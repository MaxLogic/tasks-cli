/// Real three-pane workspace widgets: task rows, the cross-page jump, loading
/// feedback, focus retention and the reduced-layout rule.
///
/// Contract: viewer/spec.md sections 4.3, 5, 6 and 9 with viewer/design.md
/// sections 2, 5 and 6. Every launch injects the synthetic reader and a
/// temporary settings root, so no test can reach the real task store
/// (spec.md section 3).
library;

import 'dart:async';
import 'dart:ui' show Tristate;

import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:tasks_viewer/controllers/announcement_controller.dart';
import 'package:tasks_viewer/data/models.dart';
import 'package:tasks_viewer/ui/app_shell.dart';
import 'package:tasks_viewer/ui/tasks_pane.dart';

import '../support/viewer_test_support.dart';

/// Project UUID the default synthetic catalog uses.
const String firstProjectId = '00000000-0000-4000-8000-000000000001';

/// One page of synthetic tasks for [count] rows, ids `1..count`.
List<TaskItem> _taskRange(int count) => <TaskItem>[
  for (var id = 1; id <= count; id++) testTaskItem(id, title: 'Task $id'),
];

/// Pumps the real workspace with the first project selected and its tasks
/// loaded, so each test starts from the browser the user would see.
Future<RealViewerHarness> pumpTaskBrowser(
  WidgetTester tester, {
  FakeWorkspaceReads? reads,
  Size surface = const Size(1600, 900),
  double textScale = 1,
}) async {
  tester.platformDispatcher.textScaleFactorTestValue = textScale;
  addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
  final harness = await pumpRealViewer(tester, reads: reads, surface: surface);
  harness.model.selectProjectIndex(0);
  await tester.pumpAndSettle();
  return harness;
}

