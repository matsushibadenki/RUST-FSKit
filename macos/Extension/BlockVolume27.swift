import FSKit
import Foundation

final class BlockVolume27: BlockCompletionVolume, FSVolume.Handler, FSVolume.ReadWriteHandler,
  FSVolume.KernelOffloadedIOHandler
{
  let transfer: BlockTransfer
  private let worker: Worker
  private let root: BlockItem
  private let entries: [BlockEntry]
  private let named: [Data: BlockEntry]
  private var items: [UInt64: BlockItem] = [:]
  private var active = false
  private var draining = false
  private var mounted = false
  private var unmountReceived = false

  init(_ transfer: BlockTransfer, worker: Worker) throws {
    self.transfer = transfer
    self.worker = worker
    root = BlockItem(
      BlockEntry(
        name: Data(),
        file: fs_block_file(
          node: fs_node(id: 1, generation: 1), size: 0, kernel_read: 0,
          short_name: fs_block_file().short_name
        )))
    var entries: [BlockEntry] = []
    var named: [Data: BlockEntry] = [:]
    for index in 0..<transfer.fileCount {
      let file = try transfer.file(index)
      let entry = try BlockEntry(file)
      guard named.updateValue(entry, forKey: Self.key(entry.name)) == nil else {
        throw POSIXError(.EINVAL)
      }
      entries.append(entry)
    }
    self.entries = entries
    self.named = named
    super.init(
      volumeID: FSVolume.Identifier(uuid: transfer.volumeID),
      volumeName: FSFileName(string: "RustFSKit FAT16"))
  }

  private static func key(_ data: Data) -> Data {
    Data(data.map { (97...122).contains($0) ? $0 - 32 : $0 })
  }

  var maximumLinkCount: Int { 1 }
  var maximumNameLength: Int { 12 }
  var restrictsOwnershipChanges: Bool { true }
  var truncatesLongNames: Bool { false }
  var requestedMountOptions: FSVolume.MountOptions { .readOnly }
  var supportedVolumeCapabilities: FSVolume.SupportedCapabilities {
    let caps = FSVolume.SupportedCapabilities()
    caps.caseFormat = .insensitive
    caps.doesNotSupportVolumeSizes = true
    caps.doesNotSupportSettingFilePermissions = true
    return caps
  }
  var volumeStatistics: FSStatFSResult {
    let stat = FSStatFSResult(fileSystemTypeName: "rustfs-fat16")
    stat.blockSize = Int(transfer.geometry.block_size)
    stat.ioSize = 65_536
    stat.totalBlocks = transfer.geometry.byte_len / transfer.geometry.block_size
    stat.totalFiles = UInt64(entries.count)
    return stat
  }

  func activateVolume(options: FSTaskOptions) async throws -> FSActivateResult {
    try await worker.run {
      try self.transfer.requireLive()
      guard !self.draining, let result = FSActivateResult(rootItem: self.root) else {
        throw POSIXError(.ESTALE)
      }
      self.active = true
      return result
    }
  }

  func mount(options: FSTaskOptions) async throws {
    try await worker.run {
      guard self.active else { throw POSIXError(.ESTALE) }
      try self.transfer.requireLive()
      self.mounted = true
    }
  }
  func synchronize(flags: FSSyncFlags) async throws {}
  func unmount() async {
    try? await worker.run(control: true) {
      try self.drain()
      self.unmountReceived = true
    }
  }
  func deactivateVolume(options: FSDeactivateOptions) async throws {
    try await worker.run(control: true) { try self.drain() }
  }

  private func drain() throws {
    active = false
    draining = true
    try transfer.beginDraining()
  }

  // Called on the worker by the filesystem's maintenance operation.
  func verify(cancelled: @escaping () -> Bool) throws {
    guard !draining else { throw POSIXError(.ESTALE) }
    do {
      try transfer.verify(cancelled: cancelled)
    } catch let error as POSIXError where error.code == .ECANCELED {
      throw error
    } catch {
      try drain()
      throw error
    }
  }

  // Called by the filesystem on the same worker in unloadResource.
  func unload(_ resource: FSResource) throws {
    guard transfer.medium?.resource === resource else { throw POSIXError(.ESTALE) }
    try finishUnloading()
  }

  @discardableResult
  func finishUnloading() throws -> UInt64 {
    try drain()
    guard !mounted || unmountReceived else { throw POSIXError(.EBUSY) }
    let abandoned = try transfer.finishAfterOSUnload()
    items.removeAll()
    return abandoned
  }

  private func item(_ candidate: FSItem) throws -> BlockItem {
    if candidate === root { return root }
    guard let file = candidate as? BlockItem, items[file.entry.file.node.id] === file else {
      throw POSIXError(.ESTALE)
    }
    return file
  }

  private func authorize(_ context: FSContext) throws {
    guard active else { throw POSIXError(.ESTALE) }
    try transfer.requireLive()
    guard context.effectiveUserID == Int(geteuid()) else { throw POSIXError(.EACCES) }
  }

  // The caller serializes access on the volume worker.
  func file(named name: FSFileName) throws -> BlockItem {
    guard let entry = named[Self.key(name.data)] else { throw POSIXError(.ENOENT) }
    let id = entry.file.node.id
    let item = items[id] ?? BlockItem(entry, owner: transfer.instanceID)
    items[id] = item
    return item
  }

  private func lookup(_ name: FSFileName, in directory: FSItem, context: FSContext) throws
    -> BlockItem
  {
    try authorize(context)
    guard directory === root else { throw POSIXError(.ENOTDIR) }
    return try file(named: name)
  }

  func lookupItem(
    named name: FSFileName, in directory: FSItem, context: FSContext,
    replyHandler reply: @escaping @Sendable (FSLookupItemResult?, Error?) -> Void
  ) {
    if !worker.submit({
      do {
        let item = try self.lookup(name, in: directory, context: context)
        guard
          let result = FSLookupItemResult(
            foundItem: item, itemName: FSFileName(data: item.entry.name),
            itemAttributes: item.entry.attributes)
        else { throw POSIXError(.EIO) }
        reply(result, nil)
      } catch { reply(nil, error) }
    }) {
      reply(nil, POSIXError(.EBUSY))
    }
  }

  func lookupItem(
    named name: FSFileName, in directory: FSItem, packer: FSExtentPacker, context: FSContext,
    replyHandler reply: @escaping @Sendable (FSLookupItemKOIOResult?, Error?) -> Void
  ) {
    // Opportunistic maps are optional. Serve lookup and wait for blockmapFile.
    if !worker.submit({
      do {
        let item = try self.lookup(name, in: directory, context: context)
        guard
          let result = FSLookupItemKOIOResult(
            foundItem: item, itemName: FSFileName(data: item.entry.name),
            itemAttributes: item.entry.attributes)
        else { throw POSIXError(.EIO) }
        reply(result, nil)
      } catch { reply(nil, error) }
    }) {
      reply(nil, POSIXError(.EBUSY))
    }
  }

  func reclaimItem(_ item: FSItem) async throws {
    try await worker.run(control: true) {
      guard item !== self.root else { return }
      let file = try self.item(item)
      _ = file.tryReclaim { self.items.removeValue(forKey: file.entry.file.node.id) }
    }
  }

  func attributes(
    _ desiredAttributes: FSItem.GetAttributesRequest, of item: FSItem, context: FSContext
  ) async throws -> FSGetAttributesResult {
    try await worker.run {
      try self.authorize(context)
      guard let result = FSGetAttributesResult(attributes: try self.item(item).entry.attributes)
      else { throw POSIXError(.EIO) }
      return result
    }
  }

  func enumerateDirectory(
    _ directory: FSItem, startingAt cookie: FSDirectoryCookie, verifier: FSDirectoryVerifier,
    attributes: FSItem.GetAttributesRequest?, packer: FSDirectoryEntryPacker, context: FSContext
  ) async throws -> FSEnumerateDirectoryResult {
    try await worker.run {
      try self.authorize(context)
      guard directory === self.root else { throw POSIXError(.ENOTDIR) }
      guard verifier == .initial || verifier.rawValue == 1 else {
        throw FSError(.invalidDirectoryCookie)
      }
      guard let result = FSEnumerateDirectoryResult(verifier: 1) else { throw POSIXError(.EIO) }
      let start = cookie == .initial ? 0 : cookie.rawValue
      guard start <= UInt64(self.entries.count) + 2 else { throw FSError(.invalidDirectoryCookie) }
      if attributes == nil {
        for (index, name) in [".", ".."].enumerated() where start <= UInt64(index) {
          if !packer.packEntry(
            name: FSFileName(string: name), itemType: .directory,
            itemID: index == 0 ? .rootDirectory : .parentOfRoot,
            nextCookie: FSDirectoryCookie(UInt64(index + 1)), attributes: nil)
          {
            return result
          }
        }
      }
      for (index, entry) in self.entries.enumerated() where index + 2 >= Int(start) {
        if !packer.packEntry(
          name: FSFileName(data: entry.name), itemType: .file,
          itemID: fs_entry_v2.identifier(entry.file.node.id),
          nextCookie: FSDirectoryCookie(UInt64(index + 3)),
          attributes: attributes == nil ? nil : entry.attributes)
        {
          break
        }
      }
      return result
    }
  }

  func read(from item: FSItem, at offset: off_t, length: Int, into buffer: FSMutableFileDataBuffer)
    async throws -> FSReadFileResult
  {
    guard offset >= 0, length >= 0, length <= 32 << 20 else { throw POSIXError(.EINVAL) }
    return try await worker.run(bytes: length) {
      guard self.active else { throw POSIXError(.ESTALE) }
      let entry = try self.item(item).entry
      guard entry.file.node.id != 1 else { throw POSIXError(.EISDIR) }
      let count = try buffer.withUnsafeMutableBytes { bytes in
        guard length <= bytes.count else { throw POSIXError(.EINVAL) }
        var total = 0
        while total < length {
          let count = min(length - total, 1 << 20)
          let dst = UnsafeMutableRawBufferPointer(rebasing: bytes[total..<total + count])
          let read = try self.transfer.read(
            entry.file.node, offset: UInt64(offset) + UInt64(total),
            into: dst)
          total += read
          if read < count { break }
        }
        return total
      }
      guard let result = FSReadFileResult(bytesRead: count, itemAttributes: entry.attributes)
      else { throw POSIXError(.EIO) }
      return result
    }
  }

  func blockmapFile(
    _ item: FSItem, offset: off_t, length: Int, flags: FSBlockmapFlags,
    operationID: FSOperationID, packer: FSExtentPacker
  ) async throws -> FSBlockmapResult {
    try await worker.run {
      guard self.active else { throw POSIXError(.ESTALE) }
      guard !flags.contains(.write) else { throw POSIXError(.EROFS) }
      guard flags == .read || (flags.isEmpty && operationID == .unspecified) else {
        throw POSIXError(.ENOTSUP)
      }
      let entry = try self.item(item).entry
      guard let resource = self.transfer.medium?.resource else { throw POSIXError(.ENXIO) }
      guard let result = FSBlockmapResult(freeSpace: nil) else { throw POSIXError(.EIO) }
      _ = try self.transfer.map(
        entry.file.node, operation: UInt64(bitPattern: Int64(operationID.rawValue)),
        offset: offset, length: length
      ) { logical, physical, count in
        packer.packExtent(
          resource: resource, type: .readOnly, logicalOffset: Int64(logical),
          physicalOffset: Int64(physical), length: Int(count))
      }
      return result
    }
  }

  override func finishBlockIO(
    for item: FSItem, offset: off_t, length: Int, statusCode: Int32,
    flags: FSCompleteIOFlags, operationID: FSOperationID,
    replyHandler reply: @escaping (FSCompleteIOResult?, Error?) -> Void
  ) {
    worker.submitControl {
      do {
        guard !flags.contains(.write) else { throw POSIXError(.EROFS) }
        guard flags.subtracting([.read, .async]).isEmpty else { throw POSIXError(.ENOTSUP) }
        // Reclaimed items still identify outstanding I/O from this volume.
        guard let file = item as? BlockItem, file.owner == self.transfer.instanceID else {
          throw POSIXError(.ESTALE)
        }
        guard let result = FSCompleteIOResult(itemAttributes: file.entry.attributes)
        else { throw POSIXError(.EIO) }
        _ = try self.transfer.complete(
          file.entry.file.node, operation: UInt64(bitPattern: Int64(operationID.rawValue)),
          offset: offset, length: length, status: statusCode)
        reply(result, nil)
      } catch { reply(nil, error) }
    }
  }

  func write(contents: Data, to item: FSItem, at offset: off_t) async throws -> FSWriteFileResult {
    throw POSIXError(.EROFS)
  }
  func createFile(
    named name: FSFileName, in directory: FSItem, attributes: FSItem.SetAttributesRequest,
    packer: FSExtentPacker, context: FSContext
  ) async throws -> FSCreateFileKOIOResult { throw POSIXError(.EROFS) }
  func createItem(
    named name: FSFileName, type: FSItem.ItemType, in directory: FSItem,
    attributes: FSItem.SetAttributesRequest, context: FSContext
  ) async throws -> FSCreateItemResult { throw POSIXError(.EROFS) }
  func createSymbolicLink(
    named name: FSFileName, in directory: FSItem, attributes: FSItem.SetAttributesRequest,
    linkContents: FSFileName, context: FSContext
  ) async throws -> FSCreateSymlinkResult { throw POSIXError(.EROFS) }
  func createLink(to item: FSItem, named name: FSFileName, in directory: FSItem, context: FSContext)
    async throws -> FSCreateLinkResult
  { throw POSIXError(.EROFS) }
  func removeItem(
    _ item: FSItem, named name: FSFileName, from directory: FSItem, context: FSContext
  ) async throws -> FSRemoveItemResult { throw POSIXError(.EROFS) }
  func renameItem(
    _ item: FSItem, inDirectory source: FSItem, named name: FSFileName, to target: FSFileName,
    inDirectory destination: FSItem, overItem: FSItem?, context: FSContext
  ) async throws -> FSRenameItemResult { throw POSIXError(.EROFS) }
  func setAttributes(_ request: FSItem.SetAttributesRequest, on item: FSItem, context: FSContext)
    async throws -> FSSetAttributesResult
  { throw POSIXError(.EROFS) }
  func readSymbolicLink(_ item: FSItem, context: FSContext) async throws -> FSReadSymlinkResult {
    throw POSIXError(.EINVAL)
  }
}

