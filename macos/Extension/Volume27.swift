import FSKit
import Foundation

final class Volume27: FSVolume, FSVolume.Handler, FSVolume.ReadWriteHandler, FSVolume.OpenCloseHandler {
  let core: Core
  private let worker: Worker
  private var active = false
  init(_ core: Core, worker: Worker) {
    self.core = core
    self.worker = worker
    super.init(
      volumeID: FSVolume.Identifier(uuid: core.uuid), volumeName: FSFileName(string: "RustFSKit"))
  }

  var maximumLinkCount: Int { 1 }
  var maximumNameLength: Int { 255 }
  var restrictsOwnershipChanges: Bool { true }
  var truncatesLongNames: Bool { false }
  var requestedMountOptions: FSVolume.MountOptions { .readOnly }
  var supportedVolumeCapabilities: FSVolume.SupportedCapabilities {
    let caps = FSVolume.SupportedCapabilities()
    caps.caseFormat = .sensitive
    caps.supports64BitObjectIDs = true
    caps.supportsPersistentObjectIDs = true
    caps.doesNotSupportSettingFilePermissions = true
    caps.doesNotSupportVolumeSizes = true
    return caps
  }
  var volumeStatistics: FSStatFSResult {
    let stat = FSStatFSResult(fileSystemTypeName: "rustfs")
    stat.blockSize = 4096
    stat.ioSize = 65536
    return stat
  }

  func activateVolume(options: FSTaskOptions) async throws -> FSActivateResult {
    try await worker.run {
      guard let root = self.core.items[1], let result = FSActivateResult(rootItem: root) else {
        throw POSIXError(.EIO)
      }
      self.active = true
      return result
    }
  }
  func mount(options: FSTaskOptions) async throws {
    try await worker.run { guard self.active else { throw POSIXError(.ESTALE) } }
  }
  func synchronize(flags: FSSyncFlags) async throws {
    try await worker.run(control: true) { try self.core.sync() }
  }
  func unmount() async {
    try? await worker.run(control: true) { self.active = false }
  }
  func deactivateVolume(options: FSDeactivateOptions) async throws {
    try await worker.run(control: true) {
      try self.core.sync()
      self.active = false
    }
  }
  private func authorized(_ item: FSItem, _ context: FSContext) throws -> Item {
    guard active else { throw POSIXError(.ESTALE) }
    guard context.effectiveUserID == Int(geteuid()) else { throw POSIXError(.EACCES) }
    return try core.item(item)
  }

  // Reply inside the same critical section as tryReclaim.
  func lookupItem(
    named name: FSFileName, in directory: FSItem, context: FSContext,
    replyHandler reply: @escaping @Sendable (FSLookupItemResult?, Error?) -> Void
  ) {
    let accepted = worker.submit {
      do {
        let item = try self.core.lookup(self.authorized(directory, context), name.data)
        guard
          let result = FSLookupItemResult(
            foundItem: item, itemName: item.entry.display,
            itemAttributes: item.entry.attributes)
        else { throw POSIXError(.EIO) }
        reply(result, nil)
      } catch { reply(nil, error) }
    }
    if !accepted { reply(nil, POSIXError(.EBUSY)) }
  }

  func reclaimItem(_ item: FSItem) async throws {
    try await worker.run(control: true) {
      let value = try self.core.item(item)
      var failure: Error?
      _ = item.tryReclaim {
        do { try self.core.release(value) } catch { failure = error }
      }
      if let failure { throw failure }
    }
  }
  func attributes(
    _ desiredAttributes: FSItem.GetAttributesRequest, of item: FSItem, context: FSContext
  ) async throws -> FSGetAttributesResult {
    try await worker.run {
      guard
        let result = try FSGetAttributesResult(
          attributes: self.authorized(item, context).entry.attributes)
      else { throw POSIXError(.EIO) }
      return result
    }
  }
  func enumerateDirectory(
    _ directory: FSItem, startingAt cookie: FSDirectoryCookie, verifier: FSDirectoryVerifier,
    attributes: FSItem.GetAttributesRequest?, packer: FSDirectoryEntryPacker, context: FSContext
  ) async throws -> FSEnumerateDirectoryResult {
    try await worker.run {
      let dir = try self.authorized(directory, context)
      guard dir.entry.type == .directory else { throw POSIXError(.ENOTDIR) }
      guard dir.entry.stat.mode & 0o500 == 0o500 else { throw POSIXError(.EACCES) }
      let version = dir.entry.stat.version
      guard verifier == .initial || verifier.rawValue == version else {
        throw FSError(.invalidDirectoryCookie)
      }
      guard let result = FSEnumerateDirectoryResult(verifier: version) else {
        throw POSIXError(.EIO)
      }
      // 1,2 follow dot entries. All persistent child IDs are >= 2.
      let position = cookie == .initial ? 0 : cookie.rawValue
      if attributes == nil {
        for (index, id) in [dir.key.id, dir.entry.parent].enumerated()
        where position <= UInt64(index) {
          if !packer.packEntry(
            name: FSFileName(string: index == 0 ? "." : ".."), itemType: .directory,
            itemID: fs_entry_v1.identifier(id), nextCookie: FSDirectoryCookie(UInt64(index + 1)),
            attributes: nil)
          {
            return result
          }
        }
      }
      try self.core.list(dir, after: position <= 2 ? 0 : position - 1, verifier: version) { entry in
        packer.packEntry(
          name: entry.display, itemType: entry.type,
          itemID: fs_entry_v1.identifier(entry.stat.node.id),
          nextCookie: FSDirectoryCookie(entry.stat.node.id + 1),
          attributes: attributes == nil ? nil : entry.attributes)
      }
      return result
    }
  }
  func openItem(_ item: FSItem, modes: FSVolume.OpenModes, context: FSContext) async throws {
    try await worker.run {
      let value = try self.authorized(item, context)
      guard !modes.contains(.write) else { throw POSIXError(.EROFS) }
      guard value.entry.stat.mode & 0o400 != 0 else { throw POSIXError(.EACCES) }
      value.modes.formUnion(modes)
    }
  }
  func closeItem(_ item: FSItem, modes: FSVolume.OpenModes, context: FSContext) async throws {
    try await worker.run(control: true) { try self.core.item(item).modes = modes }
  }
  func read(from item: FSItem, at offset: off_t, length: Int, into buffer: FSMutableFileDataBuffer)
    async throws -> FSReadFileResult
  {
    guard length >= 0, length <= 32 << 20 else { throw POSIXError(.EINVAL) }
    return try await worker.run(bytes: length) {
      let file = try self.core.item(item)
      guard self.active, file.modes.contains(.read) else { throw POSIXError(.EACCES) }
      let n = try buffer.withUnsafeMutableBytes {
        try self.core.read(file, offset: offset, length: length, into: $0)
      }
      guard let result = FSReadFileResult(bytesRead: n, itemAttributes: file.entry.attributes)
      else { throw POSIXError(.EIO) }
      return result
    }
  }

  func write(contents: Data, to item: FSItem, at offset: off_t) async throws -> FSWriteFileResult {
    throw POSIXError(.EROFS)
  }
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
  func setAttributes(_ attributes: FSItem.SetAttributesRequest, on item: FSItem, context: FSContext)
    async throws -> FSSetAttributesResult
  { throw POSIXError(.EROFS) }
  func readSymbolicLink(_ item: FSItem, context: FSContext) async throws -> FSReadSymlinkResult {
    throw POSIXError(.ENOTSUP)
  }
}
