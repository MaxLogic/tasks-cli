#ifndef RUNNER_PROGRESS_CHANNEL_H_
#define RUNNER_PROGRESS_CHANNEL_H_

#include <flutter/method_channel.h>
#include <windows.h>
#include <wrl/client.h>

struct IRawElementProviderSimple;

// Owns the UIA event source for the lifetime of the Flutter window.
class ProgressChannel {
 public:
  ProgressChannel(flutter::BinaryMessenger* messenger, HWND window);
  ~ProgressChannel();

 private:
  flutter::MethodChannel<> channel_;
  Microsoft::WRL::ComPtr<IRawElementProviderSimple> provider_;
};

#endif  // RUNNER_PROGRESS_CHANNEL_H_
