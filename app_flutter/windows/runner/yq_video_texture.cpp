#include "yq_video_texture.h"

#include <flutter/standard_method_codec.h>

#include <mutex>
#include <string>
#include <vector>

namespace {

constexpr const char kVideoTextureChannelName[] = "com.yqdesk/video_texture";
constexpr const wchar_t kYqFfiDllName[] = L"yq_ffi.dll";

// Process-lifetime synchronized callback state so asynchronous Rust frame-ready
// notifications or Flutter raster-thread surface acquisitions can never
// dereference a destroyed `YqVideoTextureBridge` during window teardown.
struct SharedTextureState {
  std::mutex mutex;
  FlutterDesktopTextureRegistrarRef registrar = nullptr;
  int64_t texture_id = -1;
  bool active = false;
  YqAcquireDxgiSurfaceFn acquire_surface = nullptr;
  YqReleaseDxgiSurfaceFn release_surface = nullptr;
};

SharedTextureState& GetSharedState() {
  static auto* state = new SharedTextureState();
  return *state;
}

// Per-acquired-frame heap context keeping `FlutterDesktopGpuSurfaceDescriptor`
// immutable and independent until Flutter invokes `release_callback`.
struct AcquiredFrameContext {
  FlutterDesktopGpuSurfaceDescriptor descriptor{};
  YqReleaseDxgiSurfaceFn release_fn = nullptr;
  uint32_t slot_id = 0;
  uint64_t submitted_ns = 0;
};

std::wstring GetExecutableDirectory() {
  std::vector<wchar_t> buffer(MAX_PATH, L'\0');
  DWORD len = ::GetModuleFileNameW(nullptr, buffer.data(),
                                   static_cast<DWORD>(buffer.size()));
  while (len == buffer.size() && ::GetLastError() == ERROR_INSUFFICIENT_BUFFER) {
    buffer.resize(buffer.size() * 2, L'\0');
    len = ::GetModuleFileNameW(nullptr, buffer.data(),
                               static_cast<DWORD>(buffer.size()));
  }
  if (len == 0) {
    return L"";
  }
  std::wstring full_path(buffer.data(), len);
  size_t pos = full_path.find_last_of(L"\\/");
  if (pos == std::wstring::npos) {
    return L"";
  }
  return full_path.substr(0, pos);
}

std::wstring ParentDirectory(const std::wstring& path) {
  if (path.empty()) {
    return L"";
  }
  size_t end = path.size();
  while (end > 0 && (path[end - 1] == L'\\' || path[end - 1] == L'/')) {
    --end;
  }
  size_t pos = path.find_last_of(L"\\/", end > 0 ? end - 1 : 0);
  if (pos == std::wstring::npos) {
    return L"";
  }
  return path.substr(0, pos);
}

bool FileExists(const std::wstring& path) {
  DWORD attrs = ::GetFileAttributesW(path.c_str());
  return attrs != INVALID_FILE_ATTRIBUTES &&
         (attrs & FILE_ATTRIBUTE_DIRECTORY) == 0;
}

HMODULE TryLoadYqFfiDll(bool* out_owns_module) {
  *out_owns_module = false;

  // Prefer an already-loaded in-process `yq_ffi.dll` (for example opened by
  // Dart `DynamicLibrary.open`) so C++ and Dart share identical global state.
  HMODULE existing = ::GetModuleHandleW(kYqFfiDllName);
  if (existing != nullptr) {
    return existing;
  }

  std::vector<std::wstring> candidates;
  const std::wstring exe_dir = GetExecutableDirectory();
  if (!exe_dir.empty()) {
    candidates.push_back(exe_dir + L"\\yq_ffi.dll");
    candidates.push_back(exe_dir + L"\\..\\..\\target\\release\\yq_ffi.dll");
    candidates.push_back(exe_dir + L"\\..\\..\\target\\debug\\yq_ffi.dll");

    // Also walk upward from `build\windows\x64\runner\Release` to repo root.
    std::wstring cursor = exe_dir;
    for (int depth = 0; depth < 7; ++depth) {
      cursor = ParentDirectory(cursor);
      if (cursor.empty()) {
        break;
      }
      candidates.push_back(cursor + L"\\target\\release\\yq_ffi.dll");
      candidates.push_back(cursor + L"\\target\\debug\\yq_ffi.dll");
    }
  }

  for (const auto& candidate : candidates) {
    if (!FileExists(candidate)) {
      continue;
    }
    HMODULE loaded = ::LoadLibraryW(candidate.c_str());
    if (loaded != nullptr) {
      *out_owns_module = true;
      return loaded;
    }
  }

  // Final fallback to standard Windows DLL search path.
  HMODULE fallback = ::LoadLibraryW(kYqFfiDllName);
  if (fallback != nullptr) {
    *out_owns_module = true;
  }
  return fallback;
}

}  // namespace

