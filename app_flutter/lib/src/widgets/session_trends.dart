import 'dart:async';
import 'dart:collection';
import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

/// One sample per second from the active desktop. Keep this mounted when
/// the popover closes so opening it shows the preceding minute.
class SessionTrends extends StatefulWidget {
  const SessionTrends({
    super.key,
    required this.session,
    required this.visible,
    this.panelBuilder,
  });

  final YqSessionState session;
  final bool visible;
  final Widget Function(Widget chart)? panelBuilder;

  @override
  State<SessionTrends> createState() => _SessionTrendsState();
}

const _seconds = 60;
typedef _Sample = ({int rtt, int fps, int kbps, _Times? times});
typedef _Receipt = ({
  int networkSeq,
  int videoSeq,
  int rtt,
  (int, int, int) video,
});
const _Sample _gap = (rtt: 0, fps: 0, kbps: 0, times: null);

class _SessionTrendsState extends State<SessionTrends> {
  final _history = ListQueue<_Sample>(_seconds);
  Timer? _timer;
  int _lastTick = 0;
  _Receipt? _lastReceipt;
  Widget? _chart;
  bool _hintsMuted = false;

  @override
  void initState() {
    super.initState();
    _restart();
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _chart = null;
  }

  @override
  void didUpdateWidget(SessionTrends oldWidget) {
    super.didUpdateWidget(oldWidget);
    final s = widget.session;
    final old = oldWidget.session;
    final restarted =
        s.sessionTime != old.sessionTime &&
        _elapsed(s.sessionTime) < _elapsed(old.sessionTime);
    if (s.peerLabel != old.peerLabel || restarted) _hintsMuted = false;
    if (s.phase != old.phase ||
        s.peerLabel != old.peerLabel ||
        s.frameStats.supported != old.frameStats.supported ||
        (!identical(s.displays, old.displays) &&
            s.activeDisplay?.rawId != old.activeDisplay?.rawId) ||
        restarted) {
      _restart(previous: old);
    }
  }

  static int _elapsed(String time) => time
      .split(':')
      .fold(0, (seconds, part) => seconds * 60 + (int.tryParse(part) ?? 0));

  void _restart({YqSessionState? previous}) {
    _timer?.cancel();
    _chart = null;
    _history.clear();
    // The connected flag can arrive before the first fresh HUD update.
    _lastReceipt = previous == null ? null : _receipt(previous);
    _lastTick = 0;
    if (widget.session.phase != YqSessionPhase.connected) return;
    _sample(0);
    _timer = Timer.periodic(const Duration(seconds: 1), (timer) {
      _sample(timer.tick);
      if (widget.visible) setState(() {});
    });
  }

  static _Receipt _receipt(YqSessionState s) => (
    networkSeq: s.frameStats.networkSeq,
    videoSeq: s.frameStats.videoSeq,
    rtt: s.rttMs,
    video: (s.frameSeq, s.fps, s.bitrateKbps),
  );

  void _sample(int tick) {
    // Timer callbacks can be delayed while the window is suspended.
    // Never stretch the last measurement across a gap in the timeline.
    final missed = (tick - _lastTick - 1).clamp(0, _seconds - 1);
    _lastTick = tick;
    for (var i = 0; i < missed; i++) {
      _append(_gap);
    }
    final s = widget.session;
    final receipt = _receipt(s);
    // New native libraries supply independent sample clocks. With a legacy
    // library only changes in the actual readings can demonstrate freshness.
    final network = s.frameStats.supported
        ? receipt.networkSeq > 0 &&
              receipt.networkSeq != _lastReceipt?.networkSeq
        : receipt.rtt != _lastReceipt?.rtt;
    final video = s.frameStats.supported
        ? receipt.videoSeq > 0 && receipt.videoSeq != _lastReceipt?.videoSeq
        : receipt.video != _lastReceipt?.video;
    _append((
      rtt: network ? s.rttMs : 0,
      fps: video ? s.fps : 0,
      kbps: video ? s.bitrateKbps : 0,
      times: video && s.frameStats.supported ? _times(s.frameStats) : null,
    ));
    _lastReceipt = receipt;
    _chart = null;
  }

