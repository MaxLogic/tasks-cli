/// Offline playback of the bundled Bella announcement clips.
///
/// Contract: viewer/spec.md section 9.1. Runtime speech is local: the player
/// writes each bundled MP3 once per process into its own temporary directory
/// and drives the Win32 MCI device through `mciSendStringW`, so no network,
/// external player or API key is involved. Tests inject [MciBridge] and an
/// asset loader, so no test ever opens an audio device.
library;

import 'dart:async';
import 'dart:io';
import 'dart:typed_data';

import 'package:ffi/ffi.dart';
import 'package:flutter/services.dart' show rootBundle;
import 'package:win32/win32.dart';

import '../controllers/announcement_catalog.dart';
import '../controllers/announcement_controller.dart';

/// Raised when one clip cannot be played.
///
/// [AnnouncementController] catches it, keeps an audio warning and falls back
/// to the live announcement, so a broken clip never blocks an operation.
class AnnouncementPlaybackError implements Exception {
  AnnouncementPlaybackError(this.message);

  final String message;

  @override
  String toString() => 'AnnouncementPlaybackError: $message';
}

/// The narrow MCI surface the player uses; tests inject a recording double.
abstract interface class MciBridge {
  /// Sends one MCI command string and returns its result code (0 on success).
  int send(String command);

  /// Windows' text for a non-zero MCI result code.
  String errorText(int code);

  /// Text answer for a `status` command, or null when it cannot be read.
  String? query(String command);
}

/// [MciBridge] backed by `winmm`'s `mciSendStringW`.
class WinmmMciBridge implements MciBridge {
  WinmmMciBridge();

  static const int _statusChars = 128;
  static const int _errorChars = 512;

  @override
  int send(String command) =>
      using((arena) => mciSendString(arena.pcwstr(command), null, 0, null));

  @override
  String errorText(int code) {
    return using((arena) {
      final buffer = arena.pwstrBuffer(_errorChars);
      if (!mciGetErrorString(code, buffer, _errorChars)) {
        return 'MCI error $code';
      }
      return buffer.toDartString();
    });
  }

  @override
  String? query(String command) {
    return using((arena) {
      final buffer = arena.pwstrBuffer(_statusChars);
      final code = mciSendString(
        arena.pcwstr(command),
        buffer,
        _statusChars,
        null,
      );
      if (code != 0) {
        return null;
      }
      return buffer.toDartString();
    });
  }
}

/// Plays the bundled clips through one MCI alias.
///
/// Exactly one clip is open at a time: a new [play] stops and closes the
/// current clip first, which is what keeps two app clips from overlapping.
class WindowsBellaClipPlayer implements ClipPlayer {
  WindowsBellaClipPlayer({
    required Future<Uint8List> Function(String assetPath) loadAsset,
    required MciBridge bridge,
    required String tempRoot,
    Duration pollInterval = const Duration(milliseconds: 200),
    Duration maximumClipDuration = const Duration(seconds: 60),
  }) : _loadAsset = loadAsset, // ignore: prefer_initializing_formals
       _bridge = bridge, // ignore: prefer_initializing_formals
       _tempRoot = tempRoot, // ignore: prefer_initializing_formals
       _pollInterval = pollInterval, // ignore: prefer_initializing_formals
       // ignore: prefer_initializing_formals
       _maximumClipDuration = maximumClipDuration;

  /// Player bound to the bundled assets and the real MCI device.
  factory WindowsBellaClipPlayer.withBundleAssets({
    MciBridge? bridge,
    String? tempRoot,
  }) => WindowsBellaClipPlayer(
    loadAsset: loadBundledClip,
    bridge: bridge ?? WinmmMciBridge(),
    tempRoot: tempRoot ?? defaultClipTempRoot,
  );

  /// MCI alias; never contains a space or a backslash.
  static const String alias = 'tasksviewerannounce';

  /// Asset directory the catalog's clip ids are resolved against.
  static const String assetDirectory = 'assets/announcements';

  /// Directory the decoded clip files are staged in for this process.
  static String get defaultClipTempRoot =>
      '${Directory.systemTemp.path}${Platform.pathSeparator}'
      'MaxLogic-tasks-viewer';

  /// Asset path of one catalog clip.
  static String assetPathFor(String clipId) => '$assetDirectory/$clipId.mp3';

  /// Reads one bundled asset as bytes.
  static Future<Uint8List> loadBundledClip(String assetPath) async {
    final data = await rootBundle.load(assetPath);
    return data.buffer.asUint8List(data.offsetInBytes, data.lengthInBytes);
  }

  final Future<Uint8List> Function(String assetPath) _loadAsset;
  final MciBridge _bridge;
  final String _tempRoot;
  final Duration _pollInterval;
  final Duration _maximumClipDuration;

