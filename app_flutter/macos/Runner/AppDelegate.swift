import Cocoa
import Darwin
import FlutterMacOS

@main
class AppDelegate: FlutterAppDelegate {
  private var statusItem: NSStatusItem?
  var allowQuit: Bool = false

  override func applicationDidFinishLaunching(_ notification: Notification) {
    setupStatusBarItem()
  }

  private func setupStatusBarItem() {
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    if let button = item.button {
      if let template = NSImage(named: "YQdeskTemplate") {
        template.isTemplate = true
        button.image = template
      } else if let appIcon = NSApp.applicationIconImage?.copy() as? NSImage {
        appIcon.size = NSSize(width: 18, height: 18)
        button.image = appIcon
      } else if #available(macOS 11.0, *),
                let sym = NSImage(systemSymbolName: "desktopcomputer", accessibilityDescription: "YQdesk") {
        sym.isTemplate = true
        button.image = sym
      } else {
        button.title = "YQ"
      }
      button.toolTip = "YQdesk 远程桌面"
    }

    let menu = NSMenu()
    let showItem = NSMenuItem(
      title: "显示主界面",
      action: #selector(showMainWindow(_:)),
      keyEquivalent: ""
    )
    showItem.target = self
    menu.addItem(showItem)
    menu.addItem(NSMenuItem.separator())
    let quitItem = NSMenuItem(
      title: "退出 YQdesk",
      action: #selector(quitApp(_:)),
      keyEquivalent: "q"
    )
    quitItem.target = self
    menu.addItem(quitItem)

    item.menu = menu
    statusItem = item
  }

  @objc func showMainWindow(_ sender: Any?) {
    NSApp.activate(ignoringOtherApps: true)
    if let window = mainFlutterWindow ?? NSApp.windows.first {
      if window.isMiniaturized {
        window.deminiaturize(nil)
      }
      window.makeKeyAndOrderFront(nil)
    }
  }

  @objc private func quitApp(_ sender: Any?) {
    allowQuit = true
    NSApp.terminate(nil)
  }

  override func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
    let reply = super.applicationShouldTerminate(sender)
    if reply != .terminateCancel {
      allowQuit = true
    }
    return reply
  }

  override func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
    return false
  }

  override func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
    if !flag {
      showMainWindow(nil)
    }
    return true
  }

  override func applicationWillTerminate(_ notification: Notification) {
    (mainFlutterWindow as? MainFlutterWindow)?.videoTexture?.dispose()
    if let item = statusItem {
      NSStatusBar.system.removeStatusItem(item)
      statusItem = nil
    }
    // Flush Rust FFI peer disconnect frames and restore host state cleanly.
    let rtldDefault = UnsafeMutableRawPointer(bitPattern: -2)
    if let sym = dlsym(rtldDefault, "yq_ffi_shutdown") {
      typealias YqShutdownFn = @convention(c) () -> Void
      let shutdownFn = unsafeBitCast(sym, to: YqShutdownFn.self)
      shutdownFn()
    }
  }

  override func applicationSupportsSecureRestorableState(_ app: NSApplication) -> Bool {
    return true
  }
}
