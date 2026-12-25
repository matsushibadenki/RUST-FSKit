import Foundation

@main struct MountRecordTest {
  static func main() {
    let boot = UUID().uuidString
    let path = "/Volumes/RustFSKit"
    func mount(
      path: String = path, bootSession: String? = boot, id: Int32 = 123, source: String = "source"
    ) -> MountRecord {
      MountRecord(
        path: path, bootSession: bootSession, fileSystemID0: id, fileSystemID1: 42,
        fileSystemType: "fskit", source: source)
    }
    let record = mount()
    let saved = record.restorationData!
    precondition(MountRecord.restore(saved) { $0.path == path ? record : nil } == record)
    precondition(MountRecord.restore(saved) { _ in nil } == nil)
    precondition(MountRecord.restore(saved) { _ in mount(id: 124) } == nil)
    precondition(MountRecord.restore(saved) { _ in mount(source: "another volume") } == nil)
    precondition(MountRecord.restore(saved) { _ in mount(bootSession: UUID().uuidString) } == nil)
    precondition(MountRecord.restore(saved) { _ in mount(path: "/Volumes/Moved") } == nil)
    precondition(MountRecord.restore(Data("invalid".utf8)) { _ in record } == nil)
    let ephemeral = mount(bootSession: nil)
    precondition(ephemeral.restorationData == nil)
    precondition(ephemeral.isCurrent { _ in ephemeral })

    precondition(MountRecord.current(at: URL(fileURLWithPath: "/"))?.path == "/")
    precondition(MountRecord.current(at: URL(fileURLWithPath: "/System/Library")) == nil)
    print("Host mount restoration handles stale, replaced and previous-boot records")
  }
}
