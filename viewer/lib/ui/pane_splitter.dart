import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';

/// Bevelled pane boundary with pointer and keyboard resizing.
class PaneSplitter extends StatefulWidget {
  const PaneSplitter({
    super.key,
    required this.label,
    required this.pixelsPerUnit,
    required this.positionPercent,
    required this.onResize,
    required this.onResizeEnd,
  });
  final String label;
  final double pixelsPerUnit;

  /// Position after a proposed horizontal movement, including pane limits.
  final int Function(double delta) positionPercent;
  final ValueChanged<double> onResize;
  final VoidCallback onResizeEnd;
  @override
  State<PaneSplitter> createState() => _PaneSplitterState();
}

class _PaneSplitterState extends State<PaneSplitter> {
  double get _keyStep => math.max(20, widget.pixelsPerUnit);
  bool _focused = false;
  double _pending = 0;
  void _step(double delta) {
    widget.onResize(delta);
    widget.onResizeEnd();
  }

  @override
  Widget build(BuildContext context) {
    final colors = Theme.of(context).colorScheme;
    return Semantics(
      container: true,
      // Windows otherwise exposes this as static text, which NVDA can use
      // as the description of the neighbouring pane when entering its list.
      slider: true,
      label: widget.label,
      value: '${widget.positionPercent(0)}%',
      increasedValue: '${widget.positionPercent(_keyStep)}%',
      decreasedValue: '${widget.positionPercent(-_keyStep)}%',
      hint: 'Drag or use Left and Right arrow keys to resize panels',
      onIncrease: () => _step(_keyStep),
      onDecrease: () => _step(-_keyStep),
      child: Focus(
        onFocusChange: (value) => setState(() => _focused = value),
        onKeyEvent: (node, event) {
          if (event is KeyDownEvent || event is KeyRepeatEvent) {
            if (event.logicalKey == LogicalKeyboardKey.arrowLeft) {
              _step(-_keyStep);
              return KeyEventResult.handled;
            }
            if (event.logicalKey == LogicalKeyboardKey.arrowRight) {
              _step(_keyStep);
              return KeyEventResult.handled;
            }
          }
          return KeyEventResult.ignored;
        },
        child: MouseRegion(
          cursor: SystemMouseCursors.resizeColumn,
          child: Tooltip(
            message: widget.label,
            excludeFromSemantics: true,
            child: GestureDetector(
              behavior: HitTestBehavior.opaque,
              onHorizontalDragStart: (_) => _pending = 0,
              onHorizontalDragUpdate: (event) {
                _pending += event.delta.dx;
                if (_pending.abs() >= math.max(16, widget.pixelsPerUnit / 2)) {
                  widget.onResize(_pending);
                  _pending = 0;
                }
              },
              onHorizontalDragEnd: (_) {
                if (_pending != 0) widget.onResize(_pending);
                widget.onResizeEnd();
              },
              child: Container(
                width: 8,
                decoration: BoxDecoration(
                  color: _focused
                      ? colors.primary
                      : colors.surfaceContainerHighest,
                  border: Border(
                    left: BorderSide(color: colors.outline, width: 2),
                    right: BorderSide(color: colors.surface, width: 2),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
