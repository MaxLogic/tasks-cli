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
  bool _statusIsProgress = false;
  int _feedbackRevision = 0;
  bool _disposed = false;
  Timer? _progressTimer;
  Object? _progressOwner;
  final List<String> _audioWarnings = <String>[];

  AnnouncementMode get mode => _mode;
  double get volume => _volume;

  /// Full, focusable status text. Always readable, never truncated and never
  /// spoken implicitly.
  String get statusText => _statusText;

  /// Text exposed through the single live announcement channel, or null when
  /// the current event must stay non-live (Bella clip played, or Off).
  String? get liveRegionText => _liveRegionText;

  bool get liveRegionIsProgress => _liveRegionText != null && _statusIsProgress;

  /// Bumped whenever the live region content changes, including a repeat of the
  /// same text, so the platform live region fires exactly once per event.
  int get liveRegionRevision => _liveRegionRevision;

  /// Persistent audio problems the user must be able to read and act on.
  List<String> get audioWarnings => List.unmodifiable(_audioWarnings);

  bool get hasPendingProgress => _progressTimer != null;

  void setMode(AnnouncementMode mode) {
    if (_mode == mode) {
      return;
    }
    _mode = mode;
    if (mode == AnnouncementMode.off) {
      _liveRegionText = null;
      _feedbackRevision++;
    }
    notifyListeners();
  }

  void setVolume(double volume) {
    final clamped = volume.clamp(0.0, 1.0);
    if (clamped == _volume) {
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
    _beginFeedback();
    _publish(text, clipId: dynamic ? null : clipId);
  }

  /// Finish without a success announcement when the operation becomes
  /// irrelevant or completes silently. A newer event owns its own Status.
  void Function({String? error}) announceProgress(
    String text, {
    String? clipId,
    bool immediate = false,
  }) {
    _beginFeedback();
    final owner = _progressOwner = Object();
    void publish() => _publish(text, clipId: clipId, progress: true);
    if (immediate) {
      publish();
    } else {
      _progressTimer = Timer(_progressDelay, publish);
      // Row loading can hand off to a detail read that finishes before
      // its own delay. The previous progress no longer describes either.
      _clearProgress();
    }
    return ({String? error}) {
      if (_disposed || _progressOwner != owner) return;
      if (error != null) {
        announceStatus(error, dynamic: true);
        return;
      }
      _beginFeedback();
      _clearProgress();
    };
  }

  void _clearProgress() {
    if (!_statusIsProgress) return;
    _statusIsProgress = false;
    _statusText = '';
    _liveRegionText = null;
    notifyListeners();
  }

  // A new event supersedes pending progress, including a clip whose
  // asynchronous failure could otherwise speak after the final result.
  void _beginFeedback() {
    _feedbackRevision++;
    _progressOwner = null;
    _progressTimer?.cancel();
    _progressTimer = null;
  }

  void _publish(String text, {String? clipId, bool progress = false}) {
    _progressTimer = null;
    _statusText = text;
    _statusIsProgress = progress;
    final clip = clipId == null ? null : _catalog?.clip(clipId);
    if (_mode == AnnouncementMode.off) {
      _liveRegionText = null;
    } else if (_mode == AnnouncementMode.bella && clip != null) {
      _liveRegionText = null;
      unawaited(_play(clip, fallbackText: text));
    } else {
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

  @override
  void dispose() {
    _disposed = true;
    _progressTimer?.cancel();
    _progressTimer = null;
    unawaited(_clipPlayer.dispose());
    super.dispose();
  }
}
