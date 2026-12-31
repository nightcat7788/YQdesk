import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' show ImageFilter;

import 'package:flutter/foundation.dart' show defaultTargetPlatform;
import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart'
    show KeyEvent, KeyDownEvent, LogicalKeyboardKey;

import '../models/device_directory.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import 'display_readout.dart';
import 'session_bar.dart';
import 'session_trends.dart';
import 'stream_viewport_controls.dart';

part 'desktop_control_menu.dart';

/// Shared by the expanded HUD, the mobile header and the reconnect banner.
extension YqRouteStyle on YqSessionRoute {
  Color get badgeColor => switch (this) {
    YqSessionRoute.lan || YqSessionRoute.gnb => YqTheme.emeraldBright,
    YqSessionRoute.p2p => YqTheme.emeraldBright,
    YqSessionRoute.selfRelay ||
    YqSessionRoute.legacyRelay => const Color(0xFFD1AB73),
    YqSessionRoute.publicRelay => const Color(0xFFD48D91),
    YqSessionRoute.unknown => const Color(0xFF94A3B8),
  };
}

const _latencyWarning = Color(0xFFDEC290);

extension _LiveNetwork on YqSessionState {
  // Zero means no sample. Reconnecting snapshots can retain the last RTT.
  bool get hasRtt => phase == YqSessionPhase.connected && rttMs > 0;
  bool get highLatency => hasRtt && rttMs >= 150;

  String? formatRtt({bool compact = false}) {
    if (!hasRtt) return null;
    final measured = rttMs == 1 ? '≤1' : '$rttMs';
    return compact ? '${measured}ms' : '$measured ms';
  }

  Color get signalColor {
    if (!hasRtt) return YqPalette.dark.textSecondary;
    if (highLatency) return _latencyWarning;
    return YqTheme.emerald;
  }
}

/// Windowed desktop session bar or compact floating controls.
class YqStreamHud extends StatefulWidget {
  const YqStreamHud({
    super.key,
    required this.session,
    this.desktopBarHeight = 0,
    this.attemptId,
    this.onSelectResolution,
    this.displayRequest,
    required this.isFullscreen,
    this.isBorderless = false,
    this.viewportScale = 1.0,
    this.nativePixels = false,
    this.onSelectNativePixels,
    this.dropTarget = YqDropTarget.clipboard,
    required this.isFileDrawerOpen,
    this.isTerminalDrawerOpen = false,
    this.isKeybarOpen = false,
    this.onToggleSoftKeyboard,
    this.softKeyboardOpen = false,
    this.isGamepadOpen = false,
    this.isKeymapOpen = false,
    this.isPortForwardDrawerOpen = false,
    this.activePortForwardCount = 0,
    required this.onSelectDisplay,
    required this.onNextDisplay,
    required this.onSessionShortcut,
    required this.onSelectQualityTier,
    this.onSelectColorMode,
    this.onSelectTargetFps,
    this.onSelectVirtualDisplayMode,
    required this.onTogglePrivacyMode,
    required this.onToggleFileDrawer,
    this.onToggleTerminalDrawer,
    this.onToggleTouchMode,
    this.onToggleVirtualKeybar,
    this.onToggleMacKeySwap,
    this.onToggleGamepadOverlay,
    this.onToggleKeymapOverlay,
    this.onOpenMacroRecorder,
    this.onTogglePortForwardDrawer,
    this.onOpenWolModal,
    required this.onToggleAudio,
    required this.onToggleRemoteMute,
    required this.onToggleRelativeMouse,
    required this.onToggleClipboard,
    required this.onSendShortcut,
    required this.onSendText,
    required this.onToggleFullscreen,
    this.onDesktopPreview,
    this.onToggleBorderless,
    this.onSelectViewportScale,
    this.onSelectDropTarget,
    this.onTriggerGnbHotUpgrade,
    this.onExpansionChanged,
    required this.onRequestDisconnect,
    required this.onTextInputFocusChanged,
  });

  final YqSessionState session;
  final double desktopBarHeight;
  final Object? attemptId;
  final void Function(int, int)? onSelectResolution;
  final DisplayRequest? displayRequest;
  final bool isFullscreen;
  final bool isBorderless;
  final double viewportScale;
  final bool nativePixels;
  final VoidCallback? onSelectNativePixels;
  final YqDropTarget dropTarget;
  final bool isFileDrawerOpen;
  final bool isTerminalDrawerOpen;
  final bool isKeybarOpen;
  final VoidCallback? onToggleSoftKeyboard;
  final bool softKeyboardOpen;
  final bool isGamepadOpen;
  final bool isKeymapOpen;
  final bool isPortForwardDrawerOpen;
  final int activePortForwardCount;
  final ValueChanged<Object> onSelectDisplay;
  final VoidCallback onNextDisplay;
  final bool Function(KeyEvent) onSessionShortcut;
  final ValueChanged<YqQualityTier> onSelectQualityTier;
  final ValueChanged<YqColorMode>? onSelectColorMode;
  final ValueChanged<int>? onSelectTargetFps;
  final ValueChanged<YqVirtualDisplayMode>? onSelectVirtualDisplayMode;
  final ValueChanged<bool> onTogglePrivacyMode;
  final VoidCallback onToggleFileDrawer;
  final VoidCallback? onToggleTerminalDrawer;
  final ValueChanged<YqTouchMode>? onToggleTouchMode;
  final VoidCallback? onToggleVirtualKeybar;
  final ValueChanged<bool>? onToggleMacKeySwap;
  final VoidCallback? onToggleGamepadOverlay;
  final VoidCallback? onToggleKeymapOverlay;
  final VoidCallback? onOpenMacroRecorder;
  final VoidCallback? onTogglePortForwardDrawer;
  final VoidCallback? onOpenWolModal;
  final ValueChanged<bool> onToggleAudio;
  final ValueChanged<bool> onToggleRemoteMute;
  final ValueChanged<bool> onToggleRelativeMouse;
  final ValueChanged<bool> onToggleClipboard;
  final Future<bool> Function(String) onSendShortcut;
  final Future<bool> Function(String) onSendText;
  final VoidCallback onToggleFullscreen;
  final VoidCallback? onDesktopPreview;
  final VoidCallback? onToggleBorderless;
  final ValueChanged<double>? onSelectViewportScale;
  final VoidCallback? onTriggerGnbHotUpgrade;
  final ValueChanged<bool>? onExpansionChanged;
  final ValueChanged<YqDropTarget>? onSelectDropTarget;
  final VoidCallback onRequestDisconnect;
  final ValueChanged<bool> onTextInputFocusChanged;

  @override
  State<YqStreamHud> createState() => _YqStreamHudState();
}

enum _HudCategoryTab {
  all('全部', 'hud_tab_all'),
  common('常用', 'hud_tab_common'),
  av('音画', 'hud_tab_av'),
  input('外设', 'hud_tab_input'),
  ops('运维', 'hud_tab_ops');

  const _HudCategoryTab(this.label, this.keyName);
  final String label;
  final String keyName;
}

class _YqStreamHudState extends State<YqStreamHud> {
  static const double _edgeMargin = 12.0;
  static const double _ballHeight = 38.0;

  bool _expanded = false;
  SessionPane _pane = SessionPane.controls;
  (SessionBarData, SessionPane?)? _lastBar;
  DesktopSessionBar? _bar;
  final _panelFocus = FocusNode(
    debugLabel: 'DesktopSessionPanel',
    skipTraversal: true,
  );
  bool _showNetworkDetails = false;
  bool _showTextBar = false;
  bool _showShortcutsBar = false;
  _HudCategoryTab _selectedTab = _HudCategoryTab.all;

  Offset? _ballPos;
  final GlobalKey _ballBoxKey = GlobalKey(debugLabel: 'HudFloatingBallBox');
  double _lastMeasuredBallW = 0.0;
  bool _isDragging = false;
  bool _isSnapping = false;
  bool _isHovered = false;
  bool _idleFaded = false;
  int _expandEpoch = 0;
  int _collapseEpoch = 0;
  Timer? _idleTimer;
  Record? _ballInputs;
  Widget? _ballSurface;

  final TextEditingController _textController = TextEditingController();
  final FocusNode _textFocusNode = FocusNode(debugLabel: 'HudSendText');

  @override
  void initState() {
    super.initState();
    _textFocusNode.addListener(_handleTextFocus);
    _scheduleIdleFade();
  }

