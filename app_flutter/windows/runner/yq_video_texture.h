#ifndef RUNNER_YQ_VIDEO_TEXTURE_H_
#define RUNNER_YQ_VIDEO_TEXTURE_H_

#include <flutter/encodable_value.h>
#include <flutter/flutter_engine.h>
#include <flutter/method_channel.h>
#include <flutter_texture_registrar.h>
#include <windows.h>

#include <cstdint>
#include <functional>
#include <memory>

// C-ABI contract matching crates/yq-ffi (`#[repr(C)] pub struct YqDxgiSurface`).
extern "C" {
struct YqDxgiSurface {
  void* dxgi_shared_handle;
  uint32_t width;
  uint32_t height;
  uint32_t slot_id;
  uint64_t submitted_ns;
};

using YqFrameReadyCallback = void (*)(void* user_data);
using YqSetFrameCallbackFn = void (*)(YqFrameReadyCallback cb, void* user_data);
using YqAcquireDxgiSurfaceFn = bool (*)(YqDxgiSurface* out);
using YqReleaseDxgiSurfaceFn = void (*)(uint32_t slot_id, uint64_t submitted_ns);
}

// Bridges zero-copy DXGI shared textures exported by `yq_ffi.dll` into Flutter's
// `FlutterDesktopTextureRegistrar` via the `"com.yqdesk/video_texture"`
// MethodChannel. Dynamically loads `yq_ffi.dll` at runtime so the runner never
// requires link-time `.lib` coupling and shares the exact same DLL instance with
// Dart `dart:ffi`.
class YqVideoTextureBridge {
 public:
  using FullscreenHandler = std::function<bool(bool enabled)>;

  YqVideoTextureBridge(flutter::FlutterEngine* engine,
                       FullscreenHandler fullscreen_handler);
  ~YqVideoTextureBridge();

  YqVideoTextureBridge(const YqVideoTextureBridge&) = delete;
  YqVideoTextureBridge& operator=(const YqVideoTextureBridge&) = delete;

  // Unregisters any active texture, clears the Rust frame-ready callback, and
  // detaches the MethodChannel handler. Safe to call multiple times.
  void Dispose();

 private:
  void HandleMethodCall(
      const flutter::MethodCall<flutter::EncodableValue>& call,
      std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>> result);

  bool EnsureLibraryLoaded();
  int64_t EnsureTextureRegistered();
  void DisposeTexture();

  static void OnFrameReady(void* user_data);
  static const FlutterDesktopGpuSurfaceDescriptor* OnAcquireSurface(
      size_t width,
      size_t height,
      void* user_data);
  static void OnReleaseSurface(void* release_context);

  flutter::FlutterEngine* engine_ = nullptr;
  FlutterDesktopTextureRegistrarRef texture_registrar_ = nullptr;
  std::unique_ptr<flutter::MethodChannel<flutter::EncodableValue>> channel_;
  FullscreenHandler fullscreen_handler_;

  HMODULE ffi_module_ = nullptr;
  bool owns_module_ = false;
  YqSetFrameCallbackFn set_frame_callback_ = nullptr;
  YqAcquireDxgiSurfaceFn acquire_surface_ = nullptr;
  YqReleaseDxgiSurfaceFn release_surface_ = nullptr;

  int64_t texture_id_ = -1;
  bool disposed_ = false;
};

#endif  // RUNNER_YQ_VIDEO_TEXTURE_H_
