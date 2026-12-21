import FSKit
import Foundation

final class ReferenceFileSystem: FSUnaryFileSystem, FSUnaryFileSystemOperations {
  private let worker = Worker()
  private var current: Volume27?

  private func openResource(_ resource: FSResource) throws -> Core {
    guard let path = resource as? FSPathURLResource else {
      throw POSIXError(.ENOTSUP)
    }
    return try Core(path.url, writable: path.isWritable)
  }

  func probeResource(resource: FSResource) async throws -> FSProbeResult {
    try await worker.run {
      do {
        guard let path = resource as? FSPathURLResource else { return .notRecognized }
        let id = try Core.probe(path.url)
        return .usable(name: "RustFSKit", containerID: FSContainerIdentifier(uuid: id))
      } catch let error as POSIXError where [.ENOENT, .ENOTSUP, .ENOTDIR].contains(error.code) {
        return .notRecognized
      }
    }
  }

  func loadResource(resource: FSResource, options: FSTaskOptions) async throws -> FSVolume {
    try await worker.run {
      guard self.current == nil else { throw POSIXError(.EBUSY) }
      let volume = Volume27(try self.openResource(resource), worker: self.worker)
      self.current = volume
      self.containerStatus = .ready
      return volume
    }
  }

  func unloadResource(resource: FSResource, options: FSTaskOptions) async throws {
    try await worker.run(control: true) {
      try self.current?.core.shutdown()
      self.current = nil
    }
  }
}
