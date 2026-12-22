/// Cross-project activity. Each list has a page of its own. Reading a task
/// here never changes the selected workspace project or an unsaved draft.
library;

import 'dart:async';

// ignore: deprecated_member_use
import 'package:flutter/material.dart';

import '../data/models.dart';
import 'accessible_virtual_list.dart';
import 'viewer_controls.dart';
import 'viewer_format.dart';

class ReportDialog extends StatefulWidget {
  const ReportDialog({super.key, required this.reader, required this.preview});
  final ReportReader reader;
  final Future<void> Function(ReportRow) preview;

  @override
  State<ReportDialog> createState() => ReportDialogState();
}

class ReportDialogState extends State<ReportDialog> {
  final _list = VirtualListController();
  ReportPage? _page;
  ViewerFailure? _failure;
  bool _decisions = false;
  int _changesOffset = 0;
  int _decisionsOffset = 0;
  int _generation = 0;

  @override
  void initState() {
    super.initState();
    unawaited(_load());
  }

  @override
  void dispose() {
    widget.reader.cancelScope('report');
    _list.dispose();
    super.dispose();
  }

  KeyEventResult handle(String id) {
    switch (id) {
      case 'report.changes':
        _select(false);
      case 'report.decisions':
        _select(true);
      case 'report.refresh':
        unawaited(_load());
      default:
        return KeyEventResult.ignored;
    }
    return KeyEventResult.handled;
  }