  void _append(_Sample sample) {
    if (_history.length == _seconds) _history.removeFirst();
    _history.addLast(sample);
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    if (!widget.visible) return const SizedBox.shrink();
    final p = YqTheme.paletteOf(context);
    // High frequency HUD updates should not rebuild the chart between ticks.
    final chart = _chart ??= RepaintBoundary(
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (widget.session.phase == YqSessionPhase.connected) ...[
            if (_diagnose(_history, widget.session.targetFps) case final hint?)
              Row(
                children: [
                  Expanded(
                    child: _hintsMuted
                        ? const Text('本次会话已关闭性能提示', style: _caption)
                        : Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              Text(
                                hint.title,
                                style: _caption.copyWith(color: p.warnFg),
                              ),
                              Text(hint.action, style: _caption),
                            ],
                          ),
                  ),
                  TextButton(
                    onPressed: () => setState(() {
                      _hintsMuted = !_hintsMuted;
                      _chart = null;
                    }),
                    child: Text(_hintsMuted ? '恢复提醒' : '本次不再提醒'),
                  ),
                ],
              ),
            if (widget.session.frameStats.supported)
              _FrameTimings(times: _history.lastOrNull?.times),
          ],
          _TrendRow(
            label: '往返延迟',
            color: (_history.lastOrNull?.rtt ?? 0) >= 150 ? p.warnFg : p.okFg,
            values: [for (final s in _history) s.rtt],
            format: (v) => v == 1 ? '≤1 ms' : '$v ms',
          ),
          _TrendRow(
            label: '画面帧率',
            color: p.infoFg,
            values: [for (final s in _history) s.fps],
            format: (v) => '$v FPS',
          ),
          _TrendRow(
            label: '解码码率',
            color: p.textPrimary,
            values: [for (final s in _history) s.kbps],
            format: (v) =>
                v < 1000 ? '$v kbps' : '${(v / 1000).toStringAsFixed(1)} Mbps',
          ),
          const SizedBox(height: 6),
          Text(switch (widget.session.phase) {
            YqSessionPhase.connected => '最近 60 秒 · 每秒采样 · 缺测留空',
            YqSessionPhase.reconnecting => '正在重连，等待新数据',
            _ => '等待连接',
          }, style: _caption),
        ],
      ),
    );
    // Receipts and the age of a still desktop update independently of the chart.
    final stats = widget.session.frameStats;
    final interval = _reading(
      stats.submitIntervalP95Ns,
      stats.submitIntervalSamples,
    );
    final content = DefaultTextStyle.merge(
      style: TextStyle(color: p.textSecondary),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          if (widget.session.phase == YqSessionPhase.connected) ...[
            _metric('输入确认往返', '含回程  ${_duration(stats.inputAckRttNs)}'),
            _metric('操作后首帧', '最近一次  ${_duration(stats.inputEchoNs)}'),
            if (stats.supported) ...[
              _metric(
                '提交间隔 P95',
                interval == null
                    ? '—'
                    : '${interval.count} 次  ${interval.ms.toStringAsFixed(1)} ms',
              ),
              _metric('距末次提交', _duration(stats.lastSubmitAgeNs)),
            ],
          ],
          chart,
        ],
      ),
    );
    return widget.panelBuilder?.call(content) ??
        SingleChildScrollView(child: content);
  }

  static String _duration(int? ns) {
    if (ns == null || ns < 0) return '—';
    if (ns >= 1000000000) return '${(ns / 1e9).toStringAsFixed(1)} 秒';
    return '${(ns / 1e6).toStringAsFixed(1)} ms';
  }

  Widget _metric(String label, String value) => Row(
    children: [
      Expanded(child: Text(label, style: _caption)),
      Flexible(
        child: Text(
          value,
          style: _caption.copyWith(
            color: YqTheme.paletteOf(context).textPrimary,
            fontFeatures: const [FontFeature.tabularFigures()],
          ),
          textAlign: TextAlign.end,
        ),
      ),
    ],
  );
}

const _caption = TextStyle(fontSize: 12, height: 1.3);

typedef _Reading = ({double ms, int count});
typedef _Times = ({
  _Reading? receive,
  _Reading? decode,
  _Reading? render,
  _Reading? total,
});

_Reading? _reading(int? ns, int count) =>
    ns == null || ns < 0 || count <= 0 ? null : (ms: ns / 1e6, count: count);