YqVideoTextureBridge::YqVideoTextureBridge(
    flutter::FlutterEngine* engine,
    FullscreenHandler fullscreen_handler)
    : engine_(engine), fullscreen_handler_(std::move(fullscreen_handler)) {
  if (!engine_) {
    return;
  }

  FlutterDesktopPluginRegistrarRef plugin_registrar =
      engine_->GetRegistrarForPlugin("YqVideoTextureBridge");
  if (plugin_registrar != nullptr) {
    texture_registrar_ =
        FlutterDesktopRegistrarGetTextureRegistrar(plugin_registrar);
  }

  channel_ = std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
      engine_->messenger(), kVideoTextureChannelName,
      &flutter::StandardMethodCodec::GetInstance());

  channel_->SetMethodCallHandler(
      [this](
          const flutter::MethodCall<flutter::EncodableValue>& call,
          std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>>
              result) { HandleMethodCall(call, std::move(result)); });
}

YqVideoTextureBridge::~YqVideoTextureBridge() {
  Dispose();
}

void YqVideoTextureBridge::Dispose() {
  if (disposed_) {
    return;
  }
  disposed_ = true;

  if (channel_) {
    channel_->SetMethodCallHandler(nullptr);
    channel_.reset();
  }

  DisposeTexture();

  // Keep `yq_ffi.dll` loaded while Dart may still call `yq_ffi_shutdown` or
  // hold function pointers; Windows reclaims module handles on process exit.
  ffi_module_ = nullptr;
  owns_module_ = false;
  set_frame_callback_ = nullptr;
  acquire_surface_ = nullptr;
  release_surface_ = nullptr;
  texture_registrar_ = nullptr;
  engine_ = nullptr;
}

void YqVideoTextureBridge::HandleMethodCall(
    const flutter::MethodCall<flutter::EncodableValue>& call,
    std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>> result) {
  const std::string& method = call.method_name();

  if (method == "ensureTexture") {
    const int64_t texture_id = EnsureTextureRegistered();
    if (texture_id < 0) {
      result->Error(
          "TEXTURE_UNAVAILABLE",
          "Failed to load yq_ffi.dll or register DXGI external texture.");
      return;
    }
    result->Success(flutter::EncodableValue(texture_id));
    return;
  }

  if (method == "disposeTexture") {
    DisposeTexture();
    result->Success(flutter::EncodableValue(true));
    return;
  }

  if (method == "setFullscreen") {
    bool enabled = false;
    if (const auto* arg = std::get_if<bool>(call.arguments())) {
      enabled = *arg;
    }
    bool actual = false;
    if (fullscreen_handler_) {
      actual = fullscreen_handler_(enabled);
    }
    result->Success(flutter::EncodableValue(actual));
    return;
  }

  result->NotImplemented();
}

bool YqVideoTextureBridge::EnsureLibraryLoaded() {
  if (set_frame_callback_ != nullptr && acquire_surface_ != nullptr &&
      release_surface_ != nullptr) {
    return true;
  }

  bool owns = false;
  HMODULE mod = TryLoadYqFfiDll(&owns);
  if (mod == nullptr) {
    return false;
  }

  auto set_cb = reinterpret_cast<YqSetFrameCallbackFn>(
      ::GetProcAddress(mod, "yq_ffi_set_frame_callback"));
  auto acquire_fn = reinterpret_cast<YqAcquireDxgiSurfaceFn>(
      ::GetProcAddress(mod, "yq_ffi_acquire_dxgi_surface"));
  auto release_fn = reinterpret_cast<YqReleaseDxgiSurfaceFn>(
      ::GetProcAddress(mod, "yq_ffi_release_dxgi_surface"));

  if (set_cb == nullptr || acquire_fn == nullptr || release_fn == nullptr) {
    if (owns) {
      ::FreeLibrary(mod);
    }
    return false;
  }

  ffi_module_ = mod;
  owns_module_ = owns;
  set_frame_callback_ = set_cb;
  acquire_surface_ = acquire_fn;
  release_surface_ = release_fn;
  return true;
}

