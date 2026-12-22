import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:tasks_viewer/data/models.dart';
import 'package:tasks_viewer/ui/report_dialog.dart';

import '../support/viewer_test_support.dart';

class _Reports implements ReportReader {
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
          projectId: 'two',
          projectName: 'Second',
          id: 1,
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

void main() {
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
