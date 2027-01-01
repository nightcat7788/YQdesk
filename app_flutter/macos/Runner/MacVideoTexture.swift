import AppKit
import CoreVideo
import Darwin
import FlutterMacOS
import Foundation

// Bind only the image Dart already opened. Loading a second Rust runtime
// would leave Flutter listening to a different, permanently empty frame slot.
private final class MacVideoSource {
  typealias Ready = @convention(c) () -> Void
  typealias Subscribe = @convention(c) (Ready?) -> Void
  typealias CopyPixel = @convention(c) () -> UnsafeMutableRawPointer?

  private let handle: UnsafeMutableRawPointer
  let subscribe: Subscribe
  let copyPixel: CopyPixel

  private init?(_ path: String) {
    guard let image = dlopen(path, RTLD_NOLOAD | RTLD_LAZY | RTLD_LOCAL) else { return nil }
    guard let subscribe = dlsym(image, "yq_ffi_mac_set_frame_callback"),
          let copy = dlsym(image, "yq_ffi_mac_copy_pixel_buffer") else {
      dlclose(image)
      return nil
    }
    handle = image
    self.subscribe = unsafeBitCast(subscribe, to: Subscribe.self)
    copyPixel = unsafeBitCast(copy, to: CopyPixel.self)
  }

  static func loaded() -> MacVideoSource? {
    guard let dir = Bundle.main.executableURL?.deletingLastPathComponent() else { return nil }
    let file = "libyq_ffi.dylib"
    var paths = [dir.appendingPathComponent(file).path,
                 dir.deletingLastPathComponent().appendingPathComponent("Frameworks/" + file).path]
    #if DEBUG
      var cursor = dir
      for _ in 0..<7 {
        let parent = cursor.deletingLastPathComponent()
        if parent == cursor { break }
        cursor = parent
        for profile in ["release", "debug"] {
          paths.append(cursor.appendingPathComponent("target/" + profile + "/" + file).path)
        }
      }
      paths.append(file)
    #endif
    for path in paths {
      if let source = MacVideoSource(path) { return source }
    }
    return nil
  }

  deinit { dlclose(handle) }
}

// Rust keeps the latest pixel buffer. A notification is just a request to
// paint it and must never acknowledge a frame on behalf of the raster thread.
final class MacVideoTexture: NSObject, FlutterTexture {
  private static let lock = NSLock()
  private static weak var current: MacVideoTexture?
  private var pending = false
  private let readLock = NSLock()
  private var attached = false
  private let read: () -> UnsafeMutableRawPointer?
  private let notify: () -> Void

  init(read: @escaping () -> UnsafeMutableRawPointer?, notify: @escaping () -> Void) {
    self.read = read
    self.notify = notify
    super.init()
  }

  func attach() {
    readLock.lock()
    attached = true
    readLock.unlock()
    Self.lock.lock()
    Self.current = self
    Self.lock.unlock()
  }

  func detach() {
    Self.lock.lock()
    if Self.current === self { Self.current = nil }
    Self.lock.unlock()
    readLock.lock()
    attached = false
    readLock.unlock()
  }

  // Called from any decoder thread. Each registration gets its own object,
  // even when Flutter reuses a numeric texture ID.
  static func frameReady() {
    lock.lock()
    defer { lock.unlock() }
    guard let texture = current, !texture.pending else { return }
    texture.pending = true
    DispatchQueue.main.async { [weak texture] in texture?.deliver() }
  }

  private func deliver() {
    Self.lock.lock()
    let active = Self.current === self
    // Rearm before calling Flutter so a concurrent last frame gets a turn.
    pending = false
    Self.lock.unlock()
    if active { notify() }
  }

  func copyPixelBuffer() -> Unmanaged<CVPixelBuffer>? {
    // Serialize the short retained read against detach. A late raster callback
    // must not consume the first frame of a subsequent registration.
    // The notification lock is never held across an FFI call.
    readLock.lock()
    defer { readLock.unlock() }
    guard attached, let retained = read() else { return nil }
    return Unmanaged<CVPixelBuffer>.fromOpaque(retained)
  }
}

final class MacVideoTextureChannel {
  private let channel: FlutterMethodChannel
  private let registry: FlutterTextureRegistry
  private var registration: (id: Int64, texture: MacVideoTexture, source: MacVideoSource)?

  init(engine: FlutterEngine) {
    registry = engine
    channel = FlutterMethodChannel(name: "com.yqdesk/video_texture",
                                   binaryMessenger: engine.binaryMessenger)
    channel.setMethodCallHandler { [weak self] call, result in
      switch call.method {
      case "ensureTexture":
        result(self?.ensureTexture())
      case "disposeTexture":
        self?.dispose()
        result(nil)
      case "sessionWindowAction" where call.arguments as? String == "home":
        guard let app = NSApp.delegate as? AppDelegate else {
          result(false)
          return
        }
        app.showMainWindow(nil)
        result(true)
      default:
        result(FlutterMethodNotImplemented)
      }
    }
  }

  private func ensureTexture() -> Int64? {
    if let registration { return registration.id }
    guard let source = MacVideoSource.loaded() else { return nil }
    let texture = MacVideoTexture(read: { source.copyPixel() }) { [weak self] in
      guard let self, let id = self.registration?.id else { return }
      self.registry.textureFrameAvailable(id)
    }
    let id = registry.register(texture)
    guard id >= 0 else { return nil }
    registration = (id, texture, source)
    texture.attach()
    // Subscription immediately signals a buffer submitted before registration.
    source.subscribe { MacVideoTexture.frameReady() }
    return id
  }

  func dispose() {
    guard let active = registration else { return }
    registration = nil
    active.texture.detach()
    active.source.subscribe(nil)
    registry.unregisterTexture(active.id)
  }
}
