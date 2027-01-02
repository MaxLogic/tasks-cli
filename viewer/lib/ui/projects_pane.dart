/// Projects region of the real workspace: query controls, the virtual catalog
/// and the selected-project summary.
///
/// Contract: viewer/spec.md sections 4.2 and 5 with viewer/design.md sections
/// 4 and 6. The pane renders [ViewerWorkspaceModel] and owns only the local
/// control state a rendering layer needs (focus nodes and search text).
library;

import 'dart:async';

import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

import '../controllers/project_controller.dart';
import '../data/models.dart';
import '../platform/project_launch.dart';
import 'accessible_virtual_list.dart';
import 'app_shell.dart';
import 'viewer_icons.dart';
import 'viewer_motion.dart';
import 'commands.dart';
import 'enrichment_preview_dialog.dart';
import 'viewer_controls.dart';
import 'viewer_format.dart';
import 'workspace_model.dart';

/// Projects region bound to one workspace model.
final class _ProjectSelectionSource implements VirtualListSelectionSource {
  const _ProjectSelectionSource(this.projects);
  final ProjectController projects;
  @override
  Key? get selectedKey => projects.selectedProjectId == null
      ? null
      : ValueKey<String>(projects.selectedProjectId!);
  @override
  int? get selectedIndex => projects.selectedIndex;
  @override
  String? get unplacedLabel => projects.unplacedLabel;
}

class ViewerProjectsPane extends StatefulWidget {
  const ViewerProjectsPane({super.key, required this.api, required this.model});

  final ViewerShellApi api;
  final ViewerWorkspaceModel model;

  @override
  State<ViewerProjectsPane> createState() => _ViewerProjectsPaneState();
}

