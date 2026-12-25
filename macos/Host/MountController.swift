import AppKit
import FSKit
import Security

@MainActor
final class MountController: NSObject, NSApplicationDelegate, NSMenuDelegate {
  private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
  private var mounted: MountRecord?
  private var pending = false
  private let client = FSClient.shared
  private let moduleID = (Bundle.main.bundleIdentifier ?? "") + ".module"
  private let mountPreference = "lastMount.v1"

  func applicationDidFinishLaunching(_ notification: Notification) {
    item.button?.image = NSImage(
      systemSymbolName: "externaldrive", accessibilityDescription: "RustFSKit")
    let menu = NSMenu()
    menu.delegate = self
    item.menu = menu
    if let saved = UserDefaults.standard.data(forKey: mountPreference) {
      remember(MountRecord.restore(saved, lookup: MountRecord.current))
    }
    NSWorkspace.shared.notificationCenter.addObserver(
      self, selector: #selector(didUnmount(_:)),
      name: NSWorkspace.didUnmountNotification, object: nil)
  }

  @objc private func didUnmount(_ event: Notification) {
    guard let url = event.userInfo?[NSWorkspace.volumeURLUserInfoKey] as? URL,
      url.standardizedFileURL.path == mounted?.path
    else { return }
    refreshMount()
  }

  private func remember(_ record: MountRecord?) {
    mounted = record
    if let data = record?.restorationData {
      UserDefaults.standard.set(data, forKey: mountPreference)
    } else {
      UserDefaults.standard.removeObject(forKey: mountPreference)
    }
  }

  private func refreshMount() {
    if let mounted, !mounted.isCurrent(MountRecord.current) { remember(nil) }
  }

  func menuNeedsUpdate(_ menu: NSMenu) {
    refreshMount()
    menu.removeAllItems()
    func add(_ title: String, _ icon: String, _ action: Selector) {
      let command = menu.addItem(
        withTitle: NSLocalizedString(title, comment: ""), action: action, keyEquivalent: "")
      command.target = self
      command.image = NSImage(systemSymbolName: icon, accessibilityDescription: nil)
    }
    if pending {
      menu.addItem(withTitle: "RustFSKit…", action: nil, keyEquivalent: "")
    } else if mounted != nil {
      add("Show in Finder", "folder", #selector(reveal))
      add("Eject", "eject", #selector(eject))
    } else {
      add("Mount Read-Only…", "externaldrive.badge.plus", #selector(selectVolume))
      add("Mount Read–Write (Experimental)…", "pencil", #selector(selectWritableVolume))
    }
    add("File System Extensions…", "gearshape", #selector(settings))
    menu.addItem(.separator())
    add("Quit RustFSKit", "power", #selector(quit))
  }

  @objc private func quit() { NSApp.terminate(nil) }
  @objc private func settings() { _ = client.openFileSystemExtensionsSettings() }
  @objc private func reveal() {
    refreshMount()
    if let mounted { NSWorkspace.shared.open(mounted.url) }
  }
  @objc private func eject() {
    refreshMount()
    guard let mounted else { return }
    do {
      try NSWorkspace.shared.unmountAndEjectDevice(at: mounted.url)
      remember(nil)
    } catch { NSAlert(error: error).runModal() }
  }

  private func showMountIssue(_ title: String, _ detail: String, offerSettings: Bool = false) {
    NSApp.activate(ignoringOtherApps: true)
    let alert = NSAlert()
    alert.messageText = NSLocalizedString(title, comment: "")
    alert.informativeText = NSLocalizedString(detail, comment: "")
    alert.addButton(withTitle: NSLocalizedString("OK", comment: ""))
    if offerSettings {
      alert.addButton(withTitle: NSLocalizedString("File System Extensions…", comment: ""))
    }
    if alert.runModal() == .alertSecondButtonReturn { settings() }
  }

  @objc private func selectVolume() { select(writable: false) }
  @objc private func selectWritableVolume() { select(writable: true) }

  private func select(writable: Bool) {
    refreshMount()
    guard !pending, mounted == nil else { return }
    pending = true
    Task {
      defer { pending = false }
      do {
        guard let task = SecTaskCreateFromSelf(nil),
          SecTaskCopyValueForEntitlement(task, "com.apple.developer.fskit.mount" as CFString, nil)
            as? Bool == true
        else {
          showMountIssue(
            "Mount permission is missing",
            "Use a build signed with the com.apple.developer.fskit.mount entitlement.")
          return
        }
        let installed = try await client.installedExtensions
        guard let fileSystem = installed.first(where: { $0.bundleIdentifier == moduleID }) else {
          showMountIssue(
            "RustFSKit extension was not found",
            "Install a signed RustFSKit app that includes the file system extension.")
          return
        }
        guard fileSystem.isEnabled else {
          showMountIssue(
            "RustFSKit extension is disabled",
            "Enable RustFSKit in File System Extensions in System Settings.",
            offerSettings: true)
          return
        }
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.resolvesAliases = false
        NSApp.activate(ignoringOtherApps: true)
        guard panel.runModal() == .OK, let url = panel.url else { return }
        let access = url.startAccessingSecurityScopedResource()
        defer { if access { url.stopAccessingSecurityScopedResource() } }
        let resource = FSPathURLResource(url: url, writable: writable)
        let mountURL = try await client.mountSingleVolume(
          resource: resource, bundleID: moduleID, options: [])
        guard let record = MountRecord.current(at: mountURL) else {
          showMountIssue(
            "Mount could not be verified",
            "Check Finder for the volume returned by macOS.")
          return
        }
        remember(record)
        reveal()
      } catch { NSAlert(error: error).runModal() }
    }
  }
}

@main struct Host {
  @MainActor static func main() {
    let app = NSApplication.shared
    let controller = MountController()
    app.delegate = controller
    withExtendedLifetime(controller) { app.run() }
  }
}