int64_t YqVideoTextureBridge::EnsureTextureRegistered() {
  if (texture_id_ >= 0) {
    return texture_id_;
  }
  if (texture_registrar_ == nullptr || !EnsureLibraryLoaded()) {
    return -1;
  }

  SharedTextureState& shared = GetSharedState();

  FlutterDesktopTextureInfo info{};
  info.type = kFlutterDesktopGpuSurfaceTexture;
  info.gpu_surface_config.struct_size =
      sizeof(FlutterDesktopGpuSurfaceTextureConfig);
  info.gpu_surface_config.type = kFlutterDesktopGpuSurfaceTypeDxgiSharedHandle;
  info.gpu_surface_config.callback = &YqVideoTextureBridge::OnAcquireSurface;
  info.gpu_surface_config.user_data = &shared;

  const int64_t id = FlutterDesktopTextureRegistrarRegisterExternalTexture(
      texture_registrar_, &info);
  if (id < 0) {
    return -1;
  }

  {
    std::lock_guard<std::mutex> lock(shared.mutex);
    shared.registrar = texture_registrar_;
    shared.texture_id = id;
    shared.acquire_surface = acquire_surface_;
    shared.release_surface = release_surface_;
    shared.active = true;
  }

  texture_id_ = id;

  // Hook Rust's frame-ready notification outside `shared.mutex` to avoid any
  // lock-order inversion with Rust's presenter lock, then mark once eagerly so
  // an already-decoded initial frame on a static desktop is sampled right away.
  set_frame_callback_(&YqVideoTextureBridge::OnFrameReady, &shared);
  FlutterDesktopTextureRegistrarMarkExternalTextureFrameAvailable(
      texture_registrar_, id);
  return texture_id_;
}

void YqVideoTextureBridge::DisposeTexture() {
  FlutterDesktopTextureRegistrarRef registrar_to_unregister = nullptr;
  int64_t id_to_unregister = -1;

  {
    SharedTextureState& shared = GetSharedState();
    std::lock_guard<std::mutex> lock(shared.mutex);
    if (shared.active || shared.texture_id >= 0) {
      registrar_to_unregister = shared.registrar;
      id_to_unregister = shared.texture_id;
      shared.active = false;
      shared.texture_id = -1;
      shared.registrar = nullptr;
      shared.acquire_surface = nullptr;
      shared.release_surface = nullptr;
    }
  }

  texture_id_ = -1;

  if (set_frame_callback_ != nullptr) {
    set_frame_callback_(nullptr, nullptr);
  }

  if (registrar_to_unregister != nullptr && id_to_unregister >= 0) {
    FlutterDesktopTextureRegistrarUnregisterExternalTexture(
        registrar_to_unregister, id_to_unregister, nullptr, nullptr);
  }
}

// static
void YqVideoTextureBridge::OnFrameReady(void* user_data) {
  auto* shared = static_cast<SharedTextureState*>(user_data);
  if (shared == nullptr) {
    return;
  }

  std::lock_guard<std::mutex> lock(shared->mutex);
  if (shared->active && shared->registrar != nullptr &&
      shared->texture_id >= 0) {
    FlutterDesktopTextureRegistrarMarkExternalTextureFrameAvailable(
        shared->registrar, shared->texture_id);
  }
}

// static
const FlutterDesktopGpuSurfaceDescriptor*
YqVideoTextureBridge::OnAcquireSurface(size_t /*width*/,
                                       size_t /*height*/,
                                       void* user_data) {
  auto* shared = static_cast<SharedTextureState*>(user_data);
  if (shared == nullptr) {
    return nullptr;
  }

  YqAcquireDxgiSurfaceFn acquire_fn = nullptr;
  YqReleaseDxgiSurfaceFn release_fn = nullptr;
  {
    std::lock_guard<std::mutex> lock(shared->mutex);
    if (!shared->active) {
      return nullptr;
    }
    acquire_fn = shared->acquire_surface;
    release_fn = shared->release_surface;
  }

  if (acquire_fn == nullptr || release_fn == nullptr) {
    return nullptr;
  }

  YqDxgiSurface surface{};
  if (!acquire_fn(&surface)) {
    return nullptr;
  }

  if (surface.dxgi_shared_handle == nullptr || surface.width == 0 ||
      surface.height == 0) {
    release_fn(surface.slot_id, surface.submitted_ns);
    return nullptr;
  }

  auto* ctx = new AcquiredFrameContext();
  ctx->release_fn = release_fn;
  ctx->slot_id = surface.slot_id;
  ctx->submitted_ns = surface.submitted_ns;

  ctx->descriptor.struct_size = sizeof(FlutterDesktopGpuSurfaceDescriptor);
  ctx->descriptor.handle = surface.dxgi_shared_handle;
  ctx->descriptor.width = static_cast<size_t>(surface.width);
  ctx->descriptor.height = static_cast<size_t>(surface.height);
  ctx->descriptor.visible_width = static_cast<size_t>(surface.width);
  ctx->descriptor.visible_height = static_cast<size_t>(surface.height);
  ctx->descriptor.format = kFlutterDesktopPixelFormatBGRA8888;
  ctx->descriptor.release_callback = &YqVideoTextureBridge::OnReleaseSurface;
  ctx->descriptor.release_context = ctx;

  return &ctx->descriptor;
}

// static
void YqVideoTextureBridge::OnReleaseSurface(void* release_context) {
  auto* ctx = static_cast<AcquiredFrameContext*>(release_context);
  if (ctx == nullptr) {
    return;
  }
  if (ctx->release_fn != nullptr) {
    ctx->release_fn(ctx->slot_id, ctx->submitted_ns);
  }
  delete ctx;
}
