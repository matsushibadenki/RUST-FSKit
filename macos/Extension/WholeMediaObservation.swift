import Foundation
import IOKit
import IOKit.storage

// This is observable IOMedia state. It does not acquire an OS write lock or
// establish immutability of a virtual medium's backing storage.
struct WholeMediaObservation {
  struct Node: Equatable {
    struct Media: Equatable {
      let whole: Bool
      let writable: Bool
    }

    let id: UInt64
    let media: Media?
  }

  let wholeID: UInt64
  var mediaID: UInt64 { chain[0].id }
  private let chain: [Node]
  private let snapshot: () throws -> [Node]

  init(bsdName: String) throws {
    try self.init { try Self.snapshot(for: bsdName) }
  }

  init(snapshot: @escaping () throws -> [Node]) throws {
    let chain = try snapshot()
    wholeID = try Self.readOnlyWholeID(in: chain)
    self.chain = chain
    self.snapshot = snapshot
  }

  func revalidate() throws {
    let current = try snapshot()
    _ = try Self.readOnlyWholeID(in: current)
    guard current == chain else { throw POSIXError(.ESTALE) }
  }

  private static func readOnlyWholeID(in chain: [Node]) throws -> UInt64 {
    // A layer can advertise itself as Whole even with another IOMedia below it.
    guard chain.first?.media != nil,
      let provider = chain.last(where: { $0.media != nil }), provider.media?.whole == true
    else { throw POSIXError(.ENOTSUP) }
    guard !chain.contains(where: { $0.media?.writable == true }) else { throw POSIXError(.EROFS) }
    return provider.id
  }

  private static func snapshot(for bsdName: String) throws -> [Node] {
    guard !bsdName.isEmpty, let matching = IOBSDNameMatching(kIOMainPortDefault, 0, bsdName) else {
      throw POSIXError(.EINVAL)
    }
    var matches: io_iterator_t = 0
    guard IOServiceGetMatchingServices(kIOMainPortDefault, matching, &matches) == KERN_SUCCESS
    else { throw POSIXError(.ENOTSUP) }
    defer { IOObjectRelease(matches) }
    var entry = try onlyEntry(in: matches)
    defer { IOObjectRelease(entry) }
    guard IOObjectConformsTo(entry, kIOMediaClass) != 0,
      property(entry, kIOBSDNameKey) as? String == bsdName
    else { throw POSIXError(.ENOTSUP) }

    let root = IORegistryGetRootEntry(kIOMainPortDefault)
    guard root != 0 else { throw POSIXError(.ENOTSUP) }
    defer { IOObjectRelease(root) }
    var chain: [Node] = []
    var visited: Set<UInt64> = []
    while IOObjectIsEqualTo(entry, root) == 0 {
      var id: UInt64 = 0
      guard IORegistryEntryGetRegistryEntryID(entry, &id) == KERN_SUCCESS, id != 0,
        visited.insert(id).inserted, chain.count < 128
      else { throw POSIXError(.ENOTSUP) }

      let media: Node.Media?
      if IOObjectConformsTo(entry, kIOMediaClass) != 0 {
        media = try Node.Media(
          whole: boolean(entry, kIOMediaWholeKey), writable: boolean(entry, kIOMediaWritableKey))
      } else {
        media = nil
      }
      chain.append(Node(id: id, media: media))

      var parents: io_iterator_t = 0
      guard IORegistryEntryGetParentIterator(entry, kIOServicePlane, &parents) == KERN_SUCCESS
      else { throw POSIXError(.ENOTSUP) }
      defer { IOObjectRelease(parents) }
      let parent = try onlyEntry(in: parents)
      IOObjectRelease(entry)
      entry = parent
    }
    return chain
  }

  private static func onlyEntry(in iterator: io_iterator_t) throws -> io_registry_entry_t {
    let first = IOIteratorNext(iterator)
    guard first != 0 else { throw POSIXError(.ENXIO) }
    let extra = IOIteratorNext(iterator)
    if extra != 0 { IOObjectRelease(extra) }
    guard extra == 0, IOIteratorIsValid(iterator) != 0 else {
      IOObjectRelease(first)
      throw POSIXError(.ENOTSUP)
    }
    return first
  }

  private static func property(_ entry: io_registry_entry_t, _ key: String) -> CFTypeRef? {
    IORegistryEntryCreateCFProperty(entry, key as CFString, kCFAllocatorDefault, 0)?
      .takeRetainedValue()
  }

  private static func boolean(_ entry: io_registry_entry_t, _ key: String) throws -> Bool {
    guard let value = property(entry, key), CFGetTypeID(value) == CFBooleanGetTypeID() else {
      throw POSIXError(.ENOTSUP)
    }
    return CFEqual(value, kCFBooleanTrue)
  }
}
