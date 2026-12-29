#include <flutter/dart_project.h>
#include <flutter/flutter_view_controller.h>
#include <windows.h>

#include "flutter_window.h"
#include "utils.h"

int APIENTRY wWinMain(_In_ HINSTANCE instance, _In_opt_ HINSTANCE prev,
                      _In_ wchar_t *command_line, _In_ int show_command) {
  // Attach to console when present (e.g., 'flutter run') or create a
  // new console when running with a debugger.
  if (!::AttachConsole(ATTACH_PARENT_PROCESS) && ::IsDebuggerPresent()) {
    CreateAndAttachConsole();
  }

  // Single-instance guard: if YQdesk is already running (including hidden in
  // the system tray), wake and foreground the existing window instead of
  // spawning a duplicate GUI process.
  HANDLE single_instance_mutex =
      ::CreateMutexW(nullptr, FALSE, L"Local\\YQdeskFlutterSingleInstance");
  const DWORD mutex_err = ::GetLastError();
  const bool already_running =
      (single_instance_mutex != nullptr && mutex_err == ERROR_ALREADY_EXISTS) ||
      (single_instance_mutex == nullptr && mutex_err == ERROR_ACCESS_DENIED);
  if (already_running) {
    HWND existing = ::FindWindowW(L"FLUTTER_RUNNER_WIN32_WINDOW", L"YQdesk");
    if (existing != nullptr) {
      ::AllowSetForegroundWindow(ASFW_ANY);
      const UINT wake_msg = ::RegisterWindowMessageW(L"YQdeskShowMainWindow");
      if (wake_msg != 0) {
        ::PostMessageW(existing, wake_msg, 0, 0);
      }
    }
    if (single_instance_mutex != nullptr) {
      ::CloseHandle(single_instance_mutex);
    }
    return EXIT_SUCCESS;
  }

  // Initialize COM, so that it is available for use in the library and/or
  // plugins.
  ::CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);

  flutter::DartProject project(L"data");

  std::vector<std::string> command_line_arguments =
      GetCommandLineArguments();

  project.set_dart_entrypoint_arguments(std::move(command_line_arguments));

  FlutterWindow window(project);
  Win32Window::Point origin(10, 10);
  Win32Window::Size size(1280, 720);
  if (!window.Create(L"YQdesk", origin, size)) {
    return EXIT_FAILURE;
  }
  window.SetQuitOnClose(true);

  ::MSG msg;
  while (::GetMessage(&msg, nullptr, 0, 0)) {
    ::TranslateMessage(&msg);
    ::DispatchMessage(&msg);
  }

  ::CoUninitialize();
  if (single_instance_mutex != nullptr) {
    ::CloseHandle(single_instance_mutex);
  }
  return EXIT_SUCCESS;
}
