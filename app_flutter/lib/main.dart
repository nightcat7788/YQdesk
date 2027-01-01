import 'dart:async';
import 'dart:io';
import 'dart:ui' show FlutterView;

import 'package:material_ui/material_ui.dart';

import 'src/bridge/yq_ffi_bridge.dart';
import 'src/models/device_directory.dart';
import 'src/models/yq_state.dart';
import 'src/screens/home_shell.dart';
import 'src/screens/startup_error_screen.dart';
import 'src/screens/stream_screen.dart';
import 'src/theme/yq_theme.dart';
import 'src/widgets/dialogs.dart';

void main() {
  YqFfiBridge.preloadWindowsImage();
  WidgetsFlutterBinding.ensureInitialized();
  runApp(
    YqDeskApp(
      role: Platform.isWindows ? YqWindowRole.home : YqWindowRole.combined,
    ),
  );
}

enum YqWindowRole { combined, home }

class YqDeskApp extends StatefulWidget {
  const YqDeskApp({
    super.key,
    this.bridge,
    this.createBridge,
    this.initialThemeMode,
    this.role = YqWindowRole.combined,
  }) : assert(bridge == null || createBridge == null);

  final YqFfiBridge? bridge;

  /// A supplied bridge is caller-owned. A factory result is owned by the app.
  final FutureOr<YqFfiBridge> Function()? createBridge;
  final ThemeMode? initialThemeMode;
  final YqWindowRole role;

  @override
  State<YqDeskApp> createState() => _YqDeskAppState();
}

ThemeMode _parseThemeModeWire(String raw) {
  switch (raw.trim().toLowerCase()) {
    case 'light':
      return ThemeMode.light;
    case 'system':
      return ThemeMode.system;
    case 'dark':
      return ThemeMode.dark;
    default:
      return Platform.isAndroid || Platform.isIOS
          ? ThemeMode.system
          : ThemeMode.light;
  }
}

class _YqDeskAppState extends State<YqDeskApp> {
  final GlobalKey<NavigatorState> _navigatorKey = GlobalKey<NavigatorState>();
  late final YqFfiBridge _bridge;
  late final bool _ownsBridge;
  late ThemeMode _themeMode;
  late final _lightTheme = YqTheme.light();
  late final _darkTheme = YqTheme.dark();
  YqStartupFailure? _failure;
  bool _ready = false;
  bool _retrying = false;
  bool _themeManuallySet = false;
  YqRepairDestination? _repair;
  final _deviceSelection = HomeDeviceSelection();
  bool _lastSessionActive = false;
  YqPromptRequest? _lastPrompt;
  Object? _lastPinAlert;
  Object? _window;
  Timer? _opening;
  FlutterView? _sessionView;

  @override
  void initState() {
    super.initState();
    _ownsBridge = widget.bridge == null;
    _themeMode = widget.initialThemeMode ?? _parseThemeModeWire('');
    unawaited(_start());
  }

  Future<void> _start() async {
    var deferred = false;
    try {
      final FutureOr<YqFfiBridge> pending =
          widget.bridge ??
          widget.createBridge?.call() ??
          switch (Platform.operatingSystem) {
            'windows' => YqFfiBridge.createWindows(isActive: () => mounted),
            'android' => YqVideoTextureChannel.androidDataDirectory().then(
              (path) => YqFfiBridge.create(dataDir: path),
            ),
            _ => YqFfiBridge.create(),
          };
      if (pending is Future<YqFfiBridge>) {
        deferred = true;
        final bridge = await pending;
        if (!mounted) {
          if (_ownsBridge) bridge.dispose();
          return;
        }
        _bridge = bridge;
      } else {
        _bridge = pending;
      }
      _attachBridge();
    } on YqStartupFailure catch (failure) {
      _failure = failure;
    } catch (_) {
      // Platform exceptions may include private paths and native arguments.
      _failure = YqStartupFailure.initializationFailed;
    } finally {
      if (deferred && mounted && !_retrying) setState(() {});
    }
  }

