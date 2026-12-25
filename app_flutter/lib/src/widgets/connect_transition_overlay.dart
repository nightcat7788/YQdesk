import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';

/// UU-style animated multi-stage connection transition overlay:
/// `节点寻址 -> QUIC 端到端握手 -> 身份鉴权 -> 硬解管线就绪`.
///
/// Uses finite stage transitions and pulse animations so both live sessions and
/// `pumpAndSettle()` widget tests remain deterministic and responsive.
class YqConnectTransitionOverlay extends StatefulWidget {
  const YqConnectTransitionOverlay({
    super.key,
    required this.session,
    required this.onCancel,
  });

  final YqSessionState session;
  final VoidCallback onCancel;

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

  int _activeStage = 0;
  Timer? _stageTimer;

  @override
  void initState() {
    super.initState();
    _syncStageFromNotice(widget.session.notice);
    _stageTimer = Timer.periodic(const Duration(milliseconds: 520), (_) {
      if (!mounted) return;
      if (_activeStage < _stages.length - 1) {
        setState(() => _activeStage++);
      } else {
        _stageTimer?.cancel();
      }
    });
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

  @override
  void dispose() {
    _stageTimer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final session = widget.session;
    final peerLabel = session.peerLabel.isNotEmpty ? session.peerLabel : '伙伴设备';
    final stage = _stages[_activeStage];

    return ColoredBox(
      key: const Key('connect_transition_overlay'),
      color: const Color(0xE6050914),
      child: SafeArea(
        child: Center(
          child: SingleChildScrollView(
            padding: const EdgeInsets.all(16),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 420),
              child: Container(
                padding: const EdgeInsets.all(24),
                decoration: BoxDecoration(
                  gradient: const LinearGradient(
                    begin: Alignment.topLeft,
                    end: Alignment.bottomRight,
                    colors: [
                      Color(0xFF131F38),
                      Color(0xFF0C1426),
                      Color(0xFF080E1C),
                    ],
                  ),
                  borderRadius: BorderRadius.circular(22),
                  border: Border.all(
                    color: const Color(0xFF33569E),
                    width: 1.3,
                  ),
                  boxShadow: const [
                    BoxShadow(
                      color: Color(0x553370FF),
                      blurRadius: 34,
                      spreadRadius: -4,
                    ),
                    BoxShadow(
                      color: Color(0x88000000),
                      blurRadius: 24,
                      offset: Offset(0, 12),
                    ),
                  ],
                ),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Row(
                      mainAxisAlignment: MainAxisAlignment.center,
                      children: [
                        Container(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 4,
                          ),
                          decoration: BoxDecoration(
                            color: const Color(0x263370FF),
                            borderRadius: BorderRadius.circular(999),
                            border: Border.all(color: const Color(0x665B93FF)),
                          ),
                          child: Text(
                            '通道建立中 · 步骤 ${_activeStage + 1}/${_stages.length}',
                            style: const TextStyle(
                              color: Color(0xFF93C5FD),
                              fontSize: 11,
                              fontWeight: FontWeight.w700,
                              fontFeatures: [FontFeature.tabularFigures()],
                            ),
                          ),
                        ),
                      ],
                    ),
                    const SizedBox(height: 16),
                    TweenAnimationBuilder<double>(
                      key: ValueKey<int>(_activeStage),
                      tween: Tween<double>(begin: 0.88, end: 1.0),
                      duration: const Duration(milliseconds: 340),
                      curve: Curves.easeOutBack,
                      builder: (context, scale, child) {
                        return Transform.scale(scale: scale, child: child);
                      },
                      child: Container(
                        width: 78,
                        height: 78,
                        padding: const EdgeInsets.all(6),
                        decoration: BoxDecoration(
                          shape: BoxShape.circle,
                          color: const Color(0x183370FF),
                          border: Border.all(
                            color: const Color(0x555B93FF),
                            width: 1.2,
                          ),
                        ),
                        child: Container(
                          decoration: BoxDecoration(
                            shape: BoxShape.circle,
                            gradient: const LinearGradient(
                              begin: Alignment.topLeft,
                              end: Alignment.bottomRight,
                              colors: [Color(0x443B82F6), Color(0x221D4ED8)],
                            ),
                            border: Border.all(
                              color: const Color(0xFF60A5FA),
                              width: 1.8,
                            ),
                            boxShadow: const [
                              BoxShadow(
                                color: Color(0x553370FF),
                                blurRadius: 18,
                              ),
                            ],
                          ),
                          child: Icon(
                            stage.icon,
                            size: 30,
                            color: const Color(0xFFBAE6FD),
                          ),
                        ),
                      ),
                    ),
                    const SizedBox(height: 18),
                    Text(
                      '正在连接 $peerLabel',
                      textAlign: TextAlign.center,
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        color: Colors.white,
                        fontSize: 17.5,
                        fontWeight: FontWeight.w800,
                        letterSpacing: 0.2,
                      ),
                    ),
                    const SizedBox(height: 6),
                    Text(
                      session.notice.isNotEmpty
                          ? session.notice
                          : '${stage.title} · ${stage.subtitle}',
                      textAlign: TextAlign.center,
                      style: const TextStyle(
                        color: Color(0xFF94A3B8),
                        fontSize: 13,
                        height: 1.45,
                      ),
                    ),
                    const SizedBox(height: 18),
                    _StageProgressTrack(activeStage: _activeStage),
                    const SizedBox(height: 18),
                    SizedBox(
                      width: double.infinity,
                      child: OutlinedButton.icon(
                        key: const Key('connect_cancel_button'),
                        style: OutlinedButton.styleFrom(
                          foregroundColor: const Color(0xFFE2E8F0),
                          backgroundColor: const Color(0x221E293B),
                          side: const BorderSide(color: Color(0xFF475569)),
                          shape: RoundedRectangleBorder(
                            borderRadius: BorderRadius.circular(11),
                          ),
                          padding: const EdgeInsets.symmetric(vertical: 12),
                        ),
                        onPressed: widget.onCancel,
                        icon: const Icon(Icons.close_rounded, size: 17),
                        label: const Text(
                          '取消连接',
                          style: TextStyle(fontWeight: FontWeight.w700),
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
    );
  }
}

class _StageProgressTrack extends StatelessWidget {
  const _StageProgressTrack({required this.activeStage});

  final int activeStage;

  static const List<String> _labels = [
    '节点寻址',
    'QUIC 端到端握手',
    '身份鉴权',
    '硬解管线就绪',
  ];

  @override
  Widget build(BuildContext context) {
    final progress = ((activeStage + 1) / _labels.length).clamp(0.0, 1.0);
    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: const Color(0xFF0A1120),
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: const Color(0xFF213252)),
      ),
      child: Column(
        children: [
          ClipRRect(
            borderRadius: BorderRadius.circular(999),
            child: LinearProgressIndicator(
              minHeight: 4,
              value: progress,
              backgroundColor: const Color(0xFF172238),
              valueColor: const AlwaysStoppedAnimation<Color>(
                Color(0xFF3B82F6),
              ),
            ),
          ),
          const SizedBox(height: 10),
          for (var i = 0; i < _labels.length; i++)
            AnimatedContainer(
              duration: const Duration(milliseconds: 200),
              margin: EdgeInsets.only(bottom: i == _labels.length - 1 ? 0 : 6),
              padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
              decoration: BoxDecoration(
                color: i == activeStage
                    ? const Color(0x1E3370FF)
                    : Colors.transparent,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(
                  color: i == activeStage
                      ? const Color(0x555B93FF)
                      : Colors.transparent,
                ),
              ),
              child: Row(
                children: [
                  AnimatedContainer(
                    duration: const Duration(milliseconds: 220),
                    width: 22,
                    height: 22,
                    decoration: BoxDecoration(
                      shape: BoxShape.circle,
                      gradient: i < activeStage
                          ? const LinearGradient(
                              colors: [Color(0xFF22C55E), Color(0xFF15803D)],
                            )
                          : (i == activeStage
                                ? const LinearGradient(
                                    colors: [
                                      Color(0xFF60A5FA),
                                      Color(0xFF2563EB),
                                    ],
                                  )
                                : null),
                      color: i > activeStage ? const Color(0xFF1A253B) : null,
                      border: Border.all(
                        color: i < activeStage
                            ? const Color(0xFF4ADE80)
                            : (i == activeStage
                                  ? const Color(0xFF93C5FD)
                                  : const Color(0xFF334155)),
                      ),
                      boxShadow: i <= activeStage
                          ? [
                              BoxShadow(
                                color: (i < activeStage
                                        ? const Color(0xFF22C55E)
                                        : const Color(0xFF3B82F6))
                                    .withAlpha(110),
                                blurRadius: 8,
                              ),
                            ]
                          : null,
                    ),
                    child: Icon(
                      i < activeStage
                          ? Icons.check_rounded
                          : (i == activeStage
                                ? Icons.sync_rounded
                                : Icons.circle),
                      size: i < activeStage ? 13 : (i == activeStage ? 12 : 6),
                      color: i <= activeStage
                          ? Colors.white
                          : const Color(0xFF64748B),
                    ),
                  ),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Text(
                      _labels[i],
                      style: TextStyle(
                        color: i <= activeStage
                            ? Colors.white
                            : const Color(0xFF64748B),
                        fontSize: 12.5,
                        fontWeight: i == activeStage
                            ? FontWeight.w700
                            : FontWeight.w500,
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
                          ? const Color(0x2216A34A)
                          : (i == activeStage
                                ? const Color(0x283370FF)
                                : Colors.transparent),
                      borderRadius: BorderRadius.circular(999),
                    ),
                    child: Text(
                      i < activeStage
                          ? '已完成'
                          : (i == activeStage ? '进行中' : '待执行'),
                      style: TextStyle(
                        color: i < activeStage
                            ? const Color(0xFF4ADE80)
                            : (i == activeStage
                                  ? const Color(0xFF93C5FD)
                                  : const Color(0xFF475569)),
                        fontSize: 11,
                        fontWeight: FontWeight.w600,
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
