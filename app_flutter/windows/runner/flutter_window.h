#ifndef RUNNER_FLUTTER_WINDOW_H_
#define RUNNER_FLUTTER_WINDOW_H_

#include <flutter/dart_project.h>
#include <flutter/flutter_view_controller.h>

#include <memory>

#include "win32_window.h"
#include "yq_video_texture.h"

// A window that hosts a Flutter view and the zero-copy DXGI video texture hook.
class FlutterWindow : public Win32Window {
 public:
  // Creates a new FlutterWindow hosting a Flutter view running |project|.
  explicit FlutterWindow(const flutter::DartProject& project);
  virtual ~FlutterWindow();

 protected:
  // Win32Window:
  bool OnCreate() override;
  void OnDestroy() override;
  LRESULT MessageHandler(HWND window, UINT const message, WPARAM const wparam,
                         LPARAM const lparam) noexcept override;

 private:
  bool SetFullscreen(bool enabled);
  bool SetBorderless(bool enabled);
  bool OpenSessionWindow(const std::string& arguments);
  void CloseSessionWindow();
  FlutterWindow& SessionTarget();
  YqVideoTextureBridge* Bridge();
  void NotifySessionState(const char* state);
  bool HandleSessionWindow(const std::string& method, const std::string& value);
  bool SetCursorLocked(bool locked);
  bool RegisterRawMouseInput(HWND hwnd);
  void UnregisterRawMouseInput();
  void SetSystemCursorHidden(bool hidden);
  void CenterCursorInClient();
  void UpdateCursorClip();
  void ReleaseCursorClip();
  void HandleRawMouseInput(HRAWINPUT raw_input_handle);
  void HandleDropFiles(HDROP hdrop);
  void AddTrayIcon();
  void RemoveTrayIcon();
  void ShowTrayBalloon(const wchar_t* title, const wchar_t* body);
  void RestoreFromTray();
  void ShowTrayContextMenu();
  void CopyLocalDeviceIdToClipboard();

  // The project to run.
  flutter::DartProject project_;

  // Both windows live on the runner thread. Only the home owns the session.
  FlutterWindow* home_window_ = nullptr;
  std::unique_ptr<FlutterWindow> session_window_;
  // Only the secondary HWND has a borrowed-engine view controller.
  FlutterDesktopViewControllerRef session_view_ = nullptr;
  std::string session_state_;

  // The Flutter instance hosted by this window.
  std::unique_ptr<flutter::FlutterViewController> flutter_controller_;

  // Zero-copy DXGI shared texture registrar & MethodChannel bridge.
  std::unique_ptr<YqVideoTextureBridge> video_texture_bridge_;

  HWND tray_hwnd_ = nullptr;
  HICON tray_icon_ = nullptr;
  UINT taskbar_created_msg_ = 0;
  UINT show_window_msg_ = 0;
  UINT quit_window_msg_ = 0;
  bool tray_icon_added_ = false;
  bool tray_balloon_shown_ = false;
  bool allow_quit_ = false;
  bool session_active_ = false;
  bool is_fullscreen_ = false;
  bool is_borderless_ = false;
  bool cursor_locked_ = false;
  bool cursor_hidden_ = false;
  bool raw_input_registered_ = false;
  bool shutdown_pending_ = false;
  LONG saved_style_ = 0;
  LONG saved_ex_style_ = 0;
  RECT saved_rect_{};
};

#endif  // RUNNER_FLUTTER_WINDOW_H_
