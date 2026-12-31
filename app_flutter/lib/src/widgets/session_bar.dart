import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../models/device_directory.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import 'display_readout.dart';

enum SessionPane { displays, monitor, controls }

String _displayName(YqDisplayInfo display) =>
    display.name.trim().isEmpty ? '显示器 ${display.idLabel}' : display.name;

String _size(int w, int h) => w > 0 && h > 0 ? '$w × $h' : '等待画面';

String _duration(String time) {
  final parts = time.split(':');
  if (parts.length == 2) parts.insert(0, '00');
  return parts.map((p) => p.padLeft(2, '0')).join(':');
}

// Keep unrelated frame, transfer and clipboard updates out of the title bar.
typedef SessionBarData = ({
  Object? attemptId,
  bool audioOn,
  String peerLabel,
  bool live,
  bool desktopReadOnly,
  YqDisplayInfo? display,
  (int, int)? desktopSize,
  String sessionTime,
  int rttMs,
  YqSignalLevel signal,
  int fps,
  int bitrateKbps,
});

/// Stabilize the icon only. The adjacent RTT and the samples stay unfiltered.
class _SignalIcon extends StatefulWidget {
  const _SignalIcon({super.key, required this.warning});
  final bool? warning;

  @override
  State<_SignalIcon> createState() => _SignalIconState();
}

class _SignalIconState extends State<_SignalIcon> {
  bool? _shown;
  Timer? _hold;

  @override
  void initState() {
    super.initState();
    _shown = widget.warning;
  }

  @override
  void didUpdateWidget(_SignalIcon oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.warning == widget.warning) return;
    _hold?.cancel();
    if (widget.warning == null || _shown == null) {
      _shown = widget.warning;
    } else if (_shown != widget.warning) {
      _hold = Timer(const Duration(milliseconds: 1500), () {
        setState(() => _shown = widget.warning);
      });
    }
  }

  @override
  void dispose() {
    _hold?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Icon(
      Icons.signal_cellular_alt_rounded,
      color: switch (_shown) {
        null => p.textMuted,
        true => p.warnFg,
        false => p.okFg,
      },
      size: 19,
    );
  }
}

class DesktopSessionBar extends StatelessWidget {
  const DesktopSessionBar({
    super.key,
    required this.session,
    required this.active,
    required this.onPane,
    required this.onDisconnect,
    required this.onFullscreen,
    required this.onToggleAudio,
  });
  final SessionBarData session;
  final SessionPane? active;
  final ValueChanged<SessionPane> onPane;
  final VoidCallback onDisconnect;
  final VoidCallback? onFullscreen;
  final VoidCallback? onToggleAudio;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final width = MediaQuery.sizeOf(context).width;
    final wide = width >= 1040;
    final live = session.live;
    final display = session.display;
    final desktopSize = session.desktopSize;
    final name = display == null ? '远程显示器' : _displayName(display);
    final peer = session.peerLabel.trim().isEmpty ? '远程桌面' : session.peerLabel;
    final rtt = session.rttMs;
    final warning = !live || rtt <= 0
        ? null
        : rtt >= 150 || session.signal == YqSignalLevel.poor;
    final metrics = [
      if (live && width >= 892)
        rtt <= 0 ? '— ms' : '${rtt == 1 ? '≤1' : rtt} ms',
      if (live && wide) '${session.fps > 0 ? session.fps : '—'} FPS',
      if (live && width >= 1210)
        session.bitrateKbps > 0
            ? '${(session.bitrateKbps / 1000).toStringAsFixed(1)} Mbps'
            : '— Mbps',
    ];

