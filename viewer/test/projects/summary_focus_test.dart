import 'dart:ui' show Tristate;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:tasks_viewer/data/models.dart';
import 'package:tasks_viewer/data/settings_draft.dart';
import 'package:tasks_viewer/ui/app_shell.dart';

import '../helpers/semantics_audit.dart';
import '../support/viewer_test_support.dart';

String focusedLabel(WidgetTester tester) {
  final nodes = visibleSemanticsNodes(tester).where(
    (node) =>
        node.getSemanticsData().flagsCollection.isFocused == Tristate.isTrue,
  );
  expect(
    nodes,
    hasLength(1),
    reason: 'Keyboard focus on ${FocusManager.instance.primaryFocus}',
  );
  return nodes.single.label;
}

void main() {
  testWidgets(
    'Tab, Shift+Tab and Alt+U reach one named, selectable project summary',
    (tester) async {
      final writes = <String>[];
      final messenger = tester.binding.defaultBinaryMessenger;
      messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
        if (call.method == 'Clipboard.setData') {
          writes.add((call.arguments as Map)['text'] as String);
        }
        return null;
      });
      addTearDown(
        () => messenger.setMockMethodCallHandler(SystemChannels.platform, null),
      );
      final harness = await pumpRealViewer(tester);
      await pressKey(tester, LogicalKeyboardKey.f1);
      await pressKey(tester, LogicalKeyboardKey.arrowDown);
      final project = harness.model.projectList.selectedItem!;
      expect(project.name, 'Project 2');
      await pressKey(tester, LogicalKeyboardKey.tab);
      expect(focusedLabel(tester), 'Actions for Project 2');
      await pressKey(tester, LogicalKeyboardKey.tab);
      final summary = focusedLabel(tester);
      expect(summary, contains('Project 2'));
      expect(summary.toLowerCase(), contains('summary'));
      final selection = tester.widget<SelectionArea>(
        find.byType(SelectionArea),
      );
      expect(selection.focusNode?.hasPrimaryFocus, isTrue);
      await pressKey(tester, LogicalKeyboardKey.tab);
      expect(focusedLabel(tester), 'Copy project ID (Alt+Y)');
      await pressShift(tester, LogicalKeyboardKey.tab);
      expect(focusedLabel(tester), summary);
      expect(selection.focusNode!.hasPrimaryFocus, isTrue);
      await pressShift(tester, LogicalKeyboardKey.tab);
      // Re-entering the list goes to its selected row, even in reverse.
      expect(focusedLabel(tester), startsWith('Project 2.'));
      expect(harness.list(ViewerRegion.projects).focusedRowIndex, 1);
      await pressAlt(tester, LogicalKeyboardKey.keyU);
      expect(focusedLabel(tester), summary);
      expect(selection.focusNode!.hasPrimaryFocus, isTrue);
      expect(harness.shell.activeRegion, ViewerRegion.projects);
      expect(writes, isEmpty);
      await pressControl(tester, LogicalKeyboardKey.keyA);
      await pressControl(tester, LogicalKeyboardKey.keyC);
      expect(writes.single, contains(project.projectId));
      expect(writes.single, contains(project.roots.single));
      expect(writes.single, contains('3 open / 3 total'));
      expect(harness.model.selectedProjectId, project.projectId);
    },
  );

  testWidgets(
    'Preview is one button in both directions and regains focus on close',
    (tester) async {
      final clipboard = FakeViewerClipboard(text: 'T-1');
      final enricher = FakeClipboardEnricher()
        ..answer = testClipboardEnrichment(text: 'T-1: First task');
      final harness = await pumpRealViewer(
        tester,
        enricher: enricher,
        clipboard: clipboard,
      );
      await pressKey(tester, LogicalKeyboardKey.f1);
      await pressAlt(tester, LogicalKeyboardKey.keyU);
      const preview = 'Preview enrichment (Alt+P)';
      for (final name in [
        'Copy project ID (Alt+Y)',
        'Enrich clipboard (Alt+E)',
        preview,
      ]) {
        await pressKey(tester, LogicalKeyboardKey.tab);
        expect(focusedLabel(tester), name);
      }
      await pressKey(tester, LogicalKeyboardKey.tab);
      expect(focusedLabel(tester), isNot(contains('Preview enrichment')));
      await pressShift(tester, LogicalKeyboardKey.tab);
      expect(focusedLabel(tester), preview);
      expect(enricher.calls, 0);
      expect(clipboard.reads, 0);
      await pressKey(tester, LogicalKeyboardKey.enter);
      expect(find.text('Enrichment preview'), findsOneWidget);
      await pressAlt(tester, LogicalKeyboardKey.keyC);
      expect(focusedLabel(tester), preview);
      expect(harness.focusedDebugLabel, 'projects preview enrichment');
      expect(enricher.textProjectIds, [harness.model.selectedProjectId]);
      expect(enricher.directProjectIds, isEmpty);
      expect(clipboard.reads, 1);
      await pressShift(tester, LogicalKeyboardKey.tab);
      expect(focusedLabel(tester), 'Enrich clipboard (Alt+E)');
    },
  );

  testWidgets('an unavailable project has no extra stop after Retry', (
    tester,
  ) async {
    final clipboard = FakeViewerClipboard(text: 'T-1');
    final enricher = FakeClipboardEnricher();
    await pumpRealViewer(
      tester,
      reads: fakeWorkspaceReads(
        projects: [testProjectItem(1, unavailable: true)],
      ),
      settings: const ViewerSettingsDraft(projectState: ProjectStateFilter.all),
      enricher: enricher,
      clipboard: clipboard,
    );
    await pressKey(tester, LogicalKeyboardKey.f1);
    await pressAlt(tester, LogicalKeyboardKey.keyU);
    expect(
      find.textContaining('Retry the project read before enriching'),
      findsOneWidget,
    );
    await pressKey(tester, LogicalKeyboardKey.tab);
    expect(focusedLabel(tester), 'Copy project ID (Alt+Y)');
    await pressKey(tester, LogicalKeyboardKey.tab);
    expect(focusedLabel(tester), 'Retry');
    await pressKey(tester, LogicalKeyboardKey.tab);
    expect(focusedLabel(tester), isNotEmpty);
    expect(focusedLabel(tester).toLowerCase(), isNot(contains('enrich')));
    await pressShift(tester, LogicalKeyboardKey.tab);
    expect(focusedLabel(tester), 'Retry');
    expect(enricher.calls, 0);
    expect(clipboard.reads, 0);
  });

  testWidgets(
    'no selection keeps an identifiable summary with no action stops',
    (tester) async {
      final clipboard = FakeViewerClipboard(text: 'T-1');
      final enricher = FakeClipboardEnricher();
      final harness = await pumpRealViewer(
        tester,
        reads: fakeWorkspaceReads(projects: []),
        enricher: enricher,
        clipboard: clipboard,
      );
      await pressKey(tester, LogicalKeyboardKey.f1);
      await pressAlt(tester, LogicalKeyboardKey.keyU);
      final summary = focusedLabel(tester);
      expect(summary, contains('No project selected'));
      expect(harness.model.selectedProjectId, isNull);
      expect(
        find.byKey(const ValueKey('projects-clipboard-reason')),
        findsOneWidget,
      );
      await pressKey(tester, LogicalKeyboardKey.tab);
      expect(focusedLabel(tester), isNotEmpty);
      expect(focusedLabel(tester).toLowerCase(), isNot(contains('enrich')));
      await pressShift(tester, LogicalKeyboardKey.tab);
      expect(focusedLabel(tester), summary);
      expect(enricher.calls, 0);
      expect(clipboard.reads, 0);
    },
  );
}
