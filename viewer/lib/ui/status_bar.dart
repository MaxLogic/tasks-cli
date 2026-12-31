/// The persistent Status region.
///
/// Exactly one channel speaks per event: a Bella clip, or one live announcement
/// (viewer/spec.md section 9.1). The full text always stays readable.
library;

import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/semantics.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../controllers/announcement_controller.dart';
import 'viewer_icons.dart';

/// Focusable, readable status area with an optional single live region.
class StatusBar extends StatefulWidget {
  const StatusBar({
    super.key,
    required this.controller,
    this.onRetry,
    this.onDetails,
    this.focusNode,
  });

  final AnnouncementController controller;

  /// Shown only while an operation can be retried.
  final VoidCallback? onRetry;

  /// Shown only while there are details to read.
  final VoidCallback? onDetails;

  final FocusNode? focusNode;

  @override
  State<StatusBar> createState() => _StatusBarState();
}

class _StatusBarState extends State<StatusBar> {
  static const _windows = MethodChannel('tasks_viewer/announcements');
  String _liveText = '';
  String _lastLiveSource = '';
  int _lastRevision = -1;
  bool _flip = false;

  /// The live region is the fallback where explicit announcements are
  /// unsupported or discouraged.
  bool _supportsAnnounce = false;

  @override
  void initState() {
    super.initState();
    widget.controller.addListener(_onAnnouncementChanged);
    _onAnnouncementChanged();
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _supportsAnnounce = MediaQuery.supportsAnnounceOf(context);
  }

  @override
  void didUpdateWidget(covariant StatusBar oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.controller != widget.controller) {
      oldWidget.controller.removeListener(_onAnnouncementChanged);
      widget.controller.addListener(_onAnnouncementChanged);
    }
  }

  @override
  void dispose() {
    widget.controller.removeListener(_onAnnouncementChanged);
    super.dispose();
  }

  void _onAnnouncementChanged() {
    final revision = widget.controller.liveRegionRevision;
    final text = widget.controller.liveRegionText ?? '';
    if (revision != _lastRevision) {
      _lastRevision = revision;
      if (text.isNotEmpty && text == _lastLiveSource) {
        // A repeated identical message must still fire exactly once.
        _flip = !_flip;
        _liveText = _flip ? '$text\u200B' : text;
      } else {
        _liveText = text;
      }
      _lastLiveSource = text;
      if (_supportsAnnounce && text.isNotEmpty) {
        if (widget.controller.liveRegionIsProgress &&
            defaultTargetPlatform == TargetPlatform.windows) {
          unawaited(_announceWindowsProgress(text));
        } else {
          SemanticsService.sendAnnouncement(
            View.of(context),
            text,
            Directionality.maybeOf(context) ?? TextDirection.ltr,
          );
        }
      }
    }
    if (mounted) {
      setState(() {});
    }
  }

  // Flutter on Windows reuses a single mutable MSAA alert. A slow reader
  // could resolve both progress and completion to the final text. UIA
  // notifications carry the progress string with the event instead.
  Future<void> _announceWindowsProgress(String text) async {
    try {
      await _windows.invokeMethod<void>('progress', text);
    } on PlatformException catch (error) {
      debugPrint('Windows progress notification failed (${error.code}).');
    } on MissingPluginException {
      // Keep the text readable. Replaying into MSAA could duplicate a result.
      debugPrint('Windows progress notifications unavailable.');
    }
  }

  @override
  Widget build(BuildContext context) {
    final controller = widget.controller;
    final statusText = controller.statusText;
    final isLive =
        !_supportsAnnounce &&
        controller.liveRegionText != null &&
        _liveText.isNotEmpty;
    final text = Text(
      statusText,
      style: Theme.of(context).textTheme.bodyMedium,
    );
    return Focus(
      focusNode: widget.focusNode,
      includeSemantics: false,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: <Widget>[
            Expanded(
              // Keep one permanent Semantics node mounted across live/non-live
              // transitions so Windows AccessibilityBridge never reparents the
              // status text (upstream Flutter #175041).
              child: Builder(
                builder: (context) {
                  final node = Focus.of(context);
                  final label = isLive ? _liveText : statusText;
                  return Semantics(
                    key: const ValueKey<String>('status-bar-text'),
                    container: true,
                    focusable: node.canRequestFocus,
                    focused: node.hasPrimaryFocus,
                    onFocus: node.requestFocus,
                    liveRegion: isLive,
                    label: label.isEmpty
                        ? 'Status'
                        : node.hasPrimaryFocus
                        ? 'Status. $label'
                        : label,
                    excludeSemantics: true,
                    child: text,
                  );
                },
              ),
            ),
            if (controller.audioWarnings.isNotEmpty)
              Padding(
                key: const ValueKey<String>('status-bar-audio-warnings'),
                padding: const EdgeInsets.only(left: 8),
                child: Text(
                  'Audio warning (${controller.audioWarnings.length})',
                  style: Theme.of(context).textTheme.bodySmall,
                ),
              ),
            if (widget.onDetails != null)
              TextButton.icon(
                key: const ValueKey<String>('status-bar-details'),
                onPressed: widget.onDetails,
                icon: const Icon(ViewerIcons.info),
                label: const Text('Details'),
              ),
            if (widget.onRetry != null)
              TextButton.icon(
                key: const ValueKey<String>('status-bar-retry'),
                onPressed: widget.onRetry,
                icon: const Icon(ViewerIcons.retry),
                label: const Text('Retry'),
              ),
          ],
        ),
      ),
    );
  }
}
