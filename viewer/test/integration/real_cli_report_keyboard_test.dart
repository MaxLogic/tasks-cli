// Keyboard navigation through the signed CLI on a disposable authority.
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:tasks_viewer/ui/app_shell.dart';
import 'package:tasks_viewer/ui/real_workspace.dart';
import 'package:tasks_viewer/ui/report_dialog.dart';

import '../support/viewer_test_support.dart' as support;
import 'real_cli_attachment_keyboard_test.dart' show mount;
import 'real_cli_attachments_test.dart' as real;

void main() {
  testWidgets(
    'signed report preview, open and return across duplicate numbers',
    (tester) async {
      if (!real.available(real.cli)) return;
      final h = (await tester.runAsync(() => real.Harness.start()))!;
      await mount(tester, h);
      final model = tester
          .widget<ViewerWorkspaceScope>(find.byType(ViewerWorkspaceScope))
          .model;
      final shell = tester.state<ViewerShellState>(find.byType(ViewerShell));
      final tasks = shell.handlesFor(ViewerRegion.tasks).list;
      await support.pressKey(tester, LogicalKeyboardKey.f2);
      expect(model.selectedProjectId, h.project);
      expect(tasks.focusedRowIndex, 0);
      final project = (await tester.runAsync(() async {
        final root = Directory('${h.root.path}/decision')..createSync();
        final args = [
          '--data-root',
          h.environment.dataRoot!,
          '--format',
          'json',
        ];
        final destination = await real.run(h.executable, [
          ...args,
          'init',
          '--root',
          root.path,
          '--key',
          'DEC',
        ]);
        final id = destination['project_id'] as String;
        final task = await real.run(h.executable, [
          ...args,
          '--project',
          id,
          'create',
          '--title',
          'Verify the decision',
          '--body-file',
          '${h.root.path}/body.md',
          '--status',
          'blocked',
          '--labels',
          'needs-human',
        ]);
        expect(task['id'], h.id);
        return id;
      }))!;

      Future<void> wait(bool Function() ready) => real.waitFor(
        tester,
        ready,
        diagnostics: () => h.launcher.diagnostics,
        realAsyncPump: true,
      );
      Future<void> report() async {
        await tester.runAsync(
          () => support.pressControl(tester, LogicalKeyboardKey.keyR),
        );
        await wait(() => find.textContaining('Page 1.').evaluate().isNotEmpty);
      }

      await report();
      await support.pressAlt(tester, LogicalKeyboardKey.keyD);
      expect(find.textContaining('DEC-001'), findsOneWidget);
      await tester.runAsync(
        () => support.pressKey(tester, LogicalKeyboardKey.enter),
      );
      await wait(
        () =>
            find.textContaining('Verify the decision').evaluate().isNotEmpty &&
            find.byType(ReportPreview).evaluate().isNotEmpty &&
            find.textContaining('Loading current task').evaluate().isEmpty,
      );
      expect(model.selectedProjectId, h.project);
      await support.pressKey(tester, LogicalKeyboardKey.escape);
      await tester.runAsync(
        () => support.pressAlt(tester, LogicalKeyboardKey.keyO),
      );
      // Wait for CLI completion before advancing the dialog exit animation.
      await wait(() => model.selectedProjectId == project);
      expect(find.byType(ReportDialog), findsNothing);
      expect(model.detail!.detail?.canonicalId, 'DEC-001');
      expect(tasks.focusedRowIndex, 0);
      await report();
      await tester.runAsync(
        () => support.pressAlt(tester, LogicalKeyboardKey.keyB),
      );
      await wait(() => model.selectedProjectId == h.project);
      expect(find.byType(ReportDialog), findsNothing);
      expect(model.detail!.detail?.canonicalId, 'ATT-001');
      expect(tasks.focusedRowIndex, 0);
      await tester.pumpWidget(const SizedBox());
      await tester.runAsync(() => h.launcher.idle);
    },
  );
}
