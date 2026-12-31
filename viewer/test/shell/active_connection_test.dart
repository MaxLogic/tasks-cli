import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:tasks_viewer/app.dart';
import 'package:tasks_viewer/app_environment.dart';
import 'package:tasks_viewer/data/settings_draft.dart';
import 'package:tasks_viewer/launch_args.dart';
import 'package:tasks_viewer/platform/startup_registration.dart';
import 'package:tasks_viewer/platform/viewer_startup.dart';
import 'package:tasks_viewer/ui/app_shell.dart';
import 'package:tasks_viewer/ui/pane_splitter.dart';
import 'package:tasks_viewer/ui/real_workspace.dart';
import 'package:tasks_viewer/ui/workspace_model.dart';

import '../support/viewer_test_support.dart';

const _other = ViewerSettingsDraft(
  dataRoot: r'C:\old\profile',
  cliPath: r'C:\old\tasks.exe',
);

class _RecordingStartup extends ViewerStartupController {
  _RecordingStartup() : super.unavailable();

  final applied = <bool>[];

  @override
  Future<StartupRegistrationReport?> applyDesired(bool desired) {
    applied.add(desired);
    return super.applyDesired(desired);
  }
}

ViewerWorkspaceModel _workspace(WidgetTester tester) => tester
    .widget<ViewerWorkspaceScope>(find.byType(ViewerWorkspaceScope))
    .model;

Future<({List<ViewerEnvironment> readers, List<ViewerSettingsDraft> saved})>
_launch(
  WidgetTester tester,
  ViewerEnvironment environment, {
  ViewerSettingsDraft initial = const ViewerSettingsDraft(),
  bool editing = false,
  ViewerStartupController? startup,
}) async {
  tester.view.physicalSize = const Size(1600, 900);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final readers = <ViewerEnvironment>[];
  final saved = <ViewerSettingsDraft>[];
  await tester.pumpWidget(
    TasksViewerApp(
      environment: environment,
      initialSettings: initial,
      startup: startup,
      readersFor: (connection) {
        readers.add(connection);
        final backend = fakeWorkspaceReads();
        return ViewerDataReader(
          projects: backend,
          tasks: backend,
          detail: backend,
          probe: backend.probe,
          update: FakeTaskWriter(),
        );
      },
      onSettingsPersist: (draft) async => saved.add(draft),
    ),
  );
  await tester.pumpAndSettle();
  final model = _workspace(tester);
  model.selectProjectIndex(0);
  await tester.pumpAndSettle();
  await model.openTaskIndex(1);
  await tester.pumpAndSettle();
  expect(model.tasks!.selectedTaskId, 2);
  if (editing) {
    await pressKey(tester, LogicalKeyboardKey.f4);
    await tester.enterText(textFieldWithLabel('Title (Alt+T)'), 'Unsent edit');
    await tester.pumpAndSettle();
    expect(model.editor.isDirty, isTrue);
  }
  expect(readers, [environment]);
  saved.clear();
  return (readers: readers, saved: saved);
}

