#ifndef RUNNER_YQ_VIDEO_TEXTURE_H_
#define RUNNER_YQ_VIDEO_TEXTURE_H_

#include <flutter/encodable_value.h>
#include <flutter/flutter_engine.h>
#include <flutter/method_channel.h>
#include <flutter_texture_registrar.h>
#include <windows.h>

#include <atomic>
#include <cstdint>
#include <functional>
#include <memory>
#include <mutex>
#include <string>
#include <unordered_map>
#include <vector>

#include "file_drag.h"

// Custom Win32 message posted from the detached STA file-picker worker thread
// back to the Flutter UI thread so `MethodResult::Success` always runs safely
// on the platform thread.
constexpr UINT kWmYqPickFilesComplete = WM_APP + 0x42;
constexpr UINT kWmYqRunFileDrag = WM_APP + 0x44;

struct YqPickFilesPayload {
  uint64_t request_id = 0;
  std::vector<std::string> paths;
};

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
using YqShutdownFn = void (*)();
using YqInputMouseRelFn = void (*)(int32_t dx, int32_t dy);
}

// Bridges zero-copy DXGI shared textures exported by `yq_ffi.dll` into Flutter's
// `FlutterDesktopTextureRegistrar` via the `"com.yqdesk/video_texture"`
// MethodChannel, along with native Win32 fullscreen, file drag-drop, async
// IFileOpenDialog picker, and cursor clipping helpers.
class YqVideoTextureBridge {
 public:
  using FullscreenHandler = std::function<bool(bool enabled)>;
  using BorderlessHandler = std::function<bool(bool enabled)>;
  using CursorLockHandler = std::function<bool(bool locked)>;
  using SessionWindowHandler =
      std::function<bool(const std::string& method, const std::string& value)>;

  YqVideoTextureBridge(flutter::FlutterEngine* engine,
                       HWND window_handle,
                       FullscreenHandler fullscreen_handler,
                       BorderlessHandler borderless_handler,
                       CursorLockHandler cursor_lock_handler,
                       SessionWindowHandler session_window_handler);
  ~YqVideoTextureBridge();

  YqVideoTextureBridge(const YqVideoTextureBridge&) = delete;
  YqVideoTextureBridge& operator=(const YqVideoTextureBridge&) = delete;

  // Pushes UTF-8 file paths dropped onto the top-level window to Dart.
  void NotifyFilesDropped(const std::vector<std::string>& paths);
  void RunFileDrag();

  // Notifies Dart that Win32 cursor lock was automatically released by focus loss.
  void NotifyCursorUnlocked();
  void NotifySessionClose();
  void NotifySessionWindow(const std::string& event);
  void SetSessionView(HWND window, FlutterDesktopViewId view_id);

  // Forwards raw Win32 WM_INPUT relative mouse deltas directly to yq_ffi.dll.
  bool SendMouseRel(int32_t dx, int32_t dy);

  // Invokes yq_ffi_shutdown() idempotently if yq_ffi.dll is loaded in-process.
  void ShutdownFfi();

  // Completes an async `pickFiles` call on the UI thread.
  void CompletePickFiles(uint64_t request_id,
                         const std::vector<std::string>& paths);

  // Unregisters any active texture, clears the Rust frame-ready callback, and
  // detaches the MethodChannel handler. Safe to call multiple times.
  void Dispose();

 private:
  void HandleMethodCall(
      const flutter::MethodCall<flutter::EncodableValue>& call,
      std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>> result);
  void StartPickFilesAsync(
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
  HWND window_handle_ = nullptr;
  HWND session_window_ = nullptr;
  FlutterDesktopViewId session_view_id_ = 0;
  FlutterDesktopTextureRegistrarRef texture_registrar_ = nullptr;
  std::unique_ptr<flutter::MethodChannel<flutter::EncodableValue>> channel_;
  FullscreenHandler fullscreen_handler_;
  BorderlessHandler borderless_handler_;
  CursorLockHandler cursor_lock_handler_;
  SessionWindowHandler session_window_handler_;

  std::shared_ptr<std::atomic<bool>> alive_ =
      std::make_shared<std::atomic<bool>>(true);
  Microsoft::WRL::ComPtr<YqFileDrag> file_drag_;
  std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>> drag_result_;
  bool drag_running_ = false;
  std::shared_ptr<std::atomic<bool>> pick_in_flight_ =
      std::make_shared<std::atomic<bool>>(false);
  std::mutex pick_mutex_;
  uint64_t next_pick_request_id_ = 1;
  std::unordered_map<
      uint64_t,
      std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>>>
      pending_pick_results_;

  HMODULE ffi_module_ = nullptr;
  YqSetFrameCallbackFn set_frame_callback_ = nullptr;
  YqAcquireDxgiSurfaceFn acquire_surface_ = nullptr;
  YqReleaseDxgiSurfaceFn release_surface_ = nullptr;
  YqShutdownFn shutdown_fn_ = nullptr;
  YqInputMouseRelFn input_mouse_rel_fn_ = nullptr;
  bool ffi_shutdown_called_ = false;

  int64_t texture_id_ = -1;
  bool disposed_ = false;
};

#endif  // RUNNER_YQ_VIDEO_TEXTURE_H_
