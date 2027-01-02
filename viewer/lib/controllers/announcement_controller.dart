/// Routes fixed app feedback to a bundled Bella clip or to exactly one live
/// NVDA announcement channel (viewer/spec.md section 9.1).
library;

import 'dart:async';

import 'package:flutter/foundation.dart';

import 'announcement_catalog.dart';

/// Announcement mode chosen in Settings.
enum AnnouncementMode { bella, nvdaOnly, off }

/// Playback surface for bundled announcement clips. Implementations are
/// injected so tests never touch real audio.
abstract class ClipPlayer {
  /// Retire the previous request immediately, including any pending load.
  Future<void> play(AnnouncementClip clip, {required double volume});

  Future<void> stop();

  Future<void> dispose();
}

/// Player used until the packaged audio pipeline is wired (slice 7) and by
/// headless runs where no audio device may be touched.
class SilentClipPlayer implements ClipPlayer {
  @override
  Future<void> play(AnnouncementClip clip, {required double volume}) async {}

  @override
  Future<void> stop() async {}

  @override
  Future<void> dispose() async {}
}

class _Progress {
  Timer? timer;
  bool bellaCancelled = false;
}

/// One announcement controller for the whole application.
class AnnouncementController extends ChangeNotifier {
  AnnouncementController({
    required ClipPlayer clipPlayer,
    AnnouncementCatalog? catalog,
    AnnouncementMode mode = AnnouncementMode.bella,
    double volume = 0.7,
    Duration progressDelay = const Duration(milliseconds: 500),
  }) : _clipPlayer = clipPlayer, // ignore: prefer_initializing_formals
       // Private fields cannot be named parameters, so the lint cannot apply.
       _catalog = catalog, // ignore: prefer_initializing_formals
       _mode = mode, // ignore: prefer_initializing_formals
       _volume = volume, // ignore: prefer_initializing_formals
       _progressDelay = progressDelay; // ignore: prefer_initializing_formals

  final ClipPlayer _clipPlayer;
  final AnnouncementCatalog? _catalog;
  final Duration _progressDelay;

  AnnouncementMode _mode;
  double _volume;
  String _statusText = '';
  String? _liveRegionText;
  int _liveRegionRevision = 0;
  _Progress? _visible;
  int _feedbackRevision = 0;
  Future<void>? _closing;
  bool get _disposed => _closing != null;
  _Progress? _operation;
  _Progress? _loading;
  final List<String> _audioWarnings = <String>[];

  AnnouncementMode get mode => _mode;
  double get volume => _volume;

  /// Full, focusable status text. Always readable, never truncated and never
  /// spoken implicitly.
  String get statusText => _statusText;

  /// Text exposed through the single live announcement channel, or null when
  /// the current event must stay non-live (Bella clip played, or Off).
  String? get liveRegionText => _liveRegionText;

  bool get liveRegionIsProgress => _liveRegionText != null && _visible != null;

  /// Bumped whenever the live region content changes, including a repeat of the
  /// same text, so the platform live region fires exactly once per event.
  int get liveRegionRevision => _liveRegionRevision;

  /// Persistent audio problems the user must be able to read and act on.
  List<String> get audioWarnings => List.unmodifiable(_audioWarnings);

  bool get hasPendingProgress =>
      _operation?.timer != null || _loading?.timer != null;

  void setMode(AnnouncementMode mode) {
    if (_disposed || _mode == mode) {
      return;
    }
    if (_mode == AnnouncementMode.bella) {
      _stopPlayback();
      // The timer still owns its readable Status, even in Off.
      _operation?.bellaCancelled = true;
      _loading?.bellaCancelled = true;
    }
    _mode = mode;
    if (mode == AnnouncementMode.off) {
      _liveRegionText = null;
    }
    notifyListeners();
  }

  void setVolume(double volume) {
    final clamped = volume.clamp(0.0, 1.0);
    if (_disposed || clamped == _volume) {
      return;
    }
    _volume = clamped;
    notifyListeners();
  }