  void _attachBridge() {
    _failure = null;
    _themeManuallySet = widget.initialThemeMode != null;
    _themeMode =
        widget.initialThemeMode ?? _parseThemeModeWire(_bridge.state.themeMode);
    _lastSessionActive = _bridge.state.session.isActive;
    _lastPrompt = _bridge.state.prompt;
    _lastPinAlert = _bridge.state.session.pinAlert;
    _bridge.addListener(_onBridgeChanged);
    _ready = true;
    if (widget.role == YqWindowRole.home) {
      _bridge.videoTexture.onSessionWindow = _windowEvent;
      _syncWindow();
    }
    if (Platform.isWindows &&
        widget.bridge == null &&
        widget.createBridge == null) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) unawaited(_bridge.videoTexture.markHomeFrame());
      });
    }
  }

  void _syncWindow() {
    final session = _bridge.state.session;
    if (!session.isActive) {
      _opening?.cancel();
      _opening = null;
      if (_window != null) {
        _window = null;
        _sessionView = null;
        _bridge.managingSessionWindow = false;
        // Unmount the View and its input client before destroying its HWND.
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) {
            unawaited(_bridge.videoTexture.sessionWindowAction('close'));
          }
        });
      }
      return;
    }
    final id = WidgetsBinding.instance.platformDispatcher.engineId;
    if (session.isHeadless || id == null) return;
    _bridge.managingSessionWindow = true;
    final token = _window = Object();
    _opening = Timer(const Duration(seconds: 10), () => _useInline(token));
    unawaited(_openView(id, token));
  }

  Future<void> _openView(int engineId, Object token) async {
    final channel = _bridge.videoTexture;
    final opened = await channel.sessionWindowAction('open:$engineId');
    if (!mounted || token != _window) return;
    final view = opened ? channel.sessionView : null;
    if (view == null) return _useInline(token);
    setState(() => _sessionView = view);
    await WidgetsBinding.instance.endOfFrame;
    if (!mounted || token != _window || view != _sessionView) return;
    if (!await channel.sessionWindowAction('ready')) return _useInline(token);
    if (!mounted || token != _window) return;
    _opening?.cancel();
    setState(() => _opening = null);
  }

  Future<void> _useInline(Object token) async {
    if (!mounted || token != _window) return;
    _opening?.cancel();
    if (_sessionView != null) {
      setState(() => _sessionView = null);
      await WidgetsBinding.instance.endOfFrame;
      if (!mounted || token != _window) return;
    }
    await _bridge.videoTexture.sessionWindowAction('close');
    if (!mounted || token != _window) return;
    setState(() {
      _window = null;
      _opening = null;
      _bridge.managingSessionWindow = false;
    });
  }

  void _windowEvent(String event) {
    final token = _window;
    if (event == 'failed' && token != null) unawaited(_useInline(token));
  }

  Future<void> _windowAction(String action) async {
    final token = _window;
    if (token == null || _opening != null) return;
    if (!await _bridge.videoTexture.sessionWindowAction(action)) {
      await _useInline(token);
    }
  }

  void _showDevices() {
    unawaited(_bridge.videoTexture.sessionWindowAction('home'));
  }

  void _repairSession(YqRepairDestination destination) {
    if (_bridge.state.session.phase != YqSessionPhase.error) return;
    if (_window != null) _showDevices();
    _repair = destination;
    _bridge.disconnectSession();
  }

  Future<void> _retry() async {
    if (_retrying || _failure == null) return;
    setState(() => _retrying = true);
    // Paint the busy state before the synchronous FFI initialization.
    await WidgetsBinding.instance.endOfFrame;
    if (!mounted) return;
    await _start();
    if (!mounted) return;
    setState(() => _retrying = false);
  }

  void _onBridgeChanged() {
    final st = _bridge.state;
    final isActive = st.session.isActive;
    var needsRebuild = false;

    if (!_themeManuallySet && st.themeMode.isNotEmpty) {
      final persisted = _parseThemeModeWire(st.themeMode);
      if (_themeMode != persisted) {
        _themeMode = persisted;
        needsRebuild = true;
      }
    }

    if (_lastSessionActive != isActive) {
      _lastSessionActive = isActive;
      if (widget.role == YqWindowRole.home) _syncWindow();
      if (isActive) {
        _repair = null;
      } else if (_bridge.startInDesktopPreview &&
          !_deviceSelection.hasSelection) {
        _repair ??= YqRepairDestination.devices;
      }
      needsRebuild = true;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted) return;
        final nav = _navigatorKey.currentState;
        if (nav == null) return;
        nav.popUntil(
          (route) => route is! DialogRoute && route is! RawDialogRoute,
        );
      });
    }
    if (_lastPrompt != st.prompt || _lastPinAlert != st.session.pinAlert) {
      final incoming = st.prompt?.requestId;
      if (incoming != null &&
          incoming != _lastPrompt?.requestId &&
          _opening == null &&
          (widget.role == YqWindowRole.home || Platform.isMacOS)) {
        // A failed focus request must not close a live session window.
        final action = _window == null ? 'home' : 'show';
        unawaited(_bridge.videoTexture.sessionWindowAction(action));
      } else if (st.session.pinAlert != null &&
          _lastPinAlert != st.session.pinAlert) {
        unawaited(_windowAction('show'));
      }
      _lastPrompt = st.prompt;
      _lastPinAlert = st.session.pinAlert;
      needsRebuild = true;
    }
    if (needsRebuild && mounted) {
      setState(() {});
    }
  }

  void _handleThemeModeChanged(ThemeMode mode) {
    _themeManuallySet = true;
    setState(() => _themeMode = mode);
    _bridge.saveThemeMode(mode);
  }

  @override
  void dispose() {
    if (_ready) {
      _opening?.cancel();
      if (widget.role == YqWindowRole.home) {
        _bridge.videoTexture.onSessionWindow = null;
        if (_window != null) {
          unawaited(_bridge.videoTexture.sessionWindowAction('close'));
        }
      }
      _bridge.removeListener(_onBridgeChanged);
      if (_ownsBridge) _bridge.dispose();
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final dark =
        _themeMode == ThemeMode.dark ||
        (_themeMode == ThemeMode.system &&
            MediaQuery.platformBrightnessOf(context) == Brightness.dark);
    final failure = _failure;
    if (!_ready && failure == null) {
      // Paint while mapping the DLL. Defer the navigator, theme generation,
      // asset decode and setup controls until the access checks finish.
      final palette = dark ? YqPalette.dark : YqPalette.light;
      return Directionality(
        textDirection: TextDirection.ltr,
        child: ColoredBox(
          key: const Key('startup_pending'),
          color: palette.canvasBg,
          child: Center(
            child: Text(
              '正在启动 YQdesk…',
              textAlign: TextAlign.center,
              style: TextStyle(
                fontFamily: YqTheme.uiFontFamily,
                fontFamilyFallback: YqTheme.cjkFontFallback,
                fontSize: 16,
                color: palette.textPrimary,
              ),
            ),
          ),
        ),
      );
    }
    final app = MaterialApp(
      navigatorKey: _navigatorKey,
      title: 'YQdesk',
      debugShowCheckedModeBanner: false,
      // Construct just the selected palette. System brightness changes
      // rebuild this widget via MediaQuery and keep the navigator intact.
      theme: dark ? _darkTheme : _lightTheme,
      darkTheme: dark ? _darkTheme : null,
      themeMode: _themeMode,
      home: failure != null
          ? YqStartupErrorScreen(
              failure: failure,
              retrying: _retrying,
              onRetry: _retry,
            )
          : _buildHome(),
    );
    if (widget.role != YqWindowRole.home) return app;
    final view = _sessionView;
    return ViewAnchor(
      view: view == null
          ? null
          : View(
              view: view,
              child: MaterialApp(
                title: 'YQdesk · 远控',
                debugShowCheckedModeBanner: false,
                theme: dark ? _darkTheme : _lightTheme,
                home: _buildHome(inSession: true),
              ),
            ),
      child: app,
    );
  }

  Widget _buildHome({bool inSession = false}) {
    final state = _bridge.state;
    final prompt = state.prompt;
    // The session window owns the approval dialogs while it is open.
    final hasModal =
        (inSession || _window == null) &&
        (prompt != null || state.session.pinAlert != null);
    Widget activeScreen;
    if (state.session.isActive && (inSession || _window == null)) {
      activeScreen = StreamScreen(
        bridge: _bridge,
        onRepair: _repairSession,
        onShowHome: inSession ? _showDevices : null,
      );
    } else if (inSession) {
      return const SizedBox.shrink();
    } else {
      activeScreen = HomeShell(
        key: ValueKey(_repair),
        initialRepair: _repair,
        deviceSelection: _deviceSelection,
        bridge: _bridge,
        themeMode: _themeMode,
        onThemeModeChanged: _handleThemeModeChanged,
      );
      if (widget.role == YqWindowRole.home) {
        activeScreen = Column(
          children: [
            if (_window != null)
              ListenableBuilder(listenable: _bridge, builder: _sessionBanner),
            Expanded(child: activeScreen),
          ],
        );
      }
    }

    return Stack(
      fit: StackFit.expand,
      children: [
        IgnorePointer(
          ignoring: hasModal,
          child: ExcludeFocus(
            excluding: hasModal,
            child: BlockSemantics(
              blocking: hasModal,
              child: ExcludeSemantics(excluding: hasModal, child: activeScreen),
            ),
          ),
        ),
        if (hasModal && prompt != null)
          _ModalScrim(
            child: YqPromptApprovalDialog(
              key: ValueKey(prompt),
              prompt: prompt,
              onDecision: (action, trust) => _bridge.answerPrompt(
                action,
                requestId: prompt.requestId,
                trust: trust && prompt.trustOffered,
              ),
            ),
          ),
        if (hasModal && state.session.pinAlert != null)
          _ModalScrim(
            child: YqPinAlertDialog(
              alert: state.session.pinAlert!,
              onTrust: () => _bridge.answerPin(trust: true),
              onReject: () => _bridge.answerPin(trust: false),
            ),
          ),
      ],
    );
  }

  Widget _sessionBanner(BuildContext context, Widget? _) {
    final state = _bridge.state;
    final session = state.session;
    final label = desktopPeerTitle(state);
    final status = switch (session.phase) {
      YqSessionPhase.connected => session.desktopReadOnly ? '正在观看' : '正在控制',
      YqSessionPhase.reconnecting => '正在重连',
      YqSessionPhase.error => '连接失败',
      _ => '正在连接',
    };
    final colors = Theme.of(context).colorScheme;
    final compact = MediaQuery.sizeOf(context).width < 560;
    final failed = session.phase == YqSessionPhase.error;
    final show = failed ? '查看详情' : '显示远控窗口';
    return Material(
      key: const Key('session_window_banner'),
      color: colors.primaryContainer,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 4),
        child: Row(
          children: [
            Icon(
              Icons.cast_connected_rounded,
              size: 19,
              color: colors.onPrimaryContainer,
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Text(
                session.powerNotice ??
                    '$status  ${label.isEmpty ? '远程桌面' : label}  ${failed ? '' : session.sessionTime}',
                overflow: TextOverflow.ellipsis,
                style: TextStyle(color: colors.onPrimaryContainer),
              ),
            ),
            if (_opening != null)
              const Padding(
                padding: EdgeInsets.all(10),
                child: Text('正在打开远控窗口…'),
              )
            else ...[
              if (compact)
                IconButton(
                  tooltip: show,
                  onPressed: () => _windowAction('show'),
                  icon: const Icon(Icons.desktop_windows_rounded),
                )
              else
                FilledButton(
                  onPressed: () => _windowAction('show'),
                  child: Text(show),
                ),
              const SizedBox(width: 8),
              TextButton(
                onPressed: () => _windowAction('disconnect'),
                style: TextButton.styleFrom(foregroundColor: colors.error),
                child: Text(failed ? '关闭' : '断开'),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

class _ModalScrim extends StatelessWidget {
  const _ModalScrim({required this.child});

  final Widget child;

  @override
  Widget build(BuildContext context) {
    return BlockSemantics(
      child: FocusScope(
        autofocus: true,
        child: ColoredBox(
          color: const Color(0xA60B0C0E),
          child: Center(child: child),
        ),
      ),
    );
  }
}
