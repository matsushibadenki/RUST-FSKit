import FSKit
import Foundation

private final class CheckTestTask: FSTask, @unchecked Sendable {
  let reply: (Error?) -> Void

  init(reply: @escaping (Error?) -> Void) {
    self.reply = reply
    super.init()
  }

  override func didComplete(error: Error?) {
    cancellationHandler = nil
    reply(error)
  }
}

extension BridgeTest {
  static func checkFAT16Image(_ path: String, outcome: String) async throws {
    let file = try FileHandle(forReadingFrom: URL(fileURLWithPath: path))
    defer { try? file.close() }
    let length = try file.seekToEnd()
    var patch: (offset: UInt64, bytes: Data)?
    let medium = BlockMedium(
      identity: path,
      geometry: fs_block_geometry(byte_len: length, block_size: 512, physical_block_size: 512),
      isLive: { true },
      read: { offset, dst in
        try file.seek(toOffset: offset)
        guard let bytes = try file.read(upToCount: dst.count), bytes.count == dst.count else {
          throw POSIXError(.EIO)
        }
        dst.copyBytes(from: bytes)
        if let patch, patch.offset >= offset,
          patch.offset + UInt64(patch.bytes.count) <= offset + UInt64(dst.count)
        {
          let start = Int(patch.offset - offset)
          UnsafeMutableRawBufferPointer(rebasing: dst[start..<start + patch.bytes.count])
            .copyBytes(from: patch.bytes)
        }
      })

    let module = ReferenceFileSystem()
    func expect(_ code: POSIXErrorCode, _ body: () async throws -> Void) async throws {
      do {
        try await body()
        preconditionFailure("expected \(code)")
      } catch let error as POSIXError {
        precondition(error.code == code, "expected \(code), got \(error.code)")
      }
    }

    switch outcome {
    case "usable":
      try await expect(.ENXIO) { try await runCheck(module, arguments: ["-n"]) }
      let probe = try ReferenceFileSystem.probeBlock(medium)
      precondition(probe.result == .usable && probe.containerID?.uuid == medium.containerID)
      let volume = try await module.loadBlock { medium }
      precondition(volume.volumeID.uuid == probe.containerID?.uuid)
      precondition(volume.requestedMountOptions == .readOnly)
      precondition(volume.transfer.fileCount == 1)
      let info = try volume.transfer.file(0)
      precondition(info.kernel_read == 0)
      try await runCheck(module, arguments: ["-n"])
      try await expect(.ENOTSUP) { try await runCheck(module, arguments: ["-y"]) }

      // Rename the normal file in the bytes seen by the checker. The modified
      // image is still valid FAT16 but the loaded catalog must be rejected.
      try file.seek(toOffset: 0)
      guard let header = try file.read(upToCount: 512), header.count == 512 else {
        throw POSIXError(.EIO)
      }
      let boot = Array(header)
      let sectorBytes = Int(boot[11]) + 256 * Int(boot[12])
      let fatSectors = Int(boot[22]) + 256 * Int(boot[23])
      let reservedSectors = Int(boot[14]) + 256 * Int(boot[15])
      let rootSector = reservedSectors + Int(boot[16]) * fatSectors
      patch = (UInt64(rootSector * sectorBytes), Data("NEW     BIN".utf8))
      try await expect(.ESTALE) { try await runCheck(module, arguments: ["-n"]) }
      patch = nil
      try await expect(.ESTALE) { try await runCheck(module, arguments: ["-n"]) }
      try volume.finishUnloading()

      let secondModule = ReferenceFileSystem()
      let reloaded = try await secondModule.loadBlock { medium }
      precondition(reloaded.volumeID.uuid == volume.volumeID.uuid)
      precondition(reloaded.transfer.instanceID != volume.transfer.instanceID)
      let secondFAT = (reservedSectors + fatSectors) * sectorBytes
      patch = (UInt64(secondFAT + 4), Data([0, 0]))
      try await expect(.EINVAL) { try await runCheck(secondModule, arguments: ["-n"]) }
      patch = nil
      try await expect(.ESTALE) { try await runCheck(secondModule, arguments: ["-n"]) }
      try reloaded.finishUnloading()
    case "unrecognized", "unsupported":
      let probe = try ReferenceFileSystem.probeBlock(medium)
      precondition(probe.result == .notRecognized)
      let expected: POSIXErrorCode = outcome == "unrecognized" ? .ENOENT : .ENOTSUP
      try await expect(expected) { try medium.inspect() }
      try await expect(expected) { _ = try await module.loadBlock { medium } }
    case "corrupt":
      try await expect(.EINVAL) { _ = try ReferenceFileSystem.probeBlock(medium) }
      try await expect(.EINVAL) { try medium.inspect() }
      try await expect(.EINVAL) { _ = try await module.loadBlock { medium } }
    default:
      throw POSIXError(.EINVAL)
    }
    print("\(URL(fileURLWithPath: path).lastPathComponent): \(outcome)")
  }

  private static func runCheck(_ module: ReferenceFileSystem, arguments: [String]) async throws {
    try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
      let task = CheckTestTask { error in
        if let error { continuation.resume(throwing: error) } else { continuation.resume() }
      }
      do { _ = try module.checkBlock(task: task, arguments: arguments) } catch {
        continuation.resume(throwing: error)
      }
    }
  }
}
