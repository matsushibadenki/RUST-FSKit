import FSKit
import Foundation

@main struct BridgeTest {
  static func main() async throws {
    let url = URL(fileURLWithPath: CommandLine.arguments[1], isDirectory: true)
    let fs = ReferenceFileSystem()
    let result = try await fs.probeResource(resource: FSPathURLResource(url: url, writable: false))
    let core = try Core(url)
    precondition(result.containerID?.uuid == core.uuid)
    let volume = Volume27(core, worker: Worker())
    precondition(volume.requestedMountOptions == .readOnly)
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
}
