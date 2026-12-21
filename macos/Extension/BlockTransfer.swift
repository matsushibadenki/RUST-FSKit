import FSKit
import Foundation

// A process-wide lease prevents two sessions in this extension from using the
// same resource. Keep the resource strongly held until the OS unloads it.
final class BlockMedium {
  private static let lock = NSLock()
  private static var leased: [String: BlockMedium] = [:]

  let identity: String
  let geometry: fs_block_geometry
  let resource: FSBlockDeviceResource?
  let isLive: () -> Bool
  let read: (UInt64, UnsafeMutableRawBufferPointer) throws -> Void

  init(
    identity: String, geometry: fs_block_geometry, isLive: @escaping () -> Bool,
    read: @escaping (UInt64, UnsafeMutableRawBufferPointer) throws -> Void,
    resource: FSBlockDeviceResource? = nil
  ) {
    self.identity = identity
    self.geometry = geometry
    self.isLive = isLive
    self.read = read
    self.resource = resource
  }

  convenience init(_ resource: FSBlockDeviceResource) throws {
    guard !resource.isRevoked, !resource.bsdName.isEmpty else { throw POSIXError(.ENXIO) }
    guard !resource.isWritable else { throw POSIXError(.EROFS) }
    let (size, overflow) = resource.blockCount.multipliedReportingOverflow(by: resource.blockSize)
    let alignment = max(resource.blockSize, resource.physicalBlockSize)
    guard !overflow, size <= UInt64(Int64.max), alignment > 0, alignment <= 1 << 20,
      alignment.nonzeroBitCount == 1, size.isMultiple(of: alignment)
    else { throw POSIXError(.EINVAL) }

    self.init(
      identity: resource.bsdName,
      geometry: fs_block_geometry(
        byte_len: size, block_size: resource.blockSize,
        physical_block_size: resource.physicalBlockSize),
      isLive: { !resource.isRevoked && !resource.isWritable },
      read: { offset, dst in
        guard !resource.isRevoked else { throw POSIXError(.ENXIO) }
        guard offset <= size, UInt64(dst.count) <= size - offset else { throw POSIXError(.ERANGE) }
        guard !dst.isEmpty else { return }

        // FSKit's direct resource reads may require full physical sectors.
        let base = offset & ~(alignment - 1)
        let end = (offset + UInt64(dst.count) + alignment - 1) & ~(alignment - 1)
        let count = Int(end - base)
        if offset == base, count == dst.count {
          let n = try resource.read(into: dst, startingAt: Int64(base), length: count)
          guard n == count else { throw POSIXError(.EIO) }
        } else {
          try withUnsafeTemporaryAllocation(byteCount: count, alignment: Int(alignment)) { buffer in
            let n = try resource.read(into: buffer, startingAt: Int64(base), length: count)
            guard n == count else { throw POSIXError(.EIO) }
            let delta = Int(offset - base)
            dst.copyMemory(from: UnsafeRawBufferPointer(rebasing: buffer[delta..<delta + dst.count]))
          }
        }
      },
      resource: resource)
  }

  func acquire() throws {
    Self.lock.lock()
    defer { Self.lock.unlock() }
    guard isLive() else { throw POSIXError(.ENXIO) }
    guard Self.leased[identity] == nil else { throw POSIXError(.EBUSY) }
    Self.leased[identity] = self
  }

  func release() {
    Self.lock.lock()
    defer { Self.lock.unlock() }
    if Self.leased[identity] === self { Self.leased.removeValue(forKey: identity) }
  }
}

private let readBlock: fs_block_read = { context, offset, data, length in
  guard let context else { return 1 }
  let medium = Unmanaged<BlockMedium>.fromOpaque(context).takeUnretainedValue()
  do {
    guard medium.isLive() else { return 1 }
    try medium.read(offset, UnsafeMutableRawBufferPointer(start: data, count: length))
    return 0
  } catch { return 1 }
}

