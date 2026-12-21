import AppKit
import FSKit
import Security

@MainActor
final class MountController: NSObject, NSApplicationDelegate, NSMenuDelegate {
  private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
  private var mounted: URL?
  private var pending = false
  private let client = FSClient.shared
  private let moduleID = (Bundle.main.bundleIdentifier ?? "") + ".module"

  func applicationDidFinishLaunching(_ notification: Notification) {
    item.button?.image = NSImage(
      systemSymbolName: "externaldrive", accessibilityDescription: "RustFSKit")
    let menu = NSMenu()
    menu.delegate = self
    item.menu = menu
    NSWorkspace.shared.notificationCenter.addObserver(
      self, selector: #selector(didUnmount(_:)),
      name: NSWorkspace.didUnmountNotification, object: nil)
  }

  @objc private func didUnmount(_ event: Notification) {
    if let url = event.userInfo?[NSWorkspace.volumeURLUserInfoKey] as? URL,
      url.standardizedFileURL == mounted?.standardizedFileURL
    {
      mounted = nil
    }
  }

  func menuNeedsUpdate(_ menu: NSMenu) {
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
    if let url = mounted { NSWorkspace.shared.open(url) }
  }
  @objc private func eject() {
    guard let url = mounted else { return }
    do {
      guard try url.resourceValues(forKeys: [.isVolumeKey]).isVolume == true else {
        mounted = nil
        throw POSIXError(.ESTALE)
      }
      try NSWorkspace.shared.unmountAndEjectDevice(at: url)
      mounted = nil
    } catch { NSAlert(error: error).runModal() }
  }

  @objc private func selectVolume() { select(writable: false) }
  @objc private func selectWritableVolume() { select(writable: true) }

  private func select(writable: Bool) {
    let panel = NSOpenPanel()
    panel.canChooseDirectories = true
    panel.canChooseFiles = false
    panel.resolvesAliases = false
    NSApp.activate(ignoringOtherApps: true)
    guard panel.runModal() == .OK, let url = panel.url else { return }
    pending = true
    Task {
      defer { pending = false }
      do {
        guard let task = SecTaskCreateFromSelf(nil),
          SecTaskCopyValueForEntitlement(task, "com.apple.developer.fskit.mount" as CFString, nil)
            as? Bool == true
        else { throw POSIXError(.EPERM) }
        let installed = try await client.installedExtensions
        guard installed.contains(where: { $0.bundleIdentifier == moduleID && $0.isEnabled }) else {
          settings()
          return
        }
        let access = url.startAccessingSecurityScopedResource()
        defer { if access { url.stopAccessingSecurityScopedResource() } }
        let resource = FSPathURLResource(url: url, writable: writable)
        mounted = try await client.mountSingleVolume(
          resource: resource, bundleID: moduleID, options: [])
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
