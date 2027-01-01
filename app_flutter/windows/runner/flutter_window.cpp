#include "flutter_window.h"

#include <flutter_windows.h>
#include <shellapi.h>

#include <algorithm>
#include <charconv>
#include <cstring>
#include <memory>
#include <optional>
#include <string>
#include <utility>
#include <vector>

#include "flutter/generated_plugin_registrant.h"
#include "resource.h"
#include "utils.h"

namespace {

constexpr USHORT kHidUsagePageGeneric = 0x01;
constexpr USHORT kHidUsageGenericMouse = 0x02;
constexpr const wchar_t kYqFfiDllName[] = L"yq_ffi.dll";
constexpr UINT kTrayIconId = 1;
constexpr UINT kWmTrayCallback = WM_APP + 0x43;
constexpr UINT kTrayCmdShow = 1001;
constexpr UINT kTrayCmdCopyId = 1002;
constexpr UINT kTrayCmdQuit = 1003;

using YqGetStateJsonFn = char* (*)();
using YqFreeStringFn = void (*)(char*);

// Optional Windows embedder ABI from flutter_windows_internal.h. Older
// runtimes without these two exports keep using the inline session.
struct ViewProperties {
  int width;
  int height;
};
using EngineForId = FlutterDesktopEngineRef (*)(int64_t);
using CreateView = FlutterDesktopViewControllerRef (*)(
    FlutterDesktopEngineRef, const ViewProperties*);

std::wstring Utf8ToWide(const std::string& utf8) {
  if (utf8.empty()) {
    return L"";
  }
  const int required = ::MultiByteToWideChar(
      CP_UTF8, 0, utf8.data(), static_cast<int>(utf8.size()), nullptr, 0);
  if (required <= 0) {
    return L"";
  }
  std::wstring wide(static_cast<size_t>(required), L'\0');
  ::MultiByteToWideChar(CP_UTF8, 0, utf8.data(), static_cast<int>(utf8.size()),
                        wide.data(), required);
  return wide;
}

std::string ExtractJsonStringField(const std::string& json,
                                   const char* key_literal) {
  const std::string needle = std::string("\"") + key_literal + "\"";
  const size_t key_pos = json.find(needle);
  if (key_pos == std::string::npos) {
    return "";
  }
  size_t pos = json.find(':', key_pos + needle.size());
  if (pos == std::string::npos) {
    return "";
  }
  pos = json.find('"', pos + 1);
  if (pos == std::string::npos) {
    return "";
  }
  const size_t end = json.find('"', pos + 1);
  if (end == std::string::npos || end <= pos + 1) {
    return "";
  }
  return json.substr(pos + 1, end - pos - 1);
}

}  // namespace

FlutterWindow::FlutterWindow(const flutter::DartProject& project)
    : project_(project) {}

FlutterWindow::~FlutterWindow() {
  // The base destructor can no longer dispatch to FlutterWindow::OnDestroy.
  OnDestroy();
}

bool FlutterWindow::OnCreate() {
  if (!Win32Window::OnCreate()) {
    return false;
  }

  if (home_window_) {
    // The owner attaches its second view after sizing the top-level HWND.
    shutdown_pending_ = true;
    session_active_ = true;
    ::DragAcceptFiles(GetHandle(), TRUE);
    return true;
  }

  RECT frame = GetClientArea();

  // The size here must match the window dimensions to avoid unnecessary surface
  // creation / destruction in the startup path.
  flutter_controller_ = std::make_unique<flutter::FlutterViewController>(
      frame.right - frame.left, frame.bottom - frame.top, project_);
  // Ensure that basic setup of the controller was successful.
  if (!flutter_controller_->engine() || !flutter_controller_->view()) {
    flutter_controller_.reset();
    return false;
  }
  // Win32Window::Create calls Destroy even before the first window exists.
  // Arm shutdown only once an engine has actually started.
  shutdown_pending_ = true;
  allow_quit_ = false;
  session_active_ = false;
  tray_balloon_shown_ = false;
  RegisterPlugins(flutter_controller_->engine());

  HWND hwnd = GetHandle();
  ::DragAcceptFiles(hwnd, TRUE);
  if (hwnd != nullptr) {
    taskbar_created_msg_ = ::RegisterWindowMessageW(L"TaskbarCreated");
    show_window_msg_ = ::RegisterWindowMessageW(L"YQdeskShowMainWindow");
    quit_window_msg_ = ::RegisterWindowMessageW(L"YQdeskQuitMainWindow");
    // Allow standard-user second-instance wake and installer upgrade quit even
    // when this instance is running elevated (Windows UIPI).
    if (show_window_msg_ != 0) {
      ::ChangeWindowMessageFilterEx(hwnd, show_window_msg_, MSGFLT_ALLOW,
                                    nullptr);
    }
    if (quit_window_msg_ != 0) {
      ::ChangeWindowMessageFilterEx(hwnd, quit_window_msg_, MSGFLT_ALLOW,
                                    nullptr);
    }
    AddTrayIcon();
  }

  video_texture_bridge_ = std::make_unique<YqVideoTextureBridge>(
      flutter_controller_->engine(), hwnd,
      [this](bool enabled) { return SessionTarget().SetFullscreen(enabled); },
      [this](bool enabled) { return SessionTarget().SetBorderless(enabled); },
      [this](bool locked) { return SessionTarget().SetCursorLocked(locked); },
      [this](const std::string& method, const std::string& value) {
        return HandleSessionWindow(method, value);
      });
  SetChildContent(flutter_controller_->view()->GetNativeWindow());

  flutter_controller_->engine()->SetNextFrameCallback([this]() {
    if (::GetEnvironmentVariableW(L"YQDESK_STARTUP_TIMINGS", nullptr, 0)) {
      LARGE_INTEGER ticks{};
      if (::QueryPerformanceCounter(&ticks)) {
        ::SetPropW(GetHandle(), L"YQdesk.FirstFrameTicks",
                   reinterpret_cast<HANDLE>(ticks.QuadPart));
      }
    }
    this->Show();
  });

  // Flutter can complete the first frame before the "show window" callback is
  // registered. The following call ensures a frame is pending to ensure the
  // window is shown. It is a no-op if the first frame hasn't completed yet.
  flutter_controller_->ForceRedraw();

  return true;
}

