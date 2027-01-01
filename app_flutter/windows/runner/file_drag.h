#ifndef RUNNER_FILE_DRAG_H_
#define RUNNER_FILE_DRAG_H_

#include <windows.h>
#include <ole2.h>
#include <wrl/implements.h>

#include <cstdint>
#include <memory>
#include <string>
#include <vector>

// Owned by the platform STA. Keep the path pinned until OLE returns.
class YqFileDrag final
    : public Microsoft::WRL::RuntimeClass<
          Microsoft::WRL::RuntimeClassFlags<Microsoft::WRL::ClassicCom>,
          IDropSource> {
 public:
  YqFileDrag(const std::string& path, const std::string& directory,
             int64_t size);
  const char* Run(HWND source);
  void Cancel() { cancelled_ = true; }

  // Null means the single-file CF_HDROP is ready.
  const char* Prepare(IDataObject** data);
  HRESULT STDMETHODCALLTYPE QueryContinueDrag(BOOL escape, DWORD keys) override;
  HRESULT STDMETHODCALLTYPE GiveFeedback(DWORD effect) override;

 private:
  std::wstring path_;
  std::wstring directory_;
  int64_t size_;
  bool cancelled_ = false;
  std::vector<std::unique_ptr<void, decltype(&::CloseHandle)>> handles_;
};

#endif  // RUNNER_FILE_DRAG_H_