void main() {
  testWidgets('Tab reaches the task row actions with room for its focus ring', (
    tester,
  ) async {
    final harness = await pumpTaskBrowser(tester);
    final semantics = tester.ensureSemantics();
    harness.shell.handlesFor(ViewerRegion.tasks).list.focusRegion();
    await tester.pumpAndSettle();
    final actions = visualTooltip('Actions for T-001');
    final button = find.descendant(
      of: actions,
      matching: find.byType(IconButton),
    );
    var reached = false;
    for (var step = 0; step < 40; step++) {
      await tester.sendKeyEvent(LogicalKeyboardKey.tab);
      await tester.pumpAndSettle();
      if (tester.getSemantics(button).flagsCollection.isFocused ==
          Tristate.isTrue) {
        reached = true;
        break;
      }
    }
    expect(
      reached,
      isTrue,
      reason: 'Tab must reach the selected task row action',
    );
    final row = find.ancestor(of: actions, matching: find.byType(Row)).first;
    final material = find.descendant(
      of: button,
      matching: find.byType(Material),
    );
    expect(
      tester.getRect(row).right - tester.getRect(material).right,
      greaterThanOrEqualTo(6),
      reason: 'Separate the outer focus ring from the selection border',
    );
    semantics.dispose();
  });
  for (final entry in {
    'blocked': LogicalKeyboardKey.keyB,
    'cancelled': LogicalKeyboardKey.keyX,
  }.entries) {
    testWidgets(
      'task menu changes status to ${entry.key} with a versioned write',
      (tester) async {
        final writer = FakeTaskWriter()..nextStatus = entry.key;
        final harness = await pumpRealViewer(tester, update: writer);
        harness.model.selectProjectIndex(0);
        await tester.pumpAndSettle();
        await tester.tap(visualTooltip('Actions for T-002'));
        await tester.pumpAndSettle();
        await pressKey(tester, entry.value);
        await tester.pumpAndSettle();
        expect(harness.list(ViewerRegion.tasks).focusedRowIndex, 1);
        expect(harness.model.tasks!.selectedTaskId, 2);
        expect(writer.requests, hasLength(1));
        expect(writer.lastRequest.id, 2);
        expect(writer.lastRequest.expectVersion, 1);
        expect(writer.lastRequest.changes.status, entry.key);
        expect(writer.lastRequest.changes.title, isNull);
      },
    );
  }

  testWidgets('a keyed project shows KEY-N in rows, actions and copies', (
    tester,
  ) async {
    String? copied;
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (call) async {
        if (call.method == 'Clipboard.setData') {
          copied = (call.arguments as Map)['text'] as String?;
        }
        return null;
      },
    );
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        null,
      ),
    );
    final catalog = <ProjectItem>[
      ProjectItem(
        projectId: testProjectItem(1).projectId,
        projectKey: 'DAK',
        name: 'Project 1',
        roots: const <String>[r'C:\work\project-1'],
        availability: ProjectAvailability.available,
        error: null,
        sampledAtMs: 1700000000001,
        stats: testProjectItem(1).stats,
      ),
    ];
    final reads = fakeWorkspaceReads(
      projects: catalog,
      tasks: <String, List<TaskItem>>{
        catalog.single.projectId: <TaskItem>[
          testTaskItem(1, title: 'First task', displayId: 'DAK-001'),
          testTaskItem(2, title: 'Second task', displayId: 'DAK-002'),
        ],
      },
      details: <int, TaskDetail>{
        1: testTaskDetail(1, title: 'First task', projectKey: 'DAK'),
        2: testTaskDetail(2, title: 'Second task', projectKey: 'DAK'),
      },
    );
    await pumpTaskBrowser(tester, reads: reads);
    expect(find.text('Project 1 (DAK)'), findsWidgets);
    expect(visualTooltip('Actions for DAK-002'), findsOneWidget);
    expect(visualTooltip('Actions for T-002'), findsNothing);
    expect(find.bySemanticsLabel(RegExp(r'^DAK-001, ')), findsWidgets);
    await pressKey(tester, LogicalKeyboardKey.f2);
    await pressKey(tester, LogicalKeyboardKey.keyC);
    expect(copied, 'DAK-001 First task');
  });

  testWidgets('task row copies summary and exposes keyboard context actions', (
    tester,
  ) async {
    String? copied;
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (call) async {
        if (call.method == 'Clipboard.setData') {
          copied = (call.arguments as Map)['text'] as String?;
        }
        return null;
      },
    );
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        null,
      ),
    );
    await pumpTaskBrowser(tester);
    await pressKey(tester, LogicalKeyboardKey.f2);
    await pressControl(tester, LogicalKeyboardKey.keyC);
    expect(copied, 'T-001 First task');
    copied = null;
    await pressKey(tester, LogicalKeyboardKey.keyC);
    expect(copied, 'T-001 First task');
    await pressKey(tester, LogicalKeyboardKey.contextMenu);
    expect(find.text('Copy ID and name (C)'), findsOneWidget);
    expect(find.text('Copy content (V)'), findsOneWidget);
    expect(find.text('Block task (B)'), findsOneWidget);
    expect(find.text('Cancel task (X)'), findsOneWidget);
    await pressKey(tester, LogicalKeyboardKey.escape);
    await tester.tap(visualTooltip('Actions for T-002'));
    await tester.pumpAndSettle();
    await pressKey(tester, LogicalKeyboardKey.keyC);
    await tester.pumpAndSettle();
    expect(copied, 'T-002 Second task');
  });

  testWidgets(
    'task heading is contextual and All status toggles every status',
    (tester) async {
      final harness = await pumpTaskBrowser(tester);
      expect(find.text('Tasks'), findsNothing);
      expect(find.text('Tasks in Project 1'), findsOneWidget);
      expect(harness.model.tasks!.scope, TaskScope.open);
      expect(harness.model.tasks!.statuses, isEmpty);
      await tester.tap(find.byTooltip('Show filters (Alt+F)'));
      await tester.pumpAndSettle();

      final allRow = find
          .ancestor(of: find.text('All'), matching: find.byType(Row))
          .first;
      final allCheckbox = find.descendant(
        of: allRow,
        matching: find.byType(Checkbox),
      );
      await tester.tap(allCheckbox);
      await tester.pumpAndSettle();
      expect(harness.model.tasks!.scope, TaskScope.all);
      expect(harness.model.tasks!.statuses, containsAll(viewerTaskStatuses));

      await tester.tap(allCheckbox);
      await tester.pumpAndSettle();
      expect(harness.model.tasks!.scope, TaskScope.open);
      expect(harness.model.tasks!.statuses, isEmpty);
    },
  );

  testWidgets(
    'compact task filters leave search available and reveal shortcuts',
    (tester) async {
      final harness = await pumpTaskBrowser(tester);
      expect(find.byTooltip('Show filters (Alt+F)'), findsOneWidget);
      expect(find.text('Search tasks (Ctrl+F)'), findsOneWidget);
      expect(find.text('Scope (Alt+S)'), findsNothing);
      await pressKey(tester, LogicalKeyboardKey.f2);
      await pressAlt(tester, LogicalKeyboardKey.keyT);
      expect(find.text('Status (Alt+T)'), findsOneWidget);
      expect(harness.focusedDebugLabel, 'tasks status all');
      await tester.tap(find.text('Hide filters'));
      await tester.pumpAndSettle();
      expect(harness.focusedDebugLabel, 'tasks filters toggle');
      expect(find.text('Scope (Alt+S)'), findsNothing);
      expect(find.text('Search tasks (Ctrl+F)'), findsOneWidget);
      await pressAlt(tester, LogicalKeyboardKey.keyO);
      expect(
        find.descendant(
          of: find.byType(ViewerTasksPane),
          matching: find.text('Sort (Alt+O)'),
        ),
        findsOneWidget,
      );
      expect(harness.focusedDebugLabel, 'tasks sort');
    },
  );

  testWidgets('project row menu exposes compact actions and copies its path', (
    tester,
  ) async {
    final semantics = tester.ensureSemantics();
    String? copied;
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      (call) async {
        if (call.method == 'Clipboard.setData') {
          copied = (call.arguments as Map<Object?, Object?>)['text'] as String?;
        }
        return null;
      },
    );
    addTearDown(
      () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        SystemChannels.platform,
        null,
      ),
    );
    await pumpRealViewer(tester);
    expect(find.bySemanticsLabel('Actions for Project 1'), findsOneWidget);
    await tester.tap(visualTooltip('Actions for Project 1'));
    await tester.pumpAndSettle();
    expect(find.text('Open in Explorer (E)'), findsOneWidget);
    expect(find.text('Open in Alacritty (R)'), findsOneWidget);
    expect(find.text('Open in Terminal (T)'), findsOneWidget);
    expect(find.text('Copy path (F)'), findsOneWidget);
    expect(find.text('Archive (A)'), findsOneWidget);
    expect(find.text('Copy project ID (D)'), findsOneWidget);
    expect(find.text('Enrich clipboard (C)'), findsWidgets);

    await pressKey(tester, LogicalKeyboardKey.keyF);
    await tester.pumpAndSettle();
    expect(copied, testProjectItem(1).roots.first);
    copied = null;
    await pressKey(tester, LogicalKeyboardKey.f1);
    await pressKey(tester, LogicalKeyboardKey.keyD);
    expect(copied, firstProjectId);
    await pressKey(tester, LogicalKeyboardKey.contextMenu);
    expect(find.text('Archive (A)'), findsOneWidget);
    await pressKey(tester, LogicalKeyboardKey.escape);
    await tester.tap(find.text('Project 1').first, buttons: 2);
    await tester.pumpAndSettle();
    expect(find.text('Copy path (F)'), findsOneWidget);
    await pressKey(tester, LogicalKeyboardKey.escape);
    await pressKey(tester, LogicalKeyboardKey.f1);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
    await pressKey(tester, LogicalKeyboardKey.f10);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
    expect(find.text('Archive (A)'), findsOneWidget);
    copied = null;
    await pressKey(tester, LogicalKeyboardKey.arrowDown);
    await pressKey(tester, LogicalKeyboardKey.arrowDown);
    await pressKey(tester, LogicalKeyboardKey.arrowDown);
    await pressKey(tester, LogicalKeyboardKey.enter);
    expect(copied, testProjectItem(1).roots.first);
    semantics.dispose();
  });

  testWidgets('clicking a project row loads its tasks', (tester) async {
    final harness = await pumpRealViewer(
      tester,
      reads: fakeWorkspaceReads(
        tasks: {
          firstProjectId: [testTaskItem(7, title: 'Clicked project task')],
        },
      ),
      surface: const Size(1600, 900),
    );
    await tester.tap(find.text('Project 1').first);
    await tester.pumpAndSettle();
    expect(harness.model.tasks?.projectId, firstProjectId);
    expect(find.text('Clicked project task'), findsOneWidget);
  });

  group('task rows', () {
    testWidgets('a row speaks its identifying fields and its position', (
      WidgetTester tester,
    ) async {
      final semantics = tester.ensureSemantics();
      try {
        final harness = await pumpTaskBrowser(
          tester,
          reads: fakeWorkspaceReads(
            tasks: {
              firstProjectId: [
                testTaskItem(
                  7,
                  title: 'Repair the viewer',
                  status: 'blocked',
                  priority: 'P1',
                  labels: ['ui', 'a11y'],
                  waitingDependencyCount: 2,
                ),
              ],
            },
          ),
        );
        expect(harness.model.tasks!.totalCount, 1);

        final row = find.bySemanticsLabel(
          RegExp(r'^T-007, P1, Blocked, Repair the viewer'),
        );
        expect(row, findsOneWidget);
        expect(
          tester.getSemantics(row).label,
          'T-007, P1, Blocked, Repair the viewer. Labels ui, a11y. '
          'Waiting on 2 dependencies',
        );
        expect(tester.getSemantics(row).value, 'row 1 of 1');
      } finally {
        semantics.dispose();
      }
    });

    testWidgets('a task waiting only on a to-verify prerequisite says so', (
      WidgetTester tester,
    ) async {
      final semantics = tester.ensureSemantics();
      try {
        await pumpTaskBrowser(
          tester,
          reads: fakeWorkspaceReads(
            tasks: {
              firstProjectId: [
                testTaskItem(
                  12,
                  title: 'Build on the parser',
                  dependencyCount: 1,
                  waitingDependencyCount: 1,
                  verifyingDependencyCount: 1,
                ),
                testTaskItem(
                  13,
                  title: 'Mixed prerequisites',
                  dependencyCount: 3,
                  waitingDependencyCount: 3,
                  verifyingDependencyCount: 2,
                ),
              ],
            },
          ),
        );
        final row = find.bySemanticsLabel(
          RegExp(r'^T-012, P2, Todo, Build on the parser'),
        );
        expect(row, findsOneWidget);
        expect(
          tester.getSemantics(row).label,
          'T-012, P2, Todo, Build on the parser. 1 dependency to verify',
        );
        expect(find.text('1 dependency to verify'), findsOneWidget);
        expect(find.textContaining('Waiting on'), findsOneWidget);
        expect(
          find.text('Waiting on 1 dependency, 2 dependencies to verify'),
          findsOneWidget,
        );
      } finally {
        semantics.dispose();
      }
    });

    testWidgets('a to-verify row shows its status and the filter selects it', (
      WidgetTester tester,
    ) async {
      final semantics = tester.ensureSemantics();
      try {
        final harness = await pumpTaskBrowser(
          tester,
          reads: fakeWorkspaceReads(
            tasks: {
              firstProjectId: [
                testTaskItem(
                  9,
                  title: 'Await the batch gate',
                  status: 'to-verify',
                  priority: 'P2',
                ),
              ],
            },
          ),
        );
        expect(
          find.bySemanticsLabel(
            RegExp(r'^T-009, P2, To verify, Await the batch gate'),
          ),
          findsOneWidget,
        );

        await pressKey(tester, LogicalKeyboardKey.f2);
        await pressAlt(tester, LogicalKeyboardKey.keyT);
        final checkbox = find.byWidgetPredicate(
          (widget) =>
              widget is Checkbox &&
              widget.focusNode?.debugLabel == 'tasks status to-verify',
        );
        expect(checkbox, findsOneWidget);
        expect(
          find.descendant(
            of: find.ancestor(
              of: checkbox,
              matching: find.byType(MergeSemantics),
            ),
            matching: find.text('To verify'),
          ),
          findsOneWidget,
        );
        await tester.tap(checkbox);
        await tester.pumpAndSettle();
        expect(harness.reads.lastTaskRequest.statuses, <String>['to-verify']);
        expect(harness.reads.lastTaskRequest.scope, TaskScope.open);
      } finally {
        semantics.dispose();
      }
    });
  });

  group('keyboard path', () {
    testWidgets('F2 focuses the Task list and Enter opens Task details', (
      WidgetTester tester,
    ) async {
      final harness = await pumpTaskBrowser(tester);

      await pressKey(tester, LogicalKeyboardKey.f2);
      expect(harness.shell.activeRegion, ViewerRegion.tasks);
      expect(harness.focusedDebugLabel, 'list-row-0');
      expect(harness.list(ViewerRegion.tasks).selectedIndex, 0);

      await pressKey(tester, LogicalKeyboardKey.enter);
      expect(harness.reads.detailRequests, <int>[1]);
      expect(harness.model.detail!.taskId, 1);
      expect(find.text('body text'), findsOneWidget);
      expect(find.text('Dependencies'), findsOneWidget);
      expect(
        harness.list(ViewerRegion.tasks).focusedRowIndex,
        0,
        reason: 'opening a task does not move the Task list focus',
      );
    });

    testWidgets('F5 refresh keeps the Task list selection and focus', (
      WidgetTester tester,
    ) async {
      final harness = await pumpTaskBrowser(tester);
      await pressKey(tester, LogicalKeyboardKey.f2);
      await pressKey(tester, LogicalKeyboardKey.arrowDown);
      expect(harness.list(ViewerRegion.tasks).focusedRowIndex, 1);
      expect(harness.model.tasks!.selectedTaskId, 2);

      await pressKey(tester, LogicalKeyboardKey.f5);
      await tester.pumpAndSettle();

      final list = harness.list(ViewerRegion.tasks);
      expect(list.selectedIndex, 1);
      expect(list.focusedRowIndex, 1);
      expect(harness.model.tasks!.selectedTaskId, 2);
      expect(harness.shell.activeRegion, ViewerRegion.tasks);
    });
  });

  group('loading feedback', () {
    for (final delay in [0, 500]) {
      testWidgets('a quick task read keeps clipboard progress at $delay ms', (
        tester,
      ) async {
        final harness = await pumpTaskBrowser(tester);
        const message = 'Enriching the clipboard...';
        final finish = harness.announcements.announceProgress(message);
        await tester.pump(Duration(milliseconds: delay));
        await harness.model.openTaskIndex(1);
        await tester.pump(const Duration(milliseconds: 600));
        expect(harness.model.detail!.detail?.id, 2);
        expect(harness.statusText, message);
        expect(harness.liveText, message);
        finish();
        expect(harness.statusText, isEmpty);
      });
    }

    testWidgets('a task read under 500 ms keeps the live channel quiet', (
      WidgetTester tester,
    ) async {
      final harness = await pumpTaskBrowser(tester);
      await harness.model.openTaskIndex(0);
      await tester.pumpAndSettle();

      expect(harness.model.detail!.hasDetail, isTrue);
      expect(harness.liveText, isNull);
    });

    testWidgets('a slow task read announces loading after half a second', (
      WidgetTester tester,
    ) async {
      final reads = fakeWorkspaceReads(
        latency: const Duration(milliseconds: 800),
      );
      final harness = await pumpRealViewer(tester, reads: reads, settle: false);
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 800));
      harness.model.selectProjectIndex(0);
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 800));
      expect(harness.model.tasks!.totalCount, 3);

      unawaited(harness.model.openTaskIndex(0));
      await tester.pump(const Duration(milliseconds: 300));
      expect(
        harness.liveText,
        isNull,
        reason: 'a read that may still finish quickly stays silent',
      );
      await tester.pump(const Duration(milliseconds: 300));
      expect(harness.statusText, 'Loading task T-001');
      expect(harness.liveText, 'Loading task T-001');

      await tester.pump(const Duration(milliseconds: 300));
      expect(find.text('body text'), findsOneWidget);
      expect(harness.statusText, isEmpty);
      expect(harness.liveText, isNull);
    });

    testWidgets('a slow read never displaces a newer result', (tester) async {
      final harness = await pumpTaskBrowser(tester);
      harness.reads.latency = const Duration(milliseconds: 800);
      final read = harness.model.openTaskIndex(1);
      await tester.pump(const Duration(milliseconds: 300));
      harness.announcements.announceStatus('Newer result');
      final revision = harness.announcements.liveRegionRevision;
      await tester.pump(const Duration(milliseconds: 300));
      expect(harness.statusText, 'Newer result');
      await tester.pump(const Duration(milliseconds: 300));
      await read;
      expect(harness.statusText, 'Newer result');
      expect(harness.announcements.liveRegionRevision, revision);
    });

    testWidgets('a slow failed read leaves an actionable Status in Off', (
      tester,
    ) async {
      final harness = await pumpTaskBrowser(tester);
      harness.announcements.setMode(AnnouncementMode.off);
      harness.reads
        ..latency = const Duration(milliseconds: 800)
        ..detailFailure = const ViewerCliErrorFailure(
          code: 'locked',
          message: 'database is locked',
          exitCode: 4,
        );
      final read = harness.model.openTaskIndex(1);
      await tester.pump(const Duration(milliseconds: 550));
      expect(harness.statusText, 'Loading task T-002');
      await tester.pump(const Duration(milliseconds: 300));
      await read;
      expect(harness.statusText, contains('database is locked'));
      expect(harness.statusText, contains('T-002'));
      expect(harness.liveText, isNull);
      expect(find.text('Retry'), findsOneWidget);
    });

    testWidgets('End reaches the last row after its page loads', (
      WidgetTester tester,
    ) async {
      final semantics = tester.ensureSemantics();
      try {
        final reads = fakeWorkspaceReads(
          tasks: {firstProjectId: _taskRange(250)},
          latency: const Duration(milliseconds: 1500),
        );
        final harness = await pumpRealViewer(
          tester,
          reads: reads,
          settle: false,
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 1500));
        harness.model.selectProjectIndex(0);
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 1500));
        expect(harness.model.tasks!.totalCount, 250);

        final list = harness.list(ViewerRegion.tasks);
        list.focusRegion();
        await tester.pump();
        expect(list.focusedRowIndex, 0);

        // The last row is still a placeholder when End is pressed. The page that
        // owns it arrives while the focus request is in flight, so the loaded
        // row replaces the placeholder under a different item key.
        await tester.sendKeyEvent(LogicalKeyboardKey.end, platform: 'windows');
        await tester.pump(const Duration(milliseconds: 16));
        expect(
          list.selectedIndex,
          0,
          reason: 'confirmed selection stays until the target is ready',
        );
        expect(list.focusedRowIndex, 0);
        expect(list.pendingTargetIndex, 249);

        await tester.pump(const Duration(milliseconds: 2000));
        await tester.pumpAndSettle();

        expect(list.selectedIndex, 249);
        expect(
          list.focusedRowIndex,
          249,
          reason: 'an End jump lands on the row it had to load first',
        );
        final row = find.bySemanticsLabel(RegExp(r'^T-250,'));
        expect(row, findsOneWidget);
        expect(tester.getSemantics(row).value, 'row 250 of 250');

        // Home is the same contract in the other direction: the first filtered
        // row, with focus, from wherever the list happens to be.
        await tester.sendKeyEvent(LogicalKeyboardKey.home, platform: 'windows');
        await tester.pump(const Duration(milliseconds: 16));
        expect(
          list.selectedIndex,
          0,
          reason:
              'the cached Home target selects when its real row takes focus',
        );

        await tester.pump(const Duration(milliseconds: 2000));
        await tester.pumpAndSettle();

        expect(list.selectedIndex, 0);
        expect(list.focusedRowIndex, 0, reason: 'Home selects the first row');
        expect(
          tester.getSemantics(find.bySemanticsLabel(RegExp(r'^T-001,'))).value,
          'row 1 of 250',
        );
      } finally {
        semantics.dispose();
      }
    });
  });

  group('layout', () {
    testWidgets(
      'the reduced layout keeps hidden panes mounted but unspeaking',
      (WidgetTester tester) async {
        final semantics = tester.ensureSemantics();
        try {
          final harness = await pumpTaskBrowser(
            tester,
            surface: const Size(800, 600),
          );
          expect(harness.shell.layoutMode, ViewerLayoutMode.singlePane);
          expect(harness.shell.activeRegion, ViewerRegion.projects);
          expect(harness.model.tasks!.totalCount, 3);

          expect(
            find.bySemanticsLabel('Search projects (Ctrl+F)'),
            findsOneWidget,
          );
          expect(find.bySemanticsLabel('Search tasks (Ctrl+F)'), findsNothing);
          expect(
            find.text('Search tasks (Ctrl+F)', skipOffstage: false),
            findsOneWidget,
            reason: 'a hidden pane keeps its state without taking speech',
          );

          await pressKey(tester, LogicalKeyboardKey.f2);
          expect(harness.shell.activeRegion, ViewerRegion.tasks);
          expect(
            find.bySemanticsLabel('Search tasks (Ctrl+F)'),
            findsOneWidget,
          );
          expect(
            find.bySemanticsLabel('Search projects (Ctrl+F)'),
            findsNothing,
          );
          expect(harness.model.tasks!.totalCount, 3);
        } finally {
          semantics.dispose();
        }
      },
    );

    const cases = <String, (Size, double)>{
      '1600x900 at 100 percent text': (Size(1600, 900), 1),
      '800x600 at 100 percent text': (Size(800, 600), 1),
      '800x600 at 200 percent text': (Size(800, 600), 2),
      '1600x900 at 200 percent text': (Size(1600, 900), 2),
    };
    for (final entry in cases.entries) {
      final (size, scale) = entry.value;
      testWidgets('the workspace paints at ${entry.key} without overflow', (
        WidgetTester tester,
      ) async {
        final harness = await pumpTaskBrowser(
          tester,
          surface: size,
          textScale: scale,
        );
        await harness.model.openTaskIndex(0);
        await tester.pumpAndSettle();

        final errors = <String>[];
        for (var attempt = 0; attempt < 8; attempt++) {
          final failure = tester.takeException();
          if (failure == null) {
            break;
          }
          errors.add(failure.toString().replaceAll(RegExp(r'\s+'), ' ').trim());
        }
        expect(errors, isEmpty);
        expect(find.text('Tasks Viewer'), findsOneWidget);
        expect(find.text('Select a task to read its details.'), findsNothing);
      });
    }
  });
}
