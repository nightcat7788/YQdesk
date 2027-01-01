import ApplicationServices
import Cocoa
import FlutterMacOS

class MainFlutterWindow: NSWindow, NSWindowDelegate {
  private var hostPermissions: FlutterMethodChannel?
  private(set) var videoTexture: MacVideoTextureChannel?

  private static func permissionCall(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    // Only the dedicated direct-distribution host is signed for use outside
    // the App Sandbox. Never offer input consent in a sandboxed Flutter build.
    let control = Bundle.main.object(forInfoDictionaryKey: "YQDesktopControl") as? Bool == true
        && ProcessInfo.processInfo.environment["APP_SANDBOX_CONTAINER_ID"] == nil
    if call.method == "status" {
      let supported: Bool
      if #available(macOS 12.3, *) {
        supported = true
      } else {
        supported = false
      }
      result([
        "appPath": Bundle.main.bundlePath,
        "supported": supported,
        "control": control,
        "screen": supported && CGPreflightScreenCaptureAccess(),
        "input": control && AXIsProcessTrusted() && CGPreflightPostEventAccess()
      ])
      return
    }
    let pane: String
    switch call.method {
    case "screen":
      if CGRequestScreenCaptureAccess() {
        result(true)
        return
      }
      pane = "Privacy_ScreenCapture"
    case "input" where control:
      pane = "Privacy_Accessibility"
    default:
      result(FlutterMethodNotImplemented)
      return
    }
    guard let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)") else {
      result(false)
      return
    }
    result(NSWorkspace.shared.open(url))
  }

  override func awakeFromNib() {
    let flutterViewController = FlutterViewController()
    let windowFrame = self.frame
    self.contentViewController = flutterViewController
    self.setFrame(windowFrame, display: true)
    self.delegate = self

    RegisterGeneratedPlugins(registry: flutterViewController)
    let channel = FlutterMethodChannel(name: "yqdesk/mac_host",
                                       binaryMessenger: flutterViewController.engine.binaryMessenger)
    channel.setMethodCallHandler(MainFlutterWindow.permissionCall)
    hostPermissions = channel
    videoTexture = MacVideoTextureChannel(engine: flutterViewController.engine)

    super.awakeFromNib()
  }

  private var pendingHideWork: DispatchWorkItem?

  func windowDidBecomeKey(_ notification: Notification) {
    pendingHideWork?.cancel()
    pendingHideWork = nil
  }

  func windowShouldClose(_ sender: NSWindow) -> Bool {
    if let appDelegate = NSApp.delegate as? AppDelegate, appDelegate.allowQuit {
      return true
    }
    if sender.styleMask.contains(.fullScreen) {
      pendingHideWork?.cancel()
      sender.toggleFullScreen(nil)
      let work = DispatchWorkItem { [weak self, weak sender] in
        guard let self, let sender else { return }
        self.pendingHideWork = nil
        if !sender.styleMask.contains(.fullScreen) {
          sender.orderOut(nil)
        }
      }
      pendingHideWork = work
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.6, execute: work)
      return false
    }
    sender.orderOut(nil)
    return false
  }
}
