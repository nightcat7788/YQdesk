// From runner in a VS developer prompt:
// cl /std:c++17 /EHsc tests\file_drag_test.cpp file_drag.cpp ole32.lib shell32.lib user32.lib uuid.lib
#ifdef NDEBUG
#error This self-check requires assertions.
#endif
#include "../file_drag.h"

#include <shlobj.h>

#include <cassert>
#include <filesystem>
#include <fstream>

namespace fs = std::filesystem;
using Microsoft::WRL::ComPtr;
using Microsoft::WRL::Make;

int main() {
  GUID id{};
  wchar_t name[40]{};
  assert(SUCCEEDED(::CoCreateGuid(&id)));
  assert(::StringFromGUID2(id, name, 40));
  // The test thread never activates its desktop or sends mouse input.
  HDESK previous = ::GetThreadDesktop(::GetCurrentThreadId());
  HDESK desktop =
      ::CreateDesktopW(name, nullptr, nullptr, 0, GENERIC_ALL, nullptr);
  assert(desktop && ::SetThreadDesktop(desktop));
  assert(SUCCEEDED(::OleInitialize(nullptr)));
  const auto root = fs::temp_directory_path() / name;
  const auto folder = root / L"\u63a5\u6536";
  const auto file = folder / L"\u62a5\u544a \U0001F600.txt";
  const auto copy = root / file.filename();
  assert(fs::create_directory(root));
  assert(fs::create_directory(folder));
  std::ofstream(file, std::ios::binary) << "abc";

  auto check = [&](const fs::path& path, const char* expected,
                   int64_t size = 3) {
    auto drag = Make<YqFileDrag>(path.u8string(), folder.u8string(), size);
    ComPtr<IDataObject> data;
    const char* error = drag->Prepare(&data);
    assert(error && std::string(error) == expected && !data);
  };
  check(file, "invalid", 4);
  check(folder / "missing", "missing");
  check(root / L"\u63a5\u65362" / "outside", "invalid");
  check(folder / ".." / file.filename(), "invalid");
  check(folder / "partial.PART.YQ", "invalid");
  check(folder / "partial.part.yq.json", "invalid");
  check(folder / "test:ads", "invalid");
  check(L"\\\\server\\folder\\name", "invalid");

  const auto link = folder / "hardlink";
  assert(::CreateHardLinkW(link.c_str(), file.c_str(), nullptr));
  check(link, "invalid");
  assert(fs::remove(link));
  const auto alias = folder / "alias";
  if (::CreateSymbolicLinkW(alias.c_str(), root.c_str(),
                            SYMBOLIC_LINK_FLAG_DIRECTORY |
                                SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE)) {
    check(alias / folder.filename() / file.filename(), "invalid");
    assert(::RemoveDirectoryW(alias.c_str()));
  }
  {
    auto drag = Make<YqFileDrag>(file.u8string(), folder.u8string(), 3);
    assert(drag->QueryContinueDrag(TRUE, MK_LBUTTON) == DRAGDROP_S_CANCEL);
    assert(drag->QueryContinueDrag(FALSE, MK_LBUTTON) == S_OK);
    assert(drag->QueryContinueDrag(FALSE, 0) == DRAGDROP_S_DROP);
    drag->Cancel();
    assert(drag->QueryContinueDrag(FALSE, 0) == DRAGDROP_S_CANCEL);
    assert(std::string(drag->Run(nullptr)) == "cancelled");
    assert(fs::exists(file) && !fs::exists(copy));
  }
  {
    auto drag = Make<YqFileDrag>(file.u8string(), folder.u8string(), 3);
    ComPtr<IDataObject> data;
    assert(!drag->Prepare(&data));
    FORMATETC format{CF_HDROP, nullptr, DVASPECT_CONTENT, -1, TYMED_HGLOBAL};
    STGMEDIUM medium{};
    assert(SUCCEEDED(data->GetData(&format, &medium)));
    const auto drop = static_cast<HDROP>(medium.hGlobal);
    wchar_t source[MAX_PATH]{};
    assert(::DragQueryFileW(drop, 0xffffffff, nullptr, 0) == 1);
    assert(::DragQueryFileW(drop, 0, source, MAX_PATH) && file == source);
    assert(!::DeleteFileW(source));
    ::ReleaseStgMedium(&medium);

    ComPtr<IShellItem> destination;
    assert(SUCCEEDED(::SHCreateItemFromParsingName(
        root.c_str(), nullptr, IID_PPV_ARGS(&destination))));
    ComPtr<IDropTarget> target;
    assert(SUCCEEDED(destination->BindToHandler(nullptr, BHID_SFUIObject,
                                                IID_PPV_ARGS(&target))));
    DWORD effect = DROPEFFECT_COPY;
    assert(SUCCEEDED(target->DragEnter(data.Get(), MK_LBUTTON, {}, &effect)));
    assert(drag->QueryContinueDrag(TRUE, MK_LBUTTON) == DRAGDROP_S_CANCEL);
    assert(SUCCEEDED(target->DragLeave()) && !fs::exists(copy));
    effect = DROPEFFECT_COPY;
    assert(SUCCEEDED(target->DragEnter(data.Get(), MK_LBUTTON, {}, &effect)));
    assert(effect == DROPEFFECT_COPY);
    assert(SUCCEEDED(target->Drop(data.Get(), 0, {}, &effect)));
    assert(effect == DROPEFFECT_COPY);
    assert(!::CopyFileW(source, copy.c_str(), TRUE));
    assert(::GetLastError() == ERROR_FILE_EXISTS);
  }
  for (const auto& path : {file, copy}) {
    std::string bytes;
    std::ifstream(path, std::ios::binary) >> bytes;
    assert(bytes == "abc" && fs::remove(path));
  }
  assert(fs::remove(folder));
  assert(fs::remove(root));
  ::OleUninitialize();
  assert(::SetThreadDesktop(previous));
  assert(::CloseDesktop(desktop));
}
