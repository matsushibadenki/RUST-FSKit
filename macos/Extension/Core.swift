import FSKit
import Foundation

func check(_ status: Int32) throws {
  guard status != 0 else { return }
  let codes: [POSIXErrorCode] = [
    .EIO, .ENOENT, .ESTALE, .EACCES, .EIO, .EINVAL, .EROFS,
    .EBUSY, .ENOTSUP, .ENOSPC, .ECANCELED, .EFBIG, .ENOTDIR, .EISDIR,
  ]
  throw POSIXError(codes.indices.contains(Int(status)) ? codes[Int(status)] : .EIO)
}

// Single SQLite connection. Keep lifecycle calls available when read admission is full.
final class Worker {
  private let queue = DispatchQueue(label: "RustFSKit.volume", qos: .userInitiated)
  private let slots = DispatchSemaphore(value: 256)
  private let lock = NSLock()
  private var remaining = 32 << 20

  func submit(bytes: Int = 0, _ work: @escaping () -> Void) -> Bool {
    guard bytes >= 0, slots.wait(timeout: .now()) == .success else { return false }
    lock.lock()
    guard bytes <= remaining else {
      lock.unlock()
      slots.signal()
      return false
    }
    remaining -= bytes
    lock.unlock()
    queue.async {
      defer {
        self.lock.lock()
        self.remaining += bytes
        self.lock.unlock()
        self.slots.signal()
      }
      work()
    }
    return true
  }

  func run<T>(control: Bool = false, bytes: Int = 0, _ body: @escaping () throws -> T) async throws
    -> T
  {
    try await withCheckedThrowingContinuation { continuation in
      if Task.isCancelled && !control {
        continuation.resume(throwing: POSIXError(.ECANCELED))
        return
      }
      let work = { continuation.resume(with: Result { try body() }) }
      if control {
        queue.async { work() }
      } else if !submit(bytes: bytes, work) {
        continuation.resume(throwing: POSIXError(.EBUSY))
      }
    }
  }
}

final class Core {
  private var handle: OpaquePointer?
  private var request = fs_request()
  private let url: URL
  private var scoped = false
  private(set) var uuid = UUID()
  private(set) var items: [UInt64: Item] = [:]

