#include "flutter_window.h"

#include <oleacc.h>
#include <wrl/client.h>

#include <optional>

#include "flutter/generated_plugin_registrant.h"
#include "progress_channel.h"

namespace {

// Flutter 3.50.4 deletes its MSAA announcement object with the view even
// when a reader still holds a proxy. COM would then release a dead object
// at apartment shutdown. The runner owns one Flutter view on its UI thread.
struct ViewAlert {
  HWND view = nullptr;
  HWINEVENTHOOK hook = nullptr;
  LONG child = 0;
};
thread_local ViewAlert alert;

void CALLBACK RememberAlert(HWINEVENTHOOK hook, DWORD, HWND hwnd, LONG object,
                            LONG child, DWORD, DWORD) {
  if (hook == alert.hook && hwnd == alert.view && object == OBJID_CLIENT &&
      child < 0) {
    alert.child = child;
  }
}

void DisconnectAlert() {
  const ViewAlert last = alert;
  alert = {};
  if (!last.hook) {
    return;
  }
  UnhookWinEvent(last.hook);
  if (!last.child) {
    return;
  }

  // Resolve only the event's own object, while the view is alive. MSAA can
  // return an Oleacc wrapper. QueryService gives us Flutter's COM identity,
  // the one to which the screen reader's proxy is actually connected.
  Microsoft::WRL::ComPtr<IAccessible> element;
  VARIANT child = {};
  const HRESULT hr = AccessibleObjectFromEvent(
      last.view, static_cast<DWORD>(OBJID_CLIENT),
      static_cast<DWORD>(last.child), &element, &child);
  const bool self = child.vt == VT_I4 && child.lVal == CHILDID_SELF;
  VariantClear(&child);
  if (FAILED(hr) || !element || !self) {
    return;
  }
  Microsoft::WRL::ComPtr<IServiceProvider> provider;
  Microsoft::WRL::ComPtr<IAccessible> node;
  if (FAILED(element.As(&provider)) ||
      FAILED(provider->QueryService(IID_IAccessible, IID_PPV_ARGS(&node))) ||
      FAILED(CoDisconnectObject(node.Get(), 0))) {
    OutputDebugStringW(L"Could not disconnect the Flutter alert.\n");
  }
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
  const HWND view = flutter_controller_->view()->GetNativeWindow();
  SetChildContent(view);
  progress_ = std::make_unique<ProgressChannel>(
      flutter_controller_->engine()->messenger(), GetHandle());
  alert.view = view;
  alert.hook = SetWinEventHook(
      EVENT_SYSTEM_ALERT, EVENT_SYSTEM_ALERT, nullptr, RememberAlert,
      GetCurrentProcessId(), GetCurrentThreadId(), WINEVENT_OUTOFCONTEXT);
  if (!alert.hook) {
    OutputDebugStringW(L"Could not monitor Flutter alert lifetime.\n");
  }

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
  if (flutter_controller_) {
    progress_.reset();
    DisconnectAlert();
    flutter_controller_ = nullptr;
  }

  Win32Window::OnDestroy();
}

LRESULT
FlutterWindow::MessageHandler(HWND hwnd, UINT const message,
                              WPARAM const wparam,
                              LPARAM const lparam) noexcept {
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
  }

  return Win32Window::MessageHandler(hwnd, message, wparam, lparam);
}
