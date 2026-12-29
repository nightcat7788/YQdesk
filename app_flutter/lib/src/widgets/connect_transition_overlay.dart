import 'dart:async';
import 'dart:ui' show ImageFilter;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import 'motion_primitives.dart';

/// The radar stays active while the session is pending. Only the transport
/// can identify a path. A peer label or a notice may mention other networks.
class YqConnectTransitionOverlay extends StatefulWidget {
  const YqConnectTransitionOverlay({
    super.key,
    required this.session,
    required this.onCancel,
    this.isLanOrGnbHint,
  });

  final YqSessionState session;
  final VoidCallback onCancel;
  final bool? isLanOrGnbHint;

  @override
  State<YqConnectTransitionOverlay> createState() =>
      _YqConnectTransitionOverlayState();
}

class _YqConnectTransitionOverlayState
    extends State<YqConnectTransitionOverlay> {
  final FocusNode _focusNode = FocusNode(debugLabel: 'ConnectOverlayFocus');
  Timer? _helpTimer;
  bool _showHelp = false;

  @override
  void initState() {
    super.initState();
    _scheduleHelp();
    HardwareKeyboard.instance.addHandler(_handleHardwareKey);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && !_focusNode.hasFocus) {
        _focusNode.requestFocus();
      }
    });
  }

  // Waiting longer can warrant advice, never a claim of progress.
  void _scheduleHelp() {
    _helpTimer?.cancel();
    _showHelp = false;
    _helpTimer = Timer(const Duration(seconds: 8), () {
      setState(() => _showHelp = true);
    });
  }

  bool _handleHardwareKey(KeyEvent event) {
    if (!mounted) return false;
    if (event is KeyDownEvent &&
        event.logicalKey == LogicalKeyboardKey.escape) {
      widget.onCancel();
      return true;
    }
    return false;
  }

  @override
  void didUpdateWidget(covariant YqConnectTransitionOverlay oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.session.phase != widget.session.phase ||
        oldWidget.session.peerLabel != widget.session.peerLabel) {
      _scheduleHelp();
    }
  }

  @override
  void dispose() {
    HardwareKeyboard.instance.removeHandler(_handleHardwareKey);
    _helpTimer?.cancel();
    _focusNode.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final session = widget.session;
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final isReconnecting = session.phase == YqSessionPhase.reconnecting;
    final peerLabel = session.peerLabel.isNotEmpty ? session.peerLabel : '伙伴设备';
    final isIntranet =
        session.hudPathKind == 'gnb' || session.hudPathKind == 'lan';
    final linkModeText = switch (session.hudPathKind) {
      'gnb' ||
      'lan' ||
      'p2p' ||
      'self_relay' ||
      'public_relay' => session.resolvedLinkLabel,
      _ when widget.isLanOrGnbHint == true => '正在尝试内网连接',
      _ => '正在确认线路',
    };
    final pulseToken = Object.hash(session.phase, linkModeText);
    final notice = session.notice.trim();

    const signalAmber = Color(0xFFEA580C);
    const signalAmberBright = Color(0xFFF97316);
    const amberSoftBgDark = Color(0xFF2B190E);
    const amberSoftBgLight = Color(0xFFFFF3EB);
    const amberSoftFgDark = Color(0xFFFDBA74);
    const amberSoftFgLight = Color(0xFFC2410C);

    final Color radarColor = isReconnecting
        ? const Color(0xFFF59E0B)
        : (isIntranet
              ? YqTheme.emerald
              : (isDark ? signalAmberBright : signalAmber));

    final scrimColor = isDark
        ? const Color(0xCC111214)
        : const Color(0xCCF6F5F2);
    final glassColors = isDark
        ? const [Color(0xEB1B1C20), Color(0xF5141518)]
        : const [Color(0xF5FFFFFF), Color(0xF5F6F5F2)];
    final cardBorder = isDark ? const Color(0xFF2A2C32) : p.border;
    final specular = YqTheme.glassSpecularHighlight(isDark);

    final linkModeBg = isIntranet
        ? p.okBg
        : (isDark ? amberSoftBgDark : amberSoftBgLight);
    final linkModeBorder = isIntranet
        ? p.okBorder
        : (isDark ? signalAmberBright : signalAmber);
    final linkModeFg = isIntranet
        ? p.okFg
        : (isDark ? amberSoftFgDark : amberSoftFgLight);

    return Focus(
      focusNode: _focusNode,
      autofocus: true,
      child: ColoredBox(
        key: const Key('connect_transition_overlay'),
        color: scrimColor,
        child: SafeArea(
          child: Center(
            child: SingleChildScrollView(
              padding: const EdgeInsets.all(16),
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 440),
                child: DecoratedBox(
                  decoration: BoxDecoration(
                    borderRadius: BorderRadius.circular(22),
                    boxShadow: [
                      BoxShadow(
                        color: p.cardShadow,
                        blurRadius: isDark ? 34 : 22,
                        offset: const Offset(0, 12),
                      ),
                      BoxShadow(
                        color: radarColor.withAlpha(isDark ? 32 : 20),
                        blurRadius: 28,
                        spreadRadius: -6,
                      ),
                    ],
                  ),
                  child: ClipRRect(
                    borderRadius: BorderRadius.circular(22),
                    child: BackdropFilter(
                      filter: ImageFilter.blur(sigmaX: 18, sigmaY: 18),
                      child: Container(
                        decoration: BoxDecoration(
                          gradient: LinearGradient(
                            begin: Alignment.topCenter,
                            end: Alignment.bottomCenter,
                            colors: glassColors,
                          ),
                          borderRadius: BorderRadius.circular(22),
                          border: Border.all(
                            color: isReconnecting
                                ? p.warnBorder.withAlpha(180)
                                : cardBorder,
                            width: 1.0,
                          ),
                        ),
                        child: Stack(
                          children: [
                            Padding(
                              padding: const EdgeInsets.fromLTRB(
                                22,
                                20,
                                22,
                                20,
                              ),
                              child: Column(
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  Container(
                                    key: const Key('connect_link_mode_capsule'),
                                    padding: const EdgeInsets.symmetric(
                                      horizontal: 10,
                                      vertical: 4,
                                    ),
                                    decoration: BoxDecoration(
                                      color: linkModeBg,
                                      borderRadius: BorderRadius.circular(999),
                                      border: Border.all(
                                        color: linkModeBorder.withAlpha(
                                          isDark ? 185 : 170,
                                        ),
                                      ),
                                    ),
                                    child: Text(
                                      linkModeText,
                                      textAlign: TextAlign.center,
                                      style: TextStyle(
                                        color: linkModeFg,
                                        fontSize: 12,
                                        fontWeight: FontWeight.w700,
                                      ),
                                    ),
                                  ),
                                  const SizedBox(height: 12),
                                  YqRadarRipple(
                                    key: const Key('connect_radar_ripple'),
                                    size: 128,
                                    minRadius: 27,
                                    color: radarColor,
                                    stagePulseToken: pulseToken,
                                    child: Stack(
                                      clipBehavior: Clip.none,
                                      alignment: Alignment.center,
                                      children: [
                                        const YqBrandMark(
                                          key: Key('connect_stage_brand_mark'),
                                          size: 46,
                                        ),
                                        Positioned(
                                          right: -5,
                                          bottom: -5,
                                          child: AnimatedSwitcher(
                                            duration: const Duration(
                                              milliseconds: 220,
                                            ),
                                            switchInCurve: Curves.easeOutBack,
                                            child: Container(
                                              key: ValueKey<int>(pulseToken),
                                              width: 22,
                                              height: 22,
                                              decoration: BoxDecoration(
                                                color: isDark
                                                    ? const Color(0xFF1B1C20)
                                                    : p.cardBg,
                                                shape: BoxShape.circle,
                                                border: Border.all(
                                                  color: radarColor,
                                                  width: 1.4,
                                                ),
                                                boxShadow: [
                                                  BoxShadow(
                                                    color: p.cardShadow,
                                                    blurRadius: 6,
                                                  ),
                                                ],
                                              ),
                                              child: Icon(
                                                isReconnecting
                                                    ? Icons.refresh_rounded
                                                    : isIntranet
                                                    ? Icons.lan_rounded
                                                    : Icons.radar_rounded,
                                                size: 12.5,
                                                color: radarColor,
                                              ),
                                            ),
                                          ),
                                        ),
                                      ],
                                    ),
                                  ),
                                  const SizedBox(height: 10),
                                  Text(
                                    isReconnecting
                                        ? '正在重连 $peerLabel'
                                        : '正在连接 $peerLabel',
                                    textAlign: TextAlign.center,
                                    maxLines: 2,
                                    overflow: TextOverflow.ellipsis,
                                    style: TextStyle(
                                      color: p.textPrimary,
                                      fontSize: 17.5,
                                      fontWeight: FontWeight.w800,
                                      letterSpacing: 0.2,
                                    ),
                                  ),
                                  const SizedBox(height: 5),
                                  Semantics(
                                    liveRegion: true,
                                    child: Text(
                                      notice.isNotEmpty && notice != '正在连接…'
                                          ? notice
                                          : '连接成功后会自动进入会话。',
                                      textAlign: TextAlign.center,
                                      style: TextStyle(
                                        color: p.textSecondary,
                                        fontSize: 13,
                                        height: 1.45,
                                      ),
                                    ),
                                  ),
                                  AnimatedSize(
                                    duration: const Duration(milliseconds: 200),
                                    curve: Curves.easeOutCubic,
                                    child: _showHelp
                                        ? Padding(
                                            padding: const EdgeInsets.only(
                                              top: 12,
                                            ),
                                            child: Text(
                                              '连接时间较长，请确认对方设备在线，或取消后重试。',
                                              textAlign: TextAlign.center,
                                              style: TextStyle(
                                                color: p.textSecondary,
                                                fontSize: 12.5,
                                                height: 1.45,
                                              ),
                                            ),
                                          )
                                        : const SizedBox.shrink(),
                                  ),
                                  const SizedBox(height: 16),
                                  SizedBox(
                                    width: double.infinity,
                                    child: YqSpringPressable(
                                      child: OutlinedButton.icon(
                                        key: const Key('connect_cancel_button'),
                                        style: OutlinedButton.styleFrom(
                                          foregroundColor: p.textPrimary,
                                          backgroundColor: isDark
                                              ? const Color(0xFF17181B)
                                              : p.cardSubtleBg,
                                          side: BorderSide(
                                            color: isDark
                                                ? const Color(0xFF3F424B)
                                                : p.borderStrong.withAlpha(180),
                                          ),
                                          shape: RoundedRectangleBorder(
                                            borderRadius: BorderRadius.circular(
                                              11,
                                            ),
                                          ),
                                          padding: const EdgeInsets.symmetric(
                                            vertical: 12,
                                          ),
                                        ),
                                        onPressed: widget.onCancel,
                                        icon: const Icon(
                                          Icons.close_rounded,
                                          size: 17,
                                        ),
                                        label: const Text(
                                          '取消连接 (Esc)',
                                          style: TextStyle(
                                            fontWeight: FontWeight.w700,
                                          ),
                                        ),
                                      ),
                                    ),
                                  ),
                                ],
                              ),
                            ),
                            Positioned(
                              top: 0,
                              left: 0,
                              right: 0,
                              child: IgnorePointer(
                                child: Container(
                                  height: 1,
                                  decoration: BoxDecoration(
                                    gradient: LinearGradient(
                                      colors: [
                                        specular.withAlpha(0),
                                        specular,
                                        specular,
                                        specular.withAlpha(0),
                                      ],
                                      stops: const [0.0, 0.08, 0.92, 1.0],
                                    ),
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
              ),
            ),
          ),
        ),
      ),
    );
  }
}
