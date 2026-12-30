/// Application root: window theme, in-app text size and the viewer shell.
///
/// Contract: viewer/spec.md sections 3 and 9, viewer/design.md sections 2 and
/// 3. The prototype workspace is injected so the same root serves the real data
/// client in later slices and synthetic panes in slice 1.
library;

import 'dart:async';

import 'package:material_ui/material_ui.dart';

import 'platform/motion_preference.dart';
import 'platform/viewer_window.dart';

import 'app_environment.dart';
import 'controllers/announcement_controller.dart';
import 'data/settings_draft.dart';
import 'data/models.dart';
import 'data/settings_store.dart';
import 'platform/crash_reporting.dart';
import 'platform/viewer_startup.dart';
import 'platform/window_state.dart';
import 'ui/app_shell.dart';
import 'ui/button_theme.dart';
import 'ui/prototype_workspace.dart';
import 'ui/real_workspace.dart';
import 'ui/workspace_model.dart';

/// Root widget of one viewer process.
class TasksViewerApp extends StatefulWidget {
  const TasksViewerApp({
    super.key,
    required this.environment,
    this.initialSettings = const ViewerSettingsDraft(),
    this.announcements,
    this.readers,
    this.readersFor,
    this.workspaceBuilder,
    this.drafts,
    this.closeGuard,
    this.startup,
    this.crashReporter,
    this.onSettingsPersist,
    this.windowsAnimationsEnabled,
  });

  final bool Function()? windowsAnimationsEnabled;

  /// Resolved paths and modes for this launch.
  final ViewerEnvironment environment;

  /// Preferences in effect before Settings is opened.
  final ViewerSettingsDraft initialSettings;

  /// Injected announcement channel. Tests pass their own double; when null the
  /// root owns a silent controller, so spoken feedback comes from the live
  /// region until the packaged Bella player lands in slice 7.
  final AnnouncementController? announcements;

  /// Real data readers. Null keeps the slice-1 prototype panes, which never
  /// touch a task store.
  final ViewerDataReader? readers;

  /// Builds the reader bundle for one environment. Settings uses it when the
  /// data root changes, so cached rows and selection start over instead of
  /// describing another store.
  final ViewerDataReader Function(ViewerEnvironment environment)? readersFor;

  /// Overrides the three panes the shell arranges; by default the root picks
  /// the prototype panes, or the real workspace when [readers] is set.
  final WorkspaceBuilder? workspaceBuilder;

  /// Recovery-draft persistence for the editor. Null keeps drafts in memory,
  /// which is what every test and the prototype workspace use; `main.dart`
  /// passes the settings-root store.
  final RecoveryDraftSink? drafts;

  /// Platform close hook, wired by `main.dart` to the window listener.
  final ViewerCloseGuard? closeGuard;

  /// Startup-registration surface; null when this build must not touch the
  /// real Startup folder (debug, test and `--test-mode` launches).
  final ViewerStartupController? startup;

  /// Optional opt-in crash-reporting coordinator.
  final ViewerCrashReporter? crashReporter;

  /// Persists a saved draft; a failure is reported in the status region.
  final Future<void> Function(ViewerSettingsDraft draft)? onSettingsPersist;

  @override
  State<TasksViewerApp> createState() => _TasksViewerAppState();
}