void FlutterWindow::OnDestroy() {
  if (!shutdown_pending_) {
    return;
  }
  shutdown_pending_ = false;

  CloseSessionWindow();
  ReleaseCursorClip();
  if (!home_window_) RemoveTrayIcon();

  HWND hwnd = GetHandle();
  if (hwnd != nullptr) {
    if (home_window_) {
      const HWND focus = ::GetFocus();
      if (focus && ::IsChild(hwnd, focus)) ::SetFocus(nullptr);
    } else {
      ::RemovePropW(hwnd, L"YQdesk.FirstFrameTicks");
      ::RemovePropW(hwnd, L"YQdesk.HomeFrameTicks");
    }
    ::DragAcceptFiles(hwnd, FALSE);
    // Hide the window immediately so the user never sees a frozen frame while
    // `ShutdownFfi()` flushes disconnect frames and restores host state.
    ::ShowWindow(hwnd, SW_HIDE);
  }

  if (home_window_) {
    if (session_view_) {
      if (auto* bridge = Bridge()) bridge->SetSessionView(nullptr, 0);
      FlutterDesktopViewControllerDestroy(std::exchange(session_view_, nullptr));
    }
    if (home_window_->session_window_.get() == this && Bridge()) {
      Bridge()->NotifySessionWindow("failed");
    }
    Win32Window::OnDestroy();
    return;
  }

  // Unregister external GPU textures and detach MethodChannel callbacks while
  // `flutter_controller_` and its engine are still valid.
  if (video_texture_bridge_) {
    video_texture_bridge_->Dispose();
  }

  if (flutter_controller_) {
    flutter_controller_ = nullptr;
  }

  // Flush disconnect frames and restore controlled-host speaker mute state
  // on real exit, after the Flutter engine and Dart isolate have stopped.
  if (video_texture_bridge_) {
    video_texture_bridge_->ShutdownFfi();
    video_texture_bridge_.reset();
  } else {
    HMODULE mod = ::GetModuleHandleW(kYqFfiDllName);
    if (mod != nullptr) {
      auto shutdown_fn = reinterpret_cast<YqShutdownFn>(
          ::GetProcAddress(mod, "yq_ffi_shutdown"));
      if (shutdown_fn != nullptr) {
        shutdown_fn();
      }
    }
  }

  Win32Window::OnDestroy();
}

FlutterWindow& FlutterWindow::SessionTarget() {
  return session_window_ ? *session_window_ : *this;
}

YqVideoTextureBridge* FlutterWindow::Bridge() {
  return (home_window_ ? home_window_ : this)->video_texture_bridge_.get();
}

void FlutterWindow::NotifySessionState(const char* state) {
  if (!home_window_ || !shutdown_pending_ || session_state_ == state ||
      home_window_->session_window_.get() != this || !Bridge()) {
    return;
  }
  session_state_ = state;
  Bridge()->NotifySessionWindow(state);
}

