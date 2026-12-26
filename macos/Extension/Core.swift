import FSKit
import Foundation

func check(_ status: Int32) throws {
  guard status != 0 else { return }
  let codes: [POSIXErrorCode] = [
    .EIO, .ENOENT, .ESTALE, .EACCES, .EIO, .EINVAL, .EROFS,
    .EBUSY, .ENOTSUP, .ENOSPC, .ECANCELED, .EFBIG, .ENOTDIR, .EISDIR, .EEXIST, .ENOTEMPTY,
    .ENOATTR, .ERANGE, .ETIMEDOUT,
  ]
  throw POSIXError(codes.indices.contains(Int(status)) ? codes[Int(status)] : .EIO)
}

// Admission and shutdown share this lock so no read can enter the worker
// queue after a lifecycle barrier has begun draining it.
final class ReadAdmission: @unchecked Sendable {
  private let lock = NSLock()
  private var generation: UInt64 = 0
  private var active = false
  private let timeout: DispatchTimeInterval

  init(timeout: DispatchTimeInterval = .seconds(30)) { self.timeout = timeout }

  func start() { lock.withLock { active = true } }
  func stop() {
    lock.withLock {
      active = false
      generation &+= 1
    }
  }

  fileprivate func admits(_ generation: UInt64) -> Bool {
    lock.withLock { active && self.generation == generation }
  }

  private func newRequest() -> ReadRequest {
    lock.withLock {
      ReadRequest(admission: self, generation: generation, deadline: .now() + timeout)
    }
  }

  private func enqueue(_ request: ReadRequest, on worker: Worker, bytes: Int = 0,
                       _ work: @escaping () -> Void) throws {
    try lock.withLock {
      guard active, generation == request.generation else { throw POSIXError(.ECANCELED) }
      guard worker.submit(bytes: bytes, work) else { throw POSIXError(.EBUSY) }
    }
  }

  // Publish callback results on the same worker as reclaim. The body owns
  // any acquired reference until it checks for cancellation before returning.
  func submit<T>(on worker: Worker, _ body: @escaping (ReadRequest) throws -> T,
                 reply: @escaping (Result<T, Error>) -> Void) {
    let request = newRequest()
    do {
      try enqueue(request, on: worker) {
        reply(Result {
          try request.check()
          return try body(request)
        })
      }
    } catch {
      reply(.failure(error))
    }
  }

  func run<T>(on worker: Worker, bytes: Int = 0, _ body: @escaping (ReadRequest) throws -> T)
    async throws -> T
  {
    let request = newRequest()
    return try await withTaskCancellationHandler {
      try await withCheckedThrowingContinuation { continuation in
        do {
          try enqueue(request, on: worker, bytes: bytes) {
            continuation.resume(with: Result {
              try request.check()
              let result = try body(request)
              try request.check()
              return result
            })
          }
        } catch {
          continuation.resume(throwing: error)
        }
      }
    } onCancel: {
      request.cancel()
    }
  }
}

private func withReadControl<T>(_ request: ReadRequest?, _ body: (fs_read_control_v1) -> T) -> T {
  if let request { return request.withControl(body) }
  return body(fs_read_control_v1())
}

final class ReadRequest: @unchecked Sendable {
  private let admission: ReadAdmission
  fileprivate let generation: UInt64
  private let deadline: DispatchTime
  private let lock = NSLock()
  private var cancelled = false

  fileprivate init(admission: ReadAdmission, generation: UInt64, deadline: DispatchTime) {
    self.admission = admission
    self.generation = generation
    self.deadline = deadline
  }

