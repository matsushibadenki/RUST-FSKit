import FSKit
import Foundation

@main struct BridgeTest {
  static func main() async throws {
    if CommandLine.arguments.contains("--offload") {
      try wholeMediaTest()
      try await offloadTest()
      return
    }
    if CommandLine.arguments.count == 4, CommandLine.arguments[1] == "--media-observation" {
      try liveMediaTest(bsdName: CommandLine.arguments[2], expected: CommandLine.arguments[3])
      return
    }
    if CommandLine.arguments.count == 4, CommandLine.arguments[1] == "--fat16-image" {
      try await checkFAT16Image(CommandLine.arguments[2], outcome: CommandLine.arguments[3])
      return
    }
    let url = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
    if CommandLine.arguments.contains("--write") {
      try writableTest(url)
      return
    }
    let fs = ReferenceFileSystem()
    let result = try await fs.probeResource(resource: FSPathURLResource(url: url, writable: false))
    let core = try Core(url)
    precondition(result.containerID?.uuid == core.uuid)
    let volume = Volume27(core, worker: Worker())
    precondition(volume.requestedMountOptions == .readOnly)
    precondition(volume.unsupportedLinkCreation.code == .EROFS)
    precondition(volume.volumeID.uuid == core.uuid)
    let root = core.items[1]!
    precondition(root.entry.attributes.fileID == .rootDirectory)
    var names = [String]()
    try core.list(root, after: 0, verifier: 0) { entry in
      names.append(entry.display.string!)
      return true
    }
    precondition(names == ["hello.txt"])
    let item = try core.lookup(root, Data(names[0].utf8))
    let again = try core.lookup(root, Data(names[0].utf8))
    precondition(item === again && item.references == 2)
    do {
      try item.validateIdentity(fs_node(id: item.key.id, generation: item.key.generation + 1))
      preconditionFailure("A cached item accepted another generation")
    } catch let error as POSIXError {
      precondition(error.code == .ESTALE && item.references == 2)
    }
    precondition(item.entry.attributes.inhibitKernelOffloadedIO)
    var data = Data(count: 512)
    let n = try data.withUnsafeMutableBytes {
      try core.read(item, offset: 0, length: 512, into: $0)
    }
    precondition(data.prefix(n) == Data("Hello from Rust-FSKit!\n".utf8))
    do {
      _ = try await volume.write(contents: Data([1]), to: item, at: 0)
      preconditionFailure("Write accepted on a read-only volume")
    } catch let error as POSIXError {
      precondition(error.code == .EROFS)
    }
    try core.release(item)
    try core.shutdown()
    let next = try Core(url)
    precondition(next.uuid == core.uuid)
    try next.shutdown()
    print("Swift → C → Rust → SQLite OK")
  }

  static func writableTest(_ url: URL) throws {
    let core = try Core(url, writable: true)
    let volume = Volume27(core, worker: Worker())
    precondition(volume.requestedMountOptions.isEmpty)
    precondition(volume.unsupportedLinkCreation.code == .ENOTSUP)
    let root = core.items[1]!
    let target = Data("hello.txt".utf8)
    let old = try core.lookup(root, target)
    let temp = Data("temporary".utf8)
    let replacement = try core.create(root, name: temp, kind: 1, mode: 0o600)
    let attr = Data("org.example.rustfskit.binary".utf8)
    let value = Data([0, 0x41, 0xff, 0, 0x5a])
    try core.setXattr(old, name: attr, value: Data([1, 2]), policy: .mustCreate)
    try core.setXattr(replacement, name: attr, value: Data(), policy: .mustCreate)
    let empty = try core.getXattr(replacement, name: attr)
    precondition(empty.isEmpty)
    do {
      try core.setXattr(replacement, name: attr, value: value, policy: .mustCreate)
      preconditionFailure("Create overwrote an existing attribute")
    } catch let error as POSIXError {
      precondition(error.code == .EEXIST)
    }
    try core.setXattr(replacement, name: attr, value: value, policy: .mustReplace)
    let pendingAttrs = try core.listXattrs(replacement)
    precondition(pendingAttrs.map(\.data) == [attr])
    let count = try core.write(replacement, offset: 0, contents: Data("replacement".utf8))
    precondition(count == 11)
    try core.set(
      replacement, size: 7, mode: nil,
      accessed: timespec(tv_sec: -1, tv_nsec: 123),
      modified: timespec(tv_sec: 1_700_000_000, tv_nsec: 987_654_321))
    try core.sync()
    do {
      try core.rename(
        replacement, from: root, name: temp, to: root, newName: target, over: replacement)
      preconditionFailure("Replacement accepted a stale destination")
    } catch let error as POSIXError {
      precondition(error.code == .ESTALE)
    }
    try core.rename(replacement, from: root, name: temp, to: root, newName: target, over: old)
    let current = try core.lookup(root, target)
    precondition(current === replacement && current.entry.display.string == "hello.txt")
    precondition(old !== current)
    var bytes = Data(count: 64)
    let oldCount = try bytes.withUnsafeMutableBytes {
      try core.read(old, offset: 0, length: 64, into: $0)
    }
    precondition(bytes.prefix(oldCount) == Data("Hello from Rust-FSKit!\n".utf8))
    try core.refresh(old)
    precondition(old.entry.attributes(writable: true).linkCount == 0)
    let oldValue = try core.getXattr(old, name: attr)
    precondition(oldValue == Data([1, 2]))
    try core.setXattr(old, name: attr, value: nil, policy: .delete)
    do {
      _ = try core.getXattr(old, name: attr)
      preconditionFailure("Deleted attribute remained visible")
    } catch let error as POSIXError {
      precondition(error.code == .ENOATTR)
    }
    try core.shutdown()

    let reader = try Core(url)
    let saved = try reader.lookup(reader.items[1]!, target)
    let persisted = try reader.getXattr(saved, name: attr)
    precondition(persisted == value)
    let timestamps = saved.entry.attributes
    precondition(timestamps.accessTime.tv_sec == -1 && timestamps.accessTime.tv_nsec == 123)
    precondition(timestamps.modifyTime.tv_sec == 1_700_000_000)
    precondition(timestamps.modifyTime.tv_nsec == 987_654_321)
    try reader.shutdown()
    print("Swift writable bridge save, replacement, timestamps and persistent xattrs OK")
  }
}
