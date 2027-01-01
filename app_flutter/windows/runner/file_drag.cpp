#include "file_drag.h"

#include <shlobj.h>

#include <algorithm>
#include <cstring>

namespace {

std::wstring LocalPath(const std::string& value) {
  // shortcut: DOS paths only, revisit when supporting long paths.
  if (value.size() > 4 * MAX_PATH || value.find('\0') != std::string::npos) {
    return {};
  }
  wchar_t wide[MAX_PATH];
  const int length = ::MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS,
                                           value.c_str(), -1, wide, MAX_PATH);
  if (length < 4) return {};
  std::wstring path(wide);
  std::replace(path.begin(), path.end(), L'/', L'\\');
  if (path[0] >= L'a' && path[0] <= L'z') path[0] -= L'a' - L'A';
  if (path[0] < L'A' || path[0] > L'Z' || path[1] != L':' || path[2] != L'\\' ||
      path.find_first_of(L":*?\"<>|", 2) != path.npos) {
    return {};
  }
  return path;
}

bool IsPartial(const std::wstring& path) {
  for (const auto suffix : {L".part.yq", L".part.yq.json"}) {
    const size_t length = wcslen(suffix);
    if (path.size() >= length &&
        _wcsicmp(path.c_str() + path.size() - length, suffix) == 0) {
      return true;
    }
  }
  return false;
}

bool DragButtonDown(HWND source) {
  const int button =
      ::GetSystemMetrics(SM_SWAPBUTTON) ? VK_RBUTTON : VK_LBUTTON;
  return source && ::GetForegroundWindow() == source &&
         (::GetAsyncKeyState(button) & 0x8000);
}

}  // namespace

YqFileDrag::YqFileDrag(const std::string& path, const std::string& directory,
                       int64_t size)
    : path_(LocalPath(path)), directory_(LocalPath(directory)), size_(size) {
  if (!directory_.empty() && directory_.back() != L'\\') directory_ += L'\\';
}

const char* YqFileDrag::Prepare(IDataObject** data) {
  if (cancelled_) return "cancelled";
  if (size_ < 0 || directory_.empty() || path_.size() <= directory_.size() ||
      path_.compare(0, directory_.size(), directory_) != 0 ||
      IsPartial(path_)) {
    return "invalid";
  }
  const UINT drive = ::GetDriveTypeW(path_.substr(0, 3).c_str());
  if (drive != DRIVE_FIXED && drive != DRIVE_REMOVABLE &&
      drive != DRIVE_RAMDISK) {
    return "invalid";
  }

  // Open parents first without delete sharing so a junction cannot be
  // substituted between checking the prefix and handing the path to OLE.
  for (size_t start = 3;;) {
    const size_t end = path_.find(L'\\', start);
    const bool parent = end != path_.npos;
    const auto component = path_.substr(start, end - start);
    if (component.empty() || component.back() == L'.' ||
        component.back() == L' ') {
      return "invalid";
    }
    const auto prefix = path_.substr(0, end);
    wchar_t full[MAX_PATH];
    if (::GetFullPathNameW(prefix.c_str(), MAX_PATH, full, nullptr) !=
            prefix.size() ||
        prefix != full) {
      return "invalid";
    }
    HANDLE handle = ::CreateFileW(
        prefix.c_str(), parent ? FILE_READ_ATTRIBUTES : GENERIC_READ,
        parent ? FILE_SHARE_READ | FILE_SHARE_WRITE : FILE_SHARE_READ, nullptr,
        OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    if (handle == INVALID_HANDLE_VALUE) {
      const auto error = ::GetLastError();
      return error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND
                 ? "missing"
                 : "invalid";
    }
    handles_.emplace_back(handle, &::CloseHandle);
    BY_HANDLE_FILE_INFORMATION info{};
    if (::GetFileType(handle) != FILE_TYPE_DISK ||
        !::GetFileInformationByHandle(handle, &info) ||
        (info.dwFileAttributes &
         (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE |
          FILE_ATTRIBUTE_DEVICE | FILE_ATTRIBUTE_TEMPORARY)) ||
        parent != ((info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0)) {
      return "invalid";
    }
    if (!parent) {
      ULARGE_INTEGER bytes{};
      bytes.HighPart = info.nFileSizeHigh;
      bytes.LowPart = info.nFileSizeLow;
      if (info.nNumberOfLinks != 1 ||
          bytes.QuadPart != static_cast<uint64_t>(size_)) {
        return "invalid";
      }
      break;
    }
    start = end + 1;
  }

  Microsoft::WRL::ComPtr<IDataObject> object;
  if (FAILED(::SHCreateDataObject(nullptr, 0, nullptr, nullptr,
                                  IID_PPV_ARGS(&object)))) {
    return "error";
  }
  // CF_HDROP uses a double-NUL-terminated UTF-16 list.
  FORMATETC format{CF_HDROP, nullptr, DVASPECT_CONTENT, -1, TYMED_HGLOBAL};
  STGMEDIUM medium{TYMED_HGLOBAL, {}, nullptr};
  medium.hGlobal = ::GlobalAlloc(
      GHND, sizeof(DROPFILES) + (path_.size() + 2) * sizeof(wchar_t));
  if (!medium.hGlobal) return "error";
  auto* drop = static_cast<DROPFILES*>(::GlobalLock(medium.hGlobal));
  if (drop) {
    drop->pFiles = sizeof(DROPFILES);
    drop->fWide = TRUE;
    std::memcpy(drop + 1, path_.data(), path_.size() * sizeof(wchar_t));
    ::GlobalUnlock(medium.hGlobal);
  }
  if (!drop || FAILED(object->SetData(&format, &medium, TRUE))) {
    ::ReleaseStgMedium(&medium);
    return "error";
  }
  *data = object.Detach();
  return nullptr;
}

HRESULT YqFileDrag::QueryContinueDrag(BOOL escape, DWORD keys) {
  if (cancelled_ || escape || (keys & (MK_RBUTTON | MK_MBUTTON))) {
    return DRAGDROP_S_CANCEL;
  }
  return keys & MK_LBUTTON ? S_OK : DRAGDROP_S_DROP;
}

HRESULT YqFileDrag::GiveFeedback(DWORD /*effect*/) {
  return DRAGDROP_S_USEDEFAULTCURSORS;
}

const char* YqFileDrag::Run(HWND source) {
  if (cancelled_ || !DragButtonDown(source)) return "cancelled";
  Microsoft::WRL::ComPtr<IDataObject> data;
  if (const auto error = Prepare(&data)) return error;
  if (cancelled_ || !DragButtonDown(source)) return "cancelled";
  DWORD effect = DROPEFFECT_NONE;
  const HRESULT hr = ::DoDragDrop(data.Get(), this, DROPEFFECT_COPY, &effect);
  if (FAILED(hr)) return "error";
  return hr == DRAGDROP_S_DROP && effect == DROPEFFECT_COPY ? "copied"
                                                            : "cancelled";
}
