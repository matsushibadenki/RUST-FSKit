import FSKit
import Foundation

final class ReferenceFileSystem: FSUnaryFileSystem, FSUnaryFileSystemOperations,
  FSManageableResourceMaintenanceOperations
{
  private let worker = Worker()
  // FSUnaryFileSystem only loads one volume at a time.
  private let reads = ReadAdmission()
  private var current: Volume27?
  private var currentBlock: BlockVolume27?

  private func openResource(_ resource: FSResource) throws -> Core {
    guard let path = resource as? FSPathURLResource else {
      throw POSIXError(.ENOTSUP)
    }
    return try Core(path.url, writable: path.isWritable)
  }

  func probeResource(resource: FSResource) async throws -> FSProbeResult {
    try await worker.run {
      if let block = resource as? FSBlockDeviceResource {
        return try Self.probeBlock(BlockMedium(block))
      }
      do {
        guard let path = resource as? FSPathURLResource else { return .notRecognized }
        let id = try Core.probe(path.url)
        return .usable(name: "RustFSKit", containerID: FSContainerIdentifier(uuid: id))
      } catch let error as POSIXError where [.ENOENT, .ENOTSUP, .ENOTDIR].contains(error.code) {
        return .notRecognized
      }
    }
  }

  static func probeBlock(_ medium: BlockMedium) throws -> FSProbeResult {
    try medium.acquire()
    defer { medium.release() }
    do {
      try medium.inspect()
      return .usable(
        name: "RustFSKit FAT16", containerID: FSContainerIdentifier(uuid: medium.containerID))
    } catch let error as POSIXError where [.ENOENT, .ENOTSUP].contains(error.code) {
      return .notRecognized
    }
  }

  func loadResource(resource: FSResource, options: FSTaskOptions) async throws -> FSVolume {
    if let block = resource as? FSBlockDeviceResource {
      return try await loadBlock { try BlockMedium(block) }
    }
    return try await worker.run {
      guard self.current == nil, self.currentBlock == nil else { throw POSIXError(.EBUSY) }
      let volume = Volume27(try self.openResource(resource), worker: self.worker, reads: self.reads)
      self.current = volume
      self.containerStatus = .ready
      return volume
    }
  }

  func loadBlock(_ medium: @escaping () throws -> BlockMedium) async throws -> BlockVolume27 {
    try await worker.run {
      guard self.current == nil, self.currentBlock == nil else { throw POSIXError(.EBUSY) }
      let transfer = try BlockTransfer(medium())
      do {
        let volume = try BlockVolume27(transfer, worker: self.worker, reads: self.reads)
        self.currentBlock = volume
        self.containerStatus = .ready
        return volume
      } catch {
        try transfer.beginDraining()
        try transfer.finishAfterOSUnload()  // Nothing was published to FSKit.
        throw error
      }
    }
  }

  func startCheck(task: FSTask, options: FSTaskOptions) throws -> Progress {
    try checkBlock(task: task, arguments: options.taskOptions)
  }

  func checkBlock(task: FSTask, arguments: [String]) throws -> Progress {
    // With or without -n, this checker never repairs. Reject repair and
    // unsupported options rather than reporting success for those requests.
    guard arguments.allSatisfy({ ["-n", "-q", "-nq", "-qn"].contains($0) }) else {
      throw POSIXError(.ENOTSUP)
    }
    let progress = Progress(totalUnitCount: 1)
    progress.isCancellable = true
    let work = DispatchGroup()
    work.enter()
    task.cancellationHandler = {
      progress.cancel()
      work.wait()
      return nil
    }
    guard
      worker.submit({
        let result = Result {
          guard !progress.isCancelled else { throw POSIXError(.ECANCELED) }
          // FSTask carries no resource. Only inspect the currently loaded block
          // volume, never a previous probe's resource.
          guard let volume = self.currentBlock else { throw POSIXError(.ENXIO) }
          try volume.verify { progress.isCancelled }
          progress.completedUnitCount = 1
        }
        work.leave()
        switch result {
        case .success: task.didComplete(error: nil)
        case .failure(let error): task.didComplete(error: error)
        }
      })
    else {
      work.leave()
      task.cancellationHandler = nil
      throw POSIXError(.EBUSY)
    }
    return progress
  }

  func startFormat(task: FSTask, options: FSTaskOptions) throws -> Progress {
    throw POSIXError(.EROFS)
  }

  func unloadResource(resource: FSResource, options: FSTaskOptions) async throws {
    reads.stop()
    try await worker.run(control: true) {
      if let block = self.currentBlock {
        try block.unload(resource)
        self.currentBlock = nil
        self.containerStatus = .notReady(status: POSIXError(.ENXIO))
        return
      }
      defer { self.current = nil }
      try self.current?.core.shutdown()
    }
  }
}
