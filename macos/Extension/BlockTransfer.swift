import FSKit
import Foundation

// Keep the resource strongly held until the OS unloads it. The BSD name also
// stays reserved if the OS reuses it for another IOMedia while we're draining.
final class BlockMedium {
  private enum Key: Hashable {
    case bsd(String)
    case whole(UInt64)
  }

  private static let lock = NSLock()
  private static var leased: [Key: BlockMedium] = [:]
  private static let containerSeed = UUID().uuid

  private let keys: [Key]
  private let observation: WholeMediaObservation?
  let geometry: fs_block_geometry
  let containerID: UUID
  let resource: FSBlockDeviceResource?
  let isLive: () -> Bool
  let read: (UInt64, UnsafeMutableRawBufferPointer) throws -> Void

  init(
    identity: String, geometry: fs_block_geometry, isLive: @escaping () -> Bool,
    read: @escaping (UInt64, UnsafeMutableRawBufferPointer) throws -> Void,
    resource: FSBlockDeviceResource? = nil, observation: WholeMediaObservation? = nil
  ) {
    keys = [.bsd(identity)] + (observation.map { [.whole($0.wholeID)] } ?? [])
    self.observation = observation
    self.geometry = geometry
    containerID = observation.map { Self.identifier(for: $0.mediaID) } ?? UUID()
    self.isLive = isLive
    self.read = read
    self.resource = resource
  }

  private static func identifier(for registryID: UInt64) -> UUID {
    // FAT16 has no container UUID. Keep probe and load consistent for this
    // IOMedia within the lifetime of this extension.
    var token = containerSeed
    var id = registryID.bigEndian
    withUnsafeBytes(of: &id) { idBytes in
      withUnsafeMutableBytes(of: &token) { uuid in
        uuid[7] = idBytes[0]  // Leave the UUID version and variant bytes untouched.
        uuid[9..<16].copyBytes(from: idBytes[1..<8])
      }
    }
    return UUID(uuid: token)
  }

  func inspect(cancelled: @escaping () -> Bool = { false }) throws {
    try checkForUse()
    try withBlockReader(self, cancelled: cancelled) { read, context in
      fs_fat16_inspect_v1(geometry, read, context)
    }
    try checkForUse()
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
        try withUnsafeTemporaryAllocation(byteCount: count, alignment: Int(alignment)) { buffer in
          let n = try resource.read(into: buffer, startingAt: Int64(base), length: count)
          guard n == count else { throw POSIXError(.EIO) }
          let delta = Int(offset - base)
          dst.copyMemory(from: UnsafeRawBufferPointer(rebasing: buffer[delta..<delta + dst.count]))
        }
      },
      resource: resource, observation: try WholeMediaObservation(bsdName: resource.bsdName))
  }

  func checkForUse() throws {
    guard isLive() else { throw POSIXError(.ENXIO) }
    try observation?.revalidate()
  }

  func acquire() throws {
    try checkForUse()
    Self.lock.lock()
    defer { Self.lock.unlock() }
    guard keys.allSatisfy({ Self.leased[$0] == nil }) else { throw POSIXError(.EBUSY) }
    for key in keys { Self.leased[key] = self }
  }

  func release() {
    Self.lock.lock()
    defer { Self.lock.unlock() }
    for key in keys where Self.leased[key] === self {
      Self.leased.removeValue(forKey: key)
    }
  }
}

private final class BlockReader {
  let medium: BlockMedium
  let cancelled: () -> Bool
  let checkRequest: () throws -> Void
  var error: Error?

  init(_ medium: BlockMedium, cancelled: @escaping () -> Bool, checkRequest: @escaping () throws -> Void) {
    self.medium = medium
    self.cancelled = cancelled
    self.checkRequest = checkRequest
  }
}

private func withBlockReader(
  _ medium: BlockMedium, cancelled: @escaping () -> Bool = { false },
  checkRequest: @escaping () throws -> Void = {},
  _ operation: (fs_block_read, UnsafeMutableRawPointer) -> Int32
) throws {
  let reader = BlockReader(medium, cancelled: cancelled, checkRequest: checkRequest)
  let status = withExtendedLifetime(reader) {
    operation(
      { context, offset, data, length in
        guard let context else { return 1 }
        let reader = Unmanaged<BlockReader>.fromOpaque(context).takeUnretainedValue()
        do {
          try reader.checkRequest()
          guard !reader.cancelled() else { throw POSIXError(.ECANCELED) }
          guard reader.medium.isLive() else { throw POSIXError(.ENXIO) }
          try reader.medium.read(offset, UnsafeMutableRawBufferPointer(start: data, count: length))
          return 0
        } catch {
          reader.error = error
          return 1
        }
      }, Unmanaged.passUnretained(reader).toOpaque())
  }
  if let error = reader.error { throw error }
  try checkRequest()
  guard !cancelled() else { throw POSIXError(.ECANCELED) }
  try check(status)
}

