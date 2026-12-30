import 'package:material_ui/material_ui.dart';

import 'src/bridge/yq_ffi_bridge.dart';
import 'src/models/yq_state.dart';
import 'src/screens/home_shell.dart';
import 'src/screens/startup_error_screen.dart';
import 'src/screens/stream_screen.dart';
import 'src/theme/yq_theme.dart';
import 'src/widgets/dialogs.dart';

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  runApp(const YqDeskApp());
}

class YqDeskApp extends StatefulWidget {
  const YqDeskApp({
    super.key,
    this.bridge,
    this.createBridge,
    this.initialThemeMode,
  }) : assert(bridge == null || createBridge == null);

  final YqFfiBridge? bridge;

  /// A supplied bridge is caller-owned. A factory result is owned by the app.
  final YqFfiBridge Function()? createBridge;
  final ThemeMode? initialThemeMode;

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
    default:
      return ThemeMode.dark;
  }
}

class _YqDeskAppState extends State<YqDeskApp> {
  final GlobalKey<NavigatorState> _navigatorKey = GlobalKey<NavigatorState>();
  late final YqFfiBridge _bridge;
  late final bool _ownsBridge;
  late ThemeMode _themeMode;
  YqStartupFailure? _failure;
  bool _retrying = false;
  bool _themeManuallySet = false;
  YqRepairDestination? _repair;
  bool _lastSessionActive = false;
  bool _lastHasPrompt = false;
  bool _lastHasPinAlert = false;

  @override
  void initState() {
    super.initState();
    _ownsBridge = widget.bridge == null;
    _themeMode = widget.initialThemeMode ?? ThemeMode.system;
    _start();
  }

  void _start() {
    try {
      _bridge =
          widget.bridge ?? widget.createBridge?.call() ?? YqFfiBridge.create();
    } on YqStartupFailure catch (failure) {
      _failure = failure;
      return;
    } catch (_) {
      // Platform exceptions may include private paths and native arguments.
      _failure = YqStartupFailure.initializationFailed;
      return;
    }
    _failure = null;
    _themeManuallySet = widget.initialThemeMode != null;
    _themeMode =
        widget.initialThemeMode ?? _parseThemeModeWire(_bridge.state.themeMode);
    _lastSessionActive = _bridge.state.session.isActive;
    _lastHasPrompt = _bridge.state.prompt != null;
    _lastHasPinAlert = _bridge.state.session.pinAlert != null;
    _bridge.addListener(_onBridgeChanged);
  }

  Future<void> _retry() async {
    if (_retrying || _failure == null) return;
    setState(() => _retrying = true);
    // Paint the busy state before the synchronous FFI initialization.
    await WidgetsBinding.instance.endOfFrame;
    if (!mounted) return;
    _start();
    setState(() => _retrying = false);
  }

  void _onBridgeChanged() {
    final st = _bridge.state;
    final isActive = st.session.isActive;
    final hasPrompt = st.prompt != null;
    final hasPinAlert = st.session.pinAlert != null;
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
      if (isActive) _repair = null;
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
    if (hasPrompt ||
        hasPinAlert ||
        _lastHasPrompt != hasPrompt ||
        _lastHasPinAlert != hasPinAlert) {
      _lastHasPrompt = hasPrompt;
      _lastHasPinAlert = hasPinAlert;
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
    if (_failure == null) {
      _bridge.removeListener(_onBridgeChanged);
      if (_ownsBridge) _bridge.dispose();
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final failure = _failure;
    return MaterialApp(
      navigatorKey: _navigatorKey,
      title: 'YQdesk',
      debugShowCheckedModeBanner: false,
      theme: YqTheme.light(),
      darkTheme: YqTheme.dark(),
      themeMode: _themeMode,
      home: failure == null
          ? _buildHome()
          : YqStartupErrorScreen(
              failure: failure,
              retrying: _retrying,
              onRetry: _retry,
            ),
    );
  }

  Widget _buildHome() {
    final state = _bridge.state;
    final hasModal = state.prompt != null || state.session.pinAlert != null;
    final activeScreen = state.session.isActive
        ? StreamScreen(
            bridge: _bridge,
            onRepair: (destination) {
              if (_bridge.state.session.phase != YqSessionPhase.error) return;
              _repair = destination;
              _bridge.disconnectSession();
            },
          )
        : HomeShell(
            initialRepair: _repair,
            bridge: _bridge,
            themeMode: _themeMode,
            onThemeModeChanged: _handleThemeModeChanged,
          );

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
        if (state.prompt != null)
          _ModalScrim(
            child: YqPromptApprovalDialog(
              prompt: state.prompt!,
              onDecision: (action, trust) =>
                  _bridge.answerPrompt(action, trust: trust),
            ),
          ),
        if (state.session.pinAlert != null)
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