  fileprivate func cancel() { lock.withLock { cancelled = true } }
  private func status() -> Int32 {
    if lock.withLock({ cancelled }) || !admission.admits(generation) {
      return Int32(FS_CANCELLED.rawValue)
    }
    return DispatchTime.now() >= deadline ? Int32(FS_TIMED_OUT.rawValue) : 0
  }
  func check() throws {
    let result = status()
    if result != 0 { throw POSIXError(result == FS_CANCELLED.rawValue ? .ECANCELED : .ETIMEDOUT) }
  }
  func withControl<T>(_ body: (fs_read_control_v1) -> T) -> T {
    withExtendedLifetime(self) {
      body(fs_read_control_v1(
        check: { pointer in
          guard let pointer else { return Int32(FS_INVALID.rawValue) }
          return Unmanaged<ReadRequest>.fromOpaque(pointer).takeUnretainedValue().status()
        },
        context: Unmanaged.passUnretained(self).toOpaque()))
    }
  }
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
        submitControl(work)
      } else if !submit(bytes: bytes, work) {
        continuation.resume(throwing: POSIXError(.EBUSY))
      }
    }
  }

  func submitControl(_ work: @escaping () -> Void) {
    queue.async { work() }
  }
}

final class Core {
  private var handle: OpaquePointer?
  private var request = fs_request()
  let url: URL
  let writable: Bool
  private var scoped = false
  private(set) var uuid = UUID()
  private(set) var items: [UInt64: Item] = [:]