struct BlockEntry {
  let name: Data
  let file: fs_block_file

  init(name: Data, file: fs_block_file) {
    self.name = name
    self.file = file
  }

  init(_ file: fs_block_file) throws {
    var shortName = file.short_name
    let bytes = withUnsafeBytes(of: &shortName) { Array($0) }
    let base = bytes.prefix(8).reversed().drop(while: { $0 == 32 }).reversed()
    let ext = bytes.suffix(3).reversed().drop(while: { $0 == 32 }).reversed()
    let excluded = Set("\"*+,./:;<=>?[\\]|".utf8)
    guard !base.isEmpty,
      (Array(base) + Array(ext)).allSatisfy({
        (33...126).contains($0) && !excluded.contains($0)
      })
    else { throw POSIXError(.ENOTSUP) }
    self.init(name: Data(Array(base) + (ext.isEmpty ? [] : [46] + Array(ext))), file: file)
  }

  var attributes: FSItem.Attributes {
    let attributes = FSItem.Attributes()
    let root = file.node.id == 1
    attributes.type = root ? .directory : .file
    attributes.fileID = fs_entry_v2.identifier(file.node.id)
    attributes.parentID = root ? .parentOfRoot : .rootDirectory
    attributes.size = file.size
    attributes.uid = geteuid()
    attributes.gid = getegid()
    attributes.mode = root ? 0o500 : 0o400
    attributes.linkCount = root ? 2 : 1
    attributes.inhibitKernelOffloadedIO = file.kernel_read == 0
    return attributes
  }
}

final class BlockItem: FSItem {
  let entry: BlockEntry
  let owner: UUID?

  init(_ entry: BlockEntry, owner: UUID? = nil) {
    self.entry = entry
    self.owner = owner
    super.init()
  }
}