  @override
  void didUpdateWidget(covariant YqStreamHud oldWidget) {
    super.didUpdateWidget(oldWidget);
    final compacted =
        oldWidget.desktopBarHeight > 0 && widget.desktopBarHeight == 0;
    if ((compacted || widget.session.relativeMouse) && _expanded) {
      _pane = SessionPane.controls;
      if (!widget.session.relativeMouse) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted && !_expanded) widget.onExpansionChanged?.call(false);
        });
      }
      _textFocusNode.unfocus();
      _expanded = false;
      _collapseEpoch++;
      _showTextBar = false;
      _showShortcutsBar = false;
      _scheduleIdleFade();
    }
  }

  void _handleTextFocus() {
    widget.onTextInputFocusChanged(_textFocusNode.hasFocus);
  }

  @override
  void dispose() {
    _idleTimer?.cancel();
    _panelFocus.dispose();
    _textFocusNode.removeListener(_handleTextFocus);
    _textFocusNode.dispose();
    _textController.dispose();
    super.dispose();
  }

  void _scheduleIdleFade() {
    _idleTimer?.cancel();
    if (_expanded || _isDragging || _isHovered) {
      return;
    }
    _idleTimer = Timer(const Duration(seconds: 3), () {
      if (!mounted || _expanded || _isDragging || _isHovered) return;
      setState(() => _idleFaded = true);
    });
  }

  double _estimatedBallWidth(YqSessionState session) {
    var w = 104.0;
    if (session.colorMode == YqColorMode.yuv444) w += 38.0;
    if (session.targetFps >= 120) w += 36.0;
    if (session.privacyMode) w += 22.0;
    if (session.fileTransfer.activeTransferCount > 0) w += 26.0;
    if (session.relativeMouse) w += 20.0;
    if (session.gamepadEnabled) w += 20.0;
    return w;
  }

  double _effectiveBallWidth(YqSessionState session) {
    final renderObj = _ballBoxKey.currentContext?.findRenderObject();
    if (renderObj is RenderBox &&
        renderObj.hasSize &&
        renderObj.size.width > 0) {
      _lastMeasuredBallW = renderObj.size.width;
      return renderObj.size.width;
    }
    if (_lastMeasuredBallW > 0) {
      return _lastMeasuredBallW;
    }
    return _estimatedBallWidth(session);
  }

  Offset _clampBall(Offset pos, Size viewport, double ballW) {
    final maxX = math.max(_edgeMargin, viewport.width - ballW - _edgeMargin);
    final maxY = math.max(
      _edgeMargin,
      viewport.height - _ballHeight - _edgeMargin,
    );
    return Offset(
      pos.dx.clamp(_edgeMargin, maxX),
      pos.dy.clamp(_edgeMargin, maxY),
    );
  }

  Offset _snapToNearestEdge(Offset pos, Size viewport, double ballW) {
    final clamped = _clampBall(pos, viewport, ballW);
    final centerX = clamped.dx + ballW / 2.0;
    final targetX = centerX <= viewport.width / 2.0
        ? _edgeMargin
        : math.max(_edgeMargin, viewport.width - ballW - _edgeMargin);
    return Offset(targetX, clamped.dy);
  }

  Alignment _computeQuadrantAlignment(
    Offset ballPos,
    Size viewport,
    double ballW,
  ) {
    final centerX = ballPos.dx + ballW / 2.0;
    final centerY = ballPos.dy + _ballHeight / 2.0;
    final double ax;
    if (centerX < viewport.width * 0.36) {
      ax = -1.0;
    } else if (centerX > viewport.width * 0.64) {
      ax = 1.0;
    } else {
      ax = 0.0;
    }
    final double ay = centerY <= viewport.height * 0.5 ? -1.0 : 1.0;
    return Alignment(ax, ay);
  }

  String _formatTopTelemetry(YqSessionState session, {bool compact = false}) {
    final fpsVal = session.fps > 0 ? '${session.fps}' : '--';
    if (compact) {
      final rttCompact = session.formatRtt(compact: true) ?? '--ms';
      return '${fpsVal}FPS·$rttCompact';
    }
    final rttVal = session.formatRtt() ?? '-- ms';
    return '$fpsVal FPS · $rttVal';
  }

  void _togglePane(SessionPane pane) {
    if (_expanded && pane == _pane) {
      _collapsePanel();
      return;
    }
    _textFocusNode.unfocus();
    _panelFocus.requestFocus();
    setState(() {
      _pane = pane;
      _showTextBar = false;
      _showShortcutsBar = false;
    });
    if (!_expanded) _expandPanel();
  }

  void _expandPanel() {
    widget.onExpansionChanged?.call(true);
    _idleTimer?.cancel();
    setState(() {
      _expanded = true;
      _expandEpoch++;
      _idleFaded = false;
      _isSnapping = false;
    });
  }

  void _collapsePanel() {
    widget.onExpansionChanged?.call(false);
    final hadTextFocus = _textFocusNode.hasFocus;
    _textFocusNode.unfocus();
    setState(() {
      _expanded = false;
      _pane = SessionPane.controls;
      _collapseEpoch++;
      _showTextBar = false;
      _showShortcutsBar = false;
    });
    if (!hadTextFocus) {
      widget.onTextInputFocusChanged(false);
    }
    _scheduleIdleFade();
  }

  Future<void> _submitText() async {
    final text = _textController.text;
    if (text.isEmpty) return;
    if (defaultTargetPlatform == TargetPlatform.macOS) _collapsePanel();
    final sent = await widget.onSendText(text);
    if (sent && mounted && _textController.text == text) {
      _textController.clear();
    }
  }

  Widget _buildDesktopBar(YqSessionState s, SessionPane? pane) {
    final data = (
      attemptId: widget.attemptId,
      peerLabel: s.peerLabel,
      live: s.phase == YqSessionPhase.connected,
      desktopReadOnly: s.desktopReadOnly,
      display: s.displays.where((d) => d.active).firstOrNull,
      desktopSize: s.remoteDesktopSize,
      sessionTime: s.sessionTime,
      audioOn: s.audioOn,
      rttMs: s.rttMs,
      signal: s.signal,
      fps: s.fps,
      bitrateKbps: s.bitrateKbps,
    );
    if (_lastBar == (data, pane)) return _bar!;
    _lastBar = (data, pane);
    return _bar = DesktopSessionBar(
      session: data,
      active: pane,
      onPane: _togglePane,
      onDisconnect: () => widget.onRequestDisconnect(),
      onToggleAudio:
          defaultTargetPlatform == TargetPlatform.windows &&
              s.phase == YqSessionPhase.connected
          ? () => widget.onToggleAudio(!widget.session.audioOn)
          : null,
      onFullscreen: defaultTargetPlatform == TargetPlatform.macOS
          ? null
          : () => _openDesktopTool(widget.onToggleFullscreen),
    );
  }

  void _openDesktopTool(VoidCallback action) {
    if (_expanded &&
        (defaultTargetPlatform == TargetPlatform.windows ||
            defaultTargetPlatform == TargetPlatform.macOS)) {
      _collapsePanel();
    }
    action();
  }

  @override
  Widget build(BuildContext context) {
    final session = widget.session;
    final barHeight = widget.desktopBarHeight;
    final desktop = barHeight > 0;
    final activePane = _expanded ? _pane : null;
    final monitor = activePane == SessionPane.monitor;
    return Focus(
      focusNode: _panelFocus,
      onKeyEvent: (_, event) {
        if (desktop &&
            _expanded &&
            !_textFocusNode.hasFocus &&
            widget.onSessionShortcut(event)) {
          _collapsePanel();
          return KeyEventResult.handled;
        }
        if (desktop &&
            _expanded &&
            event is KeyDownEvent &&
            event.logicalKey == LogicalKeyboardKey.escape) {
          _collapsePanel();
          return KeyEventResult.handled;
        }
        return KeyEventResult.ignored;
      },
      child: SafeArea(
        child: LayoutBuilder(
          builder: (context, constraints) {
            final viewport = Size(constraints.maxWidth, constraints.maxHeight);
            final ballW = _effectiveBallWidth(session);
            final defaultPos = Offset(
              math.max(_edgeMargin, (viewport.width - ballW) / 2.0),
              _edgeMargin,
            );
            final currentBall = _clampBall(
              _ballPos ?? defaultPos,
              viewport,
              ballW,
            );

            final maxAllowedW = math.max(0.0, viewport.width - _edgeMargin * 2);
            final panelW = math.min(540.0, maxAllowedW);
            final basePanelH = switch (_selectedTab) {
              _HudCategoryTab.all => panelW < 420.0 ? 735.0 : 560.0,
              _HudCategoryTab.av => 295.0,
              _HudCategoryTab.common => 200.0,
              _HudCategoryTab.input => 260.0,
              _HudCategoryTab.ops => 190.0,
            };
            final estimatedPanelH =
                basePanelH +
                (_showTextBar ? 56.0 : 0.0) +
                (_showShortcutsBar ? 54.0 : 0.0);
            final clampedEstH = math.min(
              estimatedPanelH,
              math.max(120.0, viewport.height - _edgeMargin * 2),
            );
            final maxPanelLeft = math.max(
              _edgeMargin,
              viewport.width - panelW - _edgeMargin,
            );
            final maxPanelTop = math.max(
              _edgeMargin,
              viewport.height - clampedEstH - _edgeMargin,
            );
            final panelLeft = desktop
                ? maxPanelLeft
                : (currentBall.dx + ballW / 2.0 - panelW / 2.0).clamp(
                    _edgeMargin,
                    maxPanelLeft,
                  );
            final panelTop = desktop
                ? barHeight + 8
                : currentBall.dy.clamp(_edgeMargin, maxPanelTop);
            final availablePanelH = math.max(
              0.0,
              viewport.height - panelTop - _edgeMargin,
            );
            final bloomAlignment = desktop
                ? Alignment.topRight
                : _computeQuadrantAlignment(currentBall, viewport, ballW);
            final disableAnimations =
                MediaQuery.maybeDisableAnimationsOf(context) ?? false;

            // Position Network Details card away from the ball when on the left.
            final netCardOnRight = currentBall.dx < viewport.width * 0.35;

            return Stack(
              fit: StackFit.expand,
              children: [
                if (desktop) ...[
                  Positioned(
                    top: 0,
                    left: 0,
                    right: 0,
                    height: barHeight,
                    child: _buildDesktopBar(session, activePane),
                  ),
                  if (_expanded)
                    Positioned.fill(
                      top: barHeight,
                      child: GestureDetector(
                        onTap: _collapsePanel,
                        behavior: HitTestBehavior.opaque,
                        child: const ColoredBox(color: Color(0x33000000)),
                      ),
                    ),
                  // Keep sampling across pane changes, including when minimized to the bar.
                  Positioned(
                    key: const Key('session_monitor_anchor'),
                    top: panelTop,
                    right: _edgeMargin,
                    width: 396,
                    child: SessionTrends(
                      key: ValueKey(widget.attemptId),
                      session: session,
                      visible: monitor,
                      panelBuilder: (chart) => ConstrainedBox(
                        constraints: BoxConstraints(maxHeight: availablePanelH),
                        child: SessionFlyout(
                          key: const Key('session_monitor_panel'),
                          icon: Icons.insights_rounded,
                          title: '会话监控',
                          onClose: _collapsePanel,
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.stretch,
                            children: [
                              if (session.phase == YqSessionPhase.connected)
                                Padding(
                                  padding: const EdgeInsets.only(bottom: 12),
                                  child: Text(
                                    [
                                      session.resolvedLinkLabel,
                                      '视频 ${session.currentVideoSize}',
                                      session.qualityTier.label,
                                    ].join('  ·  '),
                                    style: TextStyle(
                                      color: YqPalette.dark.textSecondary,
                                      fontSize: 13,
                                    ),
                                  ),
                                ),
                              chart,
                            ],
                          ),
                        ),
                      ),
                    ),
                  ),
                  if (activePane == SessionPane.displays)
                    Positioned(
                      left: _edgeMargin,
                      top: panelTop,
                      width: 400,
                      child: ConstrainedBox(
                        constraints: BoxConstraints(maxHeight: availablePanelH),
                        child: SessionFlyout(
                          key: const Key('session_displays_panel'),
                          icon: Icons.desktop_windows_outlined,
                          title: '显示器与分辨率',
                          onClose: _collapsePanel,
                          child: SessionDisplaySettings(
                            session: session,
                            request: widget.displayRequest,
                            onMonitor: () => _togglePane(SessionPane.monitor),
                            onDisplay: widget.onSelectDisplay,
                            onResolution: widget.onSelectResolution,
                            onMode: widget.onSelectVirtualDisplayMode,
                          ),
                        ),
                      ),
                    ),
                ],
                if (!desktop && _showNetworkDetails && !_expanded)
                  Positioned(
                    top: viewport.width < 760 ? 104 : _edgeMargin,
                    left: netCardOnRight ? null : _edgeMargin,
                    right: netCardOnRight ? _edgeMargin : null,
                    child: ConstrainedBox(
                      constraints: BoxConstraints(
                        maxWidth: maxAllowedW,
                        maxHeight: math.max(0, viewport.height - 170),
                      ),
                      child: SingleChildScrollView(
                        child: _buildNetworkDetails(session),
                      ),
                    ),
                  ),
                if (!_expanded && !desktop)
                  AnimatedPositioned(
                    key: const Key('hud_floating_ball_positioned'),
                    duration: _isSnapping && !disableAnimations
                        ? const Duration(milliseconds: 260)
                        : Duration.zero,
                    curve: Curves.easeOutBack,
                    left: currentBall.dx,
                    top: currentBall.dy,
                    child: _buildFloatingBall(
                      session,
                      viewport,
                      ballW,
                      bloomAlignment: bloomAlignment,
                      disableAnimations: disableAnimations,
                    ),
                  )
                else if (desktop && activePane == SessionPane.controls)
                  Positioned(
                    top: panelTop,
                    left: _edgeMargin,
                    right: viewport.width >= 1040 ? 74 : 42,
                    child: ConstrainedBox(
                      constraints: BoxConstraints(maxHeight: availablePanelH),
                      child: _DesktopControlMenu(
                        hud: widget,
                        close: _collapsePanel,
                        monitor: () => _togglePane(SessionPane.monitor),
                        textFocus: _textFocusNode,
                        textBar: (_) => _buildSendTextStrip(),
                        shortcuts: (_) => _buildShortcutsStrip(),
                      ),
                    ),
                  )
                else if (activePane == SessionPane.controls)
                  Positioned(
                    left: panelLeft,
                    top: panelTop,
                    width: panelW,
                    child: TweenAnimationBuilder<double>(
                      key: ValueKey<int>(_expandEpoch),
                      tween: Tween<double>(begin: 0.0, end: 1.0),
                      duration: disableAnimations
                          ? Duration.zero
                          : const Duration(milliseconds: 260),
                      curve: Curves.easeOutBack,
                      builder: (context, value, child) {
                        final scale = 0.88 + 0.12 * value;
                        final opacity = value.clamp(0.0, 1.0);
                        return Opacity(
                          opacity: opacity,
                          child: Transform.scale(
                            key: const Key('hud_control_center_bloom'),
                            scale: scale,
                            alignment: bloomAlignment,
                            child: child,
                          ),
                        );
                      },
                      child: ConstrainedBox(
                        constraints: BoxConstraints(maxHeight: availablePanelH),
                        child: SingleChildScrollView(
                          child: _buildControlCenter(session),
                        ),
                      ),
                    ),
                  ),
              ],
            );
          },
        ),
      ),
    );
  }

  Widget _buildBallSurface(YqSessionState session, {required bool showRoute}) {
    final activeTransfers = session.fileTransfer.activeTransferCount;
    final route = showRoute && session.phase == YqSessionPhase.connected
        ? session.activeRoute
        : null;
    // Reuse the ball between identical measurements and while dragging.
    // Keep only its display values, never the enclosing session snapshot.
    final inputs = (
      route,
      session.hasRtt ? session.rttMs : session.sessionTime,
      activeTransfers,
      session.colorMode,
      session.targetFps,
      session.privacyMode,
      session.relativeMouse,
      _isHovered,
      _isDragging,
    );
    if (_ballInputs == inputs) return _ballSurface!;
    _ballInputs = inputs;
    final metricText = session.formatRtt(compact: true) ?? session.sessionTime;
    final signalColor = session.signalColor;
    return _ballSurface = AnimatedScale(
      scale: _isHovered && !_isDragging ? 1.03 : 1.0,
      duration: const Duration(milliseconds: 140),
      curve: Curves.easeOutCubic,
      child: DecoratedBox(
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(999),
          boxShadow: [
            const BoxShadow(
              color: Color(0x70000000),
              blurRadius: 18,
              offset: Offset(0, 6),
            ),
            BoxShadow(
              color: (session.privacyMode ? YqTheme.primaryHover : signalColor)
                  .withAlpha(_isHovered ? 64 : 28),
              blurRadius: _isHovered ? 16 : 10,
              spreadRadius: -2,
            ),
          ],
        ),
        child: ClipRRect(
          borderRadius: BorderRadius.circular(999),
          child: BackdropFilter(
            filter: ImageFilter.blur(sigmaX: 14, sigmaY: 14),
            child: Material(
              color: Colors.transparent,
              borderRadius: BorderRadius.circular(999),
              child: AnimatedContainer(
                duration: const Duration(milliseconds: 160),
                height: _ballHeight,
                padding: const EdgeInsets.symmetric(horizontal: 12),
                decoration: BoxDecoration(
                  borderRadius: BorderRadius.circular(999),
                  gradient: LinearGradient(
                    begin: Alignment.topCenter,
                    end: Alignment.bottomCenter,
                    colors: _isHovered
                        ? const [Color(0xEB29323E), Color(0xF01B2027)]
                        : const [Color(0xDE212730), Color(0xE8191E25)],
                  ),
                  border: Border.all(
                    color: session.privacyMode
                        ? const Color(0xCC8EAFDA)
                        : (_isHovered
                              ? const Color(0xCC476997)
                              : YqPalette.dark.border),
                    width: 1.0,
                  ),
                ),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    _SignalDot(color: signalColor),
                    const SizedBox(width: 7),
                    if (route != null) ...[
                      Text(
                        route.connectionLabel,
                        key: const Key('hud_ball_route'),
                        style: TextStyle(
                          color: route.badgeColor,
                          fontSize: 11,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      const SizedBox(width: 7),
                    ],
                    Text(
                      metricText,
                      key: const Key('hud_ball_metric'),
                      semanticsLabel: session.highLatency
                          ? '延迟较高，往返延迟 $metricText'
                          : session.hasRtt
                          ? '往返延迟 $metricText'
                          : '会话时长 $metricText',
                      style: YqTheme.monoStyle(
                        color: session.highLatency
                            ? _latencyWarning
                            : YqPalette.dark.textPrimary,
                        fontSize: 12.2,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    if (session.colorMode == YqColorMode.yuv444) ...[
                      const SizedBox(width: 6),
                      Container(
                        key: const Key('hud_ball_color_badge'),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 5,
                          vertical: 1,
                        ),
                        decoration: BoxDecoration(
                          color: YqPalette.dark.navActiveBg,
                          borderRadius: BorderRadius.circular(999),
                          border: Border.all(
                            color: const Color(0xAA476997),
                            width: 1.0,
                          ),
                        ),
                        child: Text(
                          '4:4:4',
                          style: YqTheme.monoStyle(
                            color: YqPalette.dark.navActiveFg,
                            fontSize: 9.5,
                            fontWeight: FontWeight.w800,
                          ),
                        ),
                      ),
                    ],
                    if (session.targetFps >= 120) ...[
                      const SizedBox(width: 5),
                      Container(
                        key: const Key('hud_ball_fps_badge'),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 5,
                          vertical: 1,
                        ),
                        decoration: BoxDecoration(
                          color: const Color(0x2E65A795),
                          borderRadius: BorderRadius.circular(999),
                          border: Border.all(
                            color: const Color(0x9965A795),
                            width: 1.0,
                          ),
                        ),
                        child: Text(
                          '${session.targetFps}Hz',
                          style: YqTheme.monoStyle(
                            color: YqTheme.emeraldBright,
                            fontSize: 9.5,
                            fontWeight: FontWeight.w800,
                          ),
                        ),
                      ),
                    ],
                    if (session.privacyMode) ...[
                      const SizedBox(width: 6),
                      const Tooltip(
                        message: '隐私屏保护中',
                        child: Icon(
                          Icons.visibility_off_rounded,
                          size: 14,
                          color: Color(0xFFB4CEEF),
                        ),
                      ),
                    ],
                    if (session.relativeMouse) ...[
                      const SizedBox(width: 5),
                      const Tooltip(
                        message: '游戏鼠标锁定中 (Ctrl+Alt+M 解锁)',
                        child: Icon(
                          Icons.sports_esports_rounded,
                          size: 14,
                          color: Color(0xFFDEC290),
                        ),
                      ),
                    ],
                    if (activeTransfers > 0) ...[
                      const SizedBox(width: 6),
                      Container(
                        key: const Key('hud_ball_transfer_badge'),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 5,
                          vertical: 1,
                        ),
                        decoration: BoxDecoration(
                          color: YqTheme.actionFill,
                          borderRadius: BorderRadius.circular(999),
                        ),
                        child: Text(
                          '$activeTransfers',
                          style: YqTheme.monoStyle(
                            color: Colors.white,
                            fontSize: 10,
                            fontWeight: FontWeight.w800,
                          ),
                        ),
                      ),
                    ],
                    const SizedBox(width: 4),
                    Icon(
                      Icons.tune_rounded,
                      size: 14,
                      color: _isHovered
                          ? YqPalette.dark.textPrimary
                          : YqPalette.dark.textSecondary,
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildFloatingBall(
    YqSessionState session,
    Size viewport,
    double ballW, {
    required Alignment bloomAlignment,
    required bool disableAnimations,
  }) {
    var ballVisual = _buildBallSurface(
      session,
      showRoute: viewport.width >= 760,
    );
    if (_collapseEpoch > 0 && !disableAnimations) {
      ballVisual = TweenAnimationBuilder<double>(
        key: ValueKey<int>(_collapseEpoch),
        tween: Tween<double>(begin: 0.88, end: 1.0),
        duration: const Duration(milliseconds: 220),
        curve: Curves.easeOutBack,
        builder: (context, scale, child) => Transform.scale(
          scale: scale,
          alignment: bloomAlignment,
          child: child,
        ),
        child: ballVisual,
      );
    }

    return MouseRegion(
      cursor: _isDragging
          ? SystemMouseCursors.grabbing
          : SystemMouseCursors.grab,
      onEnter: (_) {
        _idleTimer?.cancel();
        setState(() {
          _isHovered = true;
          _idleFaded = false;
        });
      },
      onExit: (_) {
        setState(() => _isHovered = false);
        _scheduleIdleFade();
      },
      child: GestureDetector(
        key: const Key('hud_floating_ball'),
        onTap: _expandPanel,
        onPanStart: (_) {
          _idleTimer?.cancel();
          final liveW = _effectiveBallWidth(session);
          setState(() {
            _isDragging = true;
            _isSnapping = false;
            _idleFaded = false;
            _ballPos ??= Offset(
              math.max(_edgeMargin, (viewport.width - liveW) / 2.0),
              _edgeMargin,
            );
          });
        },
        onPanUpdate: (details) {
          final base = _ballPos;
          if (base == null) return;
          final next = _clampBall(base + details.delta, viewport, ballW);
          if (next != base) setState(() => _ballPos = next);
        },
        onPanEnd: (_) {
          final liveW = _effectiveBallWidth(session);
          setState(() {
            _isDragging = false;
            _isSnapping = true;
            if (_ballPos != null) {
              _ballPos = _snapToNearestEdge(_ballPos!, viewport, liveW);
            }
          });
          _scheduleIdleFade();
        },
        child: KeyedSubtree(
          key: _ballBoxKey,
          child: AnimatedOpacity(
            key: const Key('hud_floating_ball_opacity'),
            opacity: _idleFaded ? 0.55 : 1.0,
            duration: const Duration(milliseconds: 220),
            child: ballVisual,
          ),
        ),
      ),
    );
  }

  Widget _buildNetworkDetails(YqSessionState session) {
    return _NetworkDetailsCard(
      key: const Key('hud_network_details_card'),
      session: session,
      signalColor: session.signalColor,
      onClose: () => setState(() => _showNetworkDetails = false),
    );
  }

  Widget _buildControlCenter(YqSessionState session) {
    final activeTransfers = session.fileTransfer.activeTransferCount;
    final privacyCanToggle =
        !session.desktopReadOnly && session.privacySupported;
    final privacyTooltip = session.desktopReadOnly
        ? '仅观看模式下不可开启隐私屏'
        : (!session.privacySupported
              ? '远端设备暂不支持安全隐私屏'
              : (session.privacyMode
                    ? '关闭被控端隐私屏'
                    : '开启防窥隐私屏（被控端按 Ctrl+Alt+P 可秒退）'));

    final showAv =
        _selectedTab == _HudCategoryTab.all ||
        _selectedTab == _HudCategoryTab.av;
    final showCommon =
        _selectedTab == _HudCategoryTab.all ||
        _selectedTab == _HudCategoryTab.common;
    final showInput =
        _selectedTab == _HudCategoryTab.all ||
        _selectedTab == _HudCategoryTab.input;
    final showOps =
        _selectedTab == _HudCategoryTab.all ||
        _selectedTab == _HudCategoryTab.ops;

    return DecoratedBox(
      key: const Key('hud_control_center'),
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(18),
        boxShadow: const [
          BoxShadow(
            color: Color(0x80000000),
            blurRadius: 28,
            offset: Offset(0, 12),
          ),
          BoxShadow(color: Color(0x1F476997), blurRadius: 22, spreadRadius: -6),
        ],
      ),
      child: ClipRRect(
        borderRadius: BorderRadius.circular(18),
        child: BackdropFilter(
          filter: ImageFilter.blur(sigmaX: 14, sigmaY: 14),
          child: Material(
            color: Colors.transparent,
            borderRadius: BorderRadius.circular(18),
            child: Container(
              padding: const EdgeInsets.all(10),
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(18),
                gradient: const LinearGradient(
                  begin: Alignment.topCenter,
                  end: Alignment.bottomCenter,
                  colors: [Color(0xEB212730), Color(0xF2191E25)],
                ),
                border: Border.all(color: YqPalette.dark.border, width: 1.0),
              ),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  _buildTopBar(session),
                  if (_showNetworkDetails) ...[
                    const SizedBox(height: 8),
                    _buildNetworkDetails(session),
                  ],
                  const SizedBox(height: 8),
                  _buildCategoryFilterBar(),
                  if (showAv) ...[
                    const SizedBox(height: 8),
                    const _HudSectionHeader(
                      icon: Icons.high_quality_rounded,
                      title: '音画设置',
                    ),
                    const SizedBox(height: 4),
                    _buildAvSection(session),
                  ],
                  if (showCommon) ...[
                    const SizedBox(height: 8),
                    const _HudSectionHeader(
                      icon: Icons.flash_on_rounded,
                      title: '常用快捷',
                    ),
                    const SizedBox(height: 4),
                    _buildCommonSection(
                      session: session,
                      activeTransfers: activeTransfers,
                      privacyCanToggle: privacyCanToggle,
                      privacyTooltip: privacyTooltip,
                    ),
                  ],
                  if (showInput) ...[
                    const SizedBox(height: 8),
                    const _HudSectionHeader(
                      icon: Icons.keyboard_alt_outlined,
                      title: '键鼠与外设',
                    ),
                    const SizedBox(height: 4),
                    _buildInputSection(session),
                  ],
                  if (showOps) ...[
                    const SizedBox(height: 8),
                    const _HudSectionHeader(
                      icon: Icons.build_circle_outlined,
                      title: '运维工具',
                    ),
                    const SizedBox(height: 4),
                    _buildOpsSection(session),
                  ],
                  if (_showShortcutsBar && !session.desktopReadOnly) ...[
                    const SizedBox(height: 8),
                    _buildShortcutsStrip(),
                  ],
                  if (_showTextBar && !session.desktopReadOnly) ...[
                    const SizedBox(height: 8),
                    _buildSendTextStrip(),
                  ],
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildCategoryFilterBar() {
    return Container(
      padding: const EdgeInsets.all(3),
      decoration: BoxDecoration(
        color: YqPalette.dark.cardSubtleBg,
        borderRadius: BorderRadius.circular(11),
        border: Border.all(color: YqPalette.dark.border),
      ),
      child: LayoutBuilder(
        builder: (context, constraints) {
          if (constraints.maxWidth >= 260.0) {
            return Row(
              children: [
                for (var i = 0; i < _HudCategoryTab.values.length; i++) ...[
                  if (i > 0) const SizedBox(width: 3),
                  Expanded(
                    child: _FilterTabPill(
                      key: Key(_HudCategoryTab.values[i].keyName),
                      label: _HudCategoryTab.values[i].label,
                      selected: _selectedTab == _HudCategoryTab.values[i],
                      onTap: () => setState(
                        () => _selectedTab = _HudCategoryTab.values[i],
                      ),
                    ),
                  ),
                ],
              ],
            );
          }

          return Wrap(
            spacing: 4,
            runSpacing: 4,
            children: _HudCategoryTab.values
                .map(
                  (tab) => _FilterTabPill(
                    key: Key(tab.keyName),
                    label: tab.label,
                    selected: _selectedTab == tab,
                    onTap: () => setState(() => _selectedTab = tab),
                  ),
                )
                .toList(growable: false),
          );
        },
      ),
    );
  }

  Widget _buildTopBar(YqSessionState session) {
    final route = session.activeRoute;
    final linkLabel = route.label;
    final peerGnbIp = session.hudPeerGnbIp.trim();
    final isGnbActive = route == YqSessionRoute.gnb;
    final gnbChipColor = isGnbActive
        ? YqTheme.emeraldBright
        : (session.canUpgradeToGnb
              ? const Color(0xFFD1AB73)
              : const Color(0xFF94A3B8));

    return LayoutBuilder(
      builder: (context, constraints) {
        final compact = constraints.maxWidth < 380.0;
        final telemetryChip = _HudTelemetryMonoChip(
          key: const Key('hud_top_telemetry_chip'),
          text: _formatTopTelemetry(session, compact: compact),
          compact: compact,
          highLatency: session.highLatency,
        );
        final gnbIpChip = peerGnbIp.isNotEmpty
            ? Tooltip(
                message: isGnbActive
                    ? '正在使用 GNB 跨网，对端地址 $peerGnbIp'
                    : (session.canUpgradeToGnb
                          ? '已验证对端地址 $peerGnbIp，可切换至 GNB 跨网'
                          : '对端 GNB 地址 $peerGnbIp（$linkLabel）'),
                child: _HudBadge(
                  key: const Key('hud_top_gnb_ip_chip'),
                  label: isGnbActive ? peerGnbIp : 'GNB $peerGnbIp',
                  color: gnbChipColor,
                  glowDot: isGnbActive || session.canUpgradeToGnb,
                  mono: true,
                ),
              )
            : null;

        final disconnectBtn = Material(
          color: YqTheme.dangerFill,
          borderRadius: BorderRadius.circular(999),
          child: InkWell(
            key: const Key('hud_disconnect_button'),
            borderRadius: BorderRadius.circular(999),
            onTap: widget.onRequestDisconnect,
            child: Padding(
              padding: EdgeInsets.symmetric(
                horizontal: compact ? 7.5 : 10,
                vertical: compact ? 4 : 5,
              ),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Icon(
                    Icons.call_end_rounded,
                    size: compact ? 13 : 14,
                    color: Colors.white,
                  ),
                  SizedBox(width: compact ? 3 : 4),
                  Text(
                    '断开',
                    style: TextStyle(
                      color: Colors.white,
                      fontSize: compact ? 11.2 : 12,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ],
              ),
            ),
          ),
        );

        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          mainAxisSize: MainAxisSize.min,
          children: [
            Row(
              children: [
                _SignalDot(color: session.signalColor),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    session.peerLabel.isNotEmpty ? session.peerLabel : '远程桌面',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      color: Colors.white,
                      fontSize: 13.5,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
                const SizedBox(width: 6),
                _HudBadge(
                  key: const Key('hud_top_link_capsule'),
                  label: linkLabel,
                  color: route.badgeColor,
                  glowDot: route.isDirect,
                ),
                if (gnbIpChip != null && !compact) ...[
                  const SizedBox(width: 5),
                  gnbIpChip,
                ],
                if (session.desktopReadOnly) ...[
                  const SizedBox(width: 5),
                  const _HudBadge(label: '仅观看', color: YqTheme.primaryHover),
                ],
              ],
            ),
            SizedBox(height: compact ? 5 : 7),
            Wrap(
              spacing: compact ? 4 : 6,
              runSpacing: 4,
              alignment: WrapAlignment.spaceBetween,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                Wrap(
                  spacing: compact ? 4 : 6,
                  runSpacing: 4,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    telemetryChip,
                    if (gnbIpChip != null && compact) gnbIpChip,
                  ],
                ),
                Wrap(
                  spacing: compact ? 3 : 4,
                  runSpacing: 4,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    if (session.canUpgradeToGnb &&
                        widget.onTriggerGnbHotUpgrade != null)
                      _TopActionChip(
                        key: const Key('hud_gnb_hot_upgrade_btn'),
                        icon: Icons.bolt_rounded,
                        label: compact ? '切换 GNB' : '切换至 GNB 跨网',
                        active: true,
                        compact: compact,
                        onTap: widget.onTriggerGnbHotUpgrade!,
                      ),
                    if (!session.desktopReadOnly &&
                        widget.onToggleSoftKeyboard != null)
                      Semantics(
                        toggled: widget.softKeyboardOpen,
                        child: _TopActionChip(
                          key: const Key('hud_action_soft_keyboard'),
                          icon: widget.softKeyboardOpen
                              ? Icons.keyboard_hide_rounded
                              : Icons.keyboard_alt_outlined,
                          label: widget.softKeyboardOpen ? '收起键盘' : '虚拟键盘',
                          active: widget.softKeyboardOpen,
                          compact: compact,
                          onTap: () {
                            _collapsePanel();
                            widget.onToggleSoftKeyboard?.call();
                          },
                        ),
                      ),
                    _TopActionChip(
                      key: const Key('hud_net_details_toggle'),
                      icon: Icons.speed_rounded,
                      label: '网络详情',
                      active: _showNetworkDetails,
                      compact: compact,
                      onTap: () => setState(
                        () => _showNetworkDetails = !_showNetworkDetails,
                      ),
                    ),
                    if (widget.onDesktopPreview != null)
                      _TopIconBtn(
                        key: const Key('hud_device_preview'),
                        icon: Icons.preview_outlined,
                        tooltip: '桌面预览',
                        active: false,
                        compact: compact,
                        onTap: widget.onDesktopPreview!,
                      ),
                    if (widget.onToggleBorderless != null && !compact)
                      _TopIconBtn(
                        key: const Key('hud_borderless_button'),
                        icon: widget.isBorderless
                            ? Icons.crop_din_rounded
                            : Icons.crop_free_rounded,
                        tooltip: widget.isBorderless ? '恢复窗口标题栏' : '无边框沉浸窗口',
                        active: widget.isBorderless,
                        compact: compact,
                        onTap: () =>
                            _openDesktopTool(widget.onToggleBorderless!),
                      ),
                    if (defaultTargetPlatform != TargetPlatform.macOS)
                      _TopIconBtn(
                        key: const Key('hud_fullscreen_button'),
                        icon: widget.isFullscreen
                            ? Icons.fullscreen_exit_rounded
                            : Icons.fullscreen_rounded,
                        tooltip: widget.isFullscreen ? '退出全屏' : '全屏模式',
                        active: widget.isFullscreen,
                        compact: compact,
                        onTap: () =>
                            _openDesktopTool(widget.onToggleFullscreen),
                      ),
                    _TopIconBtn(
                      key: const Key('hud_collapse_button'),
                      icon: Icons.close_fullscreen_rounded,
                      tooltip: widget.desktopBarHeight > 0
                          ? '收起控制中心'
                          : '收起为悬浮球',
                      active: false,
                      compact: compact,
                      onTap: _collapsePanel,
                    ),
                    disconnectBtn,
                  ],
                ),
              ],
            ),
          ],
        );
      },
    );
  }

  Widget _buildAvSection(YqSessionState session) {
    final hasMultiDisplay = session.displays.length > 1;
    final desktop =
        defaultTargetPlatform == TargetPlatform.windows ||
        defaultTargetPlatform == TargetPlatform.macOS;
    final resLabel = desktop
        ? session.currentVideoSize
        : (session.width > 0 && session.height > 0)
        ? '${session.width}×${session.height}'
        : (session.displays.isNotEmpty
              ? '${session.displays.first.width}×${session.displays.first.height}'
              : '自动分辨率');

    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
      decoration: BoxDecoration(
        gradient: const LinearGradient(
          begin: Alignment.topLeft,
          end: Alignment.bottomRight,
          colors: [Color(0xFF212730), YqTheme.uuPanelSurface],
        ),
        borderRadius: BorderRadius.circular(12),
        border: Border.all(color: YqPalette.dark.border),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          Wrap(
            spacing: 8,
            runSpacing: 6,
            crossAxisAlignment: WrapCrossAlignment.center,
            alignment: WrapAlignment.spaceBetween,
            children: [
              // Multi-display segmented switcher OR resolution badge.
              if (hasMultiDisplay)
                Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    const Icon(
                      Icons.monitor_rounded,
                      size: 14,
                      color: Color(0xFFB1BDCC),
                    ),
                    const SizedBox(width: 6),
                    Container(
                      padding: const EdgeInsets.all(2),
                      decoration: BoxDecoration(
                        color: YqPalette.dark.cardSubtleBg,
                        borderRadius: BorderRadius.circular(8),
                        border: Border.all(color: YqPalette.dark.border),
                      ),
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          for (var i = 0; i < session.displays.length; i++)
                            _DisplaySegmentChip(
                              key: Key(
                                'hud_display_${session.displays[i].idLabel}',
                              ),
                              label: '屏${i + 1}',
                              tooltip:
                                  '${session.displays[i].name} (${session.displays[i].width}×${session.displays[i].height})',
                              selected: session.displays[i].active,
                              onTap: () => widget.onSelectDisplay(
                                session.displays[i].rawId,
                              ),
                            ),
                        ],
                      ),
                    ),
                  ],
                )
              else
                Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    const Icon(
                      Icons.desktop_windows_rounded,
                      size: 14,
                      color: Color(0xFFB1BDCC),
                    ),
                    const SizedBox(width: 6),
                    Text(
                      resLabel,
                      style: YqTheme.monoStyle(
                        color: YqPalette.dark.textPrimary,
                        fontSize: 11.8,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    const SizedBox(width: 8),
                    Text(
                      session.sessionTime,
                      style: YqTheme.monoStyle(
                        color: YqPalette.dark.textSecondary,
                        fontSize: 11.2,
                        fontWeight: FontWeight.w500,
                      ),
                    ),
                  ],
                ),

              // Inline 3-tier quality segmented capsule.
              Tooltip(
                message: session.qualitySupported ? '实时切换画面质量档位' : '远端暂不支持画质切换',
                child: Container(
                  key: const Key('hud_quality_switcher'),
                  padding: const EdgeInsets.all(2),
                  decoration: BoxDecoration(
                    color: YqPalette.dark.cardSubtleBg,
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(color: YqPalette.dark.border),
                  ),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: YqQualityTier.values
                        .map(
                          (tier) => _QualityTierPill(
                            key: Key('hud_quality_${tier.wireValue}'),
                            label: tier.label,
                            selected: session.qualityTier == tier,
                            enabled: session.qualitySupported,
                            onTap: () => widget.onSelectQualityTier(tier),
                          ),
                        )
                        .toList(growable: false),
                  ),
                ),
              ),

              // v3 Phase 3 Virtual Display mode capsule (原屏 / 自适应 / 扩展副屏)
              Tooltip(
                message: session.desktopReadOnly
                    ? '仅观看模式下不可切换虚拟显示模式'
                    : (!session.virtualDisplaySupported
                          ? '远端设备暂不支持虚拟显示器协议'
                          : (session.remoteVddReady
                                ? '远端虚拟显示器驱动已就绪：可切换原屏、自适应零黑边或无线扩展副屏'
                                : '远端虚拟显示驱动未就绪，请先调整本地缩放。')),
                child: Container(
                  key: const Key('hud_vdisplay_switcher'),
                  padding: const EdgeInsets.all(2),
                  decoration: BoxDecoration(
                    color: YqPalette.dark.cardSubtleBg,
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(color: YqPalette.dark.border),
                  ),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: YqVirtualDisplayMode.values
                        .map(
                          (mode) => _QualityTierPill(
                            key: Key('hud_vdisplay_${mode.wireValue}'),
                            label: mode.label,
                            selected: session.virtualDisplayMode == mode,
                            enabled:
                                session.phase == YqSessionPhase.connected &&
                                !session.desktopReadOnly &&
                                session.virtualDisplaySupported &&
                                widget.onSelectVirtualDisplayMode != null,
                            onTap: () =>
                                widget.onSelectVirtualDisplayMode?.call(mode),
                          ),
                        )
                        .toList(growable: false),
                  ),
                ),
              ),
              // Stage 4A Color Mode (4:2:0 / 4:4:4真彩) & Target FPS (60/120/144 Hz)
              if (widget.onSelectColorMode != null)
                Tooltip(
                  message: session.desktopReadOnly
                      ? '仅观看模式下不可切换色彩采样'
                      : (session.colorSupported
                            ? '切换 YUV 4:2:0 与 4:4:4 真彩无损文字模式'
                            : '远端暂不支持 4:4:4 真彩模式'),
                  child: Container(
                    key: const Key('hud_color_mode_switcher'),
                    padding: const EdgeInsets.all(2),
                    decoration: BoxDecoration(
                      color: YqPalette.dark.cardSubtleBg,
                      borderRadius: BorderRadius.circular(999),
                      border: Border.all(color: YqPalette.dark.border),
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: YqColorMode.values
                          .map(
                            (mode) => _QualityTierPill(
                              key: Key('hud_color_${mode.wireValue}'),
                              label: mode.label,
                              selected: session.colorMode == mode,
                              enabled:
                                  !session.desktopReadOnly &&
                                  session.colorSupported,
                              onTap: () => widget.onSelectColorMode!(mode),
                            ),
                          )
                          .toList(growable: false),
                    ),
                  ),
                ),

              if (widget.onSelectTargetFps != null)
                Tooltip(
                  message: session.desktopReadOnly
                      ? '仅观看模式下不可切换目标帧率'
                      : (session.highFpsSupported
                            ? '设置远控目标刷新率档位'
                            : '远端暂不支持高刷帧率档位'),
                  child: Container(
                    key: const Key('hud_fps_switcher'),
                    padding: const EdgeInsets.all(2),
                    decoration: BoxDecoration(
                      color: YqPalette.dark.cardSubtleBg,
                      borderRadius: BorderRadius.circular(999),
                      border: Border.all(color: YqPalette.dark.border),
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [60, 120, 144]
                          .map(
                            (fps) => _QualityTierPill(
                              key: Key('hud_fps_$fps'),
                              label: '${fps}Hz',
                              selected:
                                  session.targetFps == fps ||
                                  (session.targetFps == 0 && fps == 60),
                              enabled:
                                  !session.desktopReadOnly &&
                                  session.highFpsSupported,
                              onTap: () => widget.onSelectTargetFps!(fps),
                            ),
                          )
                          .toList(growable: false),
                    ),
                  ),
                ),
              if (widget.onSelectViewportScale != null &&
                  (MediaQuery.sizeOf(context).width >= 600.0 ||
                      _selectedTab == _HudCategoryTab.av))
                Tooltip(
                  message: widget.onSelectNativePixels == null
                      ? '视口缩放镜（100%–300%，自动精准映射鼠标坐标）'
                      : '原始像素 1:1 显示文字，可用方向按钮查看超出窗口的部分',
                  child: Container(
                    key: const Key('hud_zoom_row'),
                    padding: const EdgeInsets.all(2),
                    decoration: BoxDecoration(
                      color: YqPalette.dark.cardSubtleBg,
                      borderRadius: BorderRadius.circular(999),
                      border: Border.all(color: YqPalette.dark.border),
                    ),
                    child: Wrap(
                      children: [
                        for (final scale in kYqViewportZoomPresets) ...[
                          _QualityTierPill(
                            key: Key('hud_zoom_${(scale * 100).round()}'),
                            label:
                                scale == 1 &&
                                    widget.onSelectNativePixels != null
                                ? '适应'
                                : '${(scale * 100).round()}%',
                            selected:
                                !widget.nativePixels &&
                                (widget.viewportScale - scale).abs() < 0.05,
                            enabled: true,
                            onTap: () => widget.onSelectViewportScale!(scale),
                          ),
                          if (scale == 1 && widget.onSelectNativePixels != null)
                            _QualityTierPill(
                              key: const Key('hud_zoom_native'),
                              label: '原始 1:1',
                              selected: widget.nativePixels,
                              enabled: true,
                              onTap: widget.onSelectNativePixels!,
                            ),
                        ],
                      ],
                    ),
                  ),
                ),
            ],
          ),
          if (desktop) ...[
            const SizedBox(height: 8),
            DisplayReadout(
              session: session,
              request: widget.displayRequest,
              dark: true,
            ),
          ],
          if (defaultTargetPlatform != TargetPlatform.macOS) ...[
            const SizedBox(height: 8),
            Row(
              children: [
                Expanded(
                  child: _ActionTile(
                    key: const Key('hud_action_audio'),
                    icon: session.audioOn
                        ? Icons.volume_up_rounded
                        : Icons.volume_off_rounded,
                    label: '远程声音',
                    active: session.audioOn,
                    compactHorizontal: true,
                    tooltip: session.audioOn ? '关闭远端声音回传' : '开启远端声音回传',
                    onTap: () => widget.onToggleAudio(!session.audioOn),
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: _ActionTile(
                    key: const Key('hud_action_remote_mute'),
                    icon: session.remoteMuted
                        ? Icons.music_off_rounded
                        : Icons.surround_sound_rounded,
                    label: '被控静音',
                    active: session.remoteMuted,
                    compactHorizontal: true,
                    tooltip: session.readOnly
                        ? '仅观看模式下不可控制被控端静音'
                        : (session.remoteMuted ? '取消被控端扬声器静音' : '静音被控端物理扬声器'),
                    onTap: session.readOnly
                        ? null
                        : () => widget.onToggleRemoteMute(!session.remoteMuted),
                  ),
                ),
              ],
            ),
          ],
        ],
      ),
    );
  }

  Widget _buildCommonSection({
    required YqSessionState session,
    required int activeTransfers,
    required bool privacyCanToggle,
    required String privacyTooltip,
  }) {
    final tiles = <Widget Function(bool compact)>[
      (compact) => _ActionTile(
        key: const Key('hud_action_files'),
        icon: Icons.folder_copy_outlined,
        label: '文件传输',
        active: widget.isFileDrawerOpen,
        badgeCount: activeTransfers,
        badgeKey: const Key('hud_action_files_badge'),
        compactHorizontal: compact,
        tooltip: '打开双向文件管理器与传输队列',
        onTap: () => _openDesktopTool(widget.onToggleFileDrawer),
      ),
      (compact) => _ActionTile(
        key: const Key('hud_action_privacy'),
        icon: session.privacyMode
            ? Icons.visibility_off_rounded
            : Icons.shield_outlined,
        label: '隐私屏',
        active: session.privacyMode,
        activeAccent: YqTheme.primaryHover,
        compactHorizontal: compact,
        tooltip: privacyTooltip,
        onTap: privacyCanToggle
            ? () => widget.onTogglePrivacyMode(!session.privacyMode)
            : null,
      ),
      (compact) => _ActionTile(
        key: const Key('hud_action_clipboard'),
        icon: Icons.content_paste_rounded,
        label: '剪贴板',
        active: session.clipboardOn,
        compactHorizontal: compact,
        tooltip: session.clipboardOn ? '关闭剪贴板同步' : '开启剪贴板同步',
        onTap: () => widget.onToggleClipboard(!session.clipboardOn),
      ),
      (compact) => _ActionTile(
        key: const Key('hud_action_send_text'),
        icon: Icons.text_fields_rounded,
        label: '发送文本',
        active: _showTextBar,
        compactHorizontal: compact,
        tooltip: session.desktopReadOnly ? '仅观看模式下不可发送文本' : '直接向远端输入中文或密码文本',
        onTap: session.desktopReadOnly
            ? null
            : () => setState(() {
                _showTextBar = !_showTextBar;
                if (!_showTextBar) {
                  _textFocusNode.unfocus();
                }
              }),
      ),
    ];

    final grid = _buildUniformTileGrid(
      wideCols: 4,
      narrowCols: 2,
      builders: tiles,
    );
    final showDropTarget =
        widget.onSelectDropTarget != null &&
        (MediaQuery.sizeOf(context).width >= 600.0 ||
            _selectedTab == _HudCategoryTab.common);
    if (!showDropTarget) {
      return grid;
    }
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        grid,
        const SizedBox(height: 8),
        YqDropTargetSelector(
          selected: widget.dropTarget,
          enabled: !session.readOnly && session.fileSupported,
          onSelected: widget.onSelectDropTarget!,
        ),
      ],
    );
  }

  Widget _buildInputSection(YqSessionState session) {
    final tiles = <Widget Function(bool compact)>[
      (compact) => _ActionTile(
        key: const Key('hud_action_shortcuts'),
        icon: Icons.keyboard_command_key_rounded,
        label: '系统热键',
        active: _showShortcutsBar,
        compactHorizontal: compact,
        tooltip: session.desktopReadOnly ? '仅观看模式下不可发送系统热键' : '一键发送系统组合键',
        onTap: session.desktopReadOnly
            ? null
            : () => setState(() => _showShortcutsBar = !_showShortcutsBar),
      ),
      (compact) => _ActionTile(
        key: const Key('hud_action_virtual_keybar'),
        icon: Icons.keyboard_alt_outlined,
        label: '功能按键',
        active: widget.isKeybarOpen,
        activeAccent: YqTheme.primaryHover,
        compactHorizontal: compact,
        tooltip: session.desktopReadOnly
            ? '仅观看模式下不可使用虚拟按键条'
            : '展开/收起底部悬浮修饰键与功能键条',
        onTap: (session.desktopReadOnly || widget.onToggleVirtualKeybar == null)
            ? null
            : () => _openDesktopTool(widget.onToggleVirtualKeybar!),
      ),
      (compact) => _ActionTile(
        key: const Key('hud_action_touch_mode'),
        icon: session.touchMode == YqTouchMode.pointer
            ? Icons.mouse_rounded
            : Icons.touch_app_rounded,
        label: session.touchMode == YqTouchMode.pointer ? '触控: 指针' : '触控: 直点',
        active: session.touchMode == YqTouchMode.direct,
        activeAccent: YqTheme.emerald,
        compactHorizontal: compact,
        tooltip: '在指针虚拟触控板与触屏直点缩放模式之间秒切',
        onTap: widget.onToggleTouchMode == null
            ? null
            : () => widget.onToggleTouchMode!(
                session.touchMode == YqTouchMode.pointer
                    ? YqTouchMode.direct
                    : YqTouchMode.pointer,
              ),
      ),
      (compact) => _ActionTile(
        key: const Key('hud_action_mac_swap'),
        icon: Icons.swap_horiz_rounded,
        label: 'Mac 键位',
        active: session.macKeySwap,
        activeAccent: YqTheme.primaryHover,
        compactHorizontal: compact,
        tooltip: session.desktopReadOnly
            ? '仅观看模式下不可切换键位映射'
            : '跨系统键位映射：互换 Ctrl 与 Win/Cmd',
        onTap: (session.desktopReadOnly || widget.onToggleMacKeySwap == null)
            ? null
            : () => widget.onToggleMacKeySwap!(!session.macKeySwap),
      ),
      if (defaultTargetPlatform != TargetPlatform.macOS)
        (compact) => _ActionTile(
          key: const Key('hud_action_game_mouse'),
          icon: Icons.sports_esports_rounded,
          label: '游戏鼠标',
          active: session.relativeMouse,
          activeAccent: const Color(0xFFD1AB73),
          compactHorizontal: compact,
          tooltip: session.desktopReadOnly
              ? '仅观看模式下不可启用游戏鼠标'
              : '相对位移鼠标锁定（按 Ctrl+Alt+M 秒速解锁）',
          onTap: session.desktopReadOnly
              ? null
              : () {
                  final nextEnabled = !session.relativeMouse;
                  if (nextEnabled) {
                    _collapsePanel();
                  }
                  widget.onToggleRelativeMouse(nextEnabled);
                },
        ),
      (compact) => _ActionTile(
        key: const Key('hud_action_gamepad'),
        icon: Icons.gamepad_rounded,
        label: 'XInput 手柄',
        active: widget.isGamepadOpen || session.gamepadEnabled,
        activeAccent: YqTheme.emerald,
        compactHorizontal: compact,
        tooltip: session.desktopReadOnly
            ? '仅观看模式下不可使用手柄透传'
            : (!session.gamepadSupported
                  ? '远端暂不支持 XInput 手柄'
                  : '打开虚拟 Xbox 手柄浮层与透传控制'),
        onTap:
            (session.desktopReadOnly ||
                !session.gamepadSupported ||
                widget.onToggleGamepadOverlay == null)
            ? null
            : () => _openDesktopTool(widget.onToggleGamepadOverlay!),
      ),
      (compact) => _ActionTile(
        key: const Key('hud_action_keymap'),
        icon: Icons.grid_view_rounded,
        label: '云键位',
        active: widget.isKeymapOpen,
        activeAccent: YqTheme.primaryHover,
        compactHorizontal: compact,
        tooltip: session.desktopReadOnly
            ? '仅观看模式下不可使用云键位映射'
            : '开启 FPS / MOBA / 办公云端键位映射浮层',
        onTap: (session.desktopReadOnly || widget.onToggleKeymapOverlay == null)
            ? null
            : () => _openDesktopTool(widget.onToggleKeymapOverlay!),
      ),
      (compact) => _ActionTile(
        key: const Key('hud_action_macro'),
        icon: Icons.fiber_smart_record_rounded,
        label: '快捷键录制',
        active: false,
        activeAccent: const Color(0xFFD48D91),
        compactHorizontal: compact,
        tooltip: session.desktopReadOnly
            ? '仅观看模式下不可录制或执行快捷键宏'
            : '录制、管理并一键回放多键组合宏',
        onTap: (session.desktopReadOnly || widget.onOpenMacroRecorder == null)
            ? null
            : () => _openDesktopTool(widget.onOpenMacroRecorder!),
      ),
    ];

    return _buildUniformTileGrid(wideCols: 4, narrowCols: 2, builders: tiles);
  }

  Widget _buildOpsSection(YqSessionState session) {
    final tiles = <Widget Function(bool compact)>[
      (compact) => _ActionTile(
        key: const Key('hud_action_terminal'),
        icon: Icons.terminal_rounded,
        label: '远程终端',
        active: widget.isTerminalDrawerOpen,
        activeAccent: YqTheme.primaryHover,
        compactHorizontal: compact,
        tooltip: session.readOnly
            ? '仅观看模式下不可打开远程终端'
            : (!session.terminalSupported ? '远端设备暂不支持远程终端' : '呼出加密远程终端侧滑抽屉'),
        onTap:
            (session.readOnly ||
                !session.terminalSupported ||
                widget.onToggleTerminalDrawer == null)
            ? null
            : () => _openDesktopTool(widget.onToggleTerminalDrawer!),
      ),
      (compact) => _ActionTile(
        key: const Key('hud_action_port_forward'),
        icon: Icons.lan_rounded,
        label: '端口映射',
        active: widget.isPortForwardDrawerOpen,
        activeAccent: YqTheme.primaryHover,
        badgeCount: widget.activePortForwardCount,
        compactHorizontal: compact,
        tooltip: session.readOnly
            ? '仅观看模式下不可管理端口映射隧道'
            : (!session.portForwardSupported
                  ? '远端暂不支持端口映射协议'
                  : '打开 TCP-over-QUIC 端口映射抽屉'),
        onTap:
            (session.readOnly ||
                !session.portForwardSupported ||
                widget.onTogglePortForwardDrawer == null)
            ? null
            : () => _openDesktopTool(widget.onTogglePortForwardDrawer!),
      ),
      (compact) => _ActionTile(
        key: const Key('hud_action_wol'),
        icon: Icons.power_settings_new_rounded,
        label: '远程唤醒',
        active: false,
        activeAccent: YqTheme.emerald,
        compactHorizontal: compact,
        tooltip: session.readOnly
            ? '仅观看模式下不可通过远端节点代发唤醒包'
            : '借由当前活跃远控会话节点代发局域网 WOL 魔术包',
        onTap: (session.readOnly || widget.onOpenWolModal == null)
            ? null
            : widget.onOpenWolModal,
      ),
    ];

    return _buildUniformTileGrid(
      wideCols: 3,
      narrowCols: 3,
      compactOnNarrow: false,
      builders: tiles,
    );
  }

  Widget _buildUniformTileGrid({
    required int wideCols,
    required int narrowCols,
    required List<Widget Function(bool compact)> builders,
    bool compactOnNarrow = true,
  }) {
    return LayoutBuilder(
      builder: (context, c) {
        final isNarrow = c.maxWidth < 380;
        final cols = isNarrow ? narrowCols : wideCols;
        final spacing = isNarrow ? 6.0 : 8.0;
        final tileW = math.max(1.0, (c.maxWidth - spacing * (cols - 1)) / cols);
        final compact = isNarrow && compactOnNarrow;
        return Wrap(
          spacing: spacing,
          runSpacing: spacing,
          children: builders
              .map((build) => SizedBox(width: tileW, child: build(compact)))
              .toList(growable: false),
        );
      },
    );
  }

  Widget _buildShortcutsStrip() {
    const shortcuts = [
      ('ctrl_alt_del', 'Ctrl+Alt+Del'),
      ('task_mgr', '任务管理器'),
      ('win_d', '显示桌面'),
      ('win_l', '锁定屏幕'),
      ('alt_tab', 'Alt+Tab'),
      ('alt_f4', 'Alt+F4'),
    ];
    return Container(
      padding: const EdgeInsets.all(8),
      decoration: BoxDecoration(
        color: YqPalette.dark.cardSubtleBg,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: YqPalette.dark.border),
      ),
      child: Wrap(
        spacing: 6,
        runSpacing: 6,
        children: shortcuts
            .map(
              (entry) => ActionChip(
                backgroundColor: YqPalette.dark.cardBg,
                side: const BorderSide(color: Color(0xFF303944)),
                labelStyle: const TextStyle(
                  color: Color(0xFFE9EEF5),
                  fontSize: 11.5,
                  fontWeight: FontWeight.w600,
                ),
                label: Text(entry.$2),
                onPressed: () {
                  if (defaultTargetPlatform == TargetPlatform.macOS) {
                    _collapsePanel();
                  }
                  widget.onSendShortcut(entry.$1);
                },
              ),
            )
            .toList(growable: false),
      ),
    );
  }

  Widget _buildSendTextStrip() {
    return Row(
      children: [
        Expanded(
          child: TextField(
            controller: _textController,
            focusNode: _textFocusNode,
            style: const TextStyle(color: Colors.white, fontSize: 13),
            decoration: const InputDecoration(
              isDense: true,
              filled: true,
              fillColor: Color(0xFF191E25),
              hintText: '输入要发送到远端的文本（支持中文/密码）',
              hintStyle: TextStyle(color: Color(0xFF929FB0), fontSize: 12),
              border: OutlineInputBorder(
                borderSide: BorderSide(color: Color(0xFF303944)),
                borderRadius: BorderRadius.all(Radius.circular(8)),
              ),
              focusedBorder: OutlineInputBorder(
                borderSide: BorderSide(color: YqTheme.primaryHover),
                borderRadius: BorderRadius.all(Radius.circular(8)),
              ),
              contentPadding: EdgeInsets.symmetric(horizontal: 10, vertical: 9),
            ),
            onSubmitted: (_) => _submitText(),
          ),
        ),
        const SizedBox(width: 8),
        FilledButton(
          style: FilledButton.styleFrom(
            backgroundColor: YqTheme.actionFill,
            foregroundColor: Colors.white,
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
          ),
          onPressed: _submitText,
          child: const Text('发送'),
        ),
      ],
    );
  }
}

