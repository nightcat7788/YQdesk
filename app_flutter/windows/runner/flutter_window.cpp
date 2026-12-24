#include "flutter_window.h"

#include <shellapi.h>

#include <memory>
#include <optional>
#include <string>
#include <vector>

#include "flutter/generated_plugin_registrant.h"

namespace {

std::string WideToUtf8(const std::wstring& wide) {
  if (wide.empty()) {
    return "";
  }
  const int required = ::WideCharToMultiByte(
      CP_UTF8, 0, wide.data(), static_cast<int>(wide.size()), nullptr, 0,
      nullptr, nullptr);
  if (required <= 0) {
    return "";
  }
  std::string utf8(static_cast<size_t>(required), '\0');
  ::WideCharToMultiByte(CP_UTF8, 0, wide.data(), static_cast<int>(wide.size()),
                        utf8.data(), required, nullptr, nullptr);
  return utf8;
}

}  // namespace

FlutterWindow::FlutterWindow(const flutter::DartProject& project)
    : project_(project) {}

FlutterWindow::~FlutterWindow() {}

bool FlutterWindow::OnCreate() {
  if (!Win32Window::OnCreate()) {
    return false;
  }

  RECT frame = GetClientArea();

  // The size here must match the window dimensions to avoid unnecessary surface
  // creation / destruction in the startup path.
  flutter_controller_ = std::make_unique<flutter::FlutterViewController>(
      frame.right - frame.left, frame.bottom - frame.top, project_);
  // Ensure that basic setup of the controller was successful.
  if (!flutter_controller_->engine() || !flutter_controller_->view()) {
    return false;
  }
  RegisterPlugins(flutter_controller_->engine());

  HWND hwnd = GetHandle();
  if (hwnd != nullptr) {
    ::DragAcceptFiles(hwnd, TRUE);
  }

  video_texture_bridge_ = std::make_unique<YqVideoTextureBridge>(
      flutter_controller_->engine(), hwnd,
      [this](bool enabled) { return SetFullscreen(enabled); },
      [this](bool locked) { return SetCursorLocked(locked); });
  SetChildContent(flutter_controller_->view()->GetNativeWindow());

  flutter_controller_->engine()->SetNextFrameCallback([&]() {
    this->Show();
  });

  // Flutter can complete the first frame before the "show window" callback is
  // registered. The following call ensures a frame is pending to ensure the
  // window is shown. It is a no-op if the first frame hasn't completed yet.
  flutter_controller_->ForceRedraw();

  return true;
}

void FlutterWindow::OnDestroy() {
  ReleaseCursorClip();

  HWND hwnd = GetHandle();
  if (hwnd != nullptr) {
    ::DragAcceptFiles(hwnd, FALSE);
  }

  if (video_texture_bridge_) {
    video_texture_bridge_->Dispose();
    video_texture_bridge_.reset();
  }

  if (flutter_controller_) {
    flutter_controller_ = nullptr;
  }

  Win32Window::OnDestroy();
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
    saved_style_ = ::GetWindowLong(hwnd, GWL_STYLE);
    saved_ex_style_ = ::GetWindowLong(hwnd, GWL_EXSTYLE);
    ::GetWindowRect(hwnd, &saved_rect_);

    MONITORINFO mi{};
    mi.cbSize = sizeof(mi);
    if (::GetMonitorInfo(::MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                         &mi)) {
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
  }
  return is_fullscreen_;
}

bool FlutterWindow::SetCursorLocked(bool locked) {
  if (!locked) {
    ReleaseCursorClip();
    return false;
  }
  cursor_locked_ = true;
  UpdateCursorClip();
  return cursor_locked_;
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
  cursor_locked_ = false;
  ::ClipCursor(nullptr);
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
      std::string utf8 = WideToUtf8(wide);
      if (!utf8.empty()) {
        paths.push_back(std::move(utf8));
      }
    }
  }
  ::DragFinish(hdrop);

  if (video_texture_bridge_ && !paths.empty()) {
    video_texture_bridge_->NotifyFilesDropped(paths);
  }
}

LRESULT
FlutterWindow::MessageHandler(HWND hwnd, UINT const message,
                              WPARAM const wparam,
                              LPARAM const lparam) noexcept {
  if (message == kWmYqPickFilesComplete) {
    std::unique_ptr<YqPickFilesPayload> payload(
        reinterpret_cast<YqPickFilesPayload*>(lparam));
    if (payload && video_texture_bridge_) {
      video_texture_bridge_->CompletePickFiles(payload->request_id,
                                               payload->paths);
    }
    return 0;
  }

  if (message == WM_DROPFILES) {
    HandleDropFiles(reinterpret_cast<HDROP>(wparam));
    return 0;
  }

  if (message == WM_KILLFOCUS ||
      (message == WM_ACTIVATEAPP && wparam == FALSE) ||
      (message == WM_ACTIVATE && LOWORD(wparam) == WA_INACTIVE)) {
    if (cursor_locked_) {
      ReleaseCursorClip();
    }
  }

  // Give Flutter, including plugins, an opportunity to handle window messages.
  if (flutter_controller_) {
    std::optional<LRESULT> result =
        flutter_controller_->HandleTopLevelWindowProc(hwnd, message, wparam,
                                                      lparam);
    if (result) {
      return *result;
    }
  }

  switch (message) {
    case WM_FONTCHANGE:
      flutter_controller_->engine()->ReloadSystemFonts();
      break;
    case WM_SIZE:
    case WM_MOVE: {
      LRESULT res = Win32Window::MessageHandler(hwnd, message, wparam, lparam);
      if (cursor_locked_) {
        UpdateCursorClip();
      }
      return res;
    }
  }

  return Win32Window::MessageHandler(hwnd, message, wparam, lparam);
}