bool FlutterWindow::OpenSessionWindow(const std::string& arguments) {
  if (home_window_ || session_window_ || arguments.empty() ||
      !shutdown_pending_ || !flutter_controller_ || !video_texture_bridge_) {
    return false;
  }
  int64_t id = 0;
  const auto end = arguments.data() + arguments.size();
  const auto parsed = std::from_chars(arguments.data(), end, id);
  if (parsed.ec != std::errc() || parsed.ptr != end || id <= 0) return false;
  const auto module = ::GetModuleHandleW(L"flutter_windows.dll");
  if (!module) return false;
  const auto engine_for_id = reinterpret_cast<EngineForId>(
      ::GetProcAddress(module, "FlutterDesktopEngineForId"));
  const auto create_view = reinterpret_cast<CreateView>(
      ::GetProcAddress(module, "FlutterDesktopEngineCreateViewController"));
  if (!engine_for_id || !create_view) return false;
  const auto engine = engine_for_id(id);
  // The current engine maps the ID directly to an address. Check it against
  // our registrar's owner (Windows window_state.h) before dereferencing it.
  const auto registrar =
      flutter_controller_->engine()->GetRegistrarForPlugin("YqVideoTextureBridge");
  if (!registrar || !engine) return false;
  FlutterDesktopEngineRef owner = nullptr;
  std::memcpy(&owner, registrar, sizeof(owner));
  if (owner != engine) return false;

  auto session = std::make_unique<FlutterWindow>(project_);
  session->home_window_ = this;
  if (!session->Create(L"YQdesk - \u8fdc\u63a7", {50, 50}, {1280, 760})) {
    return false;
  }

  // Keep the new window on the home monitor, including negative coordinates.
  RECT home{};
  MONITORINFO monitor{};
  monitor.cbSize = sizeof(monitor);
  const HMONITOR display =
      ::MonitorFromWindow(GetHandle(), MONITOR_DEFAULTTONEAREST);
  if (::GetWindowRect(GetHandle(), &home) && ::GetMonitorInfo(display, &monitor)) {
    const RECT& work = monitor.rcWork;
    const UINT monitor_dpi = FlutterDesktopGetDpiForMonitor(display);
    const int dpi = monitor_dpi ? static_cast<int>(monitor_dpi) : 96;
    const LONG width =
        std::min<LONG>(work.right - work.left, ::MulDiv(1280, dpi, 96));
    const LONG height =
        std::min<LONG>(work.bottom - work.top, ::MulDiv(760, dpi, 96));
    const LONG offset = ::MulDiv(36, dpi, 96);
    ::SetWindowPos(session->GetHandle(), nullptr,
                   std::clamp(home.left + offset, work.left, work.right - width),
                   std::clamp(home.top + offset, work.top, work.bottom - height),
                   width, height, SWP_NOACTIVATE | SWP_NOZORDER);
  }
  const RECT frame = session->GetClientArea();
  const ViewProperties properties{static_cast<int>(frame.right - frame.left),
                                  static_cast<int>(frame.bottom - frame.top)};
  const auto controller = create_view(engine, &properties);
  if (!controller) return false;
  session->session_view_ = controller;
  const auto view = FlutterDesktopViewControllerGetView(controller);
  const HWND content = view ? FlutterDesktopViewGetHWND(view) : nullptr;
  if (!content) return false;
  const HWND previous_focus = ::GetFocus();
  session->SetChildContent(content);
  if (previous_focus && ::IsWindow(previous_focus)) ::SetFocus(previous_focus);
  if (::GetParent(content) != session->GetHandle()) return false;
  video_texture_bridge_->SetSessionView(
      session->GetHandle(), FlutterDesktopViewControllerGetViewId(controller));
  session_window_ = std::move(session);
  FlutterDesktopViewControllerForceRedraw(controller);
  return true;
}

void FlutterWindow::CloseSessionWindow() {
  // Drop ownership before WM_DESTROY so normal closure is not a failure.
  auto session = std::move(session_window_);
  if (session) session->Destroy();
}

bool FlutterWindow::HandleSessionWindow(const std::string& method,
                                        const std::string& value) {
  HWND hwnd = GetHandle();
  if (!hwnd) return false;
  if (method == "sessionWindowAction") {
    if (!home_window_) {
      if (value.rfind("open:", 0) == 0) {
        try {
          return OpenSessionWindow(value.substr(5));
        } catch (...) {
          return false;
        }
      }
      if (value == "close") {
        CloseSessionWindow();
        return true;
      }
      if (value == "home") {
        RestoreFromTray();
        return true;
      }
      if (value == "show" || value == "disconnect" || value == "ready") {
        if (!session_window_ || !session_window_->GetHandle()) return false;
        session_window_->RestoreFromTray();
        return value != "disconnect" ||
               ::PostMessage(session_window_->GetHandle(), WM_CLOSE, 0, 0) != FALSE;
      }
      if (value == "failed" && session_window_ && Bridge()) {
        Bridge()->NotifySessionWindow("failed");
        return true;
      }
    }
    if (session_window_) return session_window_->HandleSessionWindow(method, value);
    if (!session_active_ || is_fullscreen_ || is_borderless_) return false;
    if (value == "minimize") {
      return ::PostMessage(hwnd, WM_SYSCOMMAND, SC_MINIMIZE, 0) != FALSE;
    }
    if (value == "toggleMaximize") {
      const auto command = ::IsZoomed(hwnd) ? SC_RESTORE : SC_MAXIMIZE;
      return ::PostMessage(hwnd, WM_SYSCOMMAND, command, 0) != FALSE;
    }
    POINT point{};
    if (value == "drag" && ::GetKeyState(VK_LBUTTON) < 0 &&
        ::GetCursorPos(&point)) {
      ::ReleaseCapture();
      return ::PostMessage(hwnd, WM_NCLBUTTONDOWN, HTCAPTION,
                           MAKELPARAM(point.x, point.y)) != FALSE;
    }
    return false;
  }

  if (session_window_) return session_window_->HandleSessionWindow(method, value);
  if (value != "home" && value != "session" && value != "bar") return false;
  // A standalone session will be destroyed. Changing chrome here would
  // resize a Flutter view whose widget subtree is already unmounted.
  if (home_window_ && value == "home") return true;
  session_active_ = home_window_ != nullptr || value != "home";
  if (value == "home") {
    SetFullscreen(false);
    SetBorderless(false);
  }
  // Immersive modes own the live frame. Only change what they restore.
  const bool immersive = is_fullscreen_ || is_borderless_;
  const LONG style = immersive ? saved_style_ : ::GetWindowLong(hwnd, GWL_STYLE);
  const LONG next = value == "bar" ? style & ~WS_CAPTION : style | WS_CAPTION;
  if (immersive) {
    saved_style_ = next;
  } else if (style != next) {
    if (!::SetWindowLong(hwnd, GWL_STYLE, next)) return false;
    return ::SetWindowPos(hwnd, nullptr, 0, 0, 0, 0,
                          SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER |
                              SWP_NOACTIVATE | SWP_FRAMECHANGED) != FALSE;
  }
  return true;
}

