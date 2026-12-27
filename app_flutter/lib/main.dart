import 'package:material_ui/material_ui.dart';

import 'src/bridge/yq_ffi_bridge.dart';
import 'src/screens/home_shell.dart';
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
    this.initialThemeMode = ThemeMode.system,
  });

  final YqFfiBridge? bridge;
  final ThemeMode initialThemeMode;

  @override
  State<YqDeskApp> createState() => _YqDeskAppState();
}

class _YqDeskAppState extends State<YqDeskApp> {
  final GlobalKey<NavigatorState> _navigatorKey = GlobalKey<NavigatorState>();
  late final YqFfiBridge _bridge;
  late final bool _ownsBridge;
  late ThemeMode _themeMode;
  bool _lastSessionActive = false;

  @override
  void initState() {
    super.initState();
    _ownsBridge = widget.bridge == null;
    _bridge = widget.bridge ?? YqFfiBridge.create();
    _themeMode = widget.initialThemeMode;
    _lastSessionActive = _bridge.state.session.isActive;
    _bridge.addListener(_onBridgeChanged);
  }

  void _onBridgeChanged() {
    final isActive = _bridge.state.session.isActive;
    if (_lastSessionActive != isActive) {
      _lastSessionActive = isActive;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted) return;
        final nav = _navigatorKey.currentState;
        if (nav == null) return;
        nav.popUntil(
          (route) => route is! DialogRoute && route is! RawDialogRoute,
        );
      });
    }
  }

  @override
  void dispose() {
    _bridge.removeListener(_onBridgeChanged);
    if (_ownsBridge) {
      _bridge.dispose();
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      navigatorKey: _navigatorKey,
      title: 'YQdesk',
      debugShowCheckedModeBanner: false,
      theme: YqTheme.light(),
      darkTheme: YqTheme.dark(),
      themeMode: _themeMode,
      home: AnimatedBuilder(
        animation: _bridge,
        builder: (context, _) {
          final state = _bridge.state;
          final hasModal =
              state.prompt != null || state.session.pinAlert != null;
          final activeScreen = state.session.isActive
              ? StreamScreen(bridge: _bridge)
              : HomeShell(
                  bridge: _bridge,
                  themeMode: _themeMode,
                  onThemeModeChanged: (mode) =>
                      setState(() => _themeMode = mode),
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
                    child: ExcludeSemantics(
                      excluding: hasModal,
                      child: activeScreen,
                    ),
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
        },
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
          color: const Color(0x99020617),
          child: Center(child: child),
        ),
      ),
    );
  }
}
