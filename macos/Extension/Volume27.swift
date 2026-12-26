import FSKit
import Foundation

final class Volume27: FSVolume, FSVolume.Handler, FSVolume.ReadWriteHandler, FSVolume
    .OpenCloseHandler
{
  let core: Core
  private let worker: Worker
  private let reads: ReadAdmission
  private var active = false
  init(_ core: Core, worker: Worker, reads: ReadAdmission = ReadAdmission()) {
    self.core = core
    self.worker = worker
    self.reads = reads
    super.init(
      volumeID: FSVolume.Identifier(uuid: core.uuid), volumeName: FSFileName(string: "RustFSKit"))
  }

  var maximumLinkCount: Int { 1 }
  var maximumNameLength: Int { 255 }
  var maximumXattrSize: Int { Int(FS_XATTR_SIZE_LIMIT) }
  var restrictsOwnershipChanges: Bool { true }
  var truncatesLongNames: Bool { false }
  var requestedMountOptions: FSVolume.MountOptions { core.writable ? [] : .readOnly }
  var supportedVolumeCapabilities: FSVolume.SupportedCapabilities {
    let caps = FSVolume.SupportedCapabilities()
    caps.caseFormat = .sensitive
    caps.supports64BitObjectIDs = true
    caps.supportsPersistentObjectIDs = true
    caps.doesNotSupportSettingFilePermissions = !core.writable
    caps.doesNotSupportVolumeSizes = !core.writable
    return caps
  }
  var volumeStatistics: FSStatFSResult {
    let stat = FSStatFSResult(fileSystemTypeName: "rustfs")
    stat.blockSize = 4096
    stat.ioSize = 65536
    if core.writable {
      let fd = open(core.url.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
      guard fd >= 0 else { return stat }
      defer { Darwin.close(fd) }
      var backing = statvfs()
      if fstatvfs(fd, &backing) == 0 {
        stat.blockSize = Int(backing.f_frsize)
        stat.totalBlocks = UInt64(backing.f_blocks)
        stat.freeBlocks = UInt64(backing.f_bfree)
        stat.availableBlocks = UInt64(backing.f_bavail)
        stat.totalFiles = UInt64(backing.f_files)
        stat.freeFiles = UInt64(backing.f_ffree)
      }
    }
    return stat
  }

  func activateVolume(options: FSTaskOptions) async throws -> FSActivateResult {
    try await activateReference()
  }

  func activateReference() async throws -> FSActivateResult {
    try await worker.run {
      guard let root = self.core.items[1], let result = FSActivateResult(rootItem: root) else {
        throw POSIXError(.EIO)
      }
      self.active = true
      self.reads.start()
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
    reads.stop()
    try? await worker.run(control: true) {
      self.active = false
      try self.core.clearMountedItems()
    }
  }
  func deactivateVolume(options: FSDeactivateOptions) async throws {
    reads.stop()
    try await worker.run(control: true) {
      self.active = false
      try self.core.clearMountedItems()
      try self.core.sync()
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
    reads.submit(on: worker) { request in
      try self.core.lookupResult(self.authorized(directory, context), name.data, request: request) { item in
        guard
          let result = FSLookupItemResult(
            foundItem: item, itemName: item.entry.display,
            itemAttributes: item.entry.attributes(writable: self.core.writable))
        else { throw POSIXError(.EIO) }
        return result
      }
    } reply: { result in
      switch result {
      case .success(let value): reply(value, nil)
      case .failure(let error): reply(nil, error)
      }
    }
  }

  func reclaimItem(_ item: FSItem) async throws {
    try await worker.run(control: true) {
      guard self.active else { return }  // Already released during unmount.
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
    try await reads.run(on: worker) { request in
      let value = try self.authorized(item, context)
      try self.core.refresh(value, request: request)
      guard
        let result = FSGetAttributesResult(
          attributes: value.entry.attributes(writable: self.core.writable))
      else { throw POSIXError(.EIO) }
      return result
    }
  }
  func enumerateDirectory(
    _ directory: FSItem, startingAt cookie: FSDirectoryCookie, verifier: FSDirectoryVerifier,
    attributes: FSItem.GetAttributesRequest?, packer: FSDirectoryEntryPacker, context: FSContext
  ) async throws -> FSEnumerateDirectoryResult {
    try await reads.run(on: worker) { request in
      let dir = try self.authorized(directory, context)
      try self.core.refresh(dir)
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
          try request.check()
          if !packer.packEntry(
            name: FSFileName(string: index == 0 ? "." : ".."), itemType: .directory,
            itemID: fs_entry_v2.identifier(id), nextCookie: FSDirectoryCookie(UInt64(index + 1)),
            attributes: nil)
          {
            return result
          }
        }
      }
      try self.core.list(
        dir, after: position <= 2 ? 0 : position - 1, verifier: version, request: request
      ) { entry in
        packer.packEntry(
          name: entry.display, itemType: entry.type,
          itemID: fs_entry_v2.identifier(entry.stat.node.id),
          nextCookie: FSDirectoryCookie(entry.stat.node.id + 1),
          attributes: attributes == nil ? nil : entry.attributes(writable: self.core.writable))
      }
      return result
    }
  }
  func openItem(_ item: FSItem, modes: FSVolume.OpenModes, context: FSContext) async throws {
    try await worker.run {
      let value = try self.authorized(item, context)
      try self.core.refresh(value)
      guard self.core.writable || !modes.contains(.write) else { throw POSIXError(.EROFS) }
      let required: UInt32 =
        (modes.contains(.read) ? 0o400 : 0) | (modes.contains(.write) ? 0o200 : 0)
      guard value.entry.stat.mode & required == required else { throw POSIXError(.EACCES) }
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
    return try await reads.run(on: worker, bytes: length) { request in
      let file = try self.core.item(item)
      guard self.active, file.modes.contains(.read) else { throw POSIXError(.EACCES) }
      let n = try buffer.withUnsafeMutableBytes {
        try self.core.read(file, offset: offset, length: length, into: $0, request: request)
      }
      guard
        let result = FSReadFileResult(
          bytesRead: n, itemAttributes: file.entry.attributes(writable: self.core.writable))
      else { throw POSIXError(.EIO) }
      return result
    }
  }

  func write(contents: Data, to item: FSItem, at offset: off_t) async throws -> FSWriteFileResult {
    guard core.writable else { throw POSIXError(.EROFS) }
    guard contents.count <= 32 << 20 else { throw POSIXError(.EFBIG) }
    return try await worker.run(bytes: contents.count) {
      let file = try self.core.item(item)
      guard self.active, file.modes.contains(.write) else { throw POSIXError(.EACCES) }
      let count = try self.core.write(file, offset: offset, contents: contents)
      guard
        let result = FSWriteFileResult(
          bytesWritten: count,
          itemAttributes: file.entry.attributes(writable: true), freeSpace: nil)
      else {
        throw POSIXError(.EIO)
      }
      return result
    }
  }

  func createItem(
    named name: FSFileName, type: FSItem.ItemType, in directory: FSItem,
    attributes: FSItem.SetAttributesRequest, context: FSContext
  ) async throws -> FSCreateItemResult {
    guard core.writable else { throw POSIXError(.EROFS) }
    guard type == .file || type == .directory else { throw POSIXError(.ENOTSUP) }
    return try await worker.run {
      let parent = try self.authorized(directory, context)
      let kind: UInt32 = type == .file ? 1 : 2
      let mode = attributes.isValid(.mode) ? attributes.mode : (kind == 1 ? 0o600 : 0o700)
      if attributes.isValid(.uid), attributes.uid != geteuid() { throw POSIXError(.EPERM) }
      if attributes.isValid(.gid), attributes.gid != getegid() { throw POSIXError(.EPERM) }
      if attributes.isValid(.size), attributes.size != 0 { throw POSIXError(.ENOTSUP) }
      let file = try self.core.create(parent, name: name.data, kind: kind, mode: mode)
      attributes.consumedAttributes = [FSItem.Attribute.mode, .uid, .gid, .size, .type]
        .reduce(into: FSItem.Attribute()) { if attributes.isValid($1) { $0.insert($1) } }
      try self.core.refresh(parent)
      guard
        let result = FSCreateItemResult(
          newItem: file, newItemName: file.entry.display,
          newItemAttributes: file.entry.attributes(writable: true),
          directoryAttributes: parent.entry.attributes(writable: true), freeSpace: nil)
      else {
        throw POSIXError(.EIO)
      }
      return result
    }
  }

  func createSymbolicLink(
    named name: FSFileName, in directory: FSItem, attributes: FSItem.SetAttributesRequest,
    linkContents: FSFileName, context: FSContext
  ) async throws -> FSCreateSymlinkResult { throw unsupportedLinkCreation }
  func createLink(to item: FSItem, named name: FSFileName, in directory: FSItem, context: FSContext)
    async throws -> FSCreateLinkResult
  { throw unsupportedLinkCreation }

  var unsupportedLinkCreation: POSIXError { POSIXError(core.writable ? .ENOTSUP : .EROFS) }
  func removeItem(
    _ item: FSItem, named name: FSFileName, from directory: FSItem, context: FSContext
  ) async throws -> FSRemoveItemResult {
    guard core.writable else { throw POSIXError(.EROFS) }
    return try await worker.run {
      let value = try self.authorized(item, context)
      let parent = try self.authorized(directory, context)
      try self.core.remove(parent, name: name.data, item: value)
      try self.core.refresh(value)
      try self.core.refresh(parent)
      guard
        let result = FSRemoveItemResult(
          itemAttributes: value.entry.attributes(writable: true),
          directoryAttributes: parent.entry.attributes(writable: true), freeSpace: nil)
      else {
        throw POSIXError(.EIO)
      }
      return result
    }
  }

  func renameItem(
    _ item: FSItem, inDirectory source: FSItem, named name: FSFileName, to target: FSFileName,
    inDirectory destination: FSItem, overItem: FSItem?, context: FSContext
  ) async throws -> FSRenameItemResult {
    guard core.writable else { throw POSIXError(.EROFS) }
    return try await worker.run {
      let value = try self.authorized(item, context)
      let from = try self.authorized(source, context)
      let to = try self.authorized(destination, context)
      let replaced = try overItem.map { try self.authorized($0, context) }
      try self.core.rename(
        value, from: from, name: name.data, to: to, newName: target.data, over: replaced)
      try self.core.refresh(value)
      try self.core.refresh(from)
      if from !== to { try self.core.refresh(to) }
      if let replaced { try self.core.refresh(replaced) }
      guard
        let result = FSRenameItemResult(
          newName: target,
          renamedItemAttributes: value.entry.attributes(writable: true),
          sourceDirectoryAttributes: from.entry.attributes(writable: true),
          destinationDirectoryAttributes: to.entry.attributes(writable: true),
          overItemAttributes: replaced?.entry.attributes(writable: true), freeSpace: nil)
      else {
        throw POSIXError(.EIO)
      }
      return result
    }
  }

  func setAttributes(_ attributes: FSItem.SetAttributesRequest, on item: FSItem, context: FSContext)
    async throws -> FSSetAttributesResult
  {
    guard core.writable else { throw POSIXError(.EROFS) }
    return try await worker.run {
      let file = try self.authorized(item, context)
      let hasSize = attributes.isValid(.size)
      let hasMode = attributes.isValid(.mode)
      let hasAccessTime = attributes.isValid(.accessTime)
      let hasModifyTime = attributes.isValid(.modifyTime)
      guard hasSize || hasMode || hasAccessTime || hasModifyTime else { throw POSIXError(.ENOTSUP) }
      if attributes.isValid(.uid) || attributes.isValid(.gid) || attributes.isValid(.flags)
        || attributes.isValid(.birthTime)
      {
        throw POSIXError(.ENOTSUP)
      }
      try self.core.set(
        file, size: hasSize ? attributes.size : nil,
        mode: hasMode ? attributes.mode : nil,
        accessed: hasAccessTime ? attributes.accessTime : nil,
        modified: hasModifyTime ? attributes.modifyTime : nil)
      attributes.consumedAttributes = []
      if hasSize { attributes.consumedAttributes.insert(.size) }
      if hasMode { attributes.consumedAttributes.insert(.mode) }
      if hasAccessTime { attributes.consumedAttributes.insert(.accessTime) }
      if hasModifyTime { attributes.consumedAttributes.insert(.modifyTime) }
      guard
        let result = FSSetAttributesResult(
          attributes: file.entry.attributes(writable: true),
          freeSpace: nil)
      else { throw POSIXError(.EIO) }
      return result
    }
  }
  func readSymbolicLink(_ item: FSItem, context: FSContext) async throws -> FSReadSymlinkResult {
    throw POSIXError(.ENOTSUP)
  }
}

extension Volume27: FSVolume.XattrHandler {
  func xattr(named name: FSFileName, of item: FSItem, context: FSContext) async throws
    -> FSGetXattrResult
  {
    try await reads.run(on: worker, bytes: Int(FS_XATTR_SIZE_LIMIT)) { request in
      let file = try self.authorized(item, context)
      let value = try self.core.getXattr(file, name: name.data, request: request)
      guard let result = FSGetXattrResult(xattrValue: value) else { throw POSIXError(.EIO) }
      return result
    }
  }

  func xattrs(of item: FSItem, context: FSContext) async throws -> FSListXattrsResult {
    try await reads.run(on: worker, bytes: Int(FS_XATTR_SIZE_LIMIT)) { request in
      let file = try self.authorized(item, context)
      let names = try self.core.listXattrs(file, request: request)
      guard let result = FSListXattrsResult(xattrNames: names) else { throw POSIXError(.EIO) }
      return result
    }
  }

  func setXattr(
    named name: FSFileName, to value: Data?, on item: FSItem,
    policy: FSVolume.SetXattrPolicy, context: FSContext
  ) async throws -> FSSetXattrResult {
    guard core.writable else { throw POSIXError(.EROFS) }
    guard (value?.count ?? 0) <= Int(FS_XATTR_SIZE_LIMIT) else { throw POSIXError(.E2BIG) }
    return try await worker.run(bytes: value?.count ?? 0) {
      let file = try self.authorized(item, context)
      try self.core.setXattr(file, name: name.data, value: value, policy: policy)
      guard let result = FSSetXattrResult(freeSpace: nil) else { throw POSIXError(.EIO) }
      return result
    }
  }
}