  init(_ url: URL, writable: Bool = false) throws {
    self.url = url
    self.writable = writable
    guard url.isFileURL, fs_abi_version() >> 16 == 1, fs_abi_version() & 65535 >= 7 else {
      throw POSIXError(.ENOTSUP)
    }
    scoped = url.startAccessingSecurityScopedResource()
    do {
      let fd = open(url.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
      guard fd >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
      defer { Darwin.close(fd) }
      try check(fs_open_reference_v1(fd, writable ? 0 : 1, &handle, &request))
      var id = UUID().uuid
      try withUnsafeMutableBytes(of: &id) {
        try check(fs_volume_id_v1(handle, next(), $0.bindMemory(to: UInt8.self).baseAddress))
      }
      uuid = UUID(uuid: id)
      var root = fs_entry_v2()
      try check(fs_stat_entry_v2(handle, next(), fs_node(id: 1, generation: 1), &root))
      items[1] = Item(root)
    } catch {
      try? shutdown()
      throw error
    }
  }

  static func probe(_ url: URL) throws -> UUID {
    guard url.isFileURL else { throw POSIXError(.ENOTSUP) }
    let scoped = url.startAccessingSecurityScopedResource()
    defer { if scoped { url.stopAccessingSecurityScopedResource() } }
    let fd = open(url.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
    guard fd >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
    defer { Darwin.close(fd) }
    var id = UUID().uuid
    try withUnsafeMutableBytes(of: &id) {
      try check(fs_probe_volume_id_v1(fd, $0.bindMemory(to: UInt8.self).baseAddress))
    }
    return UUID(uuid: id)
  }

  private func next() -> fs_request {
    request.request_id += 1
    return request
  }

  func item(_ value: FSItem) throws -> Item {
    guard let item = value as? Item, items[item.key.id] === item else { throw POSIXError(.ESTALE) }
    return item
  }

  func lookup(_ parent: Item, _ name: Data, request: ReadRequest? = nil) throws -> Item {
    guard (1...255).contains(name.count) else { throw POSIXError(.EINVAL) }
    var entry = fs_entry_v2()
    try name.withUnsafeBytes { bytes in
      try check(withReadControl(request) { control in
        fs_lookup_controlled_v1(
          handle, next(), parent.key, bytes.bindMemory(to: UInt8.self).baseAddress, UInt32(name.count),
          &entry, control)
      })
    }
    return try retain(entry)
  }

  func lookupResult<T>(_ parent: Item, _ name: Data, request: ReadRequest,
                       makeResult: (Item) throws -> T) throws -> T {
    let item = try lookup(parent, name, request: request)
    do {
      let result = try makeResult(item)
      try request.check()
      return result
    } catch {
      try release(item, count: 1)
      throw error
    }
  }

  private func retain(_ entry: fs_entry_v2) throws -> Item {
    let key = entry.stat.node
    let item = items[key.id] ?? Item(entry)
    do {
      try item.validateIdentity(key)
    } catch {
      // Rust already retained the newly returned item. Leave the cached
      // generation and its references intact.
      try check(fs_forget_v1(handle, next(), key, 1))
      throw error
    }
    item.entry = entry
    item.references += 1
    items[key.id] = item
    return item
  }

  func refresh(_ item: Item, request: ReadRequest? = nil) throws {
    if writable || request != nil {
      var stat = fs_entry_v2()
      try check(withReadControl(request) { fs_stat_controlled_v1(handle, next(), item.key, &stat, $0) })
      applyMetadata(stat, to: item)
    }
  }

  private func applyMetadata(_ result: fs_entry_v2, to item: Item) {
    item.entry.entry.stat = result.stat
    item.entry.entry.parent = result.parent
    item.entry.entry.mtime_ns = result.entry.mtime_ns
    item.entry.entry.ctime_ns = result.entry.ctime_ns
    item.entry.atime_ns = result.atime_ns
  }

  func create(_ parent: Item, name: Data, kind: UInt32, mode: UInt32) throws -> Item {
    guard (1...255).contains(name.count) else { throw POSIXError(.EINVAL) }
    var result = fs_entry_v2()
    try name.withUnsafeBytes { bytes in
      try check(
        fs_create_v2(
          handle, next(), parent.key, bytes.bindMemory(to: UInt8.self).baseAddress,
          UInt32(bytes.count), kind, mode, &result))
    }
    return try retain(result)
  }

  func remove(_ parent: Item, name: Data, item: Item) throws {
    guard (1...255).contains(name.count) else { throw POSIXError(.EINVAL) }
    try name.withUnsafeBytes { bytes in
      try check(
        fs_remove_v1(
          handle, next(), parent.key, bytes.bindMemory(to: UInt8.self).baseAddress,
          UInt32(bytes.count), item.entry.stat.kind, item.key))
    }
  }

  func rename(
    _ item: Item, from source: Item, name: Data, to destination: Item, newName: Data, over: Item?
  )
    throws
  {
    guard (1...255).contains(name.count), (1...255).contains(newName.count) else {
      throw POSIXError(.EINVAL)
    }
    try name.withUnsafeBytes { old in
      try newName.withUnsafeBytes { new in
        try check(
          fs_rename_v1(
            handle, next(), source.key, old.bindMemory(to: UInt8.self).baseAddress,
            UInt32(old.count), destination.key, new.bindMemory(to: UInt8.self).baseAddress,
            UInt32(new.count), item.key, over?.key ?? fs_node(), over == nil ? 0 : 1))
      }
    }
  }

  func set(
    _ item: Item, size: UInt64?, mode: UInt32?, accessed: timespec? = nil,
    modified: timespec? = nil
  ) throws {
    func encode(_ time: timespec?) throws -> fs_time_v1 {
      guard let time else { return fs_time_v1() }
      guard let nanos = UInt32(exactly: time.tv_nsec), nanos < 1_000_000_000 else {
        throw POSIXError(.EINVAL)
      }
      return fs_time_v1(seconds: Int64(time.tv_sec), nanos: nanos)
    }
    var result = fs_entry_v2()
    var flags: UInt32 = 0
    if size != nil { flags |= UInt32(FS_SET_SIZE) }
    if mode != nil { flags |= UInt32(FS_SET_MODE) }
    if accessed != nil { flags |= UInt32(FS_SET_ATIME) }
    if modified != nil { flags |= UInt32(FS_SET_MTIME) }
    try check(
      fs_set_v2(
        handle, next(), item.key, flags, size ?? 0, mode ?? 0,
        encode(accessed), encode(modified), &result))
    applyMetadata(result, to: item)
  }

  func write(_ file: Item, offset: off_t, contents: Data) throws -> Int {
    guard offset >= 0, offset <= Int64.max - Int64(contents.count) else {
      throw POSIXError(.EINVAL)
    }
    var done = 0
    var result = fs_entry_v2()
    return try contents.withUnsafeBytes { bytes in
      while done < bytes.count {
        let count = min(bytes.count - done, 1 << 20)
        let status = fs_write_v2(
          handle, next(), file.key, 0, UInt64(offset) + UInt64(done),
          bytes.bindMemory(to: UInt8.self).baseAddress?.advanced(by: done), UInt32(count), &result)
        if status != 0 {
          if done == 0 { try check(status) }
          break
        }
        done += count
        applyMetadata(result, to: file)
      }
      return done
    }
  }

  func release(_ item: Item, count: UInt64? = nil) throws {
    let count = count ?? item.references
    guard count != 0 else { return }
    _ = try self.item(item)
    try check(fs_forget_v1(handle, next(), item.key, count))
    item.references -= count
    if item.references == 0 { items.removeValue(forKey: item.key.id) }
  }

  func list(_ parent: Item, after cookie: UInt64, verifier: UInt64, request control: ReadRequest? = nil,
            consume: (fs_entry_v2) -> Bool)
    throws
  {
    var page = [fs_entry_v2](repeating: fs_entry_v2(), count: 128)
    var cursor = cookie
    while true {
      var n: UInt32 = 0
      var version: UInt64 = 0
      try control?.check()
      let status = if let control {
        control.withControl {
          fs_list_controlled_v1(handle, next(), parent.key, cursor, verifier, &page, 128, &n, &version, $0)
        }
      } else {
        fs_list_v2(handle, next(), parent.key, cursor, verifier, &page, 128, &n, &version)
      }
      if status == FS_STALE.rawValue { throw FSError(.invalidDirectoryCookie) }
      try check(status)
      for entry in page.prefix(Int(n)) {
        try control?.check()
        if !consume(entry) { return }
        cursor = entry.stat.node.id
      }
      if n < 128 { return }
    }
  }

  func read(_ file: Item, offset: off_t, length: Int, into bytes: UnsafeMutableRawBufferPointer,
            request control: ReadRequest? = nil)
    throws -> Int
  {
    guard offset >= 0, length >= 0, length <= bytes.count, offset <= Int64.max - Int64(length)
    else { throw POSIXError(.EINVAL) }
    var done = 0
    while done < length {
      try control?.check()
      let size = min(length - done, 1 << 20)
      var n: UInt32 = 0
      let start = UInt64(offset) + UInt64(done)
      let destination = bytes.bindMemory(to: UInt8.self).baseAddress?.advanced(by: done)
      if let control {
        try check(control.withControl {
          fs_read_controlled_v1(handle, next(), file.key, 0, start, destination, UInt32(size), &n, $0)
        })
      } else {
        try check(fs_read_at_v1(handle, next(), file.key, start, destination, UInt32(size), &n))
      }
      done += Int(n)
      if n < size { break }
    }
    return done
  }

  private func checkXattr(_ status: Int32) throws {
    if status == FS_TOO_LARGE.rawValue { throw POSIXError(.E2BIG) }
    try check(status)
  }

  func getXattr(_ item: Item, name: Data, request: ReadRequest? = nil) throws -> Data {
    guard (1...255).contains(name.count) else { throw POSIXError(.EINVAL) }
    let capacity = Int(FS_XATTR_SIZE_LIMIT)
    var value = Data(count: capacity)
    var count: UInt32 = 0
    try name.withUnsafeBytes { key in
      try value.withUnsafeMutableBytes { dst in
        try checkXattr(withReadControl(request) {
          fs_get_xattr_controlled_v1(
            handle, next(), item.key, UInt32(FS_XATTR_DARWIN),
            key.bindMemory(to: UInt8.self).baseAddress, UInt32(key.count),
            dst.bindMemory(to: UInt8.self).baseAddress, UInt32(capacity), &count, $0)
        })
      }
    }
    value.count = Int(count)
    return value
  }

  func listXattrs(_ item: Item, request: ReadRequest? = nil) throws -> [FSFileName] {
    let capacity = Int(FS_XATTR_SIZE_LIMIT)
    var names = Data(count: capacity)
    var count: UInt32 = 0
    try names.withUnsafeMutableBytes { dst in
      try checkXattr(withReadControl(request) {
        fs_list_xattrs_controlled_v1(
          handle, next(), item.key, UInt32(FS_XATTR_DARWIN),
          dst.bindMemory(to: UInt8.self).baseAddress, UInt32(capacity), &count, $0)
      })
    }
    return names.prefix(Int(count)).split(separator: 0).map { FSFileName(data: Data($0)) }
  }

  func setXattr(_ item: Item, name: Data, value: Data?, policy: FSVolume.SetXattrPolicy) throws {
    let operation: Int32
    switch policy {
    case .alwaysSet: operation = FS_XATTR_SET
    case .mustCreate: operation = FS_XATTR_CREATE
    case .mustReplace: operation = FS_XATTR_REPLACE
    case .delete: operation = FS_XATTR_REMOVE
    @unknown default: throw POSIXError(.EINVAL)
    }
    guard (1...255).contains(name.count), (value == nil) == (policy == .delete) else {
      throw POSIXError(.EINVAL)
    }
    let contents = value ?? Data()
    guard contents.count <= Int(FS_XATTR_SIZE_LIMIT) else { throw POSIXError(.E2BIG) }
    try name.withUnsafeBytes { key in
      try contents.withUnsafeBytes { data in
        try checkXattr(
          fs_set_xattr_v1(
            handle, next(), item.key, UInt32(FS_XATTR_DARWIN),
            key.bindMemory(to: UInt8.self).baseAddress, UInt32(key.count),
            data.bindMemory(to: UInt8.self).baseAddress, UInt32(data.count), UInt32(operation)))
      }
    }
  }

  func sync() throws {
    var sequence: UInt64 = 0
    try check(fs_barrier_v1(handle, next(), &sequence))
  }

  func clearMountedItems() throws {
    guard let root = items[1]?.entry else { return }
    for item in Array(items.values) { try release(item) }
    items = [1: Item(root)]
  }

  func shutdown() throws {
    defer {
      items.removeAll()
      if scoped {
        url.stopAccessingSecurityScopedResource()
        scoped = false
      }
    }
    if handle != nil {
      do {
        try sync()
        for item in Array(items.values) { try release(item) }
        try check(fs_close_v1(&handle))
      } catch {
        // The worker is drained. Preserve any WAL for recovery and unlock.
        _ = fs_abandon_v1(&handle)
        throw error
      }
    }
  }

  deinit {
    try? shutdown()
  }
}

extension fs_entry_v2 {
  var stat: fs_stat_v1 { entry.stat }
  var parent: UInt64 { entry.parent }
  var display: FSFileName {
    var bytes = entry.name
    return withUnsafeBytes(of: &bytes) { FSFileName(data: Data($0.prefix(Int(entry.name_len)))) }
  }
  var type: FSItem.ItemType { stat.kind == 2 ? .directory : .file }
  static func identifier(_ id: UInt64) -> FSItem.Identifier {
    id == 1 ? .rootDirectory : FSItem.Identifier(id + 1)
  }
  var attributes: FSItem.Attributes { attributes(writable: false) }
  func attributes(writable: Bool) -> FSItem.Attributes {
    let a = FSItem.Attributes()
    a.type = type
    a.fileID = Self.identifier(stat.node.id)
    a.parentID = stat.node.id == 1 || parent == 0 ? .parentOfRoot : Self.identifier(parent)
    a.size = stat.size
    a.uid = geteuid()
    a.gid = getegid()
    a.mode =
      stat.mode & (type == .directory ? (writable ? 0o700 : 0o500) : (writable ? 0o600 : 0o400))
    a.linkCount = parent == 0 ? 0 : (type == .directory ? 2 : 1)
    a.inhibitKernelOffloadedIO = true
    func stamp(_ ns: Int64) -> timespec {
      let (s, n) = Int(ns).quotientAndRemainder(dividingBy: 1_000_000_000)
      return timespec(tv_sec: n < 0 ? s - 1 : s, tv_nsec: n < 0 ? n + 1_000_000_000 : n)
    }
    a.accessTime = stamp(atime_ns)
    a.modifyTime = stamp(entry.mtime_ns)
    a.changeTime = stamp(entry.ctime_ns)
    return a
  }
}

final class Item: FSItem {
  var entry: fs_entry_v2
  let key: fs_node
  var references: UInt64 = 0
  var modes: FSVolume.OpenModes = []
  init(_ entry: fs_entry_v2) {
    self.entry = entry
    key = entry.stat.node
    super.init()
  }

  func validateIdentity(_ node: fs_node) throws {
    guard node.id == key.id, node.generation == key.generation else {
      throw POSIXError(.ESTALE)
    }
  }
}