class _TasksViewerAppState extends State<TasksViewerApp>
    with WidgetsBindingObserver {
  late bool _windowsAnimationsEnabled =
      (widget.windowsAnimationsEnabled ?? readWindowsAnimationsEnabled)();
  bool get _motionOff =>
      _settings.animations == ViewerAnimations.off ||
      !_windowsAnimationsEnabled ||
      WidgetsBinding
          .instance
          .platformDispatcher
          .accessibilityFeatures
          .disableAnimations;
  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    viewerWindowFocus.addListener(_refreshMotion);
  }

  void _refreshMotion() {
    final enabled =
        (widget.windowsAnimationsEnabled ?? readWindowsAnimationsEnabled)();
    if (enabled != _windowsAnimationsEnabled && mounted) {
      setState(() => _windowsAnimationsEnabled = enabled);
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) _refreshMotion();
  }

  @override
  void didChangeAccessibilityFeatures() {
    if (mounted) setState(() {});
  }

  late final AnnouncementController _announcements =
      widget.announcements ??
      AnnouncementController(clipPlayer: SilentClipPlayer());
  late ViewerEnvironment _environment = widget.environment;
  late ViewerSettingsDraft _settings = widget.initialSettings;
  Future<void> _settingsWrite = Future<void>.value();
  late ViewerDataReader? _readers =
      widget.readers ?? widget.readersFor?.call(widget.environment);

  @override
  void dispose() {
    viewerWindowFocus.removeListener(_refreshMotion);
    WidgetsBinding.instance.removeObserver(this);
    if (widget.announcements == null) {
      _announcements.dispose();
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: viewerWindowTitle(),
      themeAnimationDuration: _motionOff
          ? Duration.zero
          : kThemeAnimationDuration,
      builder: (context, child) {
        final mq = MediaQuery.of(context);
        return MediaQuery(
          data: mq.copyWith(
            disableAnimations: _motionOff || mq.disableAnimations,
          ),
          child: child!,
        );
      },
      debugShowCheckedModeBanner: false,
      theme: _theme(
        Brightness.light,
        highContrast: _settings.themeMode == ViewerThemeMode.highContrastLight,
      ),
      darkTheme: _theme(
        Brightness.dark,
        highContrast: _settings.themeMode == ViewerThemeMode.highContrastDark,
      ),
      highContrastTheme: _theme(Brightness.light, highContrast: true),
      highContrastDarkTheme: _theme(Brightness.dark, highContrast: true),
      themeMode: switch (_settings.themeMode) {
        ViewerThemeMode.system => ThemeMode.system,
        ViewerThemeMode.light ||
        ViewerThemeMode.highContrastLight => ThemeMode.light,
        ViewerThemeMode.dark ||
        ViewerThemeMode.highContrastDark => ThemeMode.dark,
      },
      home: Builder(
        builder: (context) => MediaQuery(
          data: MediaQuery.of(context).copyWith(
            textScaler: viewerTextScaler(
              MediaQuery.textScalerOf(context),
              _settings.textScalePercent,
            ),
          ),
          child: _buildShell(),
        ),
      ),
    );
  }

  /// Automatic preference saves retain the stored paths, which can differ
  /// from the active launch arguments or discovered defaults. Only Settings
  /// can request a new connection after guarding the editor.
  void _applySettings(ViewerSettingsDraft draft, {required bool fromDialog}) {
    final connectionChanged =
        fromDialog && _environment.changesConnection(draft);
    setState(() {
      _settings = draft;
      if (connectionChanged) {
        // Every cached row and successful protocol probe belongs to the
        // previous CLI/store pair.
        _environment = _environment.withPaths(
          dataRoot: draft.dataRoot,
          tasksExe: draft.cliPath,
        );
        final build = widget.readersFor;
        if (build != null) {
          _readers = build(_environment);
        }
      }
    });
    unawaited(_persistSettings(draft));
    if (fromDialog) {
      unawaited(_applyStartupPreference(draft));
      unawaited(_applyCrashReportingPreference(draft));
    }
  }

  void _applyProjectPreferences(
    ProjectStateFilter state,
    ProjectSort sort,
    SortDirection direction,
  ) {
    final draft = _settings.copyWith(
      projectState: state,
      projectSort: sort,
      projectDirection: direction,
    );
    setState(() => _settings = draft);
    unawaited(_persistSettings(draft));
  }

  Future<void> _persistSettings(ViewerSettingsDraft draft) async {
    final persist = widget.onSettingsPersist;
    if (persist == null) {
      return;
    }
    final write = _settingsWrite.then((_) => persist(draft));
    _settingsWrite = write.then<void>((_) {}, onError: (Object _) {});
    try {
      await write;
    } on Object catch (error) {
      _announcements.announceStatus(
        'Settings could not be saved: $error. They stay in effect for this '
        'session only.',
        dynamic: true,
      );
    }
  }

  /// Startup registration is applied only when Settings is saved (spec 3.1).
  Future<void> _applyStartupPreference(ViewerSettingsDraft draft) async {
    final startup = widget.startup;
    if (startup == null) {
      return;
    }
    await startup.applyDesired(draft.startWithWindows);
  }

  Future<void> _applyCrashReportingPreference(ViewerSettingsDraft draft) async {
    final reporter = widget.crashReporter;
    if (reporter == null) {
      return;
    }
    await reporter.applyMode(draft.crashReporting);
  }

  Widget _buildShell() {
    final readers = _readers;
    final builder =
        widget.workspaceBuilder ??
        (readers == null ? buildPrototypeWorkspace : buildViewerWorkspace);
    if (readers == null) {
      return ViewerShell(
        environment: _environment,
        announcements: _announcements,
        initialSettings: _settings,
        workspaceBuilder: builder,
        startup: widget.startup,
        crashReporter: widget.crashReporter,
        actions: ViewerShellActions(onSettingsChanged: _applySettings),
      );
    }
    return ViewerWorkspaceHost(
      // A new CLI/store pair rebuilds the workspace, so selection, protocol
      // state and cached rows never describe the previous connection.
      key: ValueKey<(String?, String?)>((
        _environment.dataRoot,
        _environment.tasksExe,
      )),
      environment: _environment,
      readers: readers,
      announcements: _announcements,
      initialSettings: _settings,
      onSettingsChanged: _applySettings,
      onProjectPreferencesChanged: _applyProjectPreferences,
      startup: widget.startup,
      crashReporter: widget.crashReporter,
      drafts: widget.drafts,
      closeGuard: widget.closeGuard,
    );
  }

  ThemeData _theme(Brightness brightness, {bool highContrast = false}) =>
      viewerButtonTheme(
        ThemeData(
          colorScheme: ColorScheme.fromSeed(
            seedColor: Colors.indigo,
            brightness: brightness,
            contrastLevel: highContrast ? 1 : 0,
          ),
          dividerTheme: DividerThemeData(thickness: highContrast ? 2 : 1),
          dialogTheme: const DialogThemeData(barrierColor: Colors.black54),
          // The viewer's type scale: 13px secondary text stays readable on a
          // dense ultrawide layout, titles step down so three pane headings
          // fit. Row extents read these sizes (viewerRowExtent).
          textTheme: const TextTheme(
            bodySmall: TextStyle(fontSize: 13),
            bodyMedium: TextStyle(fontSize: 14),
            titleLarge: TextStyle(fontSize: 20),
          ),
        ),
        highContrast: highContrast,
        motionOff: _motionOff,
      );
}

/// Applies the in-app text-size choice on top of the platform text scale.
///
/// The shell resolves its pane breakpoints from the same value, so a larger
/// text size moves the layout to fewer panes instead of clipping content
/// (design.md sections 2 and 3).
TextScaler viewerTextScaler(TextScaler platform, int textScalePercent) {
  final factor = textScalePercent.clamp(50, 400) / 100;
  return TextScaler.linear(platform.scale(1) * factor);
}
