#include "progress_channel.h"

#include <UIAutomation.h>
#include <flutter/standard_method_codec.h>
#include <wrl/implements.h>

#include <climits>
#include <string>

namespace {

// UIA requires the event to come from our own provider. Use the runner
// window for identity without replacing Flutter's accessibility tree.
class WindowProvider final
    : public Microsoft::WRL::RuntimeClass<
          Microsoft::WRL::RuntimeClassFlags<Microsoft::WRL::ClassicCom>,
          IRawElementProviderSimple> {
 public:
  explicit WindowProvider(HWND window) : window_(window) {}

  IFACEMETHODIMP get_ProviderOptions(ProviderOptions* options) override {
    *options = ProviderOptions_ServerSideProvider;
    return S_OK;
  }
  IFACEMETHODIMP GetPatternProvider(PATTERNID, IUnknown** pattern) override {
    *pattern = nullptr;
    return S_OK;
  }
  IFACEMETHODIMP GetPropertyValue(PROPERTYID, VARIANT* property) override {
    VariantInit(property);
    return S_OK;
  }
  IFACEMETHODIMP get_HostRawElementProvider(
      IRawElementProviderSimple** provider) override {
    return UiaHostProviderFromHwnd(window_, provider);
  }

 private:
  const HWND window_;
};

// Each notification owns a copy of the text. A queued reader cannot
// mistake progress for the outcome carried by Flutter's MSAA alert.
HRESULT NotifyProgress(IRawElementProviderSimple* source,
                       const std::string& text) {
  if (!source || text.empty() || text.size() > INT_MAX) {
    return E_INVALIDARG;
  }
  const auto size = static_cast<int>(text.size());
  const int count = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS,
                                        text.data(), size, nullptr, 0);
  if (!count) {
    return E_INVALIDARG;
  }
  BSTR message = SysAllocStringLen(nullptr, count);
  BSTR activity = SysAllocString(L"Tasks.Viewer.Progress");
  HRESULT hr = E_OUTOFMEMORY;
  if (message && activity) {
    hr = E_INVALIDARG;
    if (MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text.data(), size,
                            message, count) == count) {
      hr = UiaRaiseNotificationEvent(
          source, NotificationKind_Other,
          NotificationProcessing_CurrentThenMostRecent, message, activity);
    }
  }
  SysFreeString(activity);
  SysFreeString(message);
  return hr;
}

}  // namespace

ProgressChannel::ProgressChannel(flutter::BinaryMessenger* messenger,
                                 HWND window)
    : channel_(messenger, "tasks_viewer/announcements",
               &flutter::StandardMethodCodec::GetInstance()),
      provider_(Microsoft::WRL::Make<WindowProvider>(window)) {
  channel_.SetMethodCallHandler(
      [source = provider_, window](const auto& call, auto result) {
        if (call.method_name() != "progress") {
          result->NotImplemented();
          return;
        }
        const auto* text = std::get_if<std::string>(call.arguments());
        if (!text) {
          result->Error("invalid_progress");
          return;
        }
        if (GetActiveWindow() == window && UiaClientsAreListening() &&
            FAILED(NotifyProgress(source.Get(), *text))) {
          result->Error("progress_unavailable");
          return;
        }
        result->Success();
      });
}

ProgressChannel::~ProgressChannel() {
  channel_.SetMethodCallHandler(nullptr);
  if (provider_ && FAILED(UiaDisconnectProvider(provider_.Get()))) {
    OutputDebugStringW(L"Could not disconnect the progress provider.\n");
  }
}
