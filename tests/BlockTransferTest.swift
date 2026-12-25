import FSKit
import Foundation

extension BridgeTest {
  static func offloadTest() async throws {
    let sector = 512
    let dataStart = 40 * sector
    let disk = offloadDisk(sector: sector, dataStart: dataStart)
    var connected = true
    func medium(
      _ image: Data = disk, name: String = "swift-test-disk",
      observation: WholeMediaObservation? = nil
    ) -> BlockMedium {
      BlockMedium(
        identity: name,
        geometry: fs_block_geometry(
          byte_len: UInt64(image.count), block_size: UInt64(sector),
          physical_block_size: UInt64(sector)),
        isLive: { connected },
        read: { offset, dst in
          let start = Int(offset)
          dst.copyBytes(from: image[start..<start + dst.count])
        }, observation: observation)
    }
    func rejected(_ expected: POSIXErrorCode, _ body: () throws -> Void) throws {
      do {
        try body()
        preconditionFailure("accepted request expected to fail with \(expected)")
      } catch let error as POSIXError {
        precondition(error.code == expected, "\(error.code) instead of \(expected)")
      }
    }

    var invalid = disk
    invalid[510] = 0
    try rejected(.ENOENT) { _ = try BlockTransfer(medium(invalid), testingKernelRead: true) }
    func chain(_ leaf: UInt64, _ whole: UInt64) -> [WholeMediaObservation.Node] {
      [
        .init(id: leaf, media: .init(whole: false, writable: false)),
        .init(id: whole, media: .init(whole: true, writable: false)),
      ]
    }
    var checks = 0
    let unstableDuringLoad = try WholeMediaObservation {
      checks += 1
      return chain(checks <= 2 ? 101 : 102, 103)
    }
    try rejected(.ESTALE) { _ = try BlockTransfer(medium(observation: unstableDuringLoad)) }
    let observed = try WholeMediaObservation { chain(101, 103) }
    let transfer = try BlockTransfer(medium(observation: observed), testingKernelRead: true)
    weak let heldMedium = transfer.medium
    let worker = Worker()
    let volume = try BlockVolume27(transfer, worker: worker)
    precondition(volume.requestedMountOptions == .readOnly)
    try rejected(.EBUSY) { _ = try BlockTransfer(medium()) }
    var siblingChain = chain(104, 103)
    let otherPartition = try WholeMediaObservation { siblingChain }
    try rejected(.EBUSY) {
      _ = try BlockTransfer(medium(name: "swift-test-sibling", observation: otherPartition))
    }
    try rejected(.EBUSY) { _ = try transfer.finishAfterOSUnload() }
    let fragmented = try transfer.file(0)
    let partial = try transfer.file(1)
    let mappedItem = try await worker.run { try volume.file(named: FSFileName(string: "map.bin")) }
    precondition(fragmented.kernel_read == 1 && partial.kernel_read == 0)
    let length = Int(fragmented.size)
    var recovered = Data()
    let pack: (UInt64, UInt64, UInt32) -> Bool = { logical, physical, count in
      precondition(logical == UInt64(recovered.count))
      let start = Int(physical)
      recovered.append(disk[start..<start + Int(count)])
      return false
    }
    try rejected(.ERANGE) {
      _ = try transfer.map(fragmented.node, operation: 9, offset: 0, length: length + sector) {
        _, _, _ in preconditionFailure("out-of-bounds request reached the packer")
      }
    }
    let first = try transfer.map(
      fragmented.node, operation: 9, offset: 0, length: length, pack: pack)
    precondition(first.next_offset == 1024 && first.remaining == 1024)
    let second = try transfer.map(
      fragmented.node, operation: 9, offset: 0, length: length, pack: pack)
    precondition(second.next_offset == 2048 && second.remaining == 0)
    precondition(recovered == Data([11, 12, 2, 3].flatMap { Array(repeating: $0, count: sector) }))
    try await completeThroughFSKit(volume, mappedItem, operation: 9, length: length)
    try await completeThroughFSKit(volume, mappedItem, operation: 9, length: length)
    let duplicate = try transfer.complete(
      fragmented.node, operation: 9, offset: 0, length: length, status: 0)
    precondition(duplicate == 2)
    for (operation, code) in [(-1, 0), (14, Int.max)] {
      let operationBits = UInt64(bitPattern: Int64(operation))
      _ = try transfer.map(
        fragmented.node, operation: operationBits, offset: 0, length: length
      ) { _, _, _ in true }
      try await completeThroughFSKit(
        volume, mappedItem, operation: operation, length: length,
        status: NSError(domain: NSPOSIXErrorDomain, code: code))
      let normalized = try transfer.complete(
        fragmented.node, operation: operationBits, offset: 0, length: length, status: EIO)
      precondition(normalized == 2)
    }

    var data = Data(count: sector)
    let count = try data.withUnsafeMutableBytes {
      try transfer.read(partial.node, offset: 0, into: $0)
    }
    precondition(count == 511 && data.prefix(count) == Data(repeating: 4, count: count))
    var crossing = Data(count: 80)
    let crossCount = try crossing.withUnsafeMutableBytes {
      try transfer.read(fragmented.node, offset: 1000, into: $0)
    }
    precondition(
      crossCount == 80 && crossing == Data(repeating: 12, count: 24) + Data(repeating: 2, count: 56)
    )
    try rejected(.ENOTSUP) {
      _ = try transfer.map(partial.node, operation: 10, offset: 0, length: sector) {
        _, _, _ in preconditionFailure("an ineligible item reached the packer")
      }
    }
    _ = try transfer.map(fragmented.node, operation: 0, offset: 0, length: length) { _, _, _ in true
    }
    let untracked = try transfer.complete(
      fragmented.node, operation: 0, offset: 0, length: length, status: 0)
    precondition(untracked == 3)
    _ = try transfer.map(fragmented.node, operation: 10, offset: 0, length: length) {
      _, _, _ in false
    }
    var acceptedBeforeDisconnect = 0
    try rejected(.ENXIO) {
      _ = try transfer.map(fragmented.node, operation: 11, offset: 0, length: length) {
        _, _, _ in
        acceptedBeforeDisconnect += 1
        connected = false
        return true
      }
    }
    precondition(acceptedBeforeDisconnect == 1)
    try rejected(.ENXIO) {
      _ = try transfer.map(fragmented.node, operation: 12, offset: 0, length: length) {
        _, _, _ in preconditionFailure("a disconnected medium reached the packer")
      }
    }
    await volume.unmount()
    try await completeThroughFSKit(
      volume, mappedItem, operation: 10, length: length,
      status: POSIXError(.EIO) as NSError)
    let failure = try transfer.complete(
      fragmented.node, operation: 10, offset: 0, length: length, status: EIO)
    precondition(failure == 2)
    connected = true  // A replacement resource is given the same BSD name.
    precondition(heldMedium != nil)
    try rejected(.EBUSY) { _ = try BlockTransfer(medium()) }
    try rejected(.ESTALE) {
      _ = try transfer.map(fragmented.node, operation: 12, offset: 0, length: length) {
        _, _, _ in preconditionFailure("an unmounted medium reached the packer")
      }
    }
    let abandoned = try await worker.run(control: true) { try volume.finishUnloading() }
    precondition(abandoned == 1 && heldMedium == nil)
    let replacement = try BlockTransfer(
      medium(name: "swift-test-sibling", observation: otherPartition))
    precondition(replacement.volumeID != transfer.volumeID)
    let ordinary = try replacement.file(0)
    precondition(ordinary.kernel_read == 0)
    siblingChain[1] = .init(id: 103, media: .init(whole: true, writable: true))
    try rejected(.EROFS) {
      _ = try data.withUnsafeMutableBytes {
        try replacement.read(ordinary.node, offset: 0, into: $0)
      }
    }
    siblingChain = chain(104, 103)
    try rejected(.ESTALE) {
      _ = try data.withUnsafeMutableBytes {
        try replacement.read(ordinary.node, offset: 0, into: $0)
      }
    }
    do {
      try await completeThroughFSKit(volume, mappedItem, operation: 9, length: length)
      preconditionFailure("accepted a completion for the unloaded volume")
    } catch let error as POSIXError {
      precondition(error.code == .ESTALE)
    }
    try replacement.beginDraining()
    try replacement.finishAfterOSUnload()
    print(
      "Swift block adapter: split extents, duplicate completion, read-only fallback and unload OK")
  }

