/// Bella clip playback over MCI (viewer/spec.md 9.1).
///
/// The MCI device is a recording double and the clips are injected bytes, so
/// these cases open no audio device and play nothing aloud; the staged files
/// live under a throwaway temp directory the test removes afterwards.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';

import 'package:tasks_viewer/controllers/announcement_catalog.dart';
import 'package:tasks_viewer/controllers/announcement_controller.dart';
import 'package:tasks_viewer/platform/announcement_player.dart';

/// Records every MCI command and answers with scripted results.
class ScriptedMciBridge implements MciBridge {
  /// Commands matching this predicate fail with [failureCode].
  bool Function(String command)? failOn;

  int failureCode = 259;
  String failureText = 'The device is not ready.';

  /// Answer for `status <alias> mode`; null stands for "no answer".
  String? mode = 'playing';

  final List<String> commands = <String>[];
  int queries = 0;

  @override
  int send(String command) {
    commands.add(command);
    if (failOn?.call(command) ?? false) {
      return failureCode;
    }
    return 0;
  }

  @override
  String errorText(int code) => 'code $code: $failureText';

  @override
  String? query(String command) {
    queries += 1;
    return mode;
  }
}

/// One catalog clip as the controller would hand it to the player.
AnnouncementClip clipFor(String id) => AnnouncementClip(id: id, text: id);

late Directory _clipRoot;
late ScriptedMciBridge _bridge;
late List<String> _requestedAssets;

/// Builds a player over the shared temp root and a fresh scripted bridge.
WindowsBellaClipPlayer _buildPlayer({
  Uint8List? bytes,
  Object? loadFailure,
  Duration pollInterval = const Duration(milliseconds: 20),
}) {
  _bridge = ScriptedMciBridge();
  final player = WindowsBellaClipPlayer(
    loadAsset: (assetPath) async {
      _requestedAssets.add(assetPath);
      final failure = loadFailure;
      if (failure != null) {
        throw failure;
      }
      return bytes ??
          Uint8List.fromList(utf8.encode('clip bytes for $assetPath'));
    },
    bridge: _bridge,
    tempRoot: _clipRoot.path,
    pollInterval: pollInterval,
  );
  addTearDown(player.dispose);
  return player;
}

/// Path the player stages one clip at for this process.
String _stagedPath(String clipId) {
  final directory = _clipRoot.listSync().single as Directory;
  expect(
    directory.path,
    startsWith('${_clipRoot.path}${Platform.pathSeparator}clips-$pid-'),
  );
  return '${directory.path}${Platform.pathSeparator}$clipId.mp3';
}

/// Keep a handle to the exact play the controller started, including failures.
class _ObservedPlayer extends WindowsBellaClipPlayer {
  _ObservedPlayer(Future<Uint8List> Function(String) load)
    : super(loadAsset: load, bridge: _bridge, tempRoot: _clipRoot.path);

  late Future<void> latest;

  @override
  Future<void> play(AnnouncementClip clip, {required double volume}) =>
      latest = super.play(clip, volume: volume);
}

_ObservedPlayer _observedPlayer(Future<Uint8List> Function(String) load) {
  _bridge = ScriptedMciBridge();
  final player = _ObservedPlayer(load);
  addTearDown(player.dispose);
  return player;
}

/// Hold the real temporary file write at a known point in staging.
class _HeldFile implements File {
  late final File file;
  final started = Completer<void>();
  final release = Completer<void>();

  @override
  String get path => file.path;

  @override
  Future<File> writeAsBytes(
    List<int> bytes, {
    FileMode mode = FileMode.write,
    bool flush = false,
  }) async {
    started.complete();
    await release.future;
    return file.writeAsBytes(bytes, mode: mode, flush: flush);
  }

  @override
  Future<FileSystemEntity> delete({bool recursive = false}) =>
      file.delete(recursive: recursive);

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  setUp(() {
    _clipRoot = Directory.systemTemp.createTempSync('viewer-clips-test-');
    _requestedAssets = <String>[];
    addTearDown(() {
      if (_clipRoot.existsSync()) {
        _clipRoot.deleteSync(recursive: true);
      }
    });
  });

