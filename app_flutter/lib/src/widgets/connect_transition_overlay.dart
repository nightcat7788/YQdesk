import 'dart:async';
import 'dart:ui' show ImageFilter;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import 'motion_primitives.dart';

/// Titanium Graphite & Signal Amber Concentric Radar Sonar multi-stage
/// connection transition stage (`节点寻址 -> QUIC 端到端握手 -> 身份鉴权 -> 硬解管线就绪`).
///
/// - Adapts automatically to Dark (Titanium Graphite) and Light (Warm
///   Sandstone) themes via `YqTheme.paletteOf(context)` + `BackdropFilter(18)`.
/// - Embeds `YqBrandMark` inside a zero-per-frame-allocation 3-ring
///   `YqRadarRipple` sonar (Signal Amber `#EA580C`/`#F97316` for QUIC, Emerald
///   `#10B981` for GNB P2P/LAN direct lock, warm gold in `reconnecting`).
/// - Supports one-key `Escape` cancellation while preserving all existing keys
///   (`connect_transition_overlay`, `connect_cancel_button`) and stage labels.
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
  static const List<({String title, String subtitle, IconData icon})> _stages =
      [
        (
          title: '节点寻址',
          subtitle: '探测直连路由与最近加速中继',
          icon: Icons.radar_rounded,
        ),
        (
          title: 'QUIC 端到端握手',
          subtitle: '建立低延迟加密多路复用通道',
          icon: Icons.bolt_rounded,
        ),
        (
          title: '身份鉴权',
          subtitle: '校验设备指纹与访问权限',
          icon: Icons.verified_user_rounded,
        ),
        (
          title: '硬解管线就绪',
          subtitle: '初始化 DXGI 零拷贝视频表面',
          icon: Icons.monitor_heart_rounded,
        ),
      ];

  static final RegExp _privateLanIpPattern = RegExp(
    r'\b(10\.\d{1,3}\.\d{1,3}\.\d{1,3}|192\.168\.\d{1,3}\.\d{1,3}|172\.(1[6-9]|2\d|3[0-1])\.\d{1,3}\.\d{1,3})\b',
  );

  final FocusNode _focusNode = FocusNode(debugLabel: 'ConnectOverlayFocus');
  int _activeStage = 0;
  Timer? _stageTimer;

  @override
  void initState() {
    super.initState();
    _syncStageFromNotice(widget.session.notice);
    HardwareKeyboard.instance.addHandler(_handleHardwareKey);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && !_focusNode.hasFocus) {
        _focusNode.requestFocus();
      }
    });
    _stageTimer = Timer.periodic(const Duration(milliseconds: 520), (_) {
      if (!mounted) return;
      if (_activeStage < _stages.length - 1) {
        setState(() => _activeStage++);
      } else {
        _stageTimer?.cancel();
      }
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
    if (oldWidget.session.notice != widget.session.notice) {
      _syncStageFromNotice(widget.session.notice);
    }
  }

  void _syncStageFromNotice(String notice) {
    final lower = notice.toLowerCase();
    var targetStage = _activeStage;
    if (lower.contains('硬解') ||
        lower.contains('管线') ||
        lower.contains('渲染') ||
        lower.contains('video')) {
      targetStage = 3;
    } else if (lower.contains('鉴权') ||
        lower.contains('验证') ||
        lower.contains('授权') ||
        lower.contains('auth')) {
      targetStage = 2;
    } else if (lower.contains('quic') ||
        lower.contains('握手') ||
        lower.contains('handshake')) {
      targetStage = 1;
    }
    if (targetStage > _activeStage) {
      setState(() => _activeStage = targetStage);
    }
  }

  bool _detectLanOrGnb(YqSessionState session) {
    if (widget.isLanOrGnbHint != null) {
      return widget.isLanOrGnbHint!;
    }
    final combined =
        '${session.peerLabel} ${session.notice} ${session.hudTelemetry}';
    final lower = combined.toLowerCase();
    return lower.contains('10.199.') ||
        lower.contains('gnb') ||
        lower.contains('局域网') ||
        lower.contains('内网') ||
        lower.contains('lan:') ||
        _privateLanIpPattern.hasMatch(combined);
  }

  @override
  void dispose() {
    HardwareKeyboard.instance.removeHandler(_handleHardwareKey);
    _stageTimer?.cancel();
    _focusNode.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final session = widget.session;
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final isReconnecting = session.phase == YqSessionPhase.reconnecting;
    final isDirectLanOrGnb = _detectLanOrGnb(session);
    final peerLabel = session.peerLabel.isNotEmpty ? session.peerLabel : '伙伴设备';
    final stage = _stages[_activeStage];

    const signalAmber = Color(0xFFEA580C);
    const signalAmberBright = Color(0xFFF97316);
    const amberSoftBgDark = Color(0xFF2B190E);
    const amberSoftBgLight = Color(0xFFFFF3EB);
    const amberSoftFgDark = Color(0xFFFDBA74);
    const amberSoftFgLight = Color(0xFFC2410C);

    final Color radarColor = isReconnecting
        ? const Color(0xFFF59E0B)
        : (isDirectLanOrGnb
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

    final linkModeBg = isDirectLanOrGnb
        ? p.okBg
        : (isDark ? amberSoftBgDark : amberSoftBgLight);
    final linkModeBorder = isDirectLanOrGnb
        ? p.okBorder
        : (isDark ? signalAmberBright : signalAmber);
    final linkModeFg = isDirectLanOrGnb
        ? p.okFg
        : (isDark ? amberSoftFgDark : amberSoftFgLight);
    final linkModeText = isDirectLanOrGnb
        ? '● GNB / 局域网直连寻址'
        : '● QUIC BBRv3 多路寻址';

    final stepBadgeBg = isReconnecting
        ? p.warnBg
        : (isDark ? const Color(0xFF141518) : p.cardSubtleBg);
    final stepBadgeBorder = isReconnecting ? p.warnBorder : cardBorder;
    final stepBadgeFg = isReconnecting ? p.warnFg : p.textSecondary;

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
                                  Wrap(
                                    spacing: 8,
                                    runSpacing: 6,
                                    alignment: WrapAlignment.center,
                                    crossAxisAlignment:
                                        WrapCrossAlignment.center,
                                    children: [
                                      Container(
                                        key: const Key(
                                          'connect_link_mode_capsule',
                                        ),
                                        padding: const EdgeInsets.symmetric(
                                          horizontal: 10,
                                          vertical: 4,
                                        ),
                                        decoration: BoxDecoration(
                                          color: linkModeBg,
                                          borderRadius: BorderRadius.circular(
                                            999,
                                          ),
                                          border: Border.all(
                                            color: linkModeBorder.withAlpha(
                                              isDark ? 185 : 170,
                                            ),
                                          ),
                                        ),
                                        child: Text(
                                          linkModeText,
                                          style: TextStyle(
                                            color: linkModeFg,
                                            fontSize: 11,
                                            fontWeight: FontWeight.w700,
                                          ),
                                        ),
                                      ),
                                      Container(
                                        padding: const EdgeInsets.symmetric(
                                          horizontal: 9,
                                          vertical: 4,
                                        ),
                                        decoration: BoxDecoration(
                                          color: stepBadgeBg,
                                          borderRadius: BorderRadius.circular(
                                            999,
                                          ),
                                          border: Border.all(
                                            color: stepBadgeBorder,
                                          ),
                                        ),
                                        child: Text(
                                          isReconnecting
                                              ? '断线重连中 · ${_activeStage + 1}/${_stages.length}'
                                              : '步骤 ${_activeStage + 1}/${_stages.length}',
                                          style: YqTheme.monoStyle(
                                            color: stepBadgeFg,
                                            fontSize: 10.8,
                                            fontWeight: FontWeight.w700,
                                          ),
                                        ),
                                      ),
                                    ],
                                  ),
                                  const SizedBox(height: 12),
                                  YqRadarRipple(
                                    key: const Key('connect_radar_ripple'),
                                    size: 128,
                                    minRadius: 27,
                                    color: radarColor,
                                    stagePulseToken: _activeStage,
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
                                              key: ValueKey<int>(_activeStage),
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
                                                stage.icon,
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
                                  Text(
                                    session.notice.isNotEmpty
                                        ? session.notice
                                        : '${stage.title} · ${stage.subtitle}',
                                    textAlign: TextAlign.center,
                                    style: TextStyle(
                                      color: p.textSecondary,
                                      fontSize: 12.8,
                                      height: 1.42,
                                    ),
                                  ),
                                  const SizedBox(height: 16),
                                  _StageProgressTrack(
                                    activeStage: _activeStage,
                                    accentColor: radarColor,
                                    isReconnecting: isReconnecting,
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

class _StageProgressTrack extends StatelessWidget {
  const _StageProgressTrack({
    required this.activeStage,
    required this.accentColor,
    required this.isReconnecting,
  });

  final int activeStage;
  final Color accentColor;
  final bool isReconnecting;

  static const List<String> _labels = [
    '节点寻址',
    'QUIC 端到端握手',
    '身份鉴权',
    '硬解管线就绪',
  ];

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final progress = ((activeStage + 1) / _labels.length).clamp(0.0, 1.0);
    final trackBg = isDark
        ? const Color(0xD9141518)
        : p.cardSubtleBg.withAlpha(235);
    final trackBorder = isDark ? const Color(0xFF2A2C32) : p.border;
    final itemBg = isDark ? const Color(0xFF1B1C20) : p.cardBg;
    final activeBg = isReconnecting
        ? p.warnBg
        : (isDark ? const Color(0xFF2B190E) : const Color(0xFFFFF3EB));
    final activeFg = isReconnecting
        ? p.warnFg
        : (isDark ? const Color(0xFFFDBA74) : const Color(0xFFC2410C));

    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: trackBg,
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: trackBorder),
      ),
      child: Column(
        children: [
          // Luminous spring progress rail with monospace stage indicators.
          Row(
            children: [
              for (var i = 0; i < _labels.length; i++) ...[
                AnimatedContainer(
                  duration: const Duration(milliseconds: 240),
                  curve: Curves.easeOutBack,
                  padding: const EdgeInsets.symmetric(
                    horizontal: 6.5,
                    vertical: 2,
                  ),
                  decoration: BoxDecoration(
                    color: i < activeStage
                        ? p.okBg
                        : (i == activeStage ? activeBg : itemBg),
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(
                      color: i < activeStage
                          ? p.okBorder
                          : (i == activeStage ? accentColor : trackBorder),
                      width: i == activeStage ? 1.2 : 1.0,
                    ),
                  ),
                  child: Text(
                    '0${i + 1}',
                    style: YqTheme.monoStyle(
                      color: i < activeStage
                          ? p.okFg
                          : (i == activeStage ? activeFg : p.textMuted),
                      fontSize: 10.2,
                      fontWeight: FontWeight.w800,
                    ),
                  ),
                ),
                if (i < _labels.length - 1)
                  Expanded(
                    child: Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 4),
                      child: ClipRRect(
                        borderRadius: BorderRadius.circular(999),
                        child: AnimatedContainer(
                          duration: const Duration(milliseconds: 260),
                          curve: Curves.easeOutCubic,
                          height: 3,
                          decoration: BoxDecoration(
                            gradient: i < activeStage
                                ? LinearGradient(
                                    colors: [YqTheme.emerald, accentColor],
                                  )
                                : (i == activeStage
                                      ? LinearGradient(
                                          colors: [
                                            accentColor,
                                            trackBorder,
                                          ],
                                        )
                                      : null),
                            color: i > activeStage ? trackBorder : null,
                          ),
                        ),
                      ),
                    ),
                  ),
              ],
            ],
          ),
          const SizedBox(height: 8),
          ClipRRect(
            borderRadius: BorderRadius.circular(999),
            child: TweenAnimationBuilder<double>(
              tween: Tween<double>(begin: 0.25, end: progress),
              duration: const Duration(milliseconds: 280),
              curve: Curves.easeOutCubic,
              builder: (context, value, _) {
                return LinearProgressIndicator(
                  minHeight: 3.5,
                  value: value,
                  backgroundColor: trackBorder,
                  valueColor: AlwaysStoppedAnimation<Color>(accentColor),
                );
              },
            ),
          ),
          const SizedBox(height: 9),
          for (var i = 0; i < _labels.length; i++)
            AnimatedContainer(
              duration: const Duration(milliseconds: 220),
              curve: Curves.easeOutCubic,
              margin: EdgeInsets.only(bottom: i == _labels.length - 1 ? 0 : 5),
              padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 6),
              decoration: BoxDecoration(
                color: i == activeStage ? activeBg : Colors.transparent,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(
                  color: i == activeStage
                      ? accentColor.withAlpha(isDark ? 160 : 140)
                      : Colors.transparent,
                ),
              ),
              child: Row(
                children: [
                  AnimatedContainer(
                    duration: const Duration(milliseconds: 220),
                    width: 20,
                    height: 20,
                    decoration: BoxDecoration(
                      shape: BoxShape.circle,
                      color: i < activeStage
                          ? YqTheme.emerald
                          : (i == activeStage ? accentColor : itemBg),
                      border: Border.all(
                        color: i < activeStage
                            ? YqTheme.emerald
                            : (i == activeStage
                                  ? accentColor
                                  : (isDark
                                        ? const Color(0xFF3F424B)
                                        : p.borderStrong)),
                      ),
                    ),
                    child: Icon(
                      i < activeStage
                          ? Icons.check_rounded
                          : (i == activeStage
                                ? Icons.bolt_rounded
                                : Icons.circle),
                      size: i < activeStage ? 12.5 : (i == activeStage ? 12 : 5),
                      color: i <= activeStage ? Colors.white : p.textMuted,
                    ),
                  ),
                  const SizedBox(width: 9),
                  Expanded(
                    child: Text(
                      _labels[i],
                      style: TextStyle(
                        color: i <= activeStage ? p.textPrimary : p.textMuted,
                        fontSize: 12.5,
                        fontWeight: i == activeStage
                            ? FontWeight.w700
                            : FontWeight.w600,
                      ),
                    ),
                  ),
                  Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 7,
                      vertical: 2,
                    ),
                    decoration: BoxDecoration(
                      color: i < activeStage
                          ? p.okBg
                          : (i == activeStage ? activeBg : Colors.transparent),
                      borderRadius: BorderRadius.circular(999),
                    ),
                    child: Text(
                      i < activeStage
                          ? '已完成'
                          : (i == activeStage ? '进行中' : '待执行'),
                      style: TextStyle(
                        color: i < activeStage
                            ? p.okFg
                            : (i == activeStage ? activeFg : p.textMuted),
                        fontSize: 11,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                ],
              ),
            ),
        ],
      ),
    );
  }
}