    Widget button({
      required String id,
      required String tip,
      required Widget child,
      required VoidCallback onTap,
      SessionPane? pane,
      bool tab = false,
    }) {
      final selected = pane != null && pane == active;
      return Tooltip(
        message: tip,
        child: Material(
          color: selected
              ? p.navActiveBg
              : tab
              ? p.cardBg
              : Colors.transparent,
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(8),
            side: selected || tab
                ? BorderSide(color: selected ? p.navActiveBorder : p.border)
                : BorderSide.none,
          ),
          clipBehavior: Clip.antiAlias,
          child: InkWell(
            key: Key(id),
            onTap: onTap,
            child: Container(
              height: 34,
              alignment: Alignment.center,
              padding: const EdgeInsets.symmetric(horizontal: 10),
              child: child,
            ),
          ),
        ),
      );
    }

    return Material(
      key: const Key('session_bar'),
      color: p.sidebarBg,
      child: DecoratedBox(
        decoration: BoxDecoration(
          border: Border(bottom: BorderSide(color: p.border)),
        ),
        child: MediaQuery.withClampedTextScaling(
          maxScaleFactor: 1.15,
          child: DefaultTextStyle(
            style: TextStyle(
              fontSize: 13,
              fontFamily: YqTheme.uiFontFamily,
              fontFamilyFallback: YqTheme.cjkFontFallback,
              color: p.textPrimary,
              fontWeight: FontWeight.w500,
              fontFeatures: const [FontFeature.tabularFigures()],
            ),
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            child: IconTheme(
              data: IconThemeData(color: p.textPrimary, size: 18),
              child: Padding(
                padding: const EdgeInsets.only(left: 12, right: 6),
                child: Row(
                  children: [
                    Expanded(
                      child: Row(
                        children: [
                          const YqBrandMark(size: 24),
                          const SizedBox(width: 9),
                          Flexible(
                            child: Tooltip(
                              message: peer,
                              child: Text(
                                peer,
                                style: const TextStyle(
                                  fontWeight: FontWeight.w600,
                                ),
                              ),
                            ),
                          ),
                          if (!live || session.desktopReadOnly)
                            Padding(
                              padding: const EdgeInsets.only(left: 6),
                              child: Text(
                                live ? '仅观看' : '重连中',
                                style: TextStyle(color: p.warnFg, fontSize: 12),
                              ),
                            ),
                          const SizedBox(width: 16),
                          SizedBox(
                            width: wide ? 266 : 174,
                            child: button(
                              id: 'session_displays',
                              tip: '显示器与分辨率',
                              tab: true,
                              pane: SessionPane.displays,
                              onTap: () => onPane(SessionPane.displays),
                              child: Row(
                                children: [
                                  const Icon(Icons.desktop_windows_outlined),
                                  const SizedBox(width: 8),
                                  Expanded(
                                    child: Text(
                                      name,
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                    ),
                                  ),
                                  if (wide && live && desktopSize != null)
                                    Text(
                                      ' ${_size(desktopSize.$1, desktopSize.$2)}',
                                      style: TextStyle(
                                        fontSize: 12,
                                        color: p.textSecondary,
                                      ),
                                    ),
                                  const SizedBox(width: 4),
                                  const Icon(Icons.expand_more_rounded),
                                ],
                              ),
                            ),
                          ),
                          const SizedBox(width: 6),
                          button(
                            id: 'session_monitor',
                            tip: '会话监控与统计',
                            pane: SessionPane.monitor,
                            onTap: () => onPane(SessionPane.monitor),
                            child: ConstrainedBox(
                              constraints: BoxConstraints(
                                maxWidth: width * .31,
                              ),
                              child: FittedBox(
                                fit: BoxFit.scaleDown,
                                child: Row(
                                  mainAxisSize: MainAxisSize.min,
                                  children: [
                                    _SignalIcon(
                                      key: ValueKey((
                                        session.attemptId,
                                        session.peerLabel,
                                      )),
                                      warning: warning,
                                    ),
                                    const SizedBox(width: 5),
                                    Text(_duration(session.sessionTime)),
                                    for (final metric in metrics) ...[
                                      const SizedBox(width: 14),
                                      Text(
                                        metric,
                                        style: TextStyle(
                                          color: p.textSecondary,
                                          fontSize: 12,
                                        ),
                                      ),
                                    ],
                                    const SizedBox(width: 8),
                                    Icon(
                                      Icons.insights_rounded,
                                      color: p.navActiveFg,
                                    ),
                                    if (width >= 960) ...[
                                      const SizedBox(width: 5),
                                      Text(
                                        '监控',
                                        style: TextStyle(
                                          fontSize: 12,
                                          color: p.navActiveFg,
                                        ),
                                      ),
                                    ],
                                  ],
                                ),
                              ),
                            ),
                          ),
                        ],
                      ),
                    ),
                    if (wide && onFullscreen != null)
                      button(
                        id: 'session_fullscreen',
                        tip: '进入全屏',
                        onTap: onFullscreen!,
                        child: const Icon(Icons.fullscreen_rounded, size: 21),
                      ),
                    if (onToggleAudio != null && width >= 892)
                      button(
                        id: 'session_audio',
                        tip: session.audioOn ? '关闭远端声音回传' : '开启远端声音回传',
                        onTap: onToggleAudio!,
                        child: Icon(
                          session.audioOn
                              ? Icons.volume_up_outlined
                              : Icons.volume_off_outlined,
                          size: 19,
                        ),
                      ),
                    button(
                      id: 'session_controls',
                      tip: '控制中心',
                      pane: SessionPane.controls,
                      onTap: () => onPane(SessionPane.controls),
                      child: const Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Icon(Icons.toggle_on_outlined),
                          SizedBox(width: 6),
                          Text('控制中心'),
                        ],
                      ),
                    ),
                    VerticalDivider(
                      width: 14,
                      indent: 13,
                      endIndent: 13,
                      color: p.borderStrong,
                    ),
                    button(
                      id: 'session_disconnect',
                      tip: '断开连接',
                      onTap: onDisconnect,
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Icon(
                            Icons.power_settings_new_rounded,
                            color: p.errorFg,
                          ),
                          if (wide) ...[
                            const SizedBox(width: 5),
                            Text('断开', style: TextStyle(color: p.errorFg)),
                          ],
                        ],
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

class SessionFlyout extends StatelessWidget {
  const SessionFlyout({
    super.key,
    required this.icon,
    required this.title,
    required this.onClose,
    required this.child,
  });

  final IconData icon;
  final String title;
  final VoidCallback onClose;
  final Widget child;
  static final _theme = YqTheme.dark();

  @override
  Widget build(BuildContext context) {
    const p = YqPalette.dark;
    return Theme(
      data: _theme,
      child: Material(
        elevation: 10,
        color: p.cardBg,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(16),
          side: BorderSide(color: p.borderStrong),
        ),
        clipBehavior: Clip.antiAlias,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(18, 6, 6, 6),
              child: Row(
                children: [
                  Icon(icon, color: YqTheme.emeraldBright, size: 20),
                  const SizedBox(width: 9),
                  Expanded(
                    child: Text(
                      title,
                      style: TextStyle(
                        color: p.textPrimary,
                        fontWeight: FontWeight.w600,
                        fontSize: 16,
                      ),
                    ),
                  ),
                  IconButton(
                    tooltip: '关闭',
                    onPressed: onClose,
                    icon: const Icon(Icons.close_rounded, size: 19),
                  ),
                ],
              ),
            ),
            Divider(color: p.border, height: 1),
            Flexible(
              child: SingleChildScrollView(
                padding: const EdgeInsets.all(16),
                child: child,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class SessionDisplaySettings extends StatelessWidget {
  const SessionDisplaySettings({
    super.key,
    required this.session,
    this.request,
    this.onMonitor,
    required this.onDisplay,
    required this.onResolution,
    required this.onMode,
  });
  final YqSessionState session;
  final DisplayRequest? request;
  final VoidCallback? onMonitor;
  final ValueChanged<Object> onDisplay;
  final void Function(int, int)? onResolution;
  final ValueChanged<YqVirtualDisplayMode>? onMode;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final live = session.phase == YqSessionPhase.connected;
    final canChange =
        live && !session.desktopReadOnly && session.virtualDisplaySupported;
    final ready = canChange && session.remoteVddReady;
    final virtual = session.virtualDisplayMode != YqVirtualDisplayMode.off;
    final reason = !live
        ? '正在重连，等待远端更新显示器信息。'
        : session.desktopReadOnly
        ? '仅观看模式下无法调整远程分辨率。'
        : !session.virtualDisplaySupported
        ? '远端不支持虚拟显示器，无法调整分辨率。'
        : !session.remoteVddReady
        ? '远端虚拟显示驱动未就绪。请先在被控端启用驱动。'
        : null;
    final size = session.remoteDesktopSize;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (session.displays.isEmpty) const Text('等待远端上报显示器'),
        for (final d in session.displays)
          Padding(
            padding: const EdgeInsets.only(bottom: 6),
            child: Material(
              color: d.active ? p.navActiveBg : p.cardSubtleBg,
              borderRadius: BorderRadius.circular(9),
              child: InkWell(
                key: Key('session_display_${d.idLabel}'),
                borderRadius: BorderRadius.circular(9),
                onTap: !live || d.active ? null : () => onDisplay(d.rawId),
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 12,
                    vertical: 10,
                  ),
                  child: Row(
                    children: [
                      Icon(
                        Icons.desktop_windows_outlined,
                        size: 19,
                        color: d.active ? p.navActiveFg : p.textSecondary,
                      ),
                      const SizedBox(width: 10),
                      Expanded(
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            Text(
                              _displayName(d),
                              overflow: TextOverflow.ellipsis,
                              maxLines: 1,
                            ),
                            Text(
                              '${d.active && size != null ? _size(size.$1, size.$2) : _size(d.width, d.height)}${d.primary ? ' · 主屏' : ''}',
                              style: TextStyle(
                                fontSize: 12,
                                color: p.textSecondary,
                              ),
                            ),
                          ],
                        ),
                      ),
                      if (d.active)
                        Icon(
                          Icons.check_rounded,
                          color: p.navActiveFg,
                          size: 18,
                        ),
                    ],
                  ),
                ),
              ),
            ),
          ),
        const SizedBox(height: 10),
        const Text(
          '远程分辨率',
          style: TextStyle(fontSize: 14, fontWeight: FontWeight.w600),
        ),
        const SizedBox(height: 6),
        DisplayReadout(
          session: session,
          request: request,
          onMonitor: onMonitor,
        ),
        if (reason != null)
          Padding(
            padding: const EdgeInsets.only(top: 8),
            child: Text(
              reason,
              style: TextStyle(fontSize: 13, height: 1.5, color: p.warnFg),
            ),
          ),
        const SizedBox(height: 12),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: [
            for (final (w, h) in const [
              (1280, 720),
              (1600, 900),
              (1920, 1080),
              (2560, 1440),
              (3840, 2160),
            ])
              ChoiceChip(
                key: Key('session_resolution_${w}x$h'),
                label: Text(_size(w, h)),
                showCheckmark: false,
                selected: live && virtual && size == (w, h),
                onSelected: ready && onResolution != null
                    ? (_) => onResolution!(w, h)
                    : null,
              ),
          ],
        ),
        const SizedBox(height: 12),
        Wrap(
          spacing: 8,
          children: [
            OutlinedButton(
              key: const Key('session_resolution_fit'),
              onPressed: ready && onMode != null
                  ? () => onMode!(YqVirtualDisplayMode.match)
                  : null,
              child: const Text('匹配本次窗口'),
            ),
            OutlinedButton(
              key: const Key('session_resolution_restore'),
              onPressed: canChange && virtual && onMode != null
                  ? () => onMode!(YqVirtualDisplayMode.off)
                  : null,
              child: const Text('恢复原屏'),
            ),
          ],
        ),
      ],
    );
  }
}