class _NetworkDetailsCard extends StatelessWidget {
  const _NetworkDetailsCard({
    super.key,
    required this.session,
    required this.signalColor,
    required this.onClose,
  });

  final YqSessionState session;
  final Color signalColor;
  final VoidCallback onClose;

  String _formatBitrate(int kbps) {
    if (kbps <= 0) return '--';
    if (kbps >= 1000) {
      return '${(kbps / 1000.0).toStringAsFixed(1)} Mbps';
    }
    return '$kbps kbps';
  }

  @override
  Widget build(BuildContext context) {
    final res = (session.width > 0 && session.height > 0)
        ? '${session.width}×${session.height}'
        : '--';
    return DecoratedBox(
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(13),
        boxShadow: const [
          BoxShadow(
            color: Color(0x66000000),
            blurRadius: 18,
            offset: Offset(0, 6),
          ),
        ],
      ),
      child: ClipRRect(
        borderRadius: BorderRadius.circular(13),
        child: RepaintBoundary(
          child: Material(
            color: YqTheme.uuPanelSurface,
            borderRadius: BorderRadius.circular(13),
            child: Container(
              constraints: const BoxConstraints(maxWidth: 320),
              padding: const EdgeInsets.fromLTRB(12, 9, 8, 9),
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(13),
                border: Border.all(color: YqPalette.dark.border, width: 1.0),
              ),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      _SignalDot(color: signalColor),
                      const SizedBox(width: 7),
                      const Text(
                        '网络与画质详情',
                        style: TextStyle(
                          color: Colors.white,
                          fontSize: 12,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                      const SizedBox(width: 10),
                      Flexible(
                        child: Text(
                          session.resolvedLinkLabel,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            color: session.activeRoute.badgeColor,
                            fontSize: 11,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                      ),
                      const SizedBox(width: 6),
                      InkWell(
                        key: const Key('hud_network_details_close'),
                        borderRadius: BorderRadius.circular(6),
                        onTap: onClose,
                        child: const Padding(
                          padding: EdgeInsets.all(2),
                          child: Icon(
                            Icons.close_rounded,
                            size: 14,
                            color: Color(0xFFB1BDCC),
                          ),
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 6),
                  Wrap(
                    spacing: 12,
                    runSpacing: 4,
                    children: [
                      _MetricPair(
                        label: 'FPS',
                        value: session.fps > 0 ? '${session.fps}' : '--',
                      ),
                      _MetricPair(
                        label: '解码码率',
                        value: _formatBitrate(session.bitrateKbps),
                      ),
                      _MetricPair(
                        label: '往返延迟 RTT',
                        value: session.formatRtt() ?? '暂无数据',
                      ),
                      _MetricPair(
                        label: '画质',
                        value: session.qualityTier.label,
                      ),
                      _MetricPair(label: '色彩', value: session.colorMode.label),
                      _MetricPair(
                        label: '目标帧率',
                        value:
                            '${session.targetFps > 0 ? session.targetFps : 60} Hz',
                      ),
                      _MetricPair(label: '分辨率', value: res),
                      if (session.hudPeerGnbIp.trim().isNotEmpty)
                        _MetricPair(
                          key: const Key('hud_net_peer_gnb_ip'),
                          label: '对端 GNB',
                          value:
                              '${session.hudPeerGnbIp.trim()}${session.activeRoute == YqSessionRoute.gnb ? ' (使用中)' : (session.canUpgradeToGnb ? ' (可切换)' : '')}',
                        ),
                      if (session.hudLocalGnbIp.trim().isNotEmpty)
                        _MetricPair(
                          key: const Key('hud_net_local_gnb_ip'),
                          label: '本机 GNB',
                          value: session.hudLocalGnbIp.trim(),
                        ),
                    ],
                  ),
                  if (session.highLatency) ...[
                    const SizedBox(height: 5),
                    Text(
                      session.qualitySupported &&
                              session.qualityTier != YqQualityTier.smooth
                          ? '延迟较高，可尝试切换至「流畅」画质。'
                          : '延迟较高，请检查两端的网络连接。',
                      key: const Key('hud_latency_advice'),
                      style: const TextStyle(
                        color: _latencyWarning,
                        fontSize: 12,
                      ),
                    ),
                  ],
                  if (session.phase == YqSessionPhase.connected &&
                      session.hudTelemetry.isNotEmpty) ...[
                    const SizedBox(height: 5),
                    Text(
                      session.hudTelemetry,
                      style: YqTheme.monoStyle(
                        color: YqPalette.dark.navActiveFg,
                        fontSize: 11,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                  ],
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _MetricPair extends StatelessWidget {
  const _MetricPair({super.key, required this.label, required this.value});

  final String label;
  final String value;

  @override
  Widget build(BuildContext context) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Text(
          '$label ',
          style: const TextStyle(color: Color(0xFFB1BDCC), fontSize: 11),
        ),
        Flexible(
          child: Text(
            value,
            style: YqTheme.monoStyle(
              color: Colors.white,
              fontSize: 11.2,
              fontWeight: FontWeight.w700,
            ),
          ),
        ),
      ],
    );
  }
}

class _SignalDot extends StatelessWidget {
  const _SignalDot({required this.color});

  final Color color;

  @override
  Widget build(BuildContext context) {
    return Container(
      width: 10,
      height: 10,
      decoration: BoxDecoration(
        color: color,
        shape: BoxShape.circle,
        border: Border.all(color: Colors.white.withAlpha(110), width: 1),
        boxShadow: [
          BoxShadow(
            color: color.withAlpha(190),
            blurRadius: 8,
            spreadRadius: 1,
          ),
          BoxShadow(
            color: color.withAlpha(90),
            blurRadius: 14,
            spreadRadius: 2,
          ),
        ],
      ),
    );
  }
}

class _HudSectionHeader extends StatelessWidget {
  const _HudSectionHeader({required this.icon, required this.title});

  final IconData icon;
  final String title;

  @override
  Widget build(BuildContext context) {
    return Row(
      children: [
        Icon(icon, size: 12.5, color: YqTheme.primaryHover),
        const SizedBox(width: 5),
        Text(
          title,
          style: const TextStyle(
            color: Color(0xFFB1BDCC),
            fontSize: 11,
            fontWeight: FontWeight.w700,
            letterSpacing: 0.4,
          ),
        ),
      ],
    );
  }
}

class _FilterTabPill extends StatefulWidget {
  const _FilterTabPill({
    super.key,
    required this.label,
    required this.selected,
    required this.onTap,
  });

  final String label;
  final bool selected;
  final VoidCallback onTap;

  @override
  State<_FilterTabPill> createState() => _FilterTabPillState();
}

class _FilterTabPillState extends State<_FilterTabPill> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    return MouseRegion(
      cursor: SystemMouseCursors.click,
      onEnter: (_) => setState(() => _hovered = true),
      onExit: (_) => setState(() => _hovered = false),
      child: Material(
        color: Colors.transparent,
        borderRadius: BorderRadius.circular(8),
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: widget.onTap,
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 140),
            padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 5),
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(8),
              gradient: widget.selected
                  ? const LinearGradient(
                      colors: [YqTheme.actionFill, YqTheme.primaryDark],
                    )
                  : null,
              color: !widget.selected && _hovered
                  ? YqPalette.dark.cardHoverBg
                  : null,
              border: Border.all(
                color: widget.selected
                    ? const Color(0x88B4CEEF)
                    : (_hovered
                          ? YqPalette.dark.borderStrong
                          : Colors.transparent),
              ),
              boxShadow: widget.selected
                  ? const [
                      BoxShadow(
                        color: Color(0x40476997),
                        blurRadius: 8,
                        offset: Offset(0, 2),
                      ),
                    ]
                  : null,
            ),
            child: Center(
              child: Text(
                widget.label,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  color: widget.selected
                      ? Colors.white
                      : (_hovered
                            ? YqPalette.dark.textPrimary
                            : YqPalette.dark.textSecondary),
                  fontSize: 11.5,
                  fontWeight: FontWeight.w700,
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _HudBadge extends StatelessWidget {
  const _HudBadge({
    super.key,
    required this.label,
    required this.color,
    this.glowDot = false,
    this.mono = false,
  });

  final String label;
  final Color color;
  final bool glowDot;
  final bool mono;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
      decoration: BoxDecoration(
        color: color.withAlpha(42),
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: color.withAlpha(155)),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          if (glowDot) ...[
            Container(
              width: 5,
              height: 5,
              decoration: BoxDecoration(
                color: color,
                shape: BoxShape.circle,
                boxShadow: [
                  BoxShadow(color: color.withAlpha(55), blurRadius: 5),
                ],
              ),
            ),
            const SizedBox(width: 4),
          ],
          Text(
            label,
            style: mono
                ? YqTheme.monoStyle(
                    color: color,
                    fontSize: 10.5,
                    fontWeight: FontWeight.w700,
                  )
                : TextStyle(
                    color: color,
                    fontSize: 10.5,
                    fontWeight: FontWeight.w700,
                  ),
          ),
        ],
      ),
    );
  }
}

class _HudTelemetryMonoChip extends StatelessWidget {
  const _HudTelemetryMonoChip({
    super.key,
    required this.text,
    required this.highLatency,
    this.compact = false,
  });

  final String text;
  final bool highLatency;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: EdgeInsets.symmetric(
        horizontal: compact ? 5.0 : 7.5,
        vertical: compact ? 2.0 : 2.5,
      ),
      decoration: BoxDecoration(
        color: YqPalette.dark.cardSubtleBg,
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: YqPalette.dark.border),
      ),
      child: Text(
        highLatency ? '延迟较高 · $text' : text,
        maxLines: 1,
        overflow: TextOverflow.ellipsis,
        style: YqTheme.monoStyle(
          color: highLatency ? _latencyWarning : const Color(0xFFCDD6E2),
          fontSize: compact ? 9.2 : 10.5,
          fontWeight: FontWeight.w700,
        ),
      ),
    );
  }
}

class _TopActionChip extends StatelessWidget {
  const _TopActionChip({
    super.key,
    required this.icon,
    required this.label,
    required this.active,
    required this.onTap,
    this.compact = false,
  });

  final IconData icon;
  final String label;
  final bool active;
  final VoidCallback onTap;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    return Material(
      color: active ? YqPalette.dark.navActiveBg : YqPalette.dark.cardBg,
      borderRadius: BorderRadius.circular(999),
      child: InkWell(
        borderRadius: BorderRadius.circular(999),
        onTap: onTap,
        child: Container(
          padding: EdgeInsets.symmetric(
            horizontal: compact ? 6 : 8,
            vertical: compact ? 3.5 : 4,
          ),
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(999),
            border: Border.all(
              color: active ? YqTheme.primary : YqPalette.dark.border,
            ),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(
                icon,
                size: compact ? 12 : 13,
                color: active
                    ? YqPalette.dark.navActiveFg
                    : const Color(0xFFCDD6E2),
              ),
              SizedBox(width: compact ? 3 : 4),
              Text(
                label,
                style: TextStyle(
                  color: active ? Colors.white : const Color(0xFFCDD6E2),
                  fontSize: compact ? 10.2 : 11,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _TopIconBtn extends StatelessWidget {
  const _TopIconBtn({
    super.key,
    required this.icon,
    required this.tooltip,
    required this.active,
    required this.onTap,
    this.compact = false,
  });

  final IconData icon;
  final String tooltip;
  final bool active;
  final VoidCallback onTap;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: tooltip,
      child: Material(
        color: active ? YqPalette.dark.navActiveBg : YqPalette.dark.cardBg,
        borderRadius: BorderRadius.circular(8),
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: onTap,
          child: Container(
            padding: EdgeInsets.all(compact ? 4.5 : 6),
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(8),
              border: Border.all(
                color: active ? YqTheme.primary : YqPalette.dark.border,
              ),
            ),
            child: Icon(
              icon,
              size: compact ? 14 : 15,
              color: active
                  ? YqPalette.dark.navActiveFg
                  : YqPalette.dark.textPrimary,
            ),
          ),
        ),
      ),
    );
  }
}

class _DisplaySegmentChip extends StatefulWidget {
  const _DisplaySegmentChip({
    super.key,
    required this.label,
    required this.tooltip,
    required this.selected,
    required this.onTap,
  });

  final String label;
  final String tooltip;
  final bool selected;
  final VoidCallback onTap;

  @override
  State<_DisplaySegmentChip> createState() => _DisplaySegmentChipState();
}

class _DisplaySegmentChipState extends State<_DisplaySegmentChip> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: widget.tooltip,
      child: MouseRegion(
        cursor: SystemMouseCursors.click,
        onEnter: (_) => setState(() => _hovered = true),
        onExit: (_) => setState(() => _hovered = false),
        child: Material(
          color: Colors.transparent,
          borderRadius: BorderRadius.circular(6),
          child: InkWell(
            borderRadius: BorderRadius.circular(6),
            onTap: widget.onTap,
            child: AnimatedContainer(
              duration: const Duration(milliseconds: 130),
              padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 4),
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(6),
                gradient: widget.selected
                    ? const LinearGradient(
                        colors: [YqTheme.actionFill, YqTheme.primaryDark],
                      )
                    : null,
                color: !widget.selected && _hovered
                    ? YqPalette.dark.cardHoverBg
                    : null,
                boxShadow: widget.selected
                    ? const [BoxShadow(color: Color(0x40476997), blurRadius: 6)]
                    : null,
              ),
              child: Text(
                widget.label,
                style: TextStyle(
                  color: widget.selected
                      ? Colors.white
                      : (_hovered
                            ? YqPalette.dark.textPrimary
                            : YqPalette.dark.textSecondary),
                  fontSize: 11.5,
                  fontWeight: FontWeight.w700,
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _QualityTierPill extends StatefulWidget {
  const _QualityTierPill({
    super.key,
    required this.label,
    required this.selected,
    required this.enabled,
    required this.onTap,
  });

  final String label;
  final bool selected;
  final bool enabled;
  final VoidCallback onTap;

  @override
  State<_QualityTierPill> createState() => _QualityTierPillState();
}

class _QualityTierPillState extends State<_QualityTierPill> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final activeHover = widget.enabled && !widget.selected && _hovered;
    return MouseRegion(
      cursor: widget.enabled
          ? SystemMouseCursors.click
          : SystemMouseCursors.basic,
      onEnter: (_) => setState(() => _hovered = true),
      onExit: (_) => setState(() => _hovered = false),
      child: Material(
        color: Colors.transparent,
        borderRadius: BorderRadius.circular(999),
        child: InkWell(
          borderRadius: BorderRadius.circular(999),
          onTap: widget.enabled ? widget.onTap : null,
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 130),
            padding: const EdgeInsets.symmetric(horizontal: 7.5, vertical: 4),
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(999),
              gradient: widget.selected && widget.enabled
                  ? const LinearGradient(
                      colors: [YqTheme.actionFill, YqTheme.primaryDark],
                    )
                  : null,
              color: widget.selected && !widget.enabled
                  ? YqPalette.dark.border
                  : (activeHover ? YqPalette.dark.cardHoverBg : null),
              boxShadow: widget.selected && widget.enabled
                  ? const [BoxShadow(color: Color(0x40476997), blurRadius: 7)]
                  : null,
            ),
            child: Text(
              widget.label,
              style: TextStyle(
                color: widget.enabled
                    ? (widget.selected
                          ? Colors.white
                          : (activeHover
                                ? Colors.white
                                : const Color(0xFFCDD6E2)))
                    : YqPalette.dark.textMuted,
                fontSize: 11.5,
                fontWeight: FontWeight.w700,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _ActionTile extends StatefulWidget {
  const _ActionTile({
    super.key,
    required this.icon,
    required this.label,
    required this.active,
    required this.tooltip,
    required this.onTap,
    this.activeAccent = YqTheme.primaryHover,
    this.badgeCount = 0,
    this.badgeKey,
    this.compactHorizontal = false,
  });

  final IconData icon;
  final String label;
  final bool active;
  final String tooltip;
  final VoidCallback? onTap;
  final Color activeAccent;
  final int badgeCount;
  final Key? badgeKey;
  final bool compactHorizontal;

  @override
  State<_ActionTile> createState() => _ActionTileState();
}

class _ActionTileState extends State<_ActionTile> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final enabled = widget.onTap != null;
    final hovered = enabled && _hovered;
    final bg = !enabled
        ? YqPalette.dark.cardSubtleBg
        : (widget.active
              ? widget.activeAccent.withAlpha(hovered ? 70 : 48)
              : (hovered ? YqPalette.dark.cardHoverBg : YqPalette.dark.cardBg));
    final border = !enabled
        ? const Color(0xFF252D38)
        : (widget.active
              ? widget.activeAccent
              : (hovered
                    ? YqPalette.dark.borderStrong
                    : YqPalette.dark.border));
    final fg = !enabled
        ? const Color(0xFF737E8F)
        : (widget.active || hovered
              ? Colors.white
              : YqPalette.dark.textPrimary);
    final iconColor = !enabled
        ? const Color(0xFF737E8F)
        : (widget.active
              ? widget.activeAccent
              : (hovered ? Colors.white : const Color(0xFFCDD6E2)));

    return Tooltip(
      message: widget.tooltip,
      child: MouseRegion(
        cursor: enabled ? SystemMouseCursors.click : SystemMouseCursors.basic,
        onEnter: (_) => setState(() => _hovered = true),
        onExit: (_) => setState(() => _hovered = false),
        child: Material(
          color: Colors.transparent,
          borderRadius: BorderRadius.circular(11),
          child: InkWell(
            borderRadius: BorderRadius.circular(11),
            onTap: widget.onTap,
            child: AnimatedContainer(
              duration: const Duration(milliseconds: 130),
              padding: widget.compactHorizontal
                  ? const EdgeInsets.symmetric(horizontal: 10, vertical: 8)
                  : const EdgeInsets.symmetric(horizontal: 6, vertical: 7),
              decoration: BoxDecoration(
                color: bg,
                borderRadius: BorderRadius.circular(11),
                border: Border.all(
                  color: border,
                  width: widget.active ? 1.3 : 1.0,
                ),
                boxShadow: widget.active
                    ? [
                        BoxShadow(
                          color: widget.activeAccent.withAlpha(48),
                          blurRadius: 10,
                          spreadRadius: -2,
                        ),
                      ]
                    : null,
              ),
              child: Stack(
                clipBehavior: Clip.none,
                children: [
                  if (widget.compactHorizontal)
                    Row(
                      mainAxisAlignment: MainAxisAlignment.center,
                      children: [
                        Icon(widget.icon, size: 16, color: iconColor),
                        const SizedBox(width: 6),
                        Flexible(
                          child: Text(
                            widget.label,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              color: fg,
                              fontSize: 11.5,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                        ),
                      ],
                    )
                  else
                    Center(
                      child: Column(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Icon(widget.icon, size: 17, color: iconColor),
                          const SizedBox(height: 3),
                          Text(
                            widget.label,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              color: fg,
                              fontSize: 11.5,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                        ],
                      ),
                    ),
                  if (widget.badgeCount > 0)
                    Positioned(
                      right: widget.compactHorizontal ? 0 : -2,
                      top: widget.compactHorizontal ? -4 : -4,
                      child: Container(
                        key: widget.badgeKey,
                        padding: const EdgeInsets.symmetric(
                          horizontal: 5,
                          vertical: 1,
                        ),
                        decoration: BoxDecoration(
                          color: YqTheme.primaryHover,
                          borderRadius: BorderRadius.circular(999),
                        ),
                        child: Text(
                          '${widget.badgeCount}',
                          style: const TextStyle(
                            color: Colors.white,
                            fontSize: 10,
                            fontWeight: FontWeight.w800,
                          ),
                        ),
                      ),
                    ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}