private final class ExtentReply {
  let put: (UInt64, UInt64, UInt32) -> UInt32
  init(_ put: @escaping (UInt64, UInt64, UInt32) -> UInt32) { self.put = put }
}

// Calls run on the owning volume's worker, including completion and unload.
final class BlockTransfer {
  private(set) var medium: BlockMedium?
  let geometry: fs_block_geometry
  let volumeID: UUID
  let instanceID = UUID()
  private var handle: OpaquePointer?
  private(set) var fileCount: UInt32 = 0

  init(_ medium: BlockMedium, testingKernelRead: Bool = false) throws {
    // An IOMedia observation does not keep the bytes immutable for cached maps.
    guard !testingKernelRead || medium.resource == nil else { throw POSIXError(.ENOTSUP) }
    self.medium = medium
    geometry = medium.geometry
    volumeID = medium.containerID
    try medium.acquire()
    do {
      var uuid = volumeID.uuid
      var session = instanceID.uuid
      let (hi, lo) = withUnsafeBytes(of: &session) {
        ($0.loadUnaligned(as: UInt64.self), $0.loadUnaligned(fromByteOffset: 8, as: UInt64.self))
      }
      try withUnsafeBytes(of: &uuid) {
        let mediumID = $0.bindMemory(to: UInt8.self).baseAddress
        try withBlockReader(medium) { read, context in
          fs_offload_open_v1(
            medium.geometry, mediumID, hi, lo, testingKernelRead ? 1 : 0, read, context,
            &handle, &fileCount)
        }
      }
      try medium.checkForUse()
    } catch {
      if handle != nil {
        // Metadata was parsed but no map or item has been published.
        try beginDraining()
        try finishAfterOSUnload()
      } else {
        medium.release()
      }
      throw error
    }
  }

  func file(_ index: UInt32) throws -> fs_block_file {
    var file = fs_block_file()
    try check(fs_offload_file_v1(handle, index, &file))
    return file
  }

  @discardableResult
  func requireLive() throws -> BlockMedium {
    guard handle != nil, let medium else { throw POSIXError(.ESTALE) }
    do {
      try medium.checkForUse()
    } catch {
      try beginDraining()
      throw error
    }
    return medium
  }

  func read(_ node: fs_node, offset: UInt64, into buffer: UnsafeMutableRawBufferPointer,
            request: ReadRequest? = nil)
    throws -> Int
  {
    let medium = try requireLive()
    var count = 0
    try withBlockReader(medium, checkRequest: { if let request { try request.check() } }) { read, context in
      fs_offload_read_v1(
        handle, node, offset, buffer.bindMemory(to: UInt8.self).baseAddress, buffer.count,
        read, context, &count)
    }
    try requireLive()
    return count
  }

  func verify(cancelled: @escaping () -> Bool) throws {
    let medium = try requireLive()
    try withBlockReader(medium, cancelled: cancelled) { read, context in
      fs_offload_verify_v1(handle, read, context)
    }
    try requireLive()
  }

  // The callback's Boolean describes room for another extent, so false still
  // consumes the extent that was just handed to FSKit.
  func map(
    _ node: fs_node, operation: UInt64, offset: Int64, length: Int,
    pack: @escaping (UInt64, UInt64, UInt32) -> Bool
  ) throws -> fs_map_progress {
    let medium = try requireLive()
    guard length > 0 else { throw POSIXError(.EINVAL) }
    let reply = ExtentReply { [medium] logical, physical, count in
      guard medium.isLive() else { return 0 }
      return pack(logical, physical, count) ? 1 : 2
    }
    var result = fs_map_progress()
    let status = withExtendedLifetime(reply) {
      fs_offload_map_v1(
        handle, node, operation, offset, UInt64(length),
        { context, logical, physical, count in
          guard let context else { return 0 }
          return Unmanaged<ExtentReply>.fromOpaque(context).takeUnretainedValue()
            .put(logical, physical, count)
        }, Unmanaged.passUnretained(reply).toOpaque(), &result)
    }
    try requireLive()
    try check(status)
    return result
  }

  func complete(_ node: fs_node, operation: UInt64, offset: Int64, length: Int, status: Int32)
    throws -> UInt32
  {
    guard handle != nil else { throw POSIXError(.ESTALE) }
    guard length >= 0 else { throw POSIXError(.EINVAL) }
    var result: UInt32 = 0
    try check(
      fs_offload_complete_v1(handle, node, operation, offset, UInt64(length), status, &result))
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
    medium?.release()
    medium = nil
    return abandoned
  }
}
