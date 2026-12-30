import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:tasks_viewer/data/editor_models.dart';
import 'package:tasks_viewer/data/models.dart';
import 'package:tasks_viewer/data/settings_draft.dart';
import 'package:tasks_viewer/data/settings_store.dart';
import 'package:tasks_viewer/ui/app_shell.dart';
import 'package:tasks_viewer/ui/editor_dialogs.dart';
import 'package:tasks_viewer/ui/report_dialog.dart';

import '../support/model_store.dart';
import '../support/viewer_test_support.dart';

class _Reports implements ReportReader {
  String destination = 'two';
  int taskId = 1;
  final reads = <(int, int)>[];
  final cancelled = <String>[];
  ReportRow? opened;
  ViewerFailure? failure;
  Completer<ReportPage>? pending;

  @override
  void cancelScope(String key) => cancelled.add(key);

  @override
  Future<ReportPage> fetchReport({
    int changesOffset = 0,
    int decisionsOffset = 0,
  }) async {
    reads.add((changesOffset, decisionsOffset));
    if (failure case final ViewerFailure error) throw error;
    if (pending case final Completer<ReportPage> wait) return wait.future;
    return ReportPage(
      changes: [
        (
          projectId: 'one',
          projectName: 'First',
          id: 1,
          displayId: 'ONE-001',
          title: 'Recent $changesOffset',
          change: (
            eventId: 7,
            version: 3,
            changedMs: 1700000000000,
            operation: 'update',
          ),
          status: null,
        ),
      ],
      decisions: [
        (
          projectId: destination,
          projectName: 'Second',
          id: taskId,
          displayId: 'TWO-001',
          title: 'Older decision $decisionsOffset',
          change: null,
          status: 'blocked',
        ),
      ],
      changesMore: changesOffset == 0,
      decisionsMore: decisionsOffset == 0,
    );
  }

  @override
  Future<TaskDetail> fetchReportTask(ReportRow row) async {
    opened = row;
    return testTaskDetail(
      row.id,
      projectKey: 'TWO',
      body: 'Current description',
    );
  }
}

class _VisitStore extends ModelStore {
  _VisitStore({super.supportsSelectionLookup = true})
    : super(count: 12, delay: Duration.zero);
  Completer<void>? hold;

  @override
  List<ProjectItem> orderedProjects(ProjectQuery q) => super
      .orderedProjects(q)
      .where(
        (p) => q.state == ProjectStateFilter.archived || p.archivedAtMs == null,
      )
      .toList();

  @override
  Future<TaskDetail> fetchTaskDetail(String projectId, int taskId) async {
    if (hold case final pending?) await pending.future;
    return super.fetchTaskDetail(projectId, taskId);
  }
}

Future<({RealViewerHarness h, _VisitStore store, _Reports reports})> _workspace(
  WidgetTester tester, {
  bool lookup = true,
  bool recovery = false,
  Size surface = const Size(1600, 900),
}) async {
  final store = _VisitStore(supportsSelectionLookup: lookup);
  addTearDown(store.close);
  final reports = _Reports()
    ..destination = store.projects.last.projectId
    ..taskId = 2;
  store.mutate(reports.destination, 2, title: 'Other project', status: 'done');
  final drafts = MemoryDraftSink();
  if (recovery) {
    final task = store.records[reports.destination]![reports.taskId]!;
    final fields = TaskEditFields.fromDetail(task);
    final draft = ViewerRecoveryDraft(
      dataRoot: viewerTestEnvironment().dataRoot!,
      projectId: reports.destination,
      taskId: 'T-002',
      baseVersion: task.version,
      baseFields: fields.toJson(),
      draftFields: fields.copyWith(title: 'Pending work').toJson(),
      updatedMs: task.updatedMs,
    );
    drafts.drafts[draft.draftId] = draft;
  }
  final h = await pumpRealViewer(
    tester,
    surface: surface,
    reads: store,
    report: reports,
    update: store.writer,
    drafts: drafts,
    settings: const ViewerSettingsDraft(
      projectSort: ProjectSort.name,
      projectDirection: SortDirection.ascending,
    ),
  );
  final projects = h.model.projectList;
  projects.setQuery('Project 001');
  unawaited(projects.submitQuery());
  await tester.pumpAndSettle();
  h.model.selectProjectIndex(0);
  await tester.pumpAndSettle();
  final tasks = h.model.tasks!;
  tasks.setSort(TaskSort.id);
  tasks.setQuery('needle');
  unawaited(tasks.submitQuery());
  await tester.pumpAndSettle();
  await pressKey(tester, LogicalKeyboardKey.f2);
  await tester.pump(const Duration(milliseconds: 300));
  await tester.pumpAndSettle();
  expect(h.model.selectedProjectId, store.projects.first.projectId);
  expect(h.model.tasks!.selectedTaskId, 2);
  expect(h.model.detail!.detail?.id, 2);
  expect(h.list(ViewerRegion.tasks).focusedRowIndex, 0);
  return (h: h, store: store, reports: reports);
}

