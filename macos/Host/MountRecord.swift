import Darwin
import Foundation

struct MountRecord: Codable, Equatable {
  let path: String
  let bootSession: String?
  let fileSystemID0: Int32
  let fileSystemID1: Int32
  let fileSystemType: String
  let source: String

  var url: URL { URL(fileURLWithPath: path, isDirectory: true) }

  static func current(at url: URL) -> Self? {
    guard url.isFileURL else { return nil }
    var info = statfs()
    let path = url.standardizedFileURL.path
    guard statfs(path, &info) == 0, string(info.f_mntonname) == path else { return nil }
    return Self(
      path: path, bootSession: bootSessionID,
      fileSystemID0: info.f_fsid.val.0, fileSystemID1: info.f_fsid.val.1,
      fileSystemType: string(info.f_fstypename), source: string(info.f_mntfromname))
  }

  func isCurrent(_ lookup: (URL) -> Self?) -> Bool {
    lookup(url) == self
  }

  var restorationData: Data? {
    guard bootSession != nil else { return nil }
    return try? JSONEncoder().encode(self)
  }

  static func restore(_ data: Data, lookup: (URL) -> Self?) -> Self? {
    guard let record = try? JSONDecoder().decode(Self.self, from: data),
      record.bootSession != nil, record.isCurrent(lookup)
    else { return nil }
    return record
  }

  private static let bootSessionID: String? = {
    var buffer = [CChar](repeating: 0, count: 64)
    let status = buffer.withUnsafeMutableBufferPointer {
      rustfs_boot_session($0.baseAddress, $0.count)
    }
    guard status == 0 else { return nil }
    let value = buffer.withUnsafeBytes {
      String(decoding: $0.prefix(while: { $0 != 0 }), as: UTF8.self)
    }
    return UUID(uuidString: value)?.uuidString
  }()

  private static func string<T>(_ value: T) -> String {
    withUnsafeBytes(of: value) { String(decoding: $0.prefix(while: { $0 != 0 }), as: UTF8.self) }
  }
}
