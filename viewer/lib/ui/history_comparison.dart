/// Historical values are read-only. Only the six editor fields can be staged.
library;

import 'dart:convert';

// ignore: deprecated_member_use
import 'package:flutter/material.dart';

import '../data/editor_models.dart';
import '../data/models.dart';

class HistoryVersion {
  HistoryVersion(this.label, this.values, this.attachments);

  final String label;
  final Map<EditorField, String> values;
  final String? attachments;

  factory HistoryVersion.current(TaskDetail detail, TaskEditFields fields) =>
      HistoryVersion('Current version ${detail.version}', {
        for (final field in EditorField.values) field: fields.textOf(field),
      }, detail.attachments.map((a) => 'A${a.id} ${a.name}').join('\n'));

  factory HistoryVersion.parse(
    String text,
    int task,
    HistoryEvent event,
    String? key,
  ) {
    final raw = jsonDecode(text);
    if (raw is! Map<String, dynamic> ||
        raw['id'] != task ||
        raw['version'] != event.resultingVersion) {
      throw const FormatException('No matching task snapshot.');
    }
    final values = <EditorField, String>{};
    for (final field in EditorField.values) {
      if (!raw.containsKey(field.wireName)) continue;
      final value = raw[field.wireName];
      values[field] = switch (field) {
        EditorField.labels
            when value is List &&
                value.every((v) => v is String && !v.contains(',')) =>
          value.join(', '),
        EditorField.deps
            when value is List && value.every((v) => v is int && v > 0) =>
          value
              .cast<int>()
              .map((id) => viewerCanonicalTaskId(id, key))
              .join(', '),
        EditorField.status when value == 'ready' => 'todo',
        EditorField.status when value == 'backlog' => 'draft',
        EditorField.status
            when value is String && viewerTaskStatuses.contains(value) =>
          value,
        EditorField.priority
            when value is String && viewerTaskPriorities.contains(value) =>
          value,
        EditorField.body || EditorField.title when value is String => value,
        _ => throw const FormatException('Invalid historical field.'),
      };
    }
    final files = raw['attachments'];
    return HistoryVersion(
      'Version ${event.resultingVersion}, event ${event.eventId}',
      values,
      files is List
          ? files
                .map(
                  (a) => a is Map ? 'A${a['id']} ${a['name']}' : a.toString(),
                )
                .join('\n')
          : null,
    );
  }

  String differences(HistoryVersion target) {
    final result = StringBuffer();
    void compare(String name, String? left, String? right) {
      if (left == right) return;
      String display(String? value) => value == null
          ? '(not recorded)'
          : value.isEmpty
          ? '(empty)'
          : value;
      result.writeln(
        '$name\n$label\n${display(left)}\n${target.label}\n${display(right)}\n',
      );
    }

    for (final field in EditorField.values) {
      compare(field.label, values[field], target.values[field]);
    }
    compare('Attachments (read only)', attachments, target.attachments);
    return result.isEmpty ? 'No field differences.' : result.toString();
  }
}

class HistoryComparisonDialog extends StatefulWidget {
  const HistoryComparisonDialog({
    super.key,
    required this.task,
    required this.source,
    required this.current,
    required this.events,
    required this.load,
  });
  final String task;
  final HistoryVersion source, current;
  final List<HistoryEvent> events;
  final Future<HistoryVersion> Function(HistoryEvent) load;

  @override
  State<HistoryComparisonDialog> createState() =>
      _HistoryComparisonDialogState();
}

class _HistoryComparisonDialogState extends State<HistoryComparisonDialog> {
  late final _text = TextEditingController(
    text: widget.source.differences(widget.current),
  );
  final _selected = <EditorField>{};
  int _target = 0;
  bool _loading = false;

  @override
  void dispose() {
    _text.dispose();
    super.dispose();
  }

  Future<void> _compare(int? id) async {
    if (id == null || id == _target) return;
    setState(() {
      _target = id;
      _selected.clear();
      _loading = id != 0;
      _text.text = _loading
          ? 'Loading snapshot…'
          : widget.source.differences(widget.current);
    });
    if (!_loading) return;
    String result;
    try {
      final target = await widget.load(
        widget.events.firstWhere((e) => e.eventId == id),
      );
      result = widget.source.differences(target);
    } on ViewerFailure catch (failure) {
      result = failure.message;
    } on FormatException {
      result = 'This event has no comparable task snapshot.';
    }
    if (mounted && _target == id) {
      setState(() {
        _loading = false;
        _text.text = result;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final source = widget.source;
    final available = source.values.keys
        .where((field) => source.values[field] != widget.current.values[field])
        .toList();
    return AlertDialog(
      title: Text('${widget.task} · ${source.label}'),
      scrollable: true,
      content: SizedBox(
        width: 620,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            DropdownButtonFormField<int>(
              initialValue: 0,
              autofocus: true,
              isExpanded: true,
              decoration: const InputDecoration(labelText: 'Compare with'),
              items: [
                DropdownMenuItem(value: 0, child: Text(widget.current.label)),
                for (final event in widget.events)
                  DropdownMenuItem(
                    value: event.eventId,
                    child: Text(
                      'Version ${event.resultingVersion}, event ${event.eventId}',
                    ),
                  ),
              ],
              onChanged: _loading ? null : _compare,
            ),
            const SizedBox(height: 12),
            TextField(
              readOnly: true,
              controller: _text,
              minLines: 2,
              maxLines: 9,
              decoration: const InputDecoration(
                labelText: 'Field differences',
                border: OutlineInputBorder(),
              ),
            ),
            const SizedBox(height: 12),
            if (_target != 0)
              const Text('Compare with the current version to restore fields.')
            else if (available.isNotEmpty) ...[
              const Text(
                'Choose fields to copy into the editor. Attachments stay unchanged. Ctrl+S saves the edit.',
              ),
              for (final field in available)
                CheckboxListTile(
                  title: Text('Restore ${field.label}'),
                  value: _selected.contains(field),
                  onChanged: (checked) => setState(() {
                    if (checked == true) {
                      _selected.add(field);
                    } else {
                      _selected.remove(field);
                    }
                  }),
                ),
              TextButton(
                onPressed: () => setState(() => _selected.addAll(available)),
                child: const Text('Select all changed fields'),
              ),
            ] else
              const Text(
                'No recorded editable fields differ from the current task.',
              ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.pop(context),
          child: const Text('Cancel'),
        ),
        FilledButton(
          onPressed: _selected.isEmpty
              ? null
              : () => Navigator.pop(context, {
                  for (final field in _selected) field: source.values[field]!,
                }),
          child: const Text('Review in editor'),
        ),
      ],
    );
  }
}
