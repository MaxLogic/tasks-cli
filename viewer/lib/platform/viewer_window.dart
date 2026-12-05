/// The viewer's one top-level window and the connected monitors, through
/// window_manager's and screen_retriever's native API (nativeapi).
///
/// Contract: viewer/spec.md sections 3, 3.1 and 7. Every call is a no-op when
/// this process has no runner window, as in widget tests.
library;

import 'dart:async';
import 'dart:ffi' hide Size;
import 'dart:io';
import 'dart:ui' show Rect, Size;

import 'package:ffi/ffi.dart';
import 'package:flutter/foundation.dart';
import 'package:screen_retriever/screen_retriever.dart'
    show DisplayManager, NativeSizeToSize, RectangleToRect;
import 'package:win32/win32.dart';
import 'package:window_manager/window_manager.dart'
    show
        RectToNative,
        SizeToNative,
        TitleBarStyle,
        Window,
        WindowCloseRequestedEvent,
        WindowEvent,
        WindowFocusedEvent;

import 'window_state.dart';

/// Window class of the Flutter Windows runner (windows/runner/win32_window.cpp).
const _runnerWindowClass = 'FLUTTER_RUNNER_WIN32_WINDOW';

Window? _window;

/// This process's runner window, or null when it has none.
///
/// nativeapi's `WindowManager.getCurrent()` answers the active window on
/// Windows. The viewer window is still hidden while it is placed, and the
/// active window may belong to another process, so the runner window is
/// looked up by class and process instead.
Window? viewerWindow() {
  final known = _window;
  if (known != null) return known;
  if (!Platform.isWindows) return null;
  final hwnd = _findRunnerWindow();
  if (hwnd == 0) return null;
  return _window = Window.createWithNativeWindow(
    Pointer<Void>.fromAddress(hwnd),
  );
}

int _findRunnerWindow() {
  return using((arena) {
    final className = _runnerWindowClass.toPcwstr(allocator: arena);
    final processId = arena<Uint32>();
    final self = GetCurrentProcessId();
    HWND? after;
    // FindWindowEx with no parent walks the top-level windows, hidden ones
    // included. A second viewer process has its own runner window.
    while (true) {
      final hwnd = FindWindowEx(null, after, className, null).value;
      if (hwnd.address == 0) return 0;
      GetWindowThreadProcessId(hwnd, processId);
      if (processId.value == self) return hwnd.address;
      after = hwnd;
    }
  });
}

/// Fires when the viewer window gains focus.
class ViewerWindowFocus extends ChangeNotifier {
  /// Reports a focus change to the listeners.
  void notifyFocused() => notifyListeners();
}

/// The one focus signal for this process; the native window feeds it.
final viewerWindowFocus = ViewerWindowFocus();

Future<bool> Function()? _mayClose;
bool _closeApproved = false;
bool _listening = false;

/// Routes the viewer window's native events: focus to [viewerWindowFocus] and
/// every close request, from the title bar or the system, to [mayClose].
///
/// The native request is cancelled at once because the answer may take a
/// dialog; when [mayClose] answers true the window is closed for real.
/// Returns false when there is no window to guard.
bool listenToViewerWindow({required Future<bool> Function() mayClose}) {
  _mayClose = mayClose;
  final window = viewerWindow();
  if (window == null) return false;
  if (!_listening) {
    window.addListener(_onWindowEvent);
    _listening = true;
  }
  return true;
}

void _onWindowEvent(WindowEvent event) {
  switch (event) {
    case WindowFocusedEvent():
      viewerWindowFocus.notifyFocused();
    case WindowCloseRequestedEvent(:final request):
      final mayClose = _mayClose;
      if (_closeApproved || mayClose == null) return;
      request.cancel();
      unawaited(_askToClose(mayClose));
    default:
      break;
  }
}

Future<void> _askToClose(Future<bool> Function() mayClose) async {
  if (!await mayClose()) return;
  final window = viewerWindow();
  if (window == null) return;
  _closeApproved = true;
  // Closing the last window ends the runner's message loop. A close that
  // another native listener refuses leaves the guard in place.
  if (!window.close()) _closeApproved = false;
}

/// Places the hidden window over [bounds], maximizes it there and shows it.
///
/// Order matters: placing it first makes Maximize use that monitor's work
/// area.
void showViewerWindow({
  required Rect bounds,
  required Size minimumSize,
  required String title,
}) {
  final window = viewerWindow();
  if (window == null) {
    throw StateError('the runner window was not found');
  }
  window.title = title;
  window.titleBarStyle = TitleBarStyle.normal;
  window.isWindowControlButtonsVisible = true;
  window.minimumSize = minimumSize.toNative();
  window.bounds = bounds.toNative();
  window.maximize();
  window.show();
  window.focus();
}

/// Brings the window forward: restored when minimized, shown and focused.
void activateViewerWindow() {
  final window = viewerWindow();
  if (window == null) return;
  if (window.isMinimized) window.restore();
  window.show();
  window.focus();
}

/// Connected monitors in logical pixels, and the primary monitor's ID.
({List<ViewerDisplay> displays, String? primaryId}) readViewerDisplays() {
  final manager = DisplayManager.instance;
  final reported = manager.getAll();
  final primary = manager.getPrimary();
  try {
    return (
      displays: [
        for (final display in reported)
          ViewerDisplay.fromReportedGeometry(
            id: '${display.id}',
            size: display.size.toSize(),
            workPosition: display.workArea.toRect().topLeft,
            workSize: display.workArea.toRect().size,
            scaleFactor: display.scaleFactor,
          ),
      ],
      primaryId: primary == null ? null : '${primary.id}',
    );
  } finally {
    for (final display in reported) {
      display.dispose();
    }
    primary?.dispose();
  }
}