  // Share an in-flight write to the same file. Unresolved asset loads
  // own no resources and must never hold up a new clip or shutdown.
  final Map<String, Future<File>> _files = {};
  Future<Directory>? _directory;
  Timer? _poll;
  Timer? _cutoff;
  bool _open = false;
  int _request = 0;
  Future<void>? _closing;

  /// True while a clip is open on the MCI device.
  bool get isPlaying => _open;

  @override
  Future<void> play(AnnouncementClip clip, {required double volume}) async {
    if (_closing != null) {
      throw AnnouncementPlaybackError(
        'The announcement player was already disposed.',
      );
    }
    final request = ++_request;
    _closeDevice();
    final file = await _clipFile(clip, request);
    if (file == null || request != _request) return;
    final path = file.path;
    if (path.contains('"')) {
      throw AnnouncementPlaybackError(
        'The clip path "$path" cannot be quoted for MCI.',
      );
    }
    // No yield between the ownership check and starting the device.
    _expect('open "$path" type mpegvideo alias $alias');
    _open = true;
    try {
      // Volume is best effort. A device without volume control can play.
      _bridge.send('setaudio $alias volume to ${_volumeLevel(volume)}');
      _expect('play $alias');
    } on Object {
      _closeDevice();
      rethrow;
    }
    _poll = Timer.periodic(_pollInterval, (_) => _pollFinished());
    _cutoff = Timer(_maximumClipDuration, () => unawaited(stop()));
  }

  @override
  Future<void> stop() async {
    _request++;
    _closeDevice();
  }

  void _closeDevice() {
    _cancelTimers();
    if (!_open) {
      return;
    }
    _open = false;
    // A stop/close failure only means the device is already idle.
    _bridge.send('stop $alias');
    _bridge.send('close $alias');
  }

  @override
  Future<void> dispose() => _closing ??= _dispose();

  Future<void> _dispose() async {
    await stop();
    for (final staged in _files.values.toList()) {
      try {
        await _remove(await staged);
      } on AnnouncementPlaybackError {
        // The staging error and partial write are handled by _stage.
      }
    }
    _files.clear();
    final directory = _directory;
    if (directory != null) await _remove(await directory);
  }

  Future<void> _remove(FileSystemEntity entry) async {
    try {
      await entry.delete();
    } on FileSystemException catch (error) {
      if (await entry.exists()) {
        stderr.writeln('Could not remove a staged announcement: $error');
      }
    }
  }

  /// MCI volume levels run 0..1000 for 0..100%.
  static int _volumeLevel(double volume) =>
      (volume.clamp(0.0, 1.0) * 1000).round();

  void _pollFinished() {
    final mode = _bridge.query('status $alias mode');
    if (mode == null) {
      return;
    }
    final normalized = mode.trim().toLowerCase();
    if (normalized == 'stopped' || normalized == 'not ready') {
      unawaited(stop());
    }
  }

  void _cancelTimers() {
    _poll?.cancel();
    _poll = null;
    _cutoff?.cancel();
    _cutoff = null;
  }

  void _expect(String command) {
    final code = _bridge.send(command);
    if (code != 0) {
      throw AnnouncementPlaybackError(
        '"$command" failed: ${_bridge.errorText(code)}',
      );
    }
  }

  /// Writes the clip once and reuses it for later plays of the same clip.
  Future<File?> _clipFile(AnnouncementClip clip, int request) async {
    final cached = _files[clip.id];
    if (cached != null) {
      return cached;
    }
    final Uint8List bytes;
    try {
      bytes = await _loadAsset(assetPathFor(clip.id));
    } on Object catch (error) {
      if (request != _request) return null;
      throw AnnouncementPlaybackError(
        'The bundled clip "${clip.id}" could not be read: $error',
      );
    }
    if (request != _request) return null;
    if (bytes.isEmpty) {
      throw AnnouncementPlaybackError(
        'The bundled clip "${clip.id}" is empty.',
      );
    }
    final staged = _files[clip.id] = _stage(clip, bytes);
    try {
      return await staged;
    } on AnnouncementPlaybackError {
      _files.remove(clip.id);
      rethrow;
    }
  }

  // Process IDs are reused. Only clean up files in our own new directory.
  Future<Directory> _createDirectory() async {
    try {
      final root = await Directory(_tempRoot).create(recursive: true);
      return await root.createTemp('clips-$pid-');
    } on FileSystemException catch (error) {
      _directory = null;
      throw AnnouncementPlaybackError('Cannot create a clip directory: $error');
    }
  }

  Future<File> _stage(AnnouncementClip clip, Uint8List bytes) async {
    final directory = await (_directory ??= _createDirectory());
    final file = File(
      '${directory.path}${Platform.pathSeparator}'
      '${clip.id}.mp3',
    );
    try {
      await file.writeAsBytes(bytes, flush: true);
    } on FileSystemException catch (error) {
      await _remove(file);
      throw AnnouncementPlaybackError(
        'The clip "${clip.id}" could not be staged at ${file.path}: '
        '${error.message}',
      );
    }
    return file;
  }
}
