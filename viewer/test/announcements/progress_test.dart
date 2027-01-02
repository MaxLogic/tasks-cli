import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:tasks_viewer/controllers/announcement_catalog.dart';
import 'package:tasks_viewer/controllers/announcement_controller.dart';
import 'package:tasks_viewer/ui/status_bar.dart';

import '../support/viewer_test_support.dart';

class _HeldClip extends RecordingClipPlayer {
  final pending = Completer<void>();

  @override
  Future<void> play(AnnouncementClip clip, {required double volume}) =>
      pending.future;
}

void main() {
  for (final mode in [AnnouncementMode.off, AnnouncementMode.nvdaOnly]) {
    testWidgets('a pending delay cannot revive Bella after $mode', (
      tester,
    ) async {
      final player = RecordingClipPlayer();
      final feedback = AnnouncementController(
        clipPlayer: player,
        catalog: const AnnouncementCatalog(
          voice: 'Test',
          entries: [AnnouncementClip(id: 'saving', text: 'Saving')],
        ),
      );
      addTearDown(feedback.dispose);
      final finish = feedback.announceProgress('Saving', clipId: 'saving');
      feedback.setMode(mode);
      feedback.setMode(AnnouncementMode.bella);
      await tester.pump(const Duration(milliseconds: 510));
      expect(feedback.statusText, 'Saving');
      expect(player.playbacks, isEmpty);
      expect(feedback.liveRegionText, isNull);
      finish();
      expect(feedback.statusText, isEmpty);
      feedback.announceStatus('Current', clipId: 'saving');
      expect(player.playbacks, hasLength(1));
    });
  }

  testWidgets('a quick task read preserves the current clip fallback', (
    tester,
  ) async {
    final player = _HeldClip();
    final feedback = AnnouncementController(
      clipPlayer: player,
      catalog: const AnnouncementCatalog(
        voice: 'Test',
        entries: [AnnouncementClip(id: 'saved', text: 'Saved')],
      ),
    );
    addTearDown(feedback.dispose);
    feedback.announceStatus('Saved', clipId: 'saved');
    final finish = feedback.announceProgress(
      'Loading task T-001',
      clipId: 'loading',
    );
    finish();
    player.pending.completeError(StateError('No audio device'));
    await tester.pump();
    expect(feedback.statusText, 'Saved');
    expect(feedback.liveRegionText, 'Saved');
    expect(feedback.liveRegionRevision, 1);
  });

  testWidgets(
    'a quick detail read retires row progress but not a newer result',
    (tester) async {
      final feedback = AnnouncementController(
        clipPlayer: RecordingClipPlayer(),
        mode: AnnouncementMode.nvdaOnly,
      );
      addTearDown(feedback.dispose);
      final row = feedback.announceProgress(
        'Loading row 42',
        clipId: 'loading',
        immediate: true,
      );
      final detail = feedback.announceProgress(
        'Loading task T-042',
        clipId: 'loading',
      );
      row();
      detail();
      await tester.pump(const Duration(milliseconds: 600));
      expect(feedback.statusText, isEmpty);
      expect(feedback.liveRegionText, isNull);
      expect(feedback.liveRegionRevision, 1);

      final slower = feedback.announceProgress(
        'Loading task T-043',
        clipId: 'loading',
      );
      await tester.pump(const Duration(milliseconds: 500));
      expect(feedback.liveRegionText, 'Loading task T-043');
      feedback.announceStatus('Check pending change');
      slower(error: 'Earlier read failed');
      expect(feedback.statusText, 'Check pending change');
      expect(feedback.liveRegionRevision, 3);

      feedback.setMode(AnnouncementMode.off);
      feedback.announceProgress(
        'Loading row 44',
        clipId: 'loading',
        immediate: true,
      );
      expect(feedback.statusText, 'Loading row 44');
      final quiet = feedback.announceProgress(
        'Loading task T-044',
        clipId: 'loading',
      );
      quiet();
      expect(feedback.statusText, isEmpty);
      expect(feedback.liveRegionRevision, 3);
    },
  );

  for (final next in ['complete', 'off', 'nvda', 'current']) {
    testWidgets('a late progress clip failure respects $next feedback', (
      tester,
    ) async {
      final player = _HeldClip();
      final feedback = AnnouncementController(
        clipPlayer: player,
        catalog: const AnnouncementCatalog(
          voice: 'Test',
          entries: [AnnouncementClip(id: 'saving', text: 'Saving')],
        ),
      );
      addTearDown(feedback.dispose);
      feedback.announceProgress('Saving', clipId: 'saving');
      await tester.pump(const Duration(milliseconds: 500));
      if (next == 'complete') feedback.announceStatus('Saved');
      if (next == 'off') feedback.setMode(AnnouncementMode.off);
      if (next == 'nvda') feedback.setMode(AnnouncementMode.nvdaOnly);
      final before = feedback.liveRegionRevision;
      player.pending.completeError(StateError('No audio device'));
      await tester.pump();
      expect(feedback.audioWarnings, hasLength(1));
      if (next == 'current') {
        expect(feedback.liveRegionText, 'Saving');
        expect(feedback.liveRegionIsProgress, isTrue);
      } else {
        expect(feedback.liveRegionRevision, before);
        expect(feedback.liveRegionText, next == 'complete' ? 'Saved' : null);
      }
    });
  }

  testWidgets(
    'Windows progress is coalesced, quiet in Off and never replayed as a result',
    (tester) async {
      const channel = MethodChannel('tasks_viewer/announcements');
      final messenger = tester.binding.defaultBinaryMessenger;
      final sent = <(String, Object?)>[];
      messenger.setMockMethodCallHandler(channel, (call) async {
        sent.add((call.method, call.arguments));
        throw PlatformException(code: 'progress_unavailable');
      });
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
      final feedback = AnnouncementController(
        clipPlayer: RecordingClipPlayer(),
        mode: AnnouncementMode.nvdaOnly,
      );
      addTearDown(feedback.dispose);
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: MediaQuery(
              data: const MediaQueryData(supportsAnnounce: true),
              child: StatusBar(controller: feedback),
            ),
          ),
        ),
      );
      feedback.announceProgress('Too short');
      await tester.pump(const Duration(milliseconds: 499));
      expect(sent, isEmpty);
      feedback.announceStatus('Saved');
      await tester.pump(const Duration(milliseconds: 500));
      expect(sent, isEmpty);
      expect(tester.takeAnnouncements().single.message, 'Saved');

      feedback.announceProgress('Superseded');
      feedback.announceProgress('Saving Łódź…');
      await tester.pump(const Duration(milliseconds: 500));
      expect(sent, [('progress', 'Saving Łódź…')]);
      expect(find.text('Saving Łódź…'), findsOneWidget);
      expect(tester.takeAnnouncements(), isEmpty);
      expect(tester.takeException(), isNull);
      feedback.announceStatus('Saved');
      await tester.pump();
      expect(tester.takeAnnouncements().single.message, 'Saved');

      feedback.announceProgress('Delayed');
      feedback.setMode(AnnouncementMode.off);
      await tester.pump(const Duration(milliseconds: 500));
      expect(feedback.liveRegionText, isNull);
      feedback.announceProgress('Detaching...', immediate: true);
      await tester.pump();
      expect(find.text('Detaching...'), findsOneWidget);
      feedback.announceStatus('Detached');
      await tester.pump();
      expect(find.text('Detached'), findsOneWidget);
      expect(sent, [('progress', 'Saving Łódź…')]);
      expect(tester.takeAnnouncements(), isEmpty);
    },
    variant: TargetPlatformVariant.only(TargetPlatform.windows),
  );
}