_Times _times(YqFrameStats s) => (
  receive: _reading(s.captureToRecvP50Ns, s.captureToRecvSamples),
  decode: _reading(s.decodeP50Ns, s.decodeSamples),
  render: _reading(s.renderP50Ns, s.renderSamples),
  total: _reading(s.glassToGlassP50Ns, s.glassToGlassSamples),
);

// Compare three consecutive readings to the ten seconds just before them.
// A gap invalidates that metric's comparison, not the whole chart.
enum _Change { stable, up, uncertain }

_Change _change(Iterable<double?> values, {double floor = 0}) {
  final samples = values.whereType<double>().toList();
  if (samples.length != 13) return _Change.uncertain;
  final before = samples.sublist(0, 10)..sort();
  final baseline = (before[4] + before[5]) / 2;
  final recent = samples.skip(10);
  if (recent.every(
    (v) => v > floor && v > baseline * 1.5 && v - baseline >= 10,
  )) {
    return _Change.up;
  }
  if (recent.every((v) => (v - baseline).abs() < math.max(10, baseline / 2))) {
    return _Change.stable;
  }
  return _Change.uncertain;
}

({String title, String action})? _diagnose(
  ListQueue<_Sample> history,
  int targetFps,
) {
  final networkHint =
      history.length >= 3 &&
          history.skip(history.length - 3).every((s) => s.rtt >= 150)
      ? (title: '网络往返延迟持续偏高', action: '检查两端网络，操作回显请看「操作后首帧」。')
      : null;
  if (history.length < 13) return networkHint;
  final window = history.skip(history.length - 13);
  if (window.any((s) => s.times == null || s.rtt <= 0)) return networkHint;
  final rtt = _change(window.map((s) => s.rtt.toDouble()));
  // Match the desktop quality menu's default for automatic frame rate.
  final frameMs = 1000 / (targetFps > 0 ? targetFps : 60);
  final decode =
      _change(window.map((s) => s.times?.decode?.ms), floor: frameMs) ==
      _Change.up;
  final render = _change(window.map((s) => s.times?.render?.ms)) == _Change.up;
  if (rtt == _Change.up &&
      !decode &&
      !render &&
      _change(window.map((s) => s.times?.receive?.ms)) == _Change.up) {
    return (title: '网络往返变慢，收帧耗时上升', action: '暂停大文件传输，或切换至流畅画质。');
  }
  if (rtt != _Change.stable || decode == render) return networkHint;
  return decode
      ? (title: '本机解码等待较长', action: '尝试降低目标帧率或视频分辨率。')
      : (title: '本机显示等待较长', action: '关闭本机占用显卡的程序，或降低目标帧率。');
}

class _FrameTimings extends StatefulWidget {
  const _FrameTimings({required this.times});
  final _Times? times;

  @override
  State<_FrameTimings> createState() => _FrameTimingsState();
}

class _FrameTimingsState extends State<_FrameTimings> {
  bool _expanded = false;