  /// Final outcome for an operation.
  ///
  /// [clipId] names a fixed catalog phrase: in Bella mode the clip is played and
  /// the status text stays non-live. Dynamic errors, validation details and
  /// NVDA-only mode use exactly one live announcement instead.
  void announceStatus(String text, {String? clipId, bool dynamic = false}) {
    if (_disposed) return;
    _cancelProgress();
    _publish(text, clipId: dynamic ? null : clipId);
  }

  /// Finish without a success announcement when the operation becomes
  /// irrelevant or completes silently. A newer event owns its own Status.
  void Function({String? error}) announceProgress(
    String text, {
    String? clipId,
    bool immediate = false,
  }) {
    if (_disposed) return ({String? error}) {};
    // A row, detail or event read can finish silently while a command
    // is still running. Only a published load replaces that command.
    final loading = clipId == 'loading';
    final owner = _Progress();
    if (loading) {
      _loading?.timer?.cancel();
      _loading = owner;
    } else {
      _cancelProgress();
      _operation = owner;
    }
    void publish() {
      owner.timer = null;
      if (loading) {
        _operation?.timer?.cancel();
        _operation = null;
      }
      _publish(text, clipId: clipId, progress: owner);
    }

    if (immediate) {
      publish();
    } else {
      owner.timer = Timer(_progressDelay, publish);
      if (!loading || _visible != _operation) _clearProgress();
    }
    return ({String? error}) {
      if (_disposed || owner != (loading ? _loading : _operation)) return;
      if (error != null) {
        announceStatus(error, dynamic: true);
        return;
      }
      owner.timer?.cancel();
      if (loading) {
        _loading = null;
      } else {
        _operation = null;
      }
      if (_visible == owner) _clearProgress();
    };
  }

  void _clearProgress() {
    if (_visible == null) return;
    _visible = null;
    _stopPlayback();
    _statusText = '';
    _liveRegionText = null;
    notifyListeners();
  }

  void _stopPlayback() {
    _feedbackRevision++;
    unawaited(_clipPlayer.stop());
  }

  void _cancelProgress() {
    _operation?.timer?.cancel();
    _operation = null;
    _loading?.timer?.cancel();
    _loading = null;
  }

  void _publish(String text, {String? clipId, _Progress? progress}) {
    _statusText = text;
    _visible = progress;
    final clip = clipId == null ? null : _catalog?.clip(clipId);
    if (_mode == AnnouncementMode.off ||
        (_mode == AnnouncementMode.bella && progress?.bellaCancelled == true)) {
      _liveRegionText = null;
    } else if (_mode == AnnouncementMode.bella && clip != null) {
      _feedbackRevision++;
      _liveRegionText = null;
      unawaited(_play(clip, fallbackText: text));
    } else {
      if (_mode == AnnouncementMode.bella) _stopPlayback();
      _setLive(text);
    }
    notifyListeners();
  }

  void _setLive(String text) {
    _liveRegionText = text;
    _liveRegionRevision++;
  }

  Future<void> _play(
    AnnouncementClip clip, {
    required String fallbackText,
  }) async {
    final revision = _feedbackRevision;
    try {
      await _clipPlayer.play(clip, volume: _volume);
    } on Object catch (error) {
      if (_disposed) return;
      final current =
          revision == _feedbackRevision && _mode != AnnouncementMode.off;
      final warning = 'Could not play announcement "${clip.id}": $error.';
      _audioWarnings.add(
        current
            ? '$warning Spoken feedback fell back to the screen reader.'
            : warning,
      );
      if (current) _setLive(fallbackText);
      notifyListeners();
    }
  }

  /// The approved window close waits for staged files, never for asset loads.
  Future<void> close() {
    _cancelProgress();
    return _closing ??= _clipPlayer.dispose();
  }

  @override
  void dispose() {
    unawaited(close());
    super.dispose();
  }
}