private final class ExtentReply {
  let put: (UInt64, UInt64, UInt32) -> UInt32
  init(_ put: @escaping (UInt64, UInt64, UInt32) -> UInt32) { self.put = put }
}

// Calls run on the owning volume's worker, including completion and unload.
final class BlockTransfer {
  let medium: BlockMedium
  let volumeID = UUID()
  private var handle: OpaquePointer?
  private(set) var fileCount: UInt32 = 0

  init(_ medium: BlockMedium, testingKernelRead: Bool = false) throws {
    // FSKit doesn't expose a device-wide exclusive acquisition API. Keep
    // production mappings disabled until external quiescence is established.
    guard !testingKernelRead || medium.resource == nil else { throw POSIXError(.ENOTSUP) }
    self.medium = medium
    try medium.acquire()
    do {
      var uuid = volumeID.uuid
      var session = UUID().uuid
      let (hi, lo) = withUnsafeBytes(of: &session) {
        ($0.loadUnaligned(as: UInt64.self), $0.loadUnaligned(fromByteOffset: 8, as: UInt64.self))
      }
      try withUnsafeBytes(of: &uuid) {
        try check(
          fs_offload_open_v1(
            medium.geometry, $0.bindMemory(to: UInt8.self).baseAddress, hi, lo,
            testingKernelRead ? 1 : 0, readBlock, Unmanaged.passUnretained(medium).toOpaque(),
            &handle, &fileCount))
      }
    } catch {
      medium.release()
      throw error
    }
  }

  func file(_ index: UInt32) throws -> fs_block_file {
    var file = fs_block_file()
    try check(fs_offload_file_v1(handle, index, &file))
    return file
  }

  func requireLive() throws {
    guard handle != nil else { throw POSIXError(.ESTALE) }
    guard medium.isLive() else {
      try beginDraining()
      throw POSIXError(.ENXIO)
    }
  }

  func read(_ node: fs_node, offset: UInt64, into buffer: UnsafeMutableRawBufferPointer)
    throws -> Int
  {
    try requireLive()
    var count = 0
    try check(
      fs_offload_read_v1(
        handle, node, offset, buffer.bindMemory(to: UInt8.self).baseAddress, buffer.count,
        readBlock, Unmanaged.passUnretained(medium).toOpaque(), &count))
    return count
  }

  // The callback's Boolean describes room for another extent, so false still
  // consumes the extent that was just handed to FSKit.
  func map(
    _ node: fs_node, operation: UInt64, offset: Int64, length: Int,
    pack: @escaping (UInt64, UInt64, UInt32) -> Bool
  ) throws -> fs_map_progress {
    try requireLive()
    guard length > 0 else { throw POSIXError(.EINVAL) }
    let reply = ExtentReply { logical, physical, count in
      pack(logical, physical, count) ? 1 : 2
    }
    var result = fs_map_progress()
    try withExtendedLifetime(reply) {
      try check(
        fs_offload_map_v1(
          handle, node, operation, offset, UInt64(length),
          { context, logical, physical, count in
            guard let context else { return 0 }
            return Unmanaged<ExtentReply>.fromOpaque(context).takeUnretainedValue()
              .put(logical, physical, count)
          }, Unmanaged.passUnretained(reply).toOpaque(), &result))
    }
    return result
  }

  func complete(_ node: fs_node, operation: UInt64, offset: Int64, length: Int, status: Int32)
    throws -> UInt32
  {
    guard length >= 0 else { throw POSIXError(.EINVAL) }
    var result: UInt32 = 0
    try check(fs_offload_complete_v1(handle, node, operation, offset, UInt64(length), status, &result))
    return result
  }

  func beginDraining() throws {
    guard handle != nil else { return }
    try check(fs_offload_drain_v1(handle))
  }

  // Only load rollback (no publication) or FSKit's unload may call this.
  @discardableResult
  func finishAfterOSUnload() throws -> UInt64 {
    var abandoned: UInt64 = 0
    try check(fs_offload_finish_v1(&handle, &abandoned))
    medium.release()
    return abandoned
  }
}