void main() {
  for (final (name, initial) in [
    ('no saved paths', const ViewerSettingsDraft()),
    ('different saved paths', _other),
  ]) {
    testWidgets('resize keeps the launch connection with $name', (
      tester,
    ) async {
      final env = viewerTestEnvironment();
      final startup = _RecordingStartup();
      addTearDown(startup.dispose);
      final (:readers, :saved) = await _launch(
        tester,
        env,
        initial: initial,
        startup: startup,
      );
      final model = _workspace(tester);
      for (final (region, name, moved) in [
        (LogicalKeyboardKey.f2, 'Resize Tasks and Task details', (22, 34, 44)),
        (LogicalKeyboardKey.f1, 'Resize Projects and Tasks', (23, 32, 45)),
      ]) {
        await pressKey(tester, region);
        FocusNode? focus;
        for (var i = 0; i < 18; i++) {
          await pressKey(tester, LogicalKeyboardKey.tab);
          focus = FocusManager.instance.primaryFocus!;
          if (focus.context!.findAncestorWidgetOfExactType<PaneSplitter>() !=
              null) {
            break;
          }
        }
        expect(
          focus!.context!.findAncestorWidgetOfExactType<PaneSplitter>()?.label,
          name,
        );
        for (final (key, widths) in [
          (LogicalKeyboardKey.arrowRight, moved),
          (LogicalKeyboardKey.arrowLeft, (22, 33, 45)),
        ]) {
          await pressKey(tester, key);
          expect(readers, [env]);
          expect(find.text('Set up Tasks Viewer'), findsNothing);
          expect(_workspace(tester), same(model));
          expect(model.tasks!.selectedTaskId, 2);
          expect(FocusManager.instance.primaryFocus, same(focus));
          final draft = saved.last;
          expect((
            draft.projectsPanePercent,
            draft.tasksPanePercent,
            draft.detailsPanePercent,
          ), widths);
        }
      }
      expect(saved, hasLength(4));
      for (final draft in saved) {
        expect(draft.dataRoot, initial.dataRoot);
        expect(draft.cliPath, initial.cliPath);
      }
      expect(readers, [env]);
      expect(startup.applied, isEmpty);
      await pressControl(tester, LogicalKeyboardKey.comma);
      await pressControl(tester, LogicalKeyboardKey.keyS);
      expect(startup.applied, [initial.startWithWindows]);
      expect(readers, [env]);
    });
  }

  testWidgets(
    'discovered paths survive a drag and confirmation preference while editing',
    (tester) async {
      final env =
          ViewerEnvironment.fromLaunchArgs(
            const ViewerLaunchArgs(settingsRoot: r'C:\test\settings'),
          ).withDiscoveredDefaults(
            standardDataRoot: r'C:\test\profile',
            bundledTasksExe: r'C:\bundle\tasks.exe',
            fileExists: (_) => true,
          );
      final (:readers, :saved) = await _launch(tester, env, editing: true);
      final model = _workspace(tester);
      final shell = tester.state<ViewerShellState>(find.byType(ViewerShell));
      shell.setConfirmationEnabled(ViewerConfirmation.attachmentPaste, false);
      await tester.pumpAndSettle();
      expect(readers, [env]);
      await tester.drag(find.byType(PaneSplitter).first, const Offset(80, 0));
      await tester.pumpAndSettle();
      expect(readers, [env]);
      expect(_workspace(tester), same(model));
      expect(model.editor.isDirty, isTrue);
      expect(model.editor.draft?.title, 'Unsent edit');
      expect(saved.last.projectsPanePercent, greaterThan(22));
      expect(
        saved.last.skippedConfirmations,
        contains(ViewerConfirmation.attachmentPaste),
      );
      expect(saved.last.dataRoot, isNull);
      expect(saved.last.cliPath, isNull);
    },
  );

  testWidgets('Cancel rolls back the live settings preview', (tester) async {
    final env = viewerTestEnvironment();
    final (:readers, :saved) = await _launch(tester, env, editing: true);
    final feedback = tester
        .widget<ViewerShell>(find.byType(ViewerShell))
        .announcements;
    for (final switchProfile in [false, true]) {
      await pressControl(tester, LogicalKeyboardKey.comma);
      await pressAlt(tester, LogicalKeyboardKey.keyV);
      await pressKey(tester, LogicalKeyboardKey.arrowRight);
      expect(feedback.volume, 0.8);
      if (switchProfile) {
        await tester.enterText(
          textFieldWithLabel('Data root (Alt+D)'),
          _other.dataRoot!,
        );
        await pressControl(tester, LogicalKeyboardKey.keyS);
        await pressAlt(tester, LogicalKeyboardKey.keyC);
      } else {
        await pressKey(tester, LogicalKeyboardKey.escape);
      }
      expect(feedback.volume, 0.7);
      expect(_workspace(tester).editor.draft?.title, 'Unsent edit');
      expect(readers, [env]);
      expect(saved, isEmpty);
    }
  });

  for (final changeCli in [true, false]) {
    final field = changeCli ? 'Tasks CLI path (Alt+E)' : 'Data root (Alt+D)';
    final target = changeCli ? _other.cliPath! : _other.dataRoot!;
    testWidgets('guard $field relative to active paths and respect Cancel', (
      tester,
    ) async {
      final env = viewerTestEnvironment();
      final (:readers, :saved) = await _launch(
        tester,
        env,
        initial: _other,
        editing: true,
      );
      final model = _workspace(tester);
      await pressControl(tester, LogicalKeyboardKey.comma);
      for (final (label, value) in [
        ('Tasks CLI path (Alt+E)', env.tasksExe),
        ('Data root (Alt+D)', env.dataRoot),
      ]) {
        expect(
          tester.widget<TextField>(textFieldWithLabel(label)).controller!.text,
          value,
        );
      }
      await tester.enterText(textFieldWithLabel(field), target);
      await pressControl(tester, LogicalKeyboardKey.keyS);
      expect(
        find.text('Switch client profiles and lose the changes to this task?'),
        findsOneWidget,
      );
      await pressAlt(tester, LogicalKeyboardKey.keyC);
      expect(readers, [env]);
      expect(saved, isEmpty);
      expect(_workspace(tester), same(model));
      expect(model.editor.isDirty, isTrue);
      expect(model.editor.draft?.title, 'Unsent edit');
      await pressControl(tester, LogicalKeyboardKey.comma);
      await pressControl(tester, LogicalKeyboardKey.keyS);
      expect(readers, [env]);
      expect(_workspace(tester), same(model));
      expect(model.editor.isDirty, isTrue);
      expect(saved, hasLength(1));
      await pressControl(tester, LogicalKeyboardKey.comma);
      await tester.enterText(textFieldWithLabel(field), target);
      await pressControl(tester, LogicalKeyboardKey.keyS);
      await pressAlt(tester, LogicalKeyboardKey.keyD);
      expect(readers, hasLength(2));
      expect(readers.last.dataRoot, changeCli ? env.dataRoot : target);
      expect(readers.last.tasksExe, changeCli ? target : env.tasksExe);
      expect(saved.last.dataRoot, readers.last.dataRoot);
      expect(saved.last.cliPath, readers.last.tasksExe);
      expect(_workspace(tester), isNot(same(model)));
    });
  }
}