class _ViewerProjectsPaneState extends State<ViewerProjectsPane>
    with FailureViewRegionFocus<ViewerProjectsPane> {
  final TextEditingController _search = TextEditingController();
  final FocusNode _stateFocus = FocusNode(debugLabel: 'projects state filter');
  final FocusNode _sortFocus = FocusNode(debugLabel: 'projects sort');
  final FocusNode _directionFocus = FocusNode(debugLabel: 'projects direction');
  final FocusNode _summaryFocus = FocusNode(debugLabel: 'projects summary');
  final FocusNode _previewFocus = FocusNode(
    debugLabel: 'projects preview enrichment',
  );
  final ProjectLauncher _projectLauncher = const ProjectLauncher();
  String? _pendingRecoveryError;
  final _copyFlash = ViewerFlashController();
  int _announcementSerial = 0;

  ProjectController get _projects => widget.model.projectList;

  ViewerRegionHandles get _handles =>
      widget.api.handlesFor(ViewerRegion.projects);

  @override
  void initState() {
    super.initState();
    widget.api.registerScopeCommands(CommandScope.projects, _onScopeCommand);
    _projects.listFocus = () => ListFocus<String>(
      ownsFocus: _handles.list.hasListFocus,
      index: _handles.list.focusedRowIndex,
      key: _handles.list.focusedRowKey is ValueKey<String>
          ? (_handles.list.focusedRowKey as ValueKey<String>).value
          : null,
    );
    _projects.addListener(_syncExternalQuery);
    _search.text = _projects.query;
  }

  @override
  void dispose() {
    _copyFlash.dispose();
    widget.api.registerScopeCommands(CommandScope.projects, null);
    _projects.removeListener(_syncExternalQuery);
    _projects.listFocus = null;
    _search.dispose();
    _stateFocus.dispose();
    _sortFocus.dispose();
    _directionFocus.dispose();
    _summaryFocus.dispose();
    _previewFocus.dispose();
    super.dispose();
  }

  /// Mirrors a query the pane did not type, for example a restored preference.
  void _syncExternalQuery() {
    if (_projects.announcementSerial != _announcementSerial) {
      _announcementSerial = _projects.announcementSerial;
      if (_projects.announcement case final text?) {
        widget.api.announce(text, dynamic: true);
      }
    }
    final query = _projects.query;
    if (query != _search.text && !_handles.filterFocus.hasFocus) {
      _search.text = query;
    }
  }

  // ------------------------------------------------------------- commands

  KeyEventResult _onScopeCommand(String id) {
    if (id.startsWith('projects.state.')) {
      _projects.setState(
        ProjectStateFilter.fromWire(id.substring('projects.state.'.length)),
      );
      return KeyEventResult.handled;
    }
    switch (id) {
      case 'projects.clearSearch':
        _clearSearch();
        return KeyEventResult.handled;
      case 'projects.stateFilter':
        _stateFocus.requestFocus();
        return KeyEventResult.handled;
      case 'projects.sort':
        _sortFocus.requestFocus();
        return KeyEventResult.handled;
      case 'projects.direction':
        _projects.setDirection(
          _projects.direction == SortDirection.ascending
              ? SortDirection.descending
              : SortDirection.ascending,
        );
        return KeyEventResult.handled;
      case 'projects.clearFilters':
        _clearFilters();
        return KeyEventResult.handled;
      case 'projects.summary':
        _summaryFocus.requestFocus();
        return KeyEventResult.handled;
      case 'projects.copyProjectId':
        unawaited(_copyProjectId());
        return KeyEventResult.handled;
      case 'projects.enrichClipboard':
        unawaited(_enrichClipboard());
        return KeyEventResult.handled;
      case 'projects.previewEnrichment':
        unawaited(_previewEnrichment());
        return KeyEventResult.handled;
      case 'projects.pasteFilter':
        if (!_handles.list.hasListFocus) {
          // A text field in this region keeps its native paste.
          return KeyEventResult.ignored;
        }
        unawaited(_pasteIntoSearch());
        return KeyEventResult.handled;
      default:
        return KeyEventResult.ignored;
    }
  }

  void _clearSearch() {
    _search.clear();
    _projects.setQuery('');
    unawaited(_projects.submitQuery());
  }

  void _clearFilters() {
    _search.clear();
    _projects.clearFilters();
  }

  /// Ctrl+V on the list: the clipboard text replaces the search and applies
  /// at once, and the keyboard stays in the list.
  Future<void> _pasteIntoSearch() async {
    final text = await readClipboardSearchText(widget.api, widget.model);
    if (text == null || !mounted) {
      return;
    }
    _search.value = TextEditingValue(
      text: text,
      selection: TextSelection.collapsed(offset: text.length),
    );
    _projects.setQuery(text);
    await _projects.submitQuery();
    if (!mounted) {
      return;
    }
    keepListFocus(_handles);
    final count = _projects.totalCount;
    widget.api.announce(
      '${count == 1 ? '1 matching project' : '$count matching projects'} '
      'for $text',
      dynamic: true,
    );
  }

  /// Fetches the page that owns [index] and settles the pending row focus.
  Future<void> _ensureRow(int index) async {
    final result = await widget.model.ensureProjectRow(index);
    if (!mounted) return;
    switch (result.state) {
      case RowLoadState.ready:
        _handles.list.retryPending();
      case RowLoadState.failed:
        if (_handles.list.failPending(index)) {
          widget.api.announce(
            'Could not load row ${index + 1}: ${result.failure!.message}',
            dynamic: true,
          );
        }
      case RowLoadState.superseded:
        _handles.list.failPending(index);
    }
  }

  Future<void> _copyProjectId() async {
    final id = _projects.selectedProjectId;
    if (id == null) {
      widget.api.announce(
        'Select a project before copying its ID.',
        dynamic: true,
      );
      return;
    }
    await Clipboard.setData(ClipboardData(text: id));
    if (mounted) _copyFlash.flash();
    widget.api.announce('Project ID copied', clipId: 'project_id_copied');
  }

  /// The same handler Ctrl+E reaches: button and shortcut never diverge.
  Future<void> _enrichClipboard() => widget.model.enrichClipboard();

  /// Preview reads the clipboard and shows both texts; it never writes one.
  Future<void> _previewEnrichment() async {
    final preview = await widget.model.previewEnrichment();
    if (preview == null || !mounted) {
      return;
    }
    await widget.api.showModal<void>(
      CommandScope.enrichmentPreview,
      (context) => ViewerEnrichmentPreviewDialog(preview: preview),
    );
    if (mounted) {
      // Close returns to the control that started the preview.
      _previewFocus.requestFocus();
    }
  }

  // ---------------------------------------------------------------- build

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: widget.model,
      builder: (context, _) {
        final projects = _projects;
        return LayoutBuilder(
          builder: (context, constraints) {
            final hasPendingChange =
                widget.model.pendingRemoteChanges.isNotEmpty;
            final pendingBudget = hasPendingChange
                ? constraints.maxHeight * 0.25
                : 0.0;
            final status = _buildStatusLine(context, projects);
            final budget = viewerPaneBudgetFor(
              context,
              constraints.maxHeight - pendingBudget,
              footerShare: 0.5,
              statusHeight:
                  status?.heightFor(context, constraints.maxWidth) ?? 0,
            );
            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                ViewerPaneRegion(
                  key: const ValueKey<String>('projects-header'),
                  maxHeight: budget.header,
                  child: _buildFilters(context, projects),
                ),
                ViewerPaneRegion(
                  key: const ValueKey<String>('projects-status'),
                  maxHeight: budget.status,
                  child: status ?? const SizedBox.shrink(),
                ),
                if (hasPendingChange)
                  ViewerPaneRegion(
                    key: const ValueKey<String>('projects-pending'),
                    maxHeight: pendingBudget,
                    child: _buildPendingRemoteChange(context),
                  ),
                Expanded(
                  key: const ValueKey<String>('projects-list'),
                  child: _buildList(context, projects),
                ),
                ConstrainedBox(
                  key: const ValueKey<String>('projects-footer'),
                  constraints: BoxConstraints(
                    maxHeight: budget.footer < 0 ? 0 : budget.footer,
                  ),
                  child: _buildFooter(context, projects),
                ),
              ],
            );
          },
        );
      },
    );
  }

  // --------------------------------------------------------------- filters

  Widget _buildFilters(BuildContext context, ProjectController projects) {
    final handles = _handles;
    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 6, 12, 2),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          LayoutBuilder(
            builder: (context, constraints) {
              final scale = MediaQuery.textScalerOf(context).scale(14) / 14;
              final inline = constraints.maxWidth >= 440 * scale;
              return Wrap(
                spacing: 8,
                runSpacing: 4,
                crossAxisAlignment: WrapCrossAlignment.start,
                children: <Widget>[
                  SizedBox(
                    width: inline
                        ? constraints.maxWidth - 152 * scale
                        : constraints.maxWidth,
                    child: TextField(
                      controller: _search,
                      focusNode: handles.filterFocus,
                      onChanged: projects.setQuery,
                      onSubmitted: (_) => unawaited(projects.submitQuery()),
                      decoration: const InputDecoration(
                        labelText: 'Search projects (Ctrl+F)',
                        helperText: 'Search name, path or ID; use | for OR',
                        helperMaxLines: 2,
                        isDense: true,
                        border: OutlineInputBorder(),
                      ),
                    ),
                  ),
                  TextButton.icon(
                    onPressed: _clearSearch,
                    icon: const Icon(ViewerIcons.clearSearch),
                    label: const Text('Clear search'),
                  ),
                ],
              );
            },
          ),
          // Room for the search field's helper line before the next floating
          // label, and between wrapped runs of outlined fields.
          const SizedBox(height: 12),
          Wrap(
            spacing: 12,
            runSpacing: 12,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: <Widget>[
              SizedBox(
                width: 220,
                child: DropdownButtonFormField<ProjectStateFilter>(
                  initialValue: projects.stateFilter,
                  focusNode: _stateFocus,
                  isDense: true,
                  // The pane can be narrow and the text scale can be 200%;
                  // the value shortens instead of overflowing the fixed box.
                  isExpanded: true,
                  decoration: const InputDecoration(
                    labelText: 'State filter (Alt+S)',
                    isDense: true,
                    border: OutlineInputBorder(),
                  ),
                  // The closed combo shows the value alone; the menu items keep
                  // their Alt+digit keys.
                  selectedItemBuilder: (context) => <Widget>[
                    for (final value in ProjectStateFilter.values)
                      Text(
                        value.label,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                      ),
                  ],
                  items: <DropdownMenuItem<ProjectStateFilter>>[
                    for (final value in ProjectStateFilter.values)
                      DropdownMenuItem<ProjectStateFilter>(
                        value: value,
                        child: Text(
                          "${value.label} (Alt+${value.index + 1})",
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                  ],
                  onChanged: (value) {
                    if (value != null) {
                      projects.setState(value);
                    }
                  },
                ),
              ),
              SizedBox(
                width: 210,
                child: DropdownButtonFormField<ProjectSort>(
                  initialValue: projects.sort,
                  focusNode: _sortFocus,
                  isDense: true,
                  isExpanded: true,
                  decoration: const InputDecoration(
                    labelText: 'Sort (Alt+O)',
                    isDense: true,
                    border: OutlineInputBorder(),
                  ),
                  items: <DropdownMenuItem<ProjectSort>>[
                    for (final value in ProjectSort.values)
                      DropdownMenuItem<ProjectSort>(
                        value: value,
                        child: Text(
                          value.label,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                  ],
                  onChanged: (value) {
                    if (value != null) {
                      projects.setSort(value);
                    }
                  },
                ),
              ),
              Tooltip(
                message: '${projects.direction.label}; reverse sort (Alt+I)',
                excludeFromSemantics: true,
                child: IconButton(
                  focusNode: _directionFocus,
                  icon: AnimatedRotation(
                    turns: projects.direction == SortDirection.ascending
                        ? 0
                        : .5,
                    duration: ViewerMotion.of(context, ViewerMotion.short),
                    curve: ViewerMotion.move,
                    child: Icon(
                      ViewerIcons.sortArrow,
                      semanticLabel:
                          '${projects.direction.label}; reverse sort (Alt+I)',
                    ),
                  ),
                  onPressed: () => projects.setDirection(
                    projects.direction == SortDirection.ascending
                        ? SortDirection.descending
                        : SortDirection.ascending,
                  ),
                ),
              ),
              Tooltip(
                message: 'Alt+C',
                child: TextButton.icon(
                  onPressed: _clearFilters,
                  icon: const Icon(ViewerIcons.clearFilters),
                  label: const Text('Clear filters'),
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }

  // -------------------------------------------------------------- status

  Widget _buildPendingRemoteChange(BuildContext context) {
    final receipt = widget.model.pendingRemoteChanges.first;
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 4),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: <Widget>[
          Text(
            _pendingRecoveryError ??
                'Pending remote change ${receipt.requestId}. Other writes are paused.',
            style: TextStyle(color: Theme.of(context).colorScheme.error),
          ),
          TextButton.icon(
            onPressed: () async {
              try {
                await widget.model.checkPendingRemoteChange(receipt.requestId);
                if (mounted) {
                  setState(() => _pendingRecoveryError = null);
                }
                widget.api.announce('Pending change checked', dynamic: true);
              } on ViewerFailure catch (failure) {
                if (mounted) {
                  setState(
                    () => _pendingRecoveryError =
                        'Pending ${receipt.requestId}: ${failure.message}',
                  );
                }
                widget.api.announce(
                  'Pending change check failed: ${failure.message}',
                  dynamic: true,
                );
              }
            },
            icon: const Icon(ViewerIcons.sync),
            label: const Text('Check pending change'),
          ),
        ],
      ),
    );
  }

  ViewerStatusLine? _buildStatusLine(
    BuildContext context,
    ProjectController projects,
  ) {
    final blocking = widget.model.startupError ?? projects.firstLoadError;
    if (blocking != null && !projects.hasConfirmedData) {
      // The failure view below carries the actionable message on its own.
      return null;
    }
    final segments = <String>[
      if (projects.isLoading && !projects.hasConfirmedData)
        'Loading projects'
      else if (projects.totalCount == 1)
        '1 matching project'
      else
        '${projects.totalCount} matching projects',
      if (projects.isLoading && projects.hasConfirmedData) 'Refreshing',
    ];
    final sampled = projects.sampledAtMs;
    if (sampled != null) {
      segments.add('sampled ${viewerTimestamp(context, sampled)}');
    }
    final failure = projects.refreshFailure;
    return ViewerStatusLine(
      text: segments.join('  |  '),
      detail: failure != null
          ? 'Refresh failed: ${failure.message} The rows below are the last '
                'confirmed data.'
          : projects.pageFailure != null
          ? 'Could not load rows: ${projects.pageFailure!.message} Press F5 to refresh.'
          : projects.notice ?? projects.unplacedLabel,
      warning: failure != null || projects.pageFailure != null,
    );
  }

  // ---------------------------------------------------------------- list

  Widget _buildList(BuildContext context, ProjectController projects) {
    final blocking = widget.model.startupError ?? projects.firstLoadError;
    if (blocking != null && !projects.hasConfirmedData) {
      claimFailureViewRegionFocus(widget.api, ViewerRegion.projects);
      return ViewerFailureView(
        failure: blocking,
        onRetry: () => unawaited(widget.model.retryStartup()),
      );
    }
    releaseFailureViewRegionFocus();
    final handles = _handles;
    final itemCount = projects.totalCount;
    final duplicates = _duplicateProjectNames(projects);
    return Focus(
      skipTraversal: true,
      onKeyEvent: (node, event) {
        if (event is! KeyDownEvent) return KeyEventResult.ignored;
        final index = handles.list.selectedIndex;
        final item = index == null ? null : projects.itemAt(index);
        if (item == null) return KeyEventResult.ignored;
        final keyboard = HardwareKeyboard.instance;
        if (event.logicalKey == LogicalKeyboardKey.contextMenu ||
            (event.logicalKey == LogicalKeyboardKey.f10 &&
                keyboard.isShiftPressed)) {
          unawaited(_showProjectMenu(context, item, index!));
          return KeyEventResult.handled;
        }
        final action = _projectActionForKey(event);
        if (action == null ||
            !_projectActionEnabled(
              action,
              item,
              widget.model.canArchiveProjects,
            )) {
          return KeyEventResult.ignored;
        }
        unawaited(_runProjectAction(item, index!, action));
        return KeyEventResult.handled;
      },
      child: AccessibleVirtualList(
        controller: handles.list,
        selectionSource: _ProjectSelectionSource(projects),
        onRowRequested: (index) => unawaited(_ensureRow(index)),
        itemCount: itemCount,
        motionKey: ListMotionKey(
          scope: 'projects',
          epoch: projects.resultEpoch,
        ),
        emptyIsTransient: projects.isLoading,
        itemExtent: viewerRowExtent(context, textLines: 3),
        listLabel: 'Projects',
        emptyLabel: projects.isLoading
            ? 'Loading projects'
            : 'No projects match these filters',
        emptyAction: projects.isLoading
            ? null
            : Tooltip(
                message: 'Alt+C',
                child: TextButton.icon(
                  onPressed: _clearFilters,
                  icon: const Icon(ViewerIcons.clearFilters),
                  label: const Text('Clear filters'),
                ),
              ),
        itemKeyBuilder: (index) => ValueKey<String>(
          projects.itemAt(index)?.projectId ?? 'projects-row-$index',
        ),
        rowSemanticsBuilder: (index) {
          final item = projects.itemAt(index);
          if (item == null) {
            return AccessibleRowSemantics(
              label: 'Project row ${index + 1} is not loaded yet',
              value: viewerRowPosition(index, itemCount),
            );
          }
          return AccessibleRowSemantics(
            label: viewerProjectRowLabel(
              context,
              item,
              includeRoot: duplicates.contains(item.name),
            ),
            value: viewerRowPosition(index, itemCount),
          );
        },
        isRowReady: projects.isRowReady,
        onPendingRowSlow: (index) => widget.api.announceProgress(
          'Loading row ${index + 1}',
          clipId: 'loading',
        ),
        onSelectedIndexChanged: _onRowSelected,
        onActivate: _onRowActivated,
        excludeRowChildSemantics: false,
        rowBuilder: (context, index, selected) {
          final item = projects.itemAt(index);
          if (item == null) {
            return const _ProjectRowPlaceholder();
          }
          return _ProjectRowTile(
            item: item,
            compact: false,
            onMenu: (rowContext) =>
                unawaited(_showProjectMenu(rowContext, item, index)),
          );
        },
      ),
    );
  }

  Future<void> _showProjectMenu(
    BuildContext anchor,
    ProjectItem item,
    int index,
  ) async {
    final overlay =
        Overlay.of(context).context.findRenderObject()! as RenderBox;
    final box = anchor.findRenderObject()! as RenderBox;
    final origin = box.localToGlobal(Offset.zero, ancestor: overlay);
    final action = await showMenu<_ProjectMenuAction>(
      context: context,
      requestFocus: true,
      // Dismiss instantly so a lingering exit route cannot overlap post-menu
      // focus restoration and enrichment semantics updates (Flutter #175041).
      popUpAnimationStyle: AnimationStyle.noAnimation,
      position: RelativeRect.fromRect(
        origin & Size(box.size.width, 24),
        Offset.zero & overlay.size,
      ),
      items: [
        for (final action in _ProjectMenuAction.values)
          _ProjectActionMenuItem(
            action: action,
            item: item,
            canArchive: widget.model.canArchiveProjects,
          ),
      ],
    );
    if (!mounted) return;
    _handles.list.focusRegion();
    if (action != null) await _runProjectAction(item, index, action);
  }

  Future<void> _runProjectAction(
    ProjectItem item,
    int index,
    _ProjectMenuAction action,
  ) async {
    final root = item.roots.isEmpty ? null : item.roots.first;
    try {
      switch (action) {
        case _ProjectMenuAction.explorer:
        case _ProjectMenuAction.alacritty:
        case _ProjectMenuAction.terminal:
          if (root == null) return;
          await _projectLauncher.open(switch (action) {
            _ProjectMenuAction.explorer => ProjectLaunchTarget.explorer,
            _ProjectMenuAction.alacritty => ProjectLaunchTarget.alacritty,
            _ => ProjectLaunchTarget.terminal,
          }, root);
          return;
        case _ProjectMenuAction.copyPath:
          if (root == null) return;
          await Clipboard.setData(ClipboardData(text: viewerDisplayPath(root)));
          widget.api.announce('Project path copied', dynamic: true);
          return;
        case _ProjectMenuAction.archive:
          final changed = await widget.model.setProjectArchived(
            item,
            archived: item.archivedAtMs == null,
          );
          if (!changed) return;
          widget.api.announce(
            item.archivedAtMs == null
                ? '${item.name} archived'
                : '${item.name} unarchived',
            dynamic: true,
          );
          return;
        case _ProjectMenuAction.copyId:
          await Clipboard.setData(ClipboardData(text: item.projectId));
          widget.api.announce('Project ID copied', dynamic: true);
          return;
        case _ProjectMenuAction.enrich:
          if (await widget.model.selectProjectRow(index)) {
            await widget.model.enrichClipboard();
          }
          return;
      }
    } on Object catch (error) {
      widget.api.announce('Project action failed: $error', dynamic: true);
    }
  }

  void _onRowSelected(int index) {
    unawaited(_selectRow(index));
  }

  /// Arrow navigation runs the dirty-draft guard first; a refusal puts the
  /// highlight back on the project the open editor still edits (spec.md 7).
  Future<void> _selectRow(int index) async {
    final moved = await widget.model.selectProjectRow(index);
    if (!mounted) {
      return;
    }
    if (!moved) {
      _restoreRowSelection(index);
      return;
    }
    await _ensureRow(index);
  }

  /// Puts the list highlight back where the model still is after a refusal.
  void _restoreRowSelection(int refusedIndex) {
    _handles.list.refuseMove(
      refusedIndex,
      widget.model.projectList.selectedIndex,
    );
  }

  void _onRowActivated(int index) {
    unawaited(_activateRow(index));
  }

  Future<void> _activateRow(int index) async {
    if (!await widget.model.selectProjectRow(index)) {
      if (mounted) {
        _restoreRowSelection(index);
      }
      return;
    }
    if (!mounted) {
      return;
    }
    await _ensureRow(index);
    if (!mounted) {
      return;
    }
    if (widget.api.isReducedLayout) {
      // In a reduced layout the Tasks pane replaces this one, so opening a
      // project has to reveal it. The full layout keeps the focus here.
      widget.api.revealRegion(ViewerRegion.tasks);
    }
  }

  /// Names that appear more than once among the rows the viewer has loaded.
  ///
  /// Those rows carry their distinguishing root inside the accessible name;
  /// unique names stay short because the summary always shows every root.
  Set<String> _duplicateProjectNames(ProjectController projects) {
    final counts = <String, int>{};
    for (var index = 0; index < projects.totalCount; index++) {
      final item = projects.itemAt(index);
      if (item == null) {
        continue;
      }
      counts[item.name] = (counts[item.name] ?? 0) + 1;
    }
    return <String>{
      for (final entry in counts.entries)
        if (entry.value > 1) entry.key,
    };
  }

  // -------------------------------------------------------------- summary

  /// The selected-project footer: its details scroll, its actions stay put.
  ///
  /// The action row is laid out first, capped at 70% of the footer, and
  /// pinned under the scrolling details, so Copy project ID and the
  /// clipboard actions stay on screen in a 720-pixel window. A pane too
  /// narrow for them scrolls the actions within their cap instead of
  /// overflowing.
  Widget _buildFooter(BuildContext context, ProjectController projects) {
    final item = projects.selectedItem;
    return FocusTraversalGroup(
      policy: WidgetOrderTraversalPolicy(),
      child: Semantics(
        container: true,
        explicitChildNodes: true,
        child: LayoutBuilder(
          builder: (context, constraints) => Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: <Widget>[
              if (projects.totalCount > 0)
                const ViewerRule(key: ValueKey<String>('projects-footer-rule')),
              Flexible(
                key: const ValueKey<String>('projects-footer-summary'),
                child: _selectableSummary(item),
              ),
              ConstrainedBox(
                key: const ValueKey<String>('projects-footer-actions'),
                constraints: BoxConstraints(
                  maxHeight: constraints.maxHeight.isFinite
                      ? constraints.maxHeight * 0.7
                      : double.infinity,
                ),
                child: SingleChildScrollView(
                  padding: const EdgeInsets.fromLTRB(
                    ViewerSpace.m,
                    ViewerSpace.xs,
                    ViewerSpace.m,
                    ViewerSpace.xs,
                  ),
                  child: _buildClipboardActions(context, projects, item),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _selectableSummary(ProjectItem? item) => ListenableBuilder(
    listenable: _summaryFocus,
    builder: (context, child) {
      final focused = _summaryFocus.hasPrimaryFocus;
      // SelectableRegion excludes its focus from semantics.
      // Expose that same focus on the visible scrolling area.
      return Semantics(
        container: true,
        explicitChildNodes: true,
        focusable: true,
        focused: focused,
        onFocus: _summaryFocus.requestFocus,
        label: item == null
            ? 'Project summary. No project selected'
            : 'Project summary. ${item.displayName}',
        child: DecoratedBox(
          position: DecorationPosition.foreground,
          decoration: BoxDecoration(
            border: focused
                ? Border.all(
                    color: Theme.of(context).colorScheme.onSurface,
                    width: 2,
                  )
                : null,
          ),
          child: child,
        ),
      );
    },
    child: SingleChildScrollView(
      padding: const EdgeInsets.fromLTRB(
        ViewerSpace.m,
        ViewerSpace.xs,
        ViewerSpace.m,
        ViewerSpace.xs,
      ),
      child: SelectionArea(
        focusNode: _summaryFocus,
        child: _buildSummary(context, item),
      ),
    ),
  );

  Widget _buildSummary(BuildContext context, ProjectItem? item) {
    final theme = Theme.of(context);
    final stats = item?.stats;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        Semantics(
          header: true,
          child: Text('Selected project', style: theme.textTheme.titleSmall),
        ),
        const SizedBox(height: ViewerSpace.xs),
        if (item == null)
          Text(
            'No project is selected. Choose a row to see its statistics and '
            'bound roots.',
            style: theme.textTheme.bodySmall,
          )
        else ...<Widget>[
          Text(item.displayName, style: theme.textTheme.bodyMedium),
          const SizedBox(height: ViewerSpace.xs),
          Table(
            columnWidths: const <int, TableColumnWidth>{
              0: IntrinsicColumnWidth(),
              1: FlexColumnWidth(),
            },
            children: <TableRow>[
              if (item.projectKey != null)
                _summaryRow(context, 'Key', item.projectKey!),
              _summaryRow(
                context,
                'Counts',
                stats == null
                    ? 'Unavailable: '
                          '${item.error?.message ?? 'project statistics '
                                  'could not be loaded'}'
                    : '${stats.open} open / ${stats.total} total / '
                          '${stats.blocked} blocked',
              ),
              _summaryRow(
                context,
                'Progress',
                stats == null || stats.progressPercent == null
                    ? 'Not applicable'
                    : '${viewerPercent(stats.progressPercent!)} percent',
              ),
              _summaryRow(
                context,
                'Started',
                stats?.startedMs == null
                    ? 'No recorded tasks'
                    : '${viewerDate(context, stats!.startedMs!)} '
                          '(first task)',
              ),
              _summaryRow(
                context,
                'Last task write',
                _summaryTimestamp(context, stats?.lastWriteMs),
              ),
              _summaryRow(
                context,
                'Sampled',
                viewerTimestamp(context, item.sampledAtMs),
              ),
              _summaryRow(context, 'UUID', item.projectId),
              if (item.roots.isEmpty)
                _summaryRow(context, 'Root', 'No bound root')
              else
                for (final (index, root) in item.roots.indexed)
                  _summaryRow(
                    context,
                    item.roots.length == 1 ? 'Root' : 'Root ${index + 1}',
                    viewerDisplayPath(root),
                  ),
            ],
          ),
        ],
      ],
    );
  }

  /// The selected project's toolbar.
  ///
  /// Both clipboard buttons stay in place when they cannot act, so the reason
  /// is readable instead of hidden in a missing control (spec.md section 8).
  Widget _buildClipboardActions(
    BuildContext context,
    ProjectController projects,
    ProjectItem? item,
  ) {
    final reason = widget.model.clipboardBlockedReason;
    final busy = widget.model.clipboard.isRunning;
    final canEnrich = reason == null && !busy;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: <Widget>[
        Wrap(
          spacing: ViewerSpace.s,
          runSpacing: ViewerSpace.xs,
          children: <Widget>[
            // One primary action; the rest are tonal, and every label names
            // its shortcut. Keys keep each button's semantics node pinned when
            // Retry appears or disappears.
            FilledButton.icon(
              key: const ValueKey<String>('projects-copy-id'),
              onPressed: item == null
                  ? null
                  : () => unawaited(_copyProjectId()),
              icon: ViewerFlashIcon(controller: _copyFlash),
              label: const Text('Copy project ID (Alt+Y)'),
            ),
            if (item != null && item.stats == null)
              FilledButton.tonalIcon(
                key: const ValueKey<String>('projects-retry'),
                onPressed: () => unawaited(projects.retry()),
                icon: const Icon(ViewerIcons.retry),
                label: const Text('Retry'),
              ),
            Tooltip(
              key: const ValueKey<String>('projects-enrich-clipboard'),
              message:
                  reason ??
                  'Enrich the clipboard in ${item?.name ?? 'the selected '
                          'project'} and write the result back.',
              child: FilledButton.tonalIcon(
                onPressed: canEnrich
                    ? () => unawaited(_enrichClipboard())
                    : null,
                icon: const Icon(ViewerIcons.enrich),
                label: const Text('Enrich clipboard (Alt+E)'),
              ),
            ),
            Tooltip(
              key: const ValueKey<String>('projects-preview-enrichment'),
              message:
                  reason ?? 'Preview enrichment without writing the clipboard.',
              child: FilledButton.tonalIcon(
                focusNode: _previewFocus,
                onPressed: canEnrich
                    ? () => unawaited(_previewEnrichment())
                    : null,
                icon: const Icon(ViewerIcons.preview),
                label: const Text('Preview enrichment (Alt+P)'),
              ),
            ),
          ],
        ),
        // The reason follows the buttons, so it never pushes them off a
        // short footer; each disabled button's tooltip repeats it.
        if (reason != null)
          Padding(
            key: const ValueKey<String>('projects-clipboard-reason'),
            padding: const EdgeInsets.only(top: ViewerSpace.xs),
            child: Text(
              reason,
              style: Theme.of(context).textTheme.bodySmall
                  ?.copyWith(color: Theme.of(context).colorScheme.error),
            ),
          ),
      ],
    );
  }

  /// One label/value pair; a screen reader hears "label: value" once.
  TableRow _summaryRow(BuildContext context, String label, String value) {
    final theme = Theme.of(context);
    return TableRow(
      children: <Widget>[
        Padding(
          padding: const EdgeInsets.only(top: 2, right: ViewerSpace.m),
          child: ExcludeSemantics(
            child: Text(
              label,
              style: theme.textTheme.bodySmall?.copyWith(
                color: theme.colorScheme.onSurfaceVariant,
              ),
            ),
          ),
        ),
        Padding(
          padding: const EdgeInsets.only(top: 2),
          child: Semantics(
            label: '$label: $value',
            excludeSemantics: true,
            child: Text(value, style: theme.textTheme.bodySmall),
          ),
        ),
      ],
    );
  }

  String _summaryTimestamp(BuildContext context, int? epochMs) =>
      epochMs == null ? 'No recorded tasks' : viewerTimestamp(context, epochMs);
}

/// One project row: name with progress, counts with the primary root, and (in
/// the expanded density) both dates.
enum _ProjectMenuAction {
  explorer,
  alacritty,
  terminal,
  copyPath,
  archive,
  copyId,
  enrich,
}

class _ProjectRowTile extends StatelessWidget {
  const _ProjectRowTile({
    required this.item,
    required this.compact,
    required this.onMenu,
  });

  final ProjectItem item;
  final bool compact;
  final ValueChanged<BuildContext> onMenu;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final stats = item.stats;
    final progress = stats?.progressPercent;
    final progressText = stats == null
        ? 'Unavailable'
        : progress == null
        ? 'Not applicable'
        : '${viewerPercent(progress)}% complete';
    final counts = stats == null
        ? (item.error?.message ?? 'Statistics unavailable')
        : '${stats.open} open / ${stats.total} total / ${stats.blocked} blocked';
    final root = item.roots.isEmpty
        ? 'No bound root'
        : viewerDisplayPath(item.roots.first);
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onSecondaryTap: () => onMenu(context),
      excludeFromSemantics: true,
      child: Container(
        padding: const EdgeInsets.fromLTRB(12, 6, 8, 6),
        child: Row(
          children: <Widget>[
            Expanded(
              child: ExcludeSemantics(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: <Widget>[
                    // The progress keeps its natural width up to half the
                    // row; only a very narrow pane shortens it.
                    LayoutBuilder(
                      builder: (context, constraints) => Row(
                        children: <Widget>[
                          Expanded(
                            child: Text(
                              item.displayName,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: theme.textTheme.bodyMedium,
                            ),
                          ),
                          const SizedBox(width: 8),
                          ConstrainedBox(
                            constraints: BoxConstraints(
                              maxWidth: constraints.maxWidth / 2,
                            ),
                            child: Text(
                              progressText,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: theme.textTheme.bodySmall,
                            ),
                          ),
                        ],
                      ),
                    ),
                    Row(
                      children: <Widget>[
                        Expanded(
                          child: Text(
                            counts,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: theme.textTheme.bodySmall,
                          ),
                        ),
                        const SizedBox(width: 8),
                        Flexible(
                          child: Text(
                            root,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            textAlign: TextAlign.right,
                            style: theme.textTheme.bodySmall,
                          ),
                        ),
                      ],
                    ),
                    if (!compact)
                      Text(
                        'Started (first task): '
                        '${stats?.startedMs == null ? 'No recorded tasks' : viewerDate(context, stats!.startedMs!)}'
                        '   Last task write: '
                        '${stats?.lastWriteMs == null ? 'No recorded tasks' : viewerTimestamp(context, stats!.lastWriteMs!)}',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: theme.textTheme.bodySmall,
                      ),
                  ],
                ),
              ),
            ),
            const SizedBox(width: 8),
            // A full 32px outlined target, centred on the row, never touching
            // the progress text (design.md section 4).
            Tooltip(
              message: 'Actions for ${item.name}',
              excludeFromSemantics: true,
              child: IconButton.outlined(
                constraints: const BoxConstraints.tightFor(
                  width: 32,
                  height: 32,
                ),
                padding: EdgeInsets.zero,
                iconSize: 18,
                onPressed: () => onMenu(context),
                icon: Icon(
                  ViewerIcons.more,
                  semanticLabel: 'Actions for ${item.name}',
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

_ProjectMenuAction? _projectActionForKey(KeyEvent event) {
  final keyboard = HardwareKeyboard.instance;
  if (event is! KeyDownEvent ||
      keyboard.isControlPressed ||
      keyboard.isAltPressed ||
      keyboard.isMetaPressed ||
      keyboard.isShiftPressed) {
    return null;
  }
  return switch (event.logicalKey) {
    LogicalKeyboardKey.keyE => _ProjectMenuAction.explorer,
    LogicalKeyboardKey.keyR => _ProjectMenuAction.alacritty,
    LogicalKeyboardKey.keyT => _ProjectMenuAction.terminal,
    LogicalKeyboardKey.keyF => _ProjectMenuAction.copyPath,
    LogicalKeyboardKey.keyA => _ProjectMenuAction.archive,
    LogicalKeyboardKey.keyD => _ProjectMenuAction.copyId,
    LogicalKeyboardKey.keyC => _ProjectMenuAction.enrich,
    _ => null,
  };
}

bool _projectActionEnabled(
  _ProjectMenuAction action,
  ProjectItem item,
  bool canArchive,
) => switch (action) {
  _ProjectMenuAction.explorer ||
  _ProjectMenuAction.alacritty ||
  _ProjectMenuAction.terminal ||
  _ProjectMenuAction.copyPath => item.roots.isNotEmpty,
  _ProjectMenuAction.archive => canArchive,
  _ProjectMenuAction.copyId => true,
  _ProjectMenuAction.enrich => item.isAvailable,
};

class _ProjectActionMenuItem extends PopupMenuItem<_ProjectMenuAction> {
  _ProjectActionMenuItem({
    required this.action,
    required this.item,
    required this.canArchive,
  }) : super(
         value: action,
         enabled: _projectActionEnabled(action, item, canArchive),
         height: 36,
         child: Text(switch (action) {
           _ProjectMenuAction.explorer => 'Open in Explorer (E)',
           _ProjectMenuAction.alacritty => 'Open in Alacritty (R)',
           _ProjectMenuAction.terminal => 'Open in Terminal (T)',
           _ProjectMenuAction.copyPath => 'Copy path (F)',
           _ProjectMenuAction.archive =>
             item.archivedAtMs == null ? 'Archive (A)' : 'Unarchive (A)',
           _ProjectMenuAction.copyId => 'Copy project ID (D)',
           _ProjectMenuAction.enrich => 'Enrich clipboard (C)',
         }),
       );
  final _ProjectMenuAction action;
  final ProjectItem item;
  final bool canArchive;

  @override
  PopupMenuItemState<_ProjectMenuAction, _ProjectActionMenuItem>
  createState() => _ProjectActionMenuItemState();
}

class _ProjectActionMenuItemState
    extends PopupMenuItemState<_ProjectMenuAction, _ProjectActionMenuItem> {
  @override
  Widget build(BuildContext context) => Focus(
    autofocus: widget.action == _ProjectMenuAction.explorer,
    skipTraversal: true,
    onKeyEvent: (node, event) {
      final activateInitial =
          node.hasPrimaryFocus &&
          event is KeyDownEvent &&
          (event.logicalKey == LogicalKeyboardKey.enter ||
              event.logicalKey == LogicalKeyboardKey.space);
      final action = activateInitial
          ? widget.action
          : _projectActionForKey(event);
      if (action == null) return KeyEventResult.ignored;
      if (_projectActionEnabled(action, widget.item, widget.canArchive)) {
        Navigator.of(context).pop(action);
      }
      return KeyEventResult.handled;
    },
    child: super.build(context),
  );
}

/// A row the viewer has not fetched yet; it never invents project identity.
class _ProjectRowPlaceholder extends StatelessWidget {
  const _ProjectRowPlaceholder();

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
      alignment: Alignment.centerLeft,
      child: Text(
        'Loading row',
        style: theme.textTheme.bodySmall?.copyWith(color: theme.disabledColor),
      ),
    );
  }
}