  group('interrupted announcements', () {
    const alias = WindowsBellaClipPlayer.alias;
    const catalog = AnnouncementCatalog(
      voice: 'Test',
      entries: [
        AnnouncementClip(id: 'saving', text: 'Saving'),
        AnnouncementClip(id: 'saved', text: 'Saved'),
      ],
    );
    final bytes = Uint8List.fromList([1, 2, 3]);

    AnnouncementController controller(_ObservedPlayer player) =>
        AnnouncementController(
          clipPlayer: player,
          catalog: catalog,
          progressDelay: Duration.zero,
        );

    for (final held in [true, false]) {
      for (final result in [
        'saved',
        'error',
        'off',
        'nvda',
        'finish',
        'dispose',
      ]) {
        test(
          '${held ? "held" : "playing"} progress stops on $result',
          () async {
            final started = Completer<void>();
            final progress = Completer<Uint8List>();
            final saved = Completer<Uint8List>();
            final player = _observedPlayer((path) {
              if (path.endsWith('saved.mp3')) return saved.future;
              started.complete();
              return progress.future;
            });
            final feedback = controller(player);
            if (result != 'dispose') addTearDown(feedback.dispose);
            final finish = feedback.announceProgress(
              'Saving',
              clipId: 'saving',
            );
            await started.future;
            final first = player.latest;
            expect(feedback.statusText, 'Saving');
            if (!held) {
              progress.complete(bytes);
              await first;
              expect(player.isPlaying, isTrue);
            }
            switch (result) {
              case 'saved':
                feedback.announceStatus('Saved', clipId: 'saved');
              case 'error':
                feedback.announceStatus('Save failed', dynamic: true);
              case 'off':
                feedback.setMode(AnnouncementMode.off);
                feedback.setMode(AnnouncementMode.bella);
              case 'nvda':
                feedback.setMode(AnnouncementMode.nvdaOnly);
                feedback.setMode(AnnouncementMode.bella);
              case 'finish':
                finish();
              case 'dispose':
                feedback.dispose();
            }
            if (!held) {
              expect(_bridge.commands.skip(3), ['stop $alias', 'close $alias']);
            } else {
              progress.complete(bytes);
              await first;
              expect(_bridge.commands, isEmpty);
              expect(_clipRoot.listSync(), isEmpty);
            }
            expect(player.isPlaying, isFalse);
            saved.complete(bytes);
            await player.latest;
            expect(player.isPlaying, result == 'saved');
            expect(feedback.statusText, switch (result) {
              'finish' => '',
              'saved' => 'Saved',
              'error' => 'Save failed',
              _ => 'Saving',
            });
            expect(feedback.audioWarnings, isEmpty);
            expect(feedback.liveRegionRevision, result == 'error' ? 1 : 0);
            expect(
              feedback.liveRegionText,
              result == 'error' ? 'Save failed' : null,
            );
            expect(
              _bridge.commands.where((command) => command == 'play $alias'),
              hasLength((held ? 0 : 1) + (result == 'saved' ? 1 : 0)),
            );
          },
        );
      }
    }

    test('a slower first asset cannot replace a newer clip', () async {
      final first = Completer<Uint8List>();
      final second = Completer<Uint8List>();
      final player = _observedPlayer(
        (path) => path.endsWith('saving.mp3') ? first.future : second.future,
      );
      final stale = player.play(clipFor('saving'), volume: 0.1);
      final current = player.play(clipFor('saved'), volume: 0.7);
      second.complete(bytes);
      await current;
      first.complete(bytes);
      await stale;
      expect(_bridge.commands, [
        'open "${_stagedPath('saved')}" type mpegvideo alias $alias',
        'setaudio $alias volume to 700',
        'play $alias',
      ]);
      expect(player.isPlaying, isTrue);
    });

    for (final dispose in [true, false]) {
      test(
        dispose ? 'disposal during a write leaves no file, alias or polling' : 'two requests for the same file share one write and only the latest plays',
        () async {
          final player = _observedPlayer((_) async => bytes);
          final write = _HeldFile();
          final outer = Zone.current;
          await IOOverrides.runZoned(
            () async {
              final playing = player.play(clipFor('saving'), volume: 1);
              await write.started.future;
              final next = dispose
                  ? player.dispose()
                  : player.play(clipFor('saving'), volume: 0.2);
              write.release.complete();
              await Future.wait([playing, next]);
            },
            createFile: (path) {
              expect(path, _stagedPath('saving'));
              write.file = outer.run(() => File(path));
              return write;
            },
          );
          if (dispose) {
            expect(_bridge.commands, isEmpty);
            expect(_bridge.queries, 0);
          } else {
            expect(_bridge.commands, [
              'open "${write.path}" type mpegvideo alias $alias',
              'setaudio $alias volume to 200',
              'play $alias',
            ]);
            await player.dispose();
          }
          expect(_clipRoot.listSync(), isEmpty);
          expect(player.isPlaying, isFalse);
        },
      );
    }

    test('an MCI play failure closes its alias and falls back once', () async {
      final player = _observedPlayer((_) async => bytes);
      _bridge.failOn = (command) => command == 'play $alias';
      final feedback = controller(player);
      addTearDown(feedback.dispose);
      feedback.announceStatus('Saved task 4', clipId: 'saved');
      await expectLater(
        player.latest,
        throwsA(isA<AnnouncementPlaybackError>()),
      );
      expect(_bridge.commands.skip(3), ['stop $alias', 'close $alias']);
      expect(player.isPlaying, isFalse);
      expect(feedback.liveRegionText, 'Saved task 4');
      expect(feedback.statusText, 'Saved task 4');
      expect(feedback.liveRegionRevision, 1);
      expect(feedback.audioWarnings.single, contains('code 259'));
    });
  });