  @override
  Widget build(BuildContext context) {
    final times = widget.times;
    final p = YqTheme.paletteOf(context);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        InkWell(
          key: const Key('session_frame_timings'),
          onTap: () => setState(() => _expanded = !_expanded),
          child: Padding(
            padding: const EdgeInsets.symmetric(vertical: 12),
            child: Row(
              children: [
                Text(
                  '帧耗时',
                  style: TextStyle(color: p.textPrimary, fontSize: 14),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    times == null ? '暂无新画面数据' : '近 120 帧内 · 中位数',
                    textAlign: TextAlign.end,
                    style: _caption,
                  ),
                ),
                Icon(
                  _expanded
                      ? Icons.expand_less_rounded
                      : Icons.expand_more_rounded,
                  size: 20,
                  color: p.textSecondary,
                ),
              ],
            ),
          ),
        ),
        if (_expanded) ...[
          _row('采集至收齐', times?.receive),
          _row('解码', times?.decode),
          _row('渲染', times?.render),
          _row('整帧', times?.total),
          const SizedBox(height: 4),
          const Text(
            '两项操作耗时从同一输入发出算起。确认往返计至收到远端注入回执，首帧计至注入后的新画面在本机提交，无法确认应用已处理。提交间隔取最近 32 次，静屏时可长时间无新画面。解码含等待，整帧单独统计。',
            style: _caption,
          ),
          const SizedBox(height: 10),
        ],
        Divider(height: 1, color: p.border),
      ],
    );
  }

  Widget _row(String label, _Reading? reading) {
    return Padding(
      padding: const EdgeInsets.only(bottom: 4),
      child: Row(
        children: [
          Expanded(child: Text(label, style: _caption)),
          if (reading != null) Text('${reading.count} 帧', style: _caption),
          const SizedBox(width: 12),
          Flexible(
            fit: FlexFit.tight,
            child: FittedBox(
              fit: BoxFit.scaleDown,
              alignment: Alignment.centerRight,
              child: Text(
                reading == null ? '—' : '${reading.ms.toStringAsFixed(1)} ms',
                style: TextStyle(
                  color: YqTheme.paletteOf(context).textPrimary,
                  fontSize: 14,
                  fontFeatures: const [FontFeature.tabularFigures()],
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }
}

class _TrendRow extends StatelessWidget {
  const _TrendRow({
    required this.label,
    required this.color,
    required this.values,
    required this.format,
  });

  final String label;
  final Color color;
  final List<int> values;
  final String Function(int) format;

  @override
  Widget build(BuildContext context) {
    final current = values.lastOrNull ?? 0;
    final peak = values.fold(0, math.max);
    final measured = values.where((v) => v > 0);
    final average = peak == 0
        ? 0
        : (measured.reduce((a, b) => a + b) / measured.length).round();
    return Container(
      padding: const EdgeInsets.symmetric(vertical: 9),
      decoration: BoxDecoration(
        border: Border(
          bottom: BorderSide(color: YqTheme.paletteOf(context).border),
        ),
      ),
      child: Row(
        children: [
          Flexible(
            flex: 4,
            fit: FlexFit.tight,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(label, style: _caption),
                const SizedBox(height: 3),
                FittedBox(
                  fit: BoxFit.scaleDown,
                  child: Text(
                    current > 0 ? format(current) : '—',
                    style: TextStyle(
                      color: color,
                      fontSize: 17,
                      height: 1.15,
                      fontWeight: FontWeight.w600,
                      fontFeatures: const [FontFeature.tabularFigures()],
                    ),
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(width: 12),
          Expanded(
            flex: 7,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.end,
              children: [
                FittedBox(
                  fit: BoxFit.scaleDown,
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Text(
                        average > 0 ? '均值 ${format(average)}' : '均值 —',
                        style: _caption,
                      ),
                      const SizedBox(width: 12),
                      Text(
                        peak > 0 ? '峰值 ${format(peak)}' : '峰值 —',
                        style: _caption,
                      ),
                    ],
                  ),
                ),
                const SizedBox(height: 3),
                CustomPaint(
                  size: const Size(double.infinity, 25),
                  painter: _Sparkline(values, peak, color),
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

class _Sparkline extends CustomPainter {
  const _Sparkline(this.values, this.peak, this.color);

  final List<int> values;
  final int peak;
  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final pen = Paint()
      ..color = color.withAlpha(40)
      ..strokeWidth = 1;
    final bottom = size.height - 3;
    canvas.drawLine(Offset(0, bottom), Offset(size.width, bottom), pen);
    if (peak == 0 || size.width < 6) return;
    pen
      ..color = color
      ..strokeWidth = 1.75
      ..strokeCap = StrokeCap.round;
    final step = (size.width - 6) / (_seconds - 1);
    Offset? previous;
    for (var i = 0; i < values.length; i++) {
      final v = values[i];
      if (v <= 0) {
        previous = null;
        continue;
      }
      final point = Offset(
        size.width - 3 - (values.length - 1 - i) * step,
        bottom - (bottom - 3) * (v / peak),
      );
      if (previous != null) canvas.drawLine(previous, point, pen);
      if (previous == null || i == values.length - 1) {
        canvas.drawCircle(point, i == values.length - 1 ? 2.5 : 1.25, pen);
      }
      previous = point;
    }
  }

  @override
  bool shouldRepaint(_Sparkline oldDelegate) =>
      oldDelegate.values != values || oldDelegate.color != color;
}