Future<void> _openDecision(WidgetTester tester) async {
  await pressControl(tester, LogicalKeyboardKey.keyR);
  await pressAlt(tester, LogicalKeyboardKey.keyD);
  await pressAlt(tester, LogicalKeyboardKey.keyO);
}

void main() {
  for (final change in ['saved', 'task closed', 'project completed']) {
    testWidgets('Return retains an origin outside its filters: $change', (
      tester,
    ) async {
      final (:h, :store, :reports) = await _workspace(tester);
      final original = store.projects.first.projectId;
      final project = change == 'project completed';
      if (change == 'saved') {
        await pressKey(tester, LogicalKeyboardKey.f4);
        h.model.editor.setField(EditorField.status, 'done');
        await pressControl(tester, LogicalKeyboardKey.keyS);
        expect(h.model.tasks!.retainedText, startsWith('Saved task'));
        await pressKey(tester, LogicalKeyboardKey.f2);
      } else if (project) {
        await pressKey(tester, LogicalKeyboardKey.f1);
      }
      await _openDecision(tester);
      expect(h.model.selectedProjectId, reports.destination);
      if (project) {
        for (final id in store.records[original]!.keys.toList()) {
          store.mutate(original, id, status: 'done');
        }
      } else if (change != 'saved') {
        store.mutate(original, 2, status: 'done');
      }
      await pressControl(tester, LogicalKeyboardKey.keyR);
      await pressAlt(tester, LogicalKeyboardKey.keyB);
      expect(h.model.selectedProjectId, original);
      expect(h.model.selectedProjectName, 'Project 001');
      expect(h.model.projectList.query, 'Project 001');
      expect(h.model.projectList.stateFilter, ProjectStateFilter.hasOpen);
      expect(h.model.tasks!.scope, TaskScope.open);
      expect(h.model.tasks!.query, 'needle');
      expect(h.model.tasks!.selectedTaskId, 2);
      expect(h.model.tasks!.selectedIndex, isNull);
      expect(
        h.model.tasks!.selectedItem?.version,
        h.model.detail!.detail?.version,
      );
      expect(h.model.detail!.detail?.id, 2);
      expect(h.model.detail!.detail?.status, 'done');
      if (project) {
        expect(h.model.projectList.selectedIndex, isNull);
        expect(h.model.projectList.retainedText, contains('Project 001'));
      }
      final list = h.list(project ? ViewerRegion.projects : ViewerRegion.tasks);
      expect(list.hasListFocus, isTrue);
      expect(list.focusedRowIndex, isNull);
      expect(h.liveText, contains('no longer matches'));
      if (change == 'saved') {
        expect(h.model.tasks!.retainedText, startsWith('Saved task'));
      }
    });
  }
  for (final chained in [false, true]) {
    testWidgets(
      'temporary visits preserve project filters, chained: $chained',
      (tester) async {
        final (:h, :store, :reports) = await _workspace(tester);
        final projects = h.model.projectList;
        projects.setQuery('');
        unawaited(projects.submitQuery());
        await tester.pumpAndSettle();
        h.model.selectProjectIndex(1);
        await tester.pumpAndSettle();
        h.model.tasks!.setSort(TaskSort.title);
        h.model.tasks!.setQuery('hay');
        unawaited(h.model.tasks!.submitQuery());
        await tester.pumpAndSettle();
        h.model.selectProjectIndex(0);
        await tester.pumpAndSettle();
        expect(h.model.savedTaskStateFor(reports.destination)!.query, 'hay');
        await _openDecision(tester);
        expect(h.model.tasks!.query, '');
        expect(h.model.selectedProjectId, reports.destination);
        final visited = reports.destination;
        if (chained) {
          final third = testProjectItem(3, name: 'Project 003');
          store.projects.add(third);
          store.records[third.projectId] = {2: testTaskDetail(2)};
          reports.destination = third.projectId;
          await _openDecision(tester);
          expect(h.model.selectedProjectId, third.projectId);
        }
        await pressControl(tester, LogicalKeyboardKey.keyR);
        await pressAlt(tester, LogicalKeyboardKey.keyB);
        if (chained) {
          expect(h.model.selectedProjectId, visited);
          expect(h.model.tasks!.scope, TaskScope.all);
          h.model.selectProjectIndex(0);
          await tester.pumpAndSettle();
        }
        expect(h.model.selectedProjectId, store.projects.first.projectId);
        h.model.selectProjectIndex(1);
        await tester.pumpAndSettle();
        expect(h.model.selectedProjectId, visited);
        expect(h.model.tasks!.query, 'hay');
        expect(h.model.tasks!.sort, TaskSort.title);
      },
    );
  }
  testWidgets('Return does not substitute another task for a missing ID', (
    tester,
  ) async {
    final (:h, :store, :reports) = await _workspace(tester);
    await _openDecision(tester);
    store.records[store.projects.first.projectId]!.remove(2);
    await pressControl(tester, LogicalKeyboardKey.keyR);
    await pressAlt(tester, LogicalKeyboardKey.keyB);
    expect(find.textContaining('unavailable'), findsWidgets);
    expect(h.model.selectedProjectId, reports.destination);
    expect(h.model.canReturnFromReport, isTrue);
  });
  testWidgets('a saved draft is offered after closing the report', (
    tester,
  ) async {
    final (:h, :store, :reports) = await _workspace(tester, recovery: true);
    await _openDecision(tester);
    expect(h.model.selectedProjectId, reports.destination);
    expect(find.text('Restore draft'), findsOneWidget);
    expect(find.byType(ReportDialog), findsNothing);
    await pressAlt(tester, LogicalKeyboardKey.keyR);
    expect(h.model.editor.draft?.title, 'Pending work');
    expect(store.writer.requests, isEmpty);
    expect(h.handles(ViewerRegion.details).regionFocus.hasFocus, isTrue);
  });
  testWidgets('saving before opening commits once to the original project', (
    tester,
  ) async {
    final (:h, :store, :reports) = await _workspace(tester);
    await pressKey(tester, LogicalKeyboardKey.f4);
    await tester.enterText(textFieldWithLabel('Title (Alt+T)'), 'Saved first');
    await _openDecision(tester);
    await pressAlt(tester, LogicalKeyboardKey.keyS);
    expect(store.writer.projectIds, [store.projects.first.projectId]);
    expect(
      store.records[store.projects.first.projectId]![2]!.title,
      'Saved first',
    );
    expect(h.model.selectedProjectId, reports.destination);
    expect(h.model.detail!.detail!.title, 'Other project');
  });
  testWidgets('a failed catalog row cannot open even with a readable task', (
    tester,
  ) async {
    final (:h, :store, reports: _) = await _workspace(tester);
    store.projects[1] = testProjectItem(2, unavailable: true);
    await _openDecision(tester);
    expect(find.textContaining('unavailable'), findsWidgets);
    expect(h.model.selectedProjectId, store.projects.first.projectId);
    expect(find.byType(ReportDialog), findsOneWidget);
  });
  testWidgets('opens an archived project and returns focus to Projects', (
    tester,
  ) async {
    final (:h, :store, :reports) = await _workspace(tester);
    store.projects[1] = testProjectItem(2, archivedAtMs: 42);
    await pressKey(tester, LogicalKeyboardKey.f1);
    await _openDecision(tester);
    expect(h.model.selectedProjectId, reports.destination);
    expect(h.model.projectList.stateFilter, ProjectStateFilter.archived);
    expect(
      h.list(ViewerRegion.tasks).focusedRowIndex,
      h.model.tasks!.selectedIndex,
    );
    await pressControl(tester, LogicalKeyboardKey.keyR);
    await pressAlt(tester, LogicalKeyboardKey.keyB);
    expect(h.model.selectedProjectId, store.projects.first.projectId);
    expect(h.list(ViewerRegion.projects).focusedRowIndex, 0);
    expect(h.model.tasks!.selectedTaskId, 2);
  });
  testWidgets(
    'Escape discards a late destination without cancelling current reads',
    (tester) async {
      final (:h, :store, reports: _) = await _workspace(tester);
      final old = h.model.tasks;
      store.hold = Completer<void>();
      await _openDecision(tester);
      expect(find.text('Opening task…'), findsOneWidget);
      await pressKey(tester, LogicalKeyboardKey.escape);
      store.cancelledScopes.clear();
      store.hold!.complete();
      await tester.pumpAndSettle();
      expect(h.model.tasks, same(old));
      expect(h.model.detail!.detail?.id, 2);
      expect(store.cancelledScopes, isEmpty);
      expect(h.list(ViewerRegion.tasks).focusedRowIndex, 0);
    },
  );
  testWidgets('a newer task blocks a mismatched detail until a fresh request', (
    tester,
  ) async {
    final (:h, :store, :reports) = await _workspace(tester);
    final old = h.model.tasks;
    store.hold = Completer<void>();
    await _openDecision(tester);
    store.mutate(reports.destination, 2, title: 'Later');
    store.hold!.complete();
    await tester.pumpAndSettle();
    expect(find.textContaining('changed while opening'), findsOneWidget);
    expect(h.model.tasks, same(old));
    await pressAlt(tester, LogicalKeyboardKey.keyO);
    expect(h.model.detail!.detail!.title, 'Later');
    expect(h.model.editor.base!.title, 'Later');
    expect(
      h.model.tasks!.selectedItem?.version,
      h.model.detail!.detail!.version,
    );
  });
  testWidgets(
    'return survives a failed lookup and restores filter focus in a narrow window',
    (tester) async {
      final (:h, :store, :reports) = await _workspace(
        tester,
        surface: const Size(770, 720),
      );
      await pressControl(tester, LogicalKeyboardKey.keyF);
      expect(h.handles(ViewerRegion.tasks).filterFocus.hasFocus, isTrue);
      await _openDecision(tester);
      expect(h.model.selectedProjectId, reports.destination);
      expect(
        h.list(ViewerRegion.tasks).focusedRowIndex,
        h.model.tasks!.selectedIndex,
      );
      await pressControl(tester, LogicalKeyboardKey.keyR);
      store.failure = (_) => const ViewerTimeoutFailure(Duration(seconds: 1));
      await pressAlt(tester, LogicalKeyboardKey.keyB);
      expect(find.textContaining('Could not open this location'), findsWidgets);
      expect(h.model.selectedProjectId, reports.destination);
      store.failure = null;
      await pressAlt(tester, LogicalKeyboardKey.keyB);
      expect(h.model.selectedProjectId, store.projects.first.projectId);
      expect(h.handles(ViewerRegion.tasks).filterFocus.hasFocus, isTrue);
      expect(h.model.tasks!.query, 'needle');
    },
  );
  testWidgets(
    'an older server retains preview and explains how to open a task',
    (tester) async {
      final (:h, :store, :reports) = await _workspace(tester, lookup: false);
      await _openDecision(tester);
      expect(find.textContaining('newer server'), findsWidgets);
      await pressKey(tester, LogicalKeyboardKey.enter);
      expect(reports.opened?.projectId, reports.destination);
      await pressKey(tester, LogicalKeyboardKey.escape);
      await pressKey(tester, LogicalKeyboardKey.escape);
      expect(h.model.selectedProjectId, store.projects.first.projectId);
    },
  );
  testWidgets(
    'Open task uses both IDs and return restores filters, focus and details',
    (tester) async {
      final (:h, :store, :reports) = await _workspace(tester);
      final original = h.model.detail!.detail!;
      await _openDecision(tester);
      expect(find.byType(ReportDialog), findsNothing);
      expect(h.model.selectedProjectId, reports.destination);
      expect(h.model.tasks!.selectedTaskId, 2);
      expect(h.model.tasks!.scope, TaskScope.all);
      expect(h.model.detail!.detail!.title, 'Other project');
      expect(
        h.list(ViewerRegion.tasks).focusedRowIndex,
        h.model.tasks!.selectedIndex,
      );
      expect(h.liveText, contains('Alt+B'));
      await pressControl(tester, LogicalKeyboardKey.keyR);
      expect(
        find.bySemanticsLabel(RegExp('Return to previous location')),
        findsOneWidget,
      );
      await pressAlt(tester, LogicalKeyboardKey.keyB);
      expect(find.byType(ReportDialog), findsNothing);
      expect(h.model.selectedProjectId, store.projects.first.projectId);
      expect(h.model.projectList.query, 'Project 001');
      expect(h.model.projectList.stateFilter, ProjectStateFilter.hasOpen);
      expect(h.model.tasks!.query, 'needle');
      expect(h.model.tasks!.sort, TaskSort.id);
      expect(h.model.tasks!.selectedTaskId, 2);
      expect(h.model.detail!.detail!.title, original.title);
      expect(h.list(ViewerRegion.tasks).focusedRowIndex, 0);
      expect(h.liveText, contains('Returned'));
    },
  );
  testWidgets(
    'Cancel leaving an editor on Open task and Return preserves the draft',
    (tester) async {
      final (:h, :store, :reports) = await _workspace(tester);
      for (final returning in [false, true]) {
        if (returning) await _openDecision(tester);
        await pressKey(tester, LogicalKeyboardKey.f4);
        await tester.enterText(textFieldWithLabel('Title (Alt+T)'), 'Unsaved');
        await pressControl(tester, LogicalKeyboardKey.keyR);
        if (!returning) await pressAlt(tester, LogicalKeyboardKey.keyD);
        await pressAlt(
          tester,
          returning ? LogicalKeyboardKey.keyB : LogicalKeyboardKey.keyO,
        );
        expect(find.byType(ViewerUnsavedChangesDialog), findsOneWidget);
        await pressKey(tester, LogicalKeyboardKey.escape);
        expect(find.byType(ReportDialog), findsOneWidget);
        await pressKey(tester, LogicalKeyboardKey.escape);
        expect(
          h.model.selectedProjectId,
          returning ? reports.destination : store.projects.first.projectId,
        );
        expect(h.model.editor.draft?.title, 'Unsaved');
        expect(store.writer.requests, isEmpty);
        await h.model.editor.discardDraft();
        await tester.pumpAndSettle();
      }
    },
  );
  testWidgets(
    'an unavailable task leaves the original workspace and report intact',
    (tester) async {
      final (:h, :store, :reports) = await _workspace(tester);
      reports.taskId = 99;
      await _openDecision(tester);
      expect(find.byType(ReportDialog), findsOneWidget);
      expect(find.textContaining('unavailable'), findsWidgets);
      expect(h.model.selectedProjectId, store.projects.first.projectId);
      expect(h.model.tasks!.query, 'needle');
      expect(h.model.tasks!.selectedTaskId, 2);
      expect(h.model.detail!.detail!.title, isNot('Other project'));
      await pressKey(tester, LogicalKeyboardKey.escape);
      expect(h.list(ViewerRegion.tasks).focusedRowIndex, 0);
    },
  );
  testWidgets(
    'report pages, task preview and refresh stay independent of the workspace',
    (tester) async {
      final reports = _Reports();
      final harness = await pumpRealViewer(tester, report: reports);
      await pressKey(tester, LogicalKeyboardKey.f1);
      final original = harness.focusedDebugLabel;
      await pressControl(tester, LogicalKeyboardKey.keyR);
      expect(find.text('Cross-project report'), findsOneWidget);
      expect(find.text('First, ONE-001, Recent 0'), findsOneWidget);
      expect(
        find.bySemanticsLabel(
          RegExp('First, ONE-001, Recent 0.*update, version 3, event 7'),
        ),
        findsOneWidget,
      );
      await tester.tap(find.text('Next page'));
      await tester.pumpAndSettle();
      expect(reports.reads.last, (50, 0));
      await pressAlt(tester, LogicalKeyboardKey.keyD);
      expect(find.text('Second, TWO-001, Older decision 0'), findsOneWidget);
      await tester.tap(find.text('Next page'));
      await tester.pumpAndSettle();
      expect(reports.reads.last, (50, 50));
      await pressKey(tester, LogicalKeyboardKey.enter);
      expect(reports.opened?.projectId, 'two');
      expect(find.textContaining('Current description'), findsOneWidget);
      await pressKey(tester, LogicalKeyboardKey.escape);
      expect(find.byType(ReportDialog), findsOneWidget);
      await pressAlt(tester, LogicalKeyboardKey.keyA);
      expect(find.text('First, ONE-001, Recent 50'), findsOneWidget);
      await tester.tap(find.text('Previous page'));
      await tester.pumpAndSettle();
      expect(reports.reads.last, (0, 50));
      await pressKey(tester, LogicalKeyboardKey.f5);
      expect(reports.reads.last, (0, 0));
      await pressKey(tester, LogicalKeyboardKey.escape);
      expect(find.byType(ReportDialog), findsNothing);
      expect(harness.focusedDebugLabel, original);
      expect(reports.cancelled, containsAll(['report-task', 'report']));
    },
  );

  testWidgets(
    'older CLI errors explain compatibility and refresh ignores stale answers',
    (tester) async {
      final reports = _Reports()
        ..failure = const ViewerCliErrorFailure(
          code: 'usage',
          message: 'Unknown command',
          exitCode: 2,
        );
      await pumpRealViewer(tester, report: reports);
      await tester.tap(find.byTooltip('Cross-project report (Ctrl+R)'));
      await tester.pumpAndSettle();
      expect(find.textContaining('support tasks report'), findsOneWidget);
      final stale = Completer<ReportPage>();
      reports
        ..failure = null
        ..pending = stale;
      await tester.tap(find.text('Retry'));
      await tester.pumpAndSettle();
      reports.pending = null;
      await pressKey(tester, LogicalKeyboardKey.f5);
      stale.complete(
        const ReportPage(
          changes: [],
          decisions: [],
          changesMore: false,
          decisionsMore: false,
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('First, ONE-001, Recent 0'), findsOneWidget);
      await pressKey(tester, LogicalKeyboardKey.escape);
    },
  );
}