bool FlutterWindow::SetFullscreen(bool enabled) {
  HWND hwnd = GetHandle();
  if (hwnd == nullptr) {
    return is_fullscreen_;
  }
  if (enabled == is_fullscreen_) {
    return is_fullscreen_;
  }

  if (enabled) {
    if (!is_borderless_) {
      saved_style_ = ::GetWindowLong(hwnd, GWL_STYLE);
      saved_ex_style_ = ::GetWindowLong(hwnd, GWL_EXSTYLE);
      ::GetWindowRect(hwnd, &saved_rect_);
    }

    MONITORINFO mi{};
    mi.cbSize = sizeof(mi);
    if (::GetMonitorInfo(::MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                         &mi)) {
      is_borderless_ = false;
      ::SetWindowLong(hwnd, GWL_STYLE,
                      saved_style_ & ~(WS_CAPTION | WS_THICKFRAME));
      ::SetWindowLong(
          hwnd, GWL_EXSTYLE,
          saved_ex_style_ &
              ~(WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE |
                WS_EX_STATICEDGE));
      ::SetWindowPos(hwnd, HWND_TOP, mi.rcMonitor.left, mi.rcMonitor.top,
                     mi.rcMonitor.right - mi.rcMonitor.left,
                     mi.rcMonitor.bottom - mi.rcMonitor.top,
                     SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
      is_fullscreen_ = true;
    }
  } else {
    ::SetWindowLong(hwnd, GWL_STYLE, saved_style_);
    ::SetWindowLong(hwnd, GWL_EXSTYLE, saved_ex_style_);
    ::SetWindowPos(hwnd, nullptr, saved_rect_.left, saved_rect_.top,
                   saved_rect_.right - saved_rect_.left,
                   saved_rect_.bottom - saved_rect_.top,
                   SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
    is_fullscreen_ = false;
  }
  if (cursor_locked_) {
    UpdateCursorClip();
    CenterCursorInClient();
  }
  return is_fullscreen_;
}

bool FlutterWindow::SetBorderless(bool enabled) {
  HWND hwnd = GetHandle();
  if (hwnd == nullptr) {
    return is_borderless_;
  }
  if (enabled == is_borderless_) {
    return is_borderless_;
  }
  if (enabled) {
    if (is_fullscreen_) {
      SetFullscreen(false);
    }
    saved_style_ = ::GetWindowLong(hwnd, GWL_STYLE);
    saved_ex_style_ = ::GetWindowLong(hwnd, GWL_EXSTYLE);
    ::GetWindowRect(hwnd, &saved_rect_);
    // Strip the titlebar caption while retaining WS_THICKFRAME so the user
    // can still drag-resize the borderless stream window cleanly.
    LONG borderless_style = (saved_style_ & ~WS_CAPTION) | WS_THICKFRAME;
    ::SetWindowLong(hwnd, GWL_STYLE, borderless_style);
    ::SetWindowPos(hwnd, nullptr, saved_rect_.left, saved_rect_.top,
                   saved_rect_.right - saved_rect_.left,
                   saved_rect_.bottom - saved_rect_.top,
                   SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
    is_borderless_ = true;
  } else {
    RECT cur_rect{};
    ::GetWindowRect(hwnd, &cur_rect);
    ::SetWindowLong(hwnd, GWL_STYLE, saved_style_);
    ::SetWindowLong(hwnd, GWL_EXSTYLE, saved_ex_style_);
    ::SetWindowPos(hwnd, nullptr, cur_rect.left, cur_rect.top,
                   cur_rect.right - cur_rect.left,
                   cur_rect.bottom - cur_rect.top,
                   SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
    is_borderless_ = false;
  }
  if (cursor_locked_) {
    UpdateCursorClip();
    CenterCursorInClient();
  }
  return is_borderless_;
}

bool FlutterWindow::SetCursorLocked(bool locked) {
  if (!locked) {
    ReleaseCursorClip();
    return false;
  }
  HWND hwnd = GetHandle();
  if (hwnd == nullptr || !::IsWindowVisible(hwnd) || ::IsIconic(hwnd) ||
      ::GetActiveWindow() != hwnd) {
    ReleaseCursorClip();
    return false;
  }
  if (!RegisterRawMouseInput(hwnd)) {
    ReleaseCursorClip();
    return false;
  }
  cursor_locked_ = true;
  UpdateCursorClip();
  CenterCursorInClient();
  SetSystemCursorHidden(true);
  return cursor_locked_;
}

bool FlutterWindow::RegisterRawMouseInput(HWND hwnd) {
  if (hwnd == nullptr || !::IsWindow(hwnd)) {
    return false;
  }
  if (raw_input_registered_) {
    return true;
  }
  RAWINPUTDEVICE rid{};
  rid.usUsagePage = kHidUsagePageGeneric;
  rid.usUsage = kHidUsageGenericMouse;
  rid.dwFlags = 0;
  rid.hwndTarget = hwnd;
  if (::RegisterRawInputDevices(&rid, 1, sizeof(rid)) == FALSE) {
    return false;
  }
  raw_input_registered_ = true;
  return true;
}

void FlutterWindow::UnregisterRawMouseInput() {
  if (!raw_input_registered_) {
    return;
  }
  RAWINPUTDEVICE rid{};
  rid.usUsagePage = kHidUsagePageGeneric;
  rid.usUsage = kHidUsageGenericMouse;
  rid.dwFlags = RIDEV_REMOVE;
  rid.hwndTarget = nullptr;
  ::RegisterRawInputDevices(&rid, 1, sizeof(rid));
  raw_input_registered_ = false;
}

void FlutterWindow::SetSystemCursorHidden(bool hidden) {
  if (hidden) {
    if (!cursor_hidden_) {
      ::ShowCursor(FALSE);
      cursor_hidden_ = true;
    }
  } else {
    if (cursor_hidden_) {
      ::ShowCursor(TRUE);
      cursor_hidden_ = false;
    }
  }
}

void FlutterWindow::CenterCursorInClient() {
  HWND hwnd = GetHandle();
  if (!cursor_locked_ || hwnd == nullptr || !::IsWindowVisible(hwnd) ||
      ::IsIconic(hwnd)) {
    return;
  }
  RECT client_rect{};
  if (!::GetClientRect(hwnd, &client_rect)) {
    return;
  }
  const LONG width = client_rect.right - client_rect.left;
  const LONG height = client_rect.bottom - client_rect.top;
  if (width <= 0 || height <= 0) {
    return;
  }
  POINT center{client_rect.left + width / 2, client_rect.top + height / 2};
  if (::ClientToScreen(hwnd, &center)) {
    ::SetCursorPos(center.x, center.y);
  }
}

void FlutterWindow::UpdateCursorClip() {
  HWND hwnd = GetHandle();
  if (!cursor_locked_ || hwnd == nullptr || !::IsWindowVisible(hwnd) ||
      ::IsIconic(hwnd)) {
    ::ClipCursor(nullptr);
    return;
  }

  RECT client_rect{};
  if (!::GetClientRect(hwnd, &client_rect)) {
    return;
  }
  POINT top_left{client_rect.left, client_rect.top};
  POINT bottom_right{client_rect.right, client_rect.bottom};
  if (::ClientToScreen(hwnd, &top_left) &&
      ::ClientToScreen(hwnd, &bottom_right)) {
    RECT clip_rect{top_left.x, top_left.y, bottom_right.x, bottom_right.y};
    if (clip_rect.right > clip_rect.left &&
        clip_rect.bottom > clip_rect.top) {
      ::ClipCursor(&clip_rect);
    }
  }
}

void FlutterWindow::ReleaseCursorClip() {
  if (!cursor_locked_ && !raw_input_registered_ && !cursor_hidden_) return;
  cursor_locked_ = false;
  UnregisterRawMouseInput();
  SetSystemCursorHidden(false);
  ::ClipCursor(nullptr);
}

void FlutterWindow::HandleRawMouseInput(HRAWINPUT raw_input_handle) {
  if (!cursor_locked_ || raw_input_handle == nullptr || !Bridge()) {
    return;
  }

  UINT data_size = 0;
  if (::GetRawInputData(raw_input_handle, RID_INPUT, nullptr, &data_size,
                        sizeof(RAWINPUTHEADER)) != 0 ||
      data_size == 0) {
    return;
  }

  alignas(RAWINPUT) BYTE stack_buffer[sizeof(RAWINPUT) + 64]{};
  std::vector<BYTE> heap_buffer;
  BYTE* buffer = stack_buffer;
  if (data_size > sizeof(stack_buffer)) {
    heap_buffer.resize(data_size);
    buffer = heap_buffer.data();
  }

  const UINT copied = ::GetRawInputData(
      raw_input_handle, RID_INPUT, buffer, &data_size,
      sizeof(RAWINPUTHEADER));
  if (copied == static_cast<UINT>(-1) || copied < sizeof(RAWINPUTHEADER)) {
    return;
  }

  const auto* raw = reinterpret_cast<const RAWINPUT*>(buffer);
  if (raw->header.dwType != RIM_TYPEMOUSE) {
    return;
  }
  if ((raw->data.mouse.usFlags & MOUSE_MOVE_ABSOLUTE) != 0) {
    return;
  }

  const int32_t dx = static_cast<int32_t>(raw->data.mouse.lLastX);
  const int32_t dy = static_cast<int32_t>(raw->data.mouse.lLastY);
  if (dx != 0 || dy != 0) {
    Bridge()->SendMouseRel(dx, dy);
    CenterCursorInClient();
  }
}

void FlutterWindow::HandleDropFiles(HDROP hdrop) {
  if (hdrop == nullptr) {
    return;
  }

  std::vector<std::string> paths;
  const UINT count = ::DragQueryFileW(hdrop, 0xFFFFFFFF, nullptr, 0);
  paths.reserve(count);
  for (UINT i = 0; i < count; ++i) {
    const UINT len = ::DragQueryFileW(hdrop, i, nullptr, 0);
    if (len == 0) {
      continue;
    }
    std::wstring wide(static_cast<size_t>(len) + 1, L'\0');
    const UINT copied = ::DragQueryFileW(hdrop, i, wide.data(), len + 1);
    if (copied > 0) {
      wide.resize(static_cast<size_t>(copied));
      std::string utf8 = Utf8FromUtf16(wide.c_str());
      if (!utf8.empty()) {
        paths.push_back(std::move(utf8));
      }
    }
  }
  ::DragFinish(hdrop);

  if (Bridge() && !paths.empty() && !session_window_) {
    Bridge()->NotifyFilesDropped(paths);
  }
}

void FlutterWindow::AddTrayIcon() {
  HWND hwnd = GetHandle();
  if (hwnd == nullptr) {
    return;
  }
  if (tray_icon_ == nullptr) {
    const int cx = ::GetSystemMetrics(SM_CXSMICON);
    const int cy = ::GetSystemMetrics(SM_CYSMICON);
    tray_icon_ = static_cast<HICON>(::LoadImageW(
        ::GetModuleHandleW(nullptr), MAKEINTRESOURCEW(IDI_APP_ICON), IMAGE_ICON,
        cx > 0 ? cx : 16, cy > 0 ? cy : 16, LR_DEFAULTCOLOR));
  }
  NOTIFYICONDATAW nid{};
  nid.cbSize = sizeof(NOTIFYICONDATAW);
  nid.hWnd = hwnd;
  nid.uID = kTrayIconId;
  nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
  nid.uCallbackMessage = kWmTrayCallback;
  nid.hIcon = tray_icon_;
  ::wcsncpy_s(nid.szTip, L"YQdesk \u8fdc\u7a0b\u684c\u9762", _TRUNCATE);
  tray_icon_added_ = ::Shell_NotifyIconW(NIM_ADD, &nid) != FALSE;
  if (tray_icon_added_) {
    tray_hwnd_ = hwnd;
  }
}

void FlutterWindow::RemoveTrayIcon() {
  HWND hwnd = tray_hwnd_ != nullptr ? tray_hwnd_ : GetHandle();
  if (tray_icon_added_ && hwnd != nullptr) {
    NOTIFYICONDATAW nid{};
    nid.cbSize = sizeof(NOTIFYICONDATAW);
    nid.hWnd = hwnd;
    nid.uID = kTrayIconId;
    ::Shell_NotifyIconW(NIM_DELETE, &nid);
  }
  tray_icon_added_ = false;
  tray_hwnd_ = nullptr;
  if (tray_icon_ != nullptr) {
    ::DestroyIcon(tray_icon_);
    tray_icon_ = nullptr;
  }
}

void FlutterWindow::ShowTrayBalloon(const wchar_t* title, const wchar_t* body) {
  HWND hwnd = GetHandle();
  if (!tray_icon_added_ || hwnd == nullptr) {
    return;
  }
  NOTIFYICONDATAW nid{};
  nid.cbSize = sizeof(NOTIFYICONDATAW);
  nid.hWnd = hwnd;
  nid.uID = kTrayIconId;
  nid.uFlags = NIF_INFO;
  nid.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
  ::wcsncpy_s(nid.szInfoTitle, title, _TRUNCATE);
  ::wcsncpy_s(nid.szInfo, body, _TRUNCATE);
  ::Shell_NotifyIconW(NIM_MODIFY, &nid);
}

void FlutterWindow::RestoreFromTray() {
  HWND hwnd = GetHandle();
  if (hwnd == nullptr) {
    return;
  }
  if (::IsIconic(hwnd)) {
    ::ShowWindow(hwnd, SW_RESTORE);
  } else {
    ::ShowWindow(hwnd, SW_SHOW);
  }
  ::SetForegroundWindow(hwnd);
  if (session_view_) {
    FlutterDesktopViewControllerForceRedraw(session_view_);
    NotifySessionState(::GetActiveWindow() == hwnd ? "resumed" : "inactive");
  } else if (flutter_controller_) {
    flutter_controller_->ForceRedraw();
  }
}

void FlutterWindow::CopyLocalDeviceIdToClipboard() {
  HMODULE mod = ::GetModuleHandleW(kYqFfiDllName);
  if (mod == nullptr) {
    return;
  }
  auto get_state = reinterpret_cast<YqGetStateJsonFn>(
      ::GetProcAddress(mod, "yq_ffi_get_state_json"));
  auto free_str = reinterpret_cast<YqFreeStringFn>(
      ::GetProcAddress(mod, "yq_ffi_free_string"));
  if (get_state == nullptr || free_str == nullptr) {
    return;
  }
  char* raw = get_state();
  if (raw == nullptr) {
    return;
  }
  const std::string json(raw);
  free_str(raw);

  const std::string dev_id = ExtractJsonStringField(json, "deviceId");
  if (dev_id.empty()) {
    ShowTrayBalloon(L"YQdesk", L"\u5f53\u524d\u5c1a\u672a\u83b7\u53d6\u5230\u8bbe\u5907 ID");
    return;
  }
  const std::wstring wide = Utf8ToWide(dev_id);
  if (wide.empty()) {
    return;
  }
  HWND hwnd = GetHandle();
  if (::OpenClipboard(hwnd)) {
    ::EmptyClipboard();
    const size_t bytes = (wide.size() + 1) * sizeof(wchar_t);
    HGLOBAL mem = ::GlobalAlloc(GMEM_MOVEABLE, bytes);
    if (mem != nullptr) {
      void* ptr = ::GlobalLock(mem);
      if (ptr != nullptr) {
        std::memcpy(ptr, wide.c_str(), bytes);
        ::GlobalUnlock(mem);
        if (::SetClipboardData(CF_UNICODETEXT, mem) == nullptr) {
          ::GlobalFree(mem);
        }
      } else {
        ::GlobalFree(mem);
      }
    }
    ::CloseClipboard();
    const std::wstring msg =
        L"\u5df2\u590d\u5236\u672c\u673a\u8bbe\u5907 ID\uff1a" + wide;
    ShowTrayBalloon(L"YQdesk", msg.c_str());
  }
}

void FlutterWindow::ShowTrayContextMenu() {
  HWND hwnd = GetHandle();
  if (hwnd == nullptr) {
    return;
  }
  HMENU menu = ::CreatePopupMenu();
  if (menu == nullptr) {
    return;
  }
  ::AppendMenuW(menu, MF_STRING, kTrayCmdShow,
                L"\u663e\u793a\u4e3b\u754c\u9762");
  ::AppendMenuW(menu, MF_STRING, kTrayCmdCopyId,
                L"\u590d\u5236\u672c\u673a\u8bbe\u5907 ID");
  ::AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
  ::AppendMenuW(menu, MF_STRING, kTrayCmdQuit,
                L"\u9000\u51fa YQdesk");
  ::SetMenuDefaultItem(menu, kTrayCmdShow, FALSE);

  POINT pt{};
  ::GetCursorPos(&pt);
  ::SetForegroundWindow(hwnd);
  const UINT cmd = static_cast<UINT>(::TrackPopupMenu(
      menu, TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RETURNCMD,
      pt.x, pt.y, 0, hwnd, nullptr));
  ::PostMessageW(hwnd, WM_NULL, 0, 0);
  ::DestroyMenu(menu);

  if (cmd == kTrayCmdShow) {
    RestoreFromTray();
  } else if (cmd == kTrayCmdCopyId) {
    CopyLocalDeviceIdToClipboard();
  } else if (cmd == kTrayCmdQuit) {
    allow_quit_ = true;
    ::DestroyWindow(hwnd);
  }
}

LRESULT
FlutterWindow::MessageHandler(HWND hwnd, UINT const message,
                              WPARAM const wparam,
                              LPARAM const lparam) noexcept {
  // During teardown the base runner still has its original content HWND.
  // Never forward focus or resize to a view as its controller is released.
  if (home_window_ && !shutdown_pending_ &&
      (message == WM_ACTIVATE || message == WM_SIZE)) {
    return 0;
  }
  if (taskbar_created_msg_ != 0 && message == taskbar_created_msg_) {
    tray_icon_added_ = false;
    AddTrayIcon();
    return 0;
  }

  if (show_window_msg_ != 0 && message == show_window_msg_) {
    RestoreFromTray();
    return 0;
  }

  if (quit_window_msg_ != 0 && message == quit_window_msg_) {
    allow_quit_ = true;
    ::DestroyWindow(hwnd);
    return 0;
  }

  if (!home_window_ && message == kWmTrayCallback) {
    const UINT evt = LOWORD(lparam);
    if (evt == WM_LBUTTONUP || evt == WM_LBUTTONDBLCLK) {
      RestoreFromTray();
    } else if (evt == WM_RBUTTONUP || evt == WM_CONTEXTMENU) {
      ShowTrayContextMenu();
    }
    return 0;
  }

  if (message == WM_CLOSE && !allow_quit_ &&
      (session_active_ || tray_icon_added_)) {
    const bool was_locked = cursor_locked_;
    ReleaseCursorClip();
    if (was_locked && Bridge()) {
      Bridge()->NotifyCursorUnlocked();
    }
    if (session_active_ && Bridge()) {
      if (::IsIconic(hwnd)) RestoreFromTray();
      Bridge()->NotifySessionClose();
      return 0;
    }
    ::ShowWindow(hwnd, SW_HIDE);
    if (!tray_balloon_shown_) {
      tray_balloon_shown_ = true;
      ShowTrayBalloon(
          L"YQdesk \u5df2\u6700\u5c0f\u5316\u5230\u7cfb\u7edf\u6258\u76d8",
          L"\u70b9\u51fb\u53f3\u4e0b\u89d2\u5e38\u9a7b\u56fe\u6807\u53ef\u968f\u65f6\u6062\u590d\uff0c\u53f3\u952e\u53ef\u5f7b\u5e95\u9000\u51fa\u3002");
    }
    return 0;
  }

  if (message == WM_ENDSESSION && wparam != FALSE) {
    allow_quit_ = true;
    ::DestroyWindow(hwnd);
    return 0;
  }
  if (message == kWmYqPickFilesComplete) {
    std::unique_ptr<YqPickFilesPayload> payload(
        reinterpret_cast<YqPickFilesPayload*>(lparam));
    if (payload && Bridge()) {
      Bridge()->CompletePickFiles(payload->request_id, payload->paths);
    }
    return 0;
  }

  if (message == kWmYqRunFileDrag) {
    if (video_texture_bridge_) video_texture_bridge_->RunFileDrag();
    return 0;
  }

  if (message == WM_DROPFILES) {
    HandleDropFiles(reinterpret_cast<HDROP>(wparam));
    return 0;
  }

  if (message == WM_INPUT) {
    if (cursor_locked_) {
      HandleRawMouseInput(reinterpret_cast<HRAWINPUT>(lparam));
      return ::DefWindowProc(hwnd, message, wparam, lparam);
    }
  }

  const bool lost_focus_outside =
      message == WM_KILLFOCUS &&
      (wparam == 0 || !::IsChild(hwnd, reinterpret_cast<HWND>(wparam)));
  if (lost_focus_outside ||
      (message == WM_ACTIVATEAPP && wparam == FALSE) ||
      (message == WM_ACTIVATE && LOWORD(wparam) == WA_INACTIVE) ||
      (message == WM_SIZE && wparam == SIZE_MINIMIZED)) {
    const bool was_locked = cursor_locked_;
    ReleaseCursorClip();
    if (was_locked && Bridge()) {
      Bridge()->NotifyCursorUnlocked();
    }
  }

  // Flutter's application lifecycle is shared across both top-level HWNDs.
  // The remote canvas also needs focus and visibility for its own window.
  if (session_view_) {
    if ((message == WM_SHOWWINDOW && !wparam) ||
        (message == WM_SIZE && wparam == SIZE_MINIMIZED)) {
      NotifySessionState("hidden");
    } else if (message == WM_ACTIVATE) {
      NotifySessionState(::IsIconic(hwnd) ? "hidden"
                         : LOWORD(wparam) == WA_INACTIVE ? "inactive"
                                                       : "resumed");
    } else if (message == WM_SIZE && session_state_ == "hidden") {
      NotifySessionState(::GetActiveWindow() == hwnd ? "resumed" : "inactive");
    }
  }

  // Give Flutter, including plugins, an opportunity to handle window messages.
  if (session_view_) {
    LRESULT result = 0;
    if (FlutterDesktopViewControllerHandleTopLevelWindowProc(
            session_view_, hwnd, message, wparam, lparam, &result)) {
      return result;
    }
  } else if (flutter_controller_) {
    std::optional<LRESULT> result =
        flutter_controller_->HandleTopLevelWindowProc(hwnd, message, wparam,
                                                      lparam);
    if (result) {
      return *result;
    }
  }

  switch (message) {
    case WM_ACTIVATE:
      // The base runner always focuses its view, even on deactivation.
      if (LOWORD(wparam) == WA_INACTIVE) return 0;
      break;
    case WM_DESTROY: {
      ReleaseCursorClip();
      if (!home_window_) RemoveTrayIcon();
      if (hwnd != nullptr) {
        ::DragAcceptFiles(hwnd, FALSE);
        ::ShowWindow(hwnd, SW_HIDE);
      }
      break;
    }
    case WM_GETMINMAXINFO: {
      auto* mmi = reinterpret_cast<MINMAXINFO*>(lparam);
      if (mmi != nullptr) {
        HMONITOR monitor = ::MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        UINT dpi =
            monitor != nullptr ? FlutterDesktopGetDpiForMonitor(monitor) : 96;
        if (dpi == 0) {
          dpi = 96;
        }
        const double scale = static_cast<double>(dpi) / 96.0;
        mmi->ptMinTrackSize.x = static_cast<LONG>(360.0 * scale + 0.5);
        mmi->ptMinTrackSize.y = static_cast<LONG>(480.0 * scale + 0.5);
      }
      return 0;
    }
    case WM_FONTCHANGE:
      if (flutter_controller_) {
        flutter_controller_->engine()->ReloadSystemFonts();
      }
      break;
    case WM_SIZE: {
      LRESULT res = Win32Window::MessageHandler(hwnd, message, wparam, lparam);
      if (cursor_locked_ && wparam != SIZE_MINIMIZED) {
        UpdateCursorClip();
        CenterCursorInClient();
      }
      return res;
    }
    case WM_MOVE: {
      LRESULT res = Win32Window::MessageHandler(hwnd, message, wparam, lparam);
      if (cursor_locked_) {
        UpdateCursorClip();
        CenterCursorInClient();
      }
      return res;
    }
  }

  return Win32Window::MessageHandler(hwnd, message, wparam, lparam);
}
