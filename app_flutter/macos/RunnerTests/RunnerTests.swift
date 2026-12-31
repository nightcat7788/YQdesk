import CoreVideo
import Foundation
import Testing
@testable import yqdesk_flutter

@MainActor
struct RunnerTests {
  private func drainMainQueue() async {
    await withCheckedContinuation { continuation in
      DispatchQueue.main.async { continuation.resume() }
    }
  }

  @Test func textureCoalescesAndNeverConsumesOnNotification() async throws {
    var buffer: CVPixelBuffer?
    let status = CVPixelBufferCreate(nil, 4, 4, kCVPixelFormatType_32BGRA, nil, &buffer)
    try #require(status == kCVReturnSuccess)
    let pixel = try #require(buffer)
    var notifications = 0
    var copies = 0
    let texture = MacVideoTexture(read: {
      copies += 1
      return Unmanaged.passRetained(pixel).toOpaque()
    }) {
      #expect(Thread.isMainThread)
      notifications += 1
      if notifications == 1 { MacVideoTexture.frameReady() }
    }
    texture.attach()
    defer { texture.detach() }
    for _ in 0..<32 { MacVideoTexture.frameReady() }
    await drainMainQueue()
    await drainMainQueue()
    #expect(notifications == 2)
    #expect(copies == 0)
    let first = try #require(texture.copyPixelBuffer()).takeRetainedValue()
    #expect(first === pixel)
    #expect(copies == 1)

    // Detach before a queued notification is delivered. The old texture
    // must not take the replacement's buffer, even if its ID was reused.
    MacVideoTexture.frameReady()
    texture.detach()
    var replacementNotifications = 0
    let next = MacVideoTexture(read: { nil }) { replacementNotifications += 1 }
    next.attach()
    defer { next.detach() }
    #expect(texture.copyPixelBuffer() == nil)
    #expect(next.copyPixelBuffer() == nil)
    await Task.detached { MacVideoTexture.frameReady() }.value
    await drainMainQueue()
    #expect(notifications == 2)
    #expect(replacementNotifications == 1)
    #expect(copies == 1)
  }
}
