import 'dart:ui' as ui;

import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:tasks_viewer/app.dart';
import 'package:tasks_viewer/data/settings_draft.dart';
import 'package:tasks_viewer/data/settings_store.dart';
import 'package:tasks_viewer/ui/pane_splitter.dart';

import '../support/viewer_test_support.dart';

void main() {
  for (final mode in ViewerThemeMode.values) {
    testWidgets('theme $mode renders and persists', (tester) async {
      final draft = ViewerSettingsDraft(themeMode: mode);
      expect(
        decodeSettingsDocument(encodeSettingsDocument(draft)).themeMode,
        mode,
      );
      await tester.pumpWidget(
        TasksViewerApp(
          environment: viewerTestEnvironment(suffix: 'theme'),
          initialSettings: draft,
        ),
      );
      await tester.pumpAndSettle();
      final theme = Theme.of(tester.element(find.text('Tasks Viewer')));
      expect(
        theme.brightness,
        mode == ViewerThemeMode.dark || mode == ViewerThemeMode.highContrastDark
            ? Brightness.dark
            : Brightness.light,
      );
      if (mode == ViewerThemeMode.highContrastDark ||
          mode == ViewerThemeMode.highContrastLight) {
        expect(theme.dividerTheme.thickness, 2);
      }
    });
  }
  testWidgets('system theme follows platform brightness and contrast changes', (
    tester,
  ) async {
    addTearDown(tester.platformDispatcher.clearPlatformBrightnessTestValue);
    addTearDown(tester.platformDispatcher.clearAccessibilityFeaturesTestValue);
    await tester.pumpWidget(
      TasksViewerApp(
        environment: viewerTestEnvironment(suffix: 'system-theme'),
      ),
    );
    await tester.pumpAndSettle();
    tester.platformDispatcher.platformBrightnessTestValue = Brightness.dark;
    tester.platformDispatcher.accessibilityFeaturesTestValue =
        const FakeAccessibilityFeatures(highContrast: true);
    await tester.pumpAndSettle();
    final theme = Theme.of(tester.element(find.text('Tasks Viewer')));
    expect(theme.brightness, Brightness.dark);
    expect(theme.dividerTheme.thickness, 2);
  });
  for (final width in [1100.0, 1600.0]) {
    testWidgets('splitters expose adjustable positions at width $width', (
      tester,
    ) async {
      await pumpRealViewer(
        tester,
        surface: Size(width, 900),
        settings: const ViewerSettingsDraft(
          projectsPanePercent: 24,
          tasksPanePercent: 24,
          detailsPanePercent: 32,
        ),
      );
      final dividers = find.byType(PaneSplitter);
      final labels = [
        'Resize Projects and Tasks',
        if (width == 1600) 'Resize Tasks and Task details',
      ];
      expect(dividers, findsNWidgets(labels.length));
      final owner = tester.binding.renderViews.single.owner!.semanticsOwner!;
      for (final (index, label) in labels.indexed) {
        final divider = dividers.at(index);
        final node = tester.getSemantics(divider);
        final before = node.getSemanticsData();
        expect(before.label, label);
        expect(before.flagsCollection.isSlider, isTrue);
        expect(before.value, index == 0 ? '30%' : '60%');
        expect(before.hasAction(ui.SemanticsAction.increase), isTrue);
        expect(before.hasAction(ui.SemanticsAction.decrease), isTrue);
        final original = tester.getCenter(divider);
        owner.performAction(node.id, ui.SemanticsAction.increase);
        await tester.pumpAndSettle();
        final moved = tester.getSemantics(divider).getSemanticsData();
        expect(tester.getCenter(divider).dx, greaterThan(original.dx));
        expect(moved.value, before.increasedValue);
        expect(moved.value, isNot(before.value));
        expect(moved.decreasedValue, before.value);
        owner.performAction(node.id, ui.SemanticsAction.decrease);
        await tester.pumpAndSettle();
        expect(tester.getCenter(divider), original);
        expect(tester.getSemantics(divider).value, before.value);
      }
    });
  }
  testWidgets('each three-pane step saves only the two adjacent changes', (
    tester,
  ) async {
    final saved = <(int, int, int)>[];
    await pumpRealViewer(
      tester,
      settings: const ViewerSettingsDraft(
        projectsPanePercent: 24,
        tasksPanePercent: 24,
        detailsPanePercent: 32,
      ),
      onSettingsChanged: (draft) => saved.add((
        draft.projectsPanePercent,
        draft.tasksPanePercent,
        draft.detailsPanePercent,
      )),
    );
    final dividers = find.byType(PaneSplitter);
    final owner = tester.binding.renderViews.single.owner!.semanticsOwner!;
    for (final index in [0, 1]) {
      final node = tester.getSemantics(dividers.at(index));
      owner.performAction(node.id, ui.SemanticsAction.increase);
      await tester.pumpAndSettle();
    }
    expect(saved, [(25, 23, 32), (25, 24, 31)]);
  });
  testWidgets('moving left cannot grow the right pane past its limit', (
    tester,
  ) async {
    final viewer = await pumpRealViewer(
      tester,
      settings: const ViewerSettingsDraft(
        projectsPanePercent: 20,
        tasksPanePercent: 20,
        detailsPanePercent: 60,
      ),
    );
    final node = tester.getSemantics(find.byType(PaneSplitter).last);
    final before = node.getSemanticsData();
    expect(before.value, '40%');
    expect(before.decreasedValue, before.value);
    final owner = tester.binding.renderViews.single.owner!.semanticsOwner!;
    owner.performAction(node.id, ui.SemanticsAction.decrease);
    await tester.pumpAndSettle();
    expect(viewer.shell.settings.tasksPanePercent, 20);
    expect(viewer.shell.settings.detailsPanePercent, 60);
  });
  testWidgets('a step moves at least one unit with small pane weights', (
    tester,
  ) async {
    await pumpRealViewer(
      tester,
      surface: const Size(1600, 900),
      settings: const ViewerSettingsDraft(
        projectsPanePercent: 12,
        tasksPanePercent: 12,
        detailsPanePercent: 12,
      ),
    );
    final divider = find.byType(PaneSplitter).first;
    final before = tester.getSemantics(divider).getSemanticsData();
    expect(before.value, '33%');
    expect(before.increasedValue, '36%');
    final owner = tester.binding.renderViews.single.owner!.semanticsOwner!;
    owner.performAction(
      tester.getSemantics(divider).id,
      ui.SemanticsAction.increase,
    );
    await tester.pumpAndSettle();
    expect(tester.getSemantics(divider).value, before.increasedValue);
  });
  testWidgets('a splitter at the Settings limit reports no further increase', (
    tester,
  ) async {
    final viewer = await pumpRealViewer(
      tester,
      settings: const ViewerSettingsDraft(
        projectsPanePercent: 60,
        tasksPanePercent: 20,
        detailsPanePercent: 20,
      ),
    );
    final divider = find.byType(PaneSplitter).first;
    final node = tester.getSemantics(divider);
    final before = node.getSemanticsData();
    expect(before.value, '60%');
    expect(before.increasedValue, before.value);
    final owner = tester.binding.renderViews.single.owner!.semanticsOwner!;
    owner.performAction(node.id, ui.SemanticsAction.increase);
    await tester.pumpAndSettle();
    expect(viewer.shell.settings.projectsPanePercent, 60);
  });
  testWidgets('two-pane drag keeps all three saved widths valid in Settings', (
    tester,
  ) async {
    final viewer = await pumpRealViewer(
      tester,
      surface: const Size(1100, 900),
      settings: const ViewerSettingsDraft(
        projectsPanePercent: 30,
        tasksPanePercent: 10,
        detailsPanePercent: 60,
      ),
    );
    final divider = find.byType(PaneSplitter);
    await tester.drag(divider, const Offset(370, 0));
    await tester.pumpAndSettle();
    final settings = viewer.shell.settings;
    expect(settings.tasksPanePercent, 10);
    expect(settings.projectsPanePercent, 60);
    expect(settings.detailsPanePercent, 30);
    expect(tester.getSemantics(divider).value, '60%');
  });
  testWidgets('two drag updates before the next frame use the live widths', (
    tester,
  ) async {
    final viewer = await pumpRealViewer(tester, surface: const Size(1100, 900));
    final divider = find.byType(PaneSplitter);
    final control = tester.widget<PaneSplitter>(divider);
    control.onResize(20);
    control.onResize(20);
    control.onResizeEnd();
    await tester.pumpAndSettle();
    final settings = viewer.shell.settings;
    expect(settings.projectsPanePercent, 26);
    expect(settings.tasksPanePercent, 31);
    expect(settings.detailsPanePercent, 43);
    expect(tester.getSemantics(divider).value, '26%');
  });
  testWidgets('decrease never widens an already narrow projects pane', (
    tester,
  ) async {
    await pumpRealViewer(tester, surface: const Size(1100, 900));
    final divider = find.byType(PaneSplitter);
    final original = tester.getCenter(divider);
    final node = tester.getSemantics(divider);
    final owner = tester.binding.renderViews.single.owner!.semanticsOwner!;
    owner.performAction(node.id, ui.SemanticsAction.decrease);
    await tester.pumpAndSettle();
    expect(tester.getCenter(divider), original);
    expect(tester.getSemantics(divider).value, '22%');
  });
  testWidgets('splitter supports drag and keyboard resizing', (tester) async {
    var movement = 0.0;
    var saves = 0;
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Row(
            children: [
              PaneSplitter(
                label: 'Resize panels',
                pixelsPerUnit: 10,
                positionPercent: (delta) => 50 + (delta / 10).round(),
                onResize: (delta) => movement += delta,
                onResizeEnd: () => saves++,
              ),
            ],
          ),
        ),
      ),
    );
    final splitter = tester.getSemantics(find.byType(PaneSplitter));
    expect(splitter.label, 'Resize panels');
    expect(splitter.tooltip, isEmpty);
    expect(splitter.hint, contains('Left and Right'));
    expect(visualTooltip('Resize panels'), findsOneWidget);
    await tester.drag(find.byType(PaneSplitter), const Offset(100, 0));
    expect(movement, greaterThan(0));
    expect(saves, 1);
    final previous = movement;
    await tester.sendKeyEvent(LogicalKeyboardKey.tab);
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
    expect(movement, previous + 20);
    expect(saves, 2);
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowLeft);
    expect(movement, previous);
    expect(saves, 3);
  });
}
