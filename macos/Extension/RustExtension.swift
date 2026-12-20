import FSKit
import Foundation

@main
struct RustExtension: UnaryFileSystemExtension {
  let fileSystem = ReferenceFileSystem()
}
