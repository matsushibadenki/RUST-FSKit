import Foundation

extension BridgeTest {
  static func wholeMediaTest() throws {
    typealias Node = WholeMediaObservation.Node
    let slice = Node(id: 1, media: .init(whole: false, writable: false))
    let virtualWhole = Node(id: 2, media: .init(whole: true, writable: false))
    let physicalWhole = Node(id: 3, media: .init(whole: true, writable: false))
    let driver = Node(id: 4, media: nil)
    let writable = Node(id: 3, media: .init(whole: true, writable: true))
    var chain = [slice, driver, virtualWhole, physicalWhole]
    let observed = try WholeMediaObservation { chain }
    precondition(observed.wholeID == physicalWhole.id)
    try observed.revalidate()

    func expectRejected(_ expected: POSIXErrorCode, _ body: () throws -> Void) throws {
      do {
        try body()
        preconditionFailure("expected \(expected)")
      } catch let error as POSIXError {
        precondition(error.code == expected, "\(error.code) instead of \(expected)")
      }
    }

    chain = [slice, driver, virtualWhole, writable]
    try expectRejected(.EROFS) { _ = try WholeMediaObservation { chain } }
    try expectRejected(.EROFS) { try observed.revalidate() }
    chain = [slice, driver]
    try expectRejected(.ENOTSUP) { try observed.revalidate() }
    chain = [slice, Node(id: 5, media: nil), virtualWhole, physicalWhole]
    try expectRejected(.ESTALE) { try observed.revalidate() }
    chain = [slice, driver, virtualWhole, Node(id: 6, media: physicalWhole.media)]
    try expectRejected(.ESTALE) { try observed.revalidate() }
    try expectRejected(.ENOTSUP) { _ = try WholeMediaObservation { throw POSIXError(.ENOTSUP) } }
    print("IOMedia policy: whole ancestry, writable provider and replaced registry entries OK")
  }

  static func liveMediaTest(bsdName: String, expected: String) throws {
    do {
      let observation = try WholeMediaObservation(bsdName: bsdName)
      try observation.revalidate()
      guard expected == "read-only" else { throw POSIXError(.EINVAL) }
      print("\(bsdName): read-only through whole IOMedia \(observation.wholeID)")
    } catch let error as POSIXError where expected == "writable" && error.code == .EROFS {
      print("\(bsdName): writable IOMedia rejected")
    } catch let error as POSIXError where expected == "missing" && error.code == .ENXIO {
      print("\(bsdName): missing IOMedia rejected")
    }
  }
}