  void _focusRows() {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && ModalRoute.isCurrentOf(context) == true) {
        _list.focusRegion();
      }
    });
  }

  void _select(bool decisions) {
    setState(() => _decisions = decisions);
    _focusRows();
  }

  Future<void> _load({int changes = 0, int decisions = 0}) async {
    final generation = ++_generation;
    setState(() {
      _page = null;
      _failure = null;
    });
    try {
      final result = await widget.reader.fetchReport(
        changesOffset: changes,
        decisionsOffset: decisions,
      );
      if (!mounted || generation != _generation) return;
      setState(() {
        _page = result;
        _changesOffset = changes;
        _decisionsOffset = decisions;
      });
      _focusRows();
    } on ViewerFailure catch (failure) {
      if (!mounted || generation != _generation) return;
      setState(() => _failure = failure);
    }
  }

  void _move(int delta) {
    unawaited(
      _load(
        changes: _changesOffset + (_decisions ? 0 : delta),
        decisions: _decisionsOffset + (_decisions ? delta : 0),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final page = _page;
    final rows =
        (_decisions ? page?.decisions : page?.changes) ?? const <ReportRow>[];
    final offset = _decisions ? _decisionsOffset : _changesOffset;
    final more =
        (_decisions ? page?.decisionsMore : page?.changesMore) ?? false;
    final section = _decisions
        ? 'Outstanding human decisions'
        : 'Changes in the last 24 hours';
    final theme = Theme.of(context);
    String subtitle(ReportRow row) {
      final change = row.change;
      if (change == null) return 'Needs human decision, ${row.status}';
      return '${change.operation}, version ${change.version}, event ${change.eventId}, '
          '${viewerTimestamp(context, change.changedMs)}';
    }

    String title(ReportRow row) =>
        '${row.projectName}, ${row.displayId}, ${row.title}';

    return Dialog(
      child: SizedBox(
        width: 900,
        height: 650,
        child: LayoutBuilder(
          builder: (context, bounds) => Column(
            children: [
              ViewerPaneRegion(
                maxHeight: bounds.maxHeight * .33,
                child: Column(
                  children: [
                    Semantics(
                      header: true,
                      child: Text(
                        'Cross-project report',
                        style: theme.textTheme.titleLarge,
                      ),
                    ),
                    Wrap(
                      spacing: 12,
                      children: [
                        TextButton(
                          onPressed: () => _select(false),
                          child: const Text('Activity (Alt+A)'),
                        ),
                        TextButton(
                          onPressed: () => _select(true),
                          child: const Text('Decisions (Alt+D)'),
                        ),
                        TextButton(
                          onPressed: () => unawaited(_load()),
                          child: const Text('Refresh (F5)'),
                        ),
                      ],
                    ),
                    if (page != null)
                      Semantics(
                        liveRegion: true,
                        child: Text(
                          '$section. Page ${offset ~/ ReportPage.limit + 1}. ${rows.length} items${more ? ', more available' : ''}.',
                        ),
                      ),
                  ],
                ),
              ),
              const ViewerRule(),
              Expanded(
                child: switch ((_failure, page)) {
                  (final ViewerFailure failure, _) => Semantics(
                    liveRegion: true,
                    child: ViewerFailureView(
                      heading: 'Could not load the report. Check that the CLI and server support tasks report.',
                      failure: failure,
                      onRetry: () => unawaited(_load()),
                    ),
                  ),
                  (_, null) => Semantics(
                    liveRegion: true,
                    child: const Center(child: Text('Loading report…')),
                  ),
                  _ => AccessibleVirtualList(
                    key: ValueKey((_decisions, offset, _generation)),
                    controller: _list,
                    itemCount: rows.length,
                    itemExtent: viewerRowExtent(context),
                    listLabel: section,
                    emptyLabel: offset > 0
                        ? 'This page is now empty. Refresh for the latest results.'
                        : _decisions
                        ? 'No outstanding human decisions'
                        : 'No changes in the last 24 hours',
                    itemKeyBuilder: (i) => ValueKey((
                      rows[i].projectId,
                      rows[i].id,
                      rows[i].change?.eventId,
                    )),
                    rowSemanticsBuilder: (i) => AccessibleRowSemantics(
                      label: '${title(rows[i])}. ${subtitle(rows[i])}',
                      value: viewerRowPosition(i, rows.length),
                    ),
                    onActivate: (i) => unawaited(widget.preview(rows[i])),
                    activateOnDoubleTap: true,
                    rowBuilder: (context, i, selected) => Container(
                      color: selected
                          ? theme.colorScheme.primaryContainer
                          : null,
                      padding: const EdgeInsets.symmetric(horizontal: 12),
                      child: Column(
                        mainAxisAlignment: MainAxisAlignment.center,
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Text(
                            title(rows[i]),
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: theme.textTheme.bodyMedium,
                          ),
                          Text(
                            subtitle(rows[i]),
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: theme.textTheme.bodySmall,
                          ),
                        ],
                      ),
                    ),
                  ),
                },
              ),
              const ViewerRule(),
              ViewerPaneRegion(
                maxHeight: bounds.maxHeight * .27,
                child: Wrap(
                  spacing: 12,
                  children: [
                    TextButton(
                      onPressed: page != null && offset > 0
                          ? () => _move(-ReportPage.limit)
                          : null,
                      child: const Text('Previous page'),
                    ),
                    TextButton(
                      onPressed: more ? () => _move(ReportPage.limit) : null,
                      child: const Text('Next page'),
                    ),
                    TextButton(
                      onPressed: rows.isEmpty
                          ? null
                          : () => unawaited(
                              widget.preview(rows[_list.selectedIndex ?? 0]),
                            ),
                      child: const Text('View current task (Enter)'),
                    ),
                    TextButton(
                      autofocus: true,
                      onPressed: () => Navigator.pop(context),
                      child: const Text('Close'),
                    ),
                  ],
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class ReportPreview extends StatefulWidget {
  const ReportPreview({super.key, required this.reader, required this.row});
  final ReportReader reader;
  final ReportRow row;
  @override
  State<ReportPreview> createState() => _ReportPreviewState();
}

class _ReportPreviewState extends State<ReportPreview> {
  late final _task = widget.reader.fetchReportTask(widget.row);

  @override
  void dispose() {
    widget.reader.cancelScope('report-task');
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => Dialog(
    child: SizedBox(
      width: 800,
      height: 550,
      child: Padding(
        padding: const EdgeInsets.all(16),
        child: Column(
          children: [
            Expanded(
              child: FutureBuilder<TaskDetail>(
                future: _task,
                builder: (context, result) {
                  if (result.hasError) {
                    return Semantics(
                      liveRegion: true,
                      child: SingleChildScrollView(
                        child: Text('Could not load task. ${result.error}'),
                      ),
                    );
                  }
                  final task = result.data;
                  if (task == null) {
                    return const Center(child: Text('Loading current task…'));
                  }
                  return TextFormField(
                    readOnly: true,
                    autofocus: true,
                    expands: true,
                    maxLines: null,
                    decoration: InputDecoration(
                      labelText:
                          'Current task, ${widget.row.projectName}, ${task.canonicalId}',
                    ),
                    initialValue:
                        '${task.title}\n${task.status}, ${task.priority}, version ${task.version}\n\n${task.body}',
                  );
                },
              ),
            ),
            TextButton(
              onPressed: () => Navigator.pop(context),
              child: const Text('Back to report'),
            ),
          ],
        ),
      ),
    ),
  );
}