  group('clip identity', () {
    test('clip ids resolve to the bundled asset paths', () {
      expect(
        WindowsBellaClipPlayer.assetPathFor('saving'),
        'assets/announcements/saving.mp3',
      );
      expect(WindowsBellaClipPlayer.alias, isNot(contains(' ')));
      expect(WindowsBellaClipPlayer.alias, isNot(contains(r'\')));
    });
  });

  group('play', () {
    test('stages the clip once and hands MCI open, volume and play', () async {
      final player = _buildPlayer();
      await player.play(clipFor('saving'), volume: 0.7);

      expect(_requestedAssets, <String>['assets/announcements/saving.mp3']);
      final staged = File(_stagedPath('saving'));
      expect(staged.existsSync(), isTrue);
      expect(staged.readAsBytesSync(), isNotEmpty);
      expect(player.isPlaying, isTrue);
      expect(_bridge.commands, <String>[
        'open "${staged.path}" type mpegvideo alias ${WindowsBellaClipPlayer.alias}',
        'setaudio ${WindowsBellaClipPlayer.alias} volume to 700',
        'play ${WindowsBellaClipPlayer.alias}',
      ]);
    });

    test(
      'never overlaps: the previous clip closes before the next opens',
      () async {
        final player = _buildPlayer();
        await player.play(clipFor('saving'), volume: 1);
        await player.play(clipFor('refreshed'), volume: 0.4);

        final alias = WindowsBellaClipPlayer.alias;
        expect(_bridge.commands, <String>[
          'open "${_stagedPath('saving')}" type mpegvideo alias $alias',
          'setaudio $alias volume to 1000',
          'play $alias',
          'stop $alias',
          'close $alias',
          'open "${_stagedPath('refreshed')}" type mpegvideo alias $alias',
          'setaudio $alias volume to 400',
          'play $alias',
        ]);
      },
    );

    test('a repeated clip reuses the staged file', () async {
      final player = _buildPlayer();
      await player.play(clipFor('saving'), volume: 1);
      await player.stop();
      await player.play(clipFor('saving'), volume: 1);

      expect(_requestedAssets, hasLength(1));
      expect(
        _bridge.commands.where((command) => command.startsWith('open ')),
        hasLength(2),
      );
    });

    test('volume maps onto the MCI 0..1000 range and is clamped', () async {
      final player = _buildPlayer();
      for (final (volume, level) in <(double, int)>[
        (0, 0),
        (0.55, 550),
        (1, 1000),
        (2, 1000),
        (-1, 0),
      ]) {
        await player.play(clipFor('saving'), volume: volume);
        expect(
          _bridge.commands.last,
          'play ${WindowsBellaClipPlayer.alias}',
          reason: 'every play still runs',
        );
        expect(
          _bridge.commands,
          contains('setaudio ${WindowsBellaClipPlayer.alias} volume to $level'),
          reason: 'volume $volume maps to $level',
        );
      }
    });

    test('a missing bundle asset is a typed error naming the clip', () async {
      final player = _buildPlayer(loadFailure: StateError('asset missing'));
      await expectLater(
        player.play(clipFor('saving'), volume: 1),
        throwsA(
          isA<AnnouncementPlaybackError>().having(
            (error) => error.message,
            'message',
            contains('"saving"'),
          ),
        ),
      );
      expect(player.isPlaying, isFalse);
      expect(_bridge.commands, isEmpty);
    });

    test('an empty bundle asset is refused before MCI is asked', () async {
      final player = _buildPlayer(bytes: Uint8List(0));
      await expectLater(
        player.play(clipFor('saving'), volume: 1),
        throwsA(isA<AnnouncementPlaybackError>()),
      );
      expect(_bridge.commands, isEmpty);
    });

    test('an MCI failure is a typed error naming the command', () async {
      final player = _buildPlayer();
      _bridge.failOn = (command) => command.startsWith('play ');
      await expectLater(
        player.play(clipFor('saving'), volume: 1),
        throwsA(
          isA<AnnouncementPlaybackError>().having(
            (error) => error.message,
            'message',
            contains('play ${WindowsBellaClipPlayer.alias}'),
          ),
        ),
      );
      // Failed playback must already be closed, even before a second stop.
      expect(player.isPlaying, isFalse);
      await player.stop();
      expect(
        _bridge.commands,
        containsAllInOrder(<String>[
          'stop ${WindowsBellaClipPlayer.alias}',
          'close ${WindowsBellaClipPlayer.alias}',
        ]),
      );
    });

    test('a path that cannot be quoted never reaches MCI', () async {
      final root = Directory.systemTemp.createTempSync('viewer-clips-quote-');
      addTearDown(() {
        if (root.existsSync()) {
          root.deleteSync(recursive: true);
        }
      });
      final bridge = ScriptedMciBridge();
      final player = WindowsBellaClipPlayer(
        loadAsset: (assetPath) async => Uint8List.fromList(<int>[1, 2, 3]),
        bridge: bridge,
        tempRoot: '${root.path}${Platform.pathSeparator}odd"quote',
        pollInterval: const Duration(milliseconds: 20),
      );
      addTearDown(player.dispose);

      await expectLater(
        player.play(clipFor('saving'), volume: 1),
        throwsA(isA<AnnouncementPlaybackError>()),
      );
      expect(
        bridge.commands.where((command) => command.startsWith('open ')),
        isEmpty,
      );
    });
  });

  group('stop and poll', () {
    test('stop closes the alias and stops polling', () async {
      final player = _buildPlayer();
      await player.play(clipFor('saving'), volume: 1);
      await player.stop();

      expect(player.isPlaying, isFalse);
      expect(
        _bridge.commands,
        containsAllInOrder(<String>[
          'stop ${WindowsBellaClipPlayer.alias}',
          'close ${WindowsBellaClipPlayer.alias}',
        ]),
      );
      final queries = _bridge.queries;
      await Future<void>.delayed(const Duration(milliseconds: 100));
      expect(_bridge.queries, queries);
    });

    test(
      'the poll closes the alias once MCI reports the clip stopped',
      () async {
        final player = _buildPlayer();
        await player.play(clipFor('saving'), volume: 1);
        _bridge.mode = 'stopped';

        await Future<void>.delayed(const Duration(milliseconds: 200));
        expect(_bridge.queries, greaterThan(0));
        expect(player.isPlaying, isFalse);
        expect(
          _bridge.commands,
          containsAllInOrder(<String>[
            'stop ${WindowsBellaClipPlayer.alias}',
            'close ${WindowsBellaClipPlayer.alias}',
          ]),
        );

        final queries = _bridge.queries;
        await Future<void>.delayed(const Duration(milliseconds: 100));
        expect(_bridge.queries, queries);
      },
    );

    test('stop is safe when no clip is open', () async {
      final player = _buildPlayer();
      await player.stop();
      expect(_bridge.commands, isEmpty);
      expect(player.isPlaying, isFalse);
    });
  });

  group('dispose', () {
    test('a reused process ID leaves earlier files alone', () async {
      final previous = File(
        '${_clipRoot.path}${Platform.pathSeparator}clips-$pid'
        '${Platform.pathSeparator}saving.mp3',
      );
      previous.parent.createSync();
      previous.writeAsStringSync('previous');
      final player = _buildPlayer();
      await player.play(clipFor('saving'), volume: 1);
      expect(player.isPlaying, isTrue);
      await player.dispose();
      expect(previous.existsSync(), isTrue);
      expect(previous.readAsStringSync(), 'previous');
      expect(_clipRoot.listSync().map((entry) => entry.path), [
        previous.parent.path,
      ]);
    });

    test('removes the staged clips and refuses further playback', () async {
      final player = _buildPlayer();
      await player.play(clipFor('saving'), volume: 1);
      final staged = File(_stagedPath('saving'));
      expect(staged.existsSync(), isTrue);

      await player.dispose();
      expect(staged.existsSync(), isFalse);
      expect(player.isPlaying, isFalse);
      final leftovers = _clipRoot
          .listSync(recursive: true)
          .whereType<File>()
          .where((file) => file.path.endsWith('.mp3'));
      expect(leftovers, isEmpty);

      // Repeating dispose is a no-op, and playback afterwards is refused.
      await player.dispose();
      await expectLater(
        player.play(clipFor('saving'), volume: 1),
        throwsA(isA<AnnouncementPlaybackError>()),
      );
    });
  });
}
