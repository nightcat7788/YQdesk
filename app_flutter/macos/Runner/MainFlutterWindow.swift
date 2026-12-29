import Cocoa
import FlutterMacOS

class MainFlutterWindow: NSWindow, NSWindowDelegate {
  override func awakeFromNib() {
    let flutterViewController = FlutterViewController()
    let windowFrame = self.frame
    self.contentViewController = flutterViewController
    self.setFrame(windowFrame, display: true)
    self.delegate = self

    RegisterGeneratedPlugins(registry: flutterViewController)

    super.awakeFromNib()
  }

  func windowShouldClose(_ sender: NSWindow) -> Bool {
    if let appDelegate = NSApp.delegate as? AppDelegate, appDelegate.allowQuit {
      return true
    }
    if sender.styleMask.contains(.fullScreen) {
      sender.toggleFullScreen(nil)
      DispatchQueue.main.asyncAfter(deadline: .now() + 0.6) {
        if !sender.styleMask.contains(.fullScreen) {
          sender.orderOut(nil)
        }
      }
      return false
    }
    sender.orderOut(nil)
    return false
  }
}