  init(_ url: URL) throws {
    self.url = url
    guard url.isFileURL, fs_abi_version() >> 16 == 1, fs_abi_version() & 65535 >= 1 else {
      throw POSIXError(.ENOTSUP)
    }
    scoped = url.startAccessingSecurityScopedResource()
    do {
      let fd = open(url.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
      guard fd >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
      defer { Darwin.close(fd) }
      try check(fs_open_reference_v1(fd, 1, &handle, &request))
      var id = UUID().uuid
      try withUnsafeMutableBytes(of: &id) {
        try check(fs_volume_id_v1(handle, next(), $0.bindMemory(to: UInt8.self).baseAddress))
      }
      uuid = UUID(uuid: id)
      var root = fs_entry_v1()
      try check(fs_stat_entry_v1(handle, next(), fs_node(id: 1, generation: 1), &root))
      items[1] = Item(root)
    } catch {
      try? shutdown()
      throw error
    }
  }

  private func next() -> fs_request {
    request.request_id += 1
    return request
  }

  func item(_ value: FSItem) throws -> Item {
    guard let item = value as? Item, items[item.key.id] === item else { throw POSIXError(.ESTALE) }
    return item
  }

  func lookup(_ parent: Item, _ name: Data) throws -> Item {
    guard (1...255).contains(name.count) else { throw POSIXError(.EINVAL) }
    var entry = fs_entry_v1()
    try name.withUnsafeBytes {
      try check(
        fs_lookup_entry_v1(
          handle, next(), parent.key, $0.bindMemory(to: UInt8.self).baseAddress, UInt32(name.count),
          &entry))
    }
    let id = entry.stat.node.id
    let item = items[id] ?? Item(entry)
    item.references += 1
    items[id] = item
    return item
  }

  func release(_ item: Item) throws {
    guard item.references != 0 else { return }
    try check(fs_forget_v1(handle, next(), item.key, item.references))
    item.references = 0
    items.removeValue(forKey: item.key.id)
  }

  func list(_ parent: Item, after cookie: UInt64, verifier: UInt64, consume: (fs_entry_v1) -> Bool)
    throws
  {
    var page = [fs_entry_v1](repeating: fs_entry_v1(), count: 128)
    var cursor = cookie
    while true {
      var n: UInt32 = 0
      var version: UInt64 = 0
      let status = fs_list_v1(
        handle, next(), parent.key, cursor, verifier, &page, 128, &n, &version)
      if status == FS_STALE.rawValue { throw FSError(.invalidDirectoryCookie) }
      try check(status)
      for entry in page.prefix(Int(n)) {
        if !consume(entry) { return }
        cursor = entry.stat.node.id
      }
      if n < 128 { return }
    }
  }

  func read(_ file: Item, offset: off_t, length: Int, into bytes: UnsafeMutableRawBufferPointer)
    throws -> Int
  {
    guard offset >= 0, length >= 0, length <= bytes.count, offset <= Int64.max - Int64(length)
    else { throw POSIXError(.EINVAL) }
    var done = 0
    while done < length {
      let size = min(length - done, 1 << 20)
      var n: UInt32 = 0
      try check(
        fs_read_at_v1(
          handle, next(), file.key, UInt64(offset) + UInt64(done),
          bytes.bindMemory(to: UInt8.self).baseAddress?.advanced(by: done), UInt32(size), &n))
      done += Int(n)
      if n < size { break }
    }
    return done
  }

  func sync() throws {
    var sequence: UInt64 = 0
    try check(fs_barrier_v1(handle, next(), &sequence))
  }

  func shutdown() throws {
    if handle != nil {
      try sync()
      for item in Array(items.values) { try release(item) }
      try check(fs_close_v1(&handle))
      items.removeAll()
    }
    if scoped {
      url.stopAccessingSecurityScopedResource()
      scoped = false
    }
  }

  deinit { try? shutdown() }
}

extension fs_entry_v1 {
  var display: FSFileName {
    var bytes = name
    return withUnsafeBytes(of: &bytes) { FSFileName(data: Data($0.prefix(Int(name_len)))) }
  }
  var type: FSItem.ItemType { stat.kind == 2 ? .directory : .file }
  static func identifier(_ id: UInt64) -> FSItem.Identifier {
    id == 1 ? .rootDirectory : FSItem.Identifier(id + 1)
  }
  var attributes: FSItem.Attributes {
    let a = FSItem.Attributes()
    a.type = type
    a.fileID = Self.identifier(stat.node.id)
    a.parentID = stat.node.id == 1 ? .parentOfRoot : Self.identifier(parent)
    a.size = stat.size
    a.uid = geteuid()
    a.gid = getegid()
    a.mode = stat.mode & (type == .directory ? 0o500 : 0o400)
    a.linkCount = type == .directory ? 2 : 1
    a.inhibitKernelOffloadedIO = true
    func stamp(_ ns: Int64) -> timespec {
      let (s, n) = Int(ns).quotientAndRemainder(dividingBy: 1_000_000_000)
      return timespec(tv_sec: n < 0 ? s - 1 : s, tv_nsec: n < 0 ? n + 1_000_000_000 : n)
    }
    a.modifyTime = stamp(mtime_ns)
    a.changeTime = stamp(ctime_ns)
    return a
  }
}

final class Item: FSItem {
  let entry: fs_entry_v1
  var key: fs_node { entry.stat.node }
  var references: UInt64 = 0
  var modes: FSVolume.OpenModes = []
  init(_ entry: fs_entry_v1) {
    self.entry = entry
    super.init()
  }
}