  private static func completeThroughFSKit(
    _ volume: BlockCompletionVolume, _ item: FSItem, operation: Int, length: Int,
    status: NSError? = nil
  ) async throws {
    try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
      testFSKitCompletion(volume, item, 0, length, status, FSOperationID(rawValue: operation)) {
        result, error in
        if let error {
          continuation.resume(throwing: error)
        } else if result != nil {
          continuation.resume()
        } else {
          continuation.resume(throwing: POSIXError(.EIO))
        }
      }
    }
  }

  private static func offloadDisk(sector: Int, dataStart: Int) -> Data {
    let fatStart = 5 * sector
    let fatLength = 17 * sector
    let root = fatStart + 2 * fatLength
    var image = Data(count: dataStart + 4096 * sector)
    func put(_ offset: Int, _ value: UInt16) {
      image[offset] = UInt8(truncatingIfNeeded: value)
      image[offset + 1] = UInt8(value >> 8)
    }
    func link(_ cluster: Int, _ next: UInt16) {
      put(fatStart + 2 * cluster, next)
      put(fatStart + fatLength + 2 * cluster, next)
    }
    image.replaceSubrange(0..<3, with: [0xeb, 0x3c, 0x90])
    put(11, UInt16(sector))
    image[13] = 1
    put(14, 5)
    image[16] = 2
    put(17, 16)
    put(19, UInt16(image.count / sector))
    image[21] = 0xf8
    put(22, 17)
    put(510, 0xaa55)
    link(0, 0xfff8)
    link(1, 0xffff)
    link(11, 12)
    link(12, 2)
    link(2, 3)
    link(3, 0xffff)
    link(4, 0xffff)
    image.replaceSubrange(root..<root + 11, with: "MAP     BIN".utf8)
    image[root + 11] = 0x20
    put(root + 26, 11)
    put(root + 28, 2048)
    image.replaceSubrange(root + 32..<root + 43, with: "TAIL    BIN".utf8)
    image[root + 43] = 0x20
    put(root + 58, 4)
    put(root + 60, 511)
    for cluster in [2, 3, 4, 11, 12] {
      let offset = dataStart + (cluster - 2) * sector
      image.replaceSubrange(
        offset..<offset + sector, with: Data(repeating: UInt8(cluster), count: sector))
    }
    return image
  }
}
