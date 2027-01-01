import 'dart:math' as math;

import 'package:flutter/foundation.dart' show defaultTargetPlatform;
import 'package:material_ui/material_ui.dart';

import '../models/device_directory.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import 'device_cover.dart';
import 'device_link_artwork.dart';

IconData devicePlatformIcon(String platform) {
  final os = platform.toLowerCase();
  if (os.startsWith('win')) return Icons.window;
  if (isMacPlatform(os)) return Icons.apple;
  if (os.contains('linux')) return Icons.terminal_outlined;
  if (os.contains('android')) return Icons.android_outlined;
  if (os.contains('ios')) return Icons.phone_iphone_outlined;
  return Icons.desktop_windows_outlined;
}

String devicePlatformLabel(String platform) => switch (platform.toLowerCase()) {
  'windows' => 'Windows',
  'linux' => 'Linux',
  'android' => 'Android',
  'ios' => 'iOS',
  '' => '桌面设备',
  _ => DeviceAccess.platformLabel(platform),
};

class DeviceSidebarList extends StatelessWidget {
  const DeviceSidebarList({
    super.key,
    required this.index,
    required this.selected,
    required this.onSelect,
    this.query = '',
  });

  final DeviceListIndex index;
  final YqDeviceItem? selected;
  final ValueChanged<YqDeviceItem?> onSelect;
  final String query;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final term = query.trim().toLowerCase();
    final id = connectionTargetKey(term);
    final rows = term.isEmpty
        ? index.desktopRows
        : index.desktopRows
              .where(
                (d) =>
                    d.connectionName.toLowerCase().contains(term) ||
                    d.remoteDisplayName.toLowerCase().contains(term) ||
                    connectionTargetKey(d.id).toLowerCase().contains(id),
              )
              .toList(growable: false);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        TextButton(
          key: const Key('sidebar_all_devices'),
          style: TextButton.styleFrom(
            padding: const EdgeInsets.symmetric(horizontal: 8),
            foregroundColor: p.textSecondary,
            minimumSize: const Size(0, 34),
            tapTargetSize: MaterialTapTargetSize.shrinkWrap,
          ),
          onPressed: () => onSelect(null),
          child: Row(
            children: [
              Expanded(
                child: Text(
                  '全部设备 (${index.rows.length})',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
              const Icon(Icons.folder_open_outlined, size: 16),
            ],
          ),
        ),
        if (rows.isNotEmpty)
          Expanded(
            child: ListView.builder(
              key: const Key('sidebar_desktop_devices'),
              padding: EdgeInsets.zero,
              primary: false,
              itemCount: rows.length,
              itemBuilder: (context, i) {
                final d = rows[i];
                final access = index.directory.access(d);
                final name = access.displayName;
                final active = d == selected;
                Widget line(
                  String text,
                  double size,
                  Color color,
                  FontWeight weight,
                ) => RichText(
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  textScaler: MediaQuery.textScalerOf(context),
                  text: TextSpan(
                    text: text,
                    style: Theme.of(context).textTheme.bodyMedium?.copyWith(
                      fontSize: size,
                      color: color,
                      fontWeight: weight,
                    ),
                  ),
                );
                return Semantics(
                  selected: active,
                  button: true,
                  child: Material(
                    color: active ? p.navActiveBg : Colors.transparent,
                    borderRadius: BorderRadius.circular(8),
                    child: InkWell(
                      key: Key('sidebar_device_${d.id}'),
                      borderRadius: BorderRadius.circular(8),
                      onTap: () => onSelect(d),
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 8,
                        ),
                        child: Row(
                          children: [
                            Icon(
                              devicePlatformIcon(d.platform),
                              size: 21,
                              color: p.navActiveFg,
                            ),
                            const SizedBox(width: 13),
                            Expanded(
                              child: Tooltip(
                                message: name,
                                excludeFromSemantics: true,
                                child: Column(
                                  crossAxisAlignment: CrossAxisAlignment.start,
                                  children: [
                                    line(
                                      name,
                                      13.5,
                                      p.textPrimary,
                                      active
                                          ? FontWeight.w700
                                          : FontWeight.w600,
                                    ),
                                    const SizedBox(height: 2),
                                    Row(
                                      children: [
                                        const Icon(
                                          Icons.circle,
                                          size: 7,
                                          color: YqTheme.emerald,
                                        ),
                                        const SizedBox(width: 6),
                                        Expanded(
                                          child: line(
                                            '在线 · ${access.routeLabel}',
                                            11.5,
                                            p.textSecondary,
                                            FontWeight.w400,
                                          ),
                                        ),
                                      ],
                                    ),
                                  ],
                                ),
                              ),
                            ),
                          ],
                        ),
                      ),
                    ),
                  ),
                );
              },
            ),
          )
        else
          Flexible(
            child: Padding(
              padding: const EdgeInsets.all(8),
              child: Text(
                term.isEmpty ? '暂无在线桌面' : '没有匹配的在线桌面',
                style: TextStyle(color: p.textMuted, fontSize: 12),
              ),
            ),
          ),
      ],
    );
  }
}

/// A directory entry has no frame or viewing grant. Only the session below
/// can render the live surface.
class DeviceOverview extends StatelessWidget {
  const DeviceOverview({
    super.key,
    required this.access,
    this.hasWindow = false,
    this.onShowWindow,
    required this.onBack,
    required this.onEnter,
    required this.onPreview,
    required this.onFiles,
    required this.onTerminal,
    this.onRestart,
    this.onShutdown,
    required this.onCopyId,
    required this.onWake,
    required this.onEditTags,
    required this.onRename,
  });

  final DeviceAccess access;
  final bool hasWindow;
  final VoidCallback? onShowWindow;
  final VoidCallback onBack, onEnter, onPreview, onFiles, onTerminal;
  final VoidCallback? onRestart, onShutdown;
  final VoidCallback onCopyId, onWake, onEditTags, onRename;

  @override
  Widget build(BuildContext context) {
    final d = access.device;
    final p = YqTheme.paletteOf(context);
    final wake = onShowWindow == null && !d.online && d.mac.isNotEmpty;
    final enter =
        onShowWindow ??
        (wake
            ? onWake
            : hasWindow
            ? null
            : onEnter);
    final platform = devicePlatformLabel(d.platform);
    final hostname = access.displayHostname;
    return _Overview(
      name: access.displayName,
      status: !d.online
          ? '离线'
          : access.canDesktop && onShowWindow == null
          ? '在线 · ${access.routeLabel}'
          : '在线',
      online: d.online,
      leading: IconButton(
        key: const Key('device_back_to_all'),
        tooltip: '全部设备',
        onPressed: onBack,
        icon: const Icon(Icons.arrow_back_rounded, size: 20),
      ),
      trailing: PopupMenuButton<VoidCallback>(
        tooltip: '更多操作',
        icon: const Icon(Icons.more_horiz_rounded),
        onSelected: (callback) => callback(),
        itemBuilder: (_) => [
          if (!d.id.startsWith('lan:'))
            PopupMenuItem(value: onCopyId, child: const Text('复制设备 ID')),
          if (d.accountBound)
            PopupMenuItem(value: onRename, child: const Text('修改备注')),
          PopupMenuItem(value: onEditTags, child: const Text('编辑标签')),
        ],
      ),
      media: DeviceCover(platform: d.platform, deviceId: d.id),
      mediaLabel: '$platform · 默认封面',
      mediaIcon: devicePlatformIcon(d.platform),
      onRestart: onRestart,
      onShutdown: onShutdown,
      primary: access.canDesktop || wake || onShowWindow != null
          ? FilledButton.icon(
              key: const Key('device_enter'),
              onPressed: enter,
              icon: Icon(
                wake
                    ? Icons.power_settings_new_rounded
                    : devicePlatformIcon(d.platform),
                size: 17,
              ),
              label: Text(
                onShowWindow != null
                    ? '显示远控窗口'
                    : wake
                    ? '唤醒设备'
                    : DeviceAccess.macViewOnly
                    ? '观看桌面'
                    : access.needsMacHandshake
                    ? '尝试进入桌面'
                    : '进入桌面',
              ),
            )
          : Text(
              access.desktopUnavailable ?? '暂时无法连接',
              textAlign: TextAlign.center,
              style: TextStyle(
                color: p.textSecondary,
                fontWeight: FontWeight.w600,
              ),
            ),
      actions: [
        _Action(
          'device_preview',
          '桌面预览',
          Icons.visibility_outlined,
          access.canDesktop && !hasWindow ? onPreview : null,
        ),
        _Action(
          'device_overview_files',
          '文件传输',
          Icons.folder_open_rounded,
          access.canConnect && !hasWindow ? onFiles : null,
        ),
        _Action(
          'device_overview_terminal',
          '终端',
          Icons.terminal_rounded,
          access.canConnect && !hasWindow ? onTerminal : null,
        ),
      ],
      info: [
        _Info('系统', platform),
        if (!d.id.startsWith('lan:'))
          _Info('设备 ID', formatGroupedDeviceId(d.id), onCopyId),
        if (hostname.isNotEmpty) _Info('主机名', hostname),
        if (d.accountBound) const _Info('账号绑定', '同账号'),
        if (access.lan && d.lanIp.isNotEmpty) _Info('局域网', d.lanIp),
        if (access.gnbIp.isNotEmpty) _Info(access.gnbLabel, access.gnbIp),
        if (d.mac.isNotEmpty) _Info('网卡 MAC', d.mac),
        if (d.tags.isNotEmpty) _Info('标签', d.tags.join(' · ')),
      ],
    );
  }
}

/// Uses StreamScreen's texture. This widget never opens a connection, captures
/// a screenshot, or forwards pointer/keyboard events to the peer.
class LiveDeviceOverview extends StatelessWidget {
  const LiveDeviceOverview({
    super.key,
    required this.session,
    required this.textureId,
    required this.hasFrame,
    this.onRetry,
    required this.onEnter,
    required this.onDisconnect,
    this.onFiles,
    this.onTerminal,
    this.onPortForward,
    this.onRestart,
    this.onShutdown,
  });

  final YqSessionState session;
  final int? textureId;
  final bool hasFrame;
  final VoidCallback? onRetry;
  final VoidCallback onEnter, onDisconnect;
  final VoidCallback? onFiles, onTerminal, onPortForward;
  final VoidCallback? onRestart, onShutdown;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    // On macOS frameSeq advances when Flutter takes a pixel buffer.
    // Paint the submitted texture once before waiting for that receipt.
    final mountTexture =
        textureId != null &&
        (hasFrame || defaultTargetPlatform == TargetPlatform.macOS) &&
        session.width > 0 &&
        session.height > 0 &&
        session.phase == YqSessionPhase.connected &&
        session.pinAlert == null &&
        !session.headlessFiles &&
        !session.headlessTerminal;
    final ready = mountTexture && hasFrame;
    return Scaffold(
      key: const Key('live_device_overview'),
      backgroundColor: p.canvasBg,
      body: SafeArea(
        child: _Overview(
          name: session.peerLabel.isEmpty ? '远程桌面' : session.peerLabel,
          status:
              session.powerNotice ??
              (session.desktopReadOnly ? '仅观看 · 桌面预览' : '远控中 · 桌面预览'),
          online: true,
          onRestart: onRestart,
          onShutdown: onShutdown,
          mediaRatio: mountTexture ? session.width / session.height : 16 / 9,
          mediaLabel: ready ? '实时画面' : null,
          media: Stack(
            fit: StackFit.expand,
            children: [
              if (mountTexture)
                IgnorePointer(
                  child: Texture(
                    key: const Key('device_live_texture'),
                    textureId: textureId!,
                    filterQuality: FilterQuality.medium,
                  ),
                ),
              if (!ready)
                ColoredBox(
                  color: p.cardBg,
                  child: Column(
                    mainAxisAlignment: MainAxisAlignment.center,
                    children: [
                      Flexible(
                        child: Text(
                          session.notice.startsWith('画面恢复失败')
                              ? session.notice
                              : textureId == null && hasFrame
                              ? '当前无法显示桌面画面'
                              : '等待桌面画面…',
                          maxLines: 2,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(color: p.textSecondary),
                        ),
                      ),
                      if (onRetry != null)
                        TextButton(
                          key: const Key('retry_desktop_video'),
                          onPressed: onRetry,
                          child: const Text('重试画面'),
                        ),
                    ],
                  ),
                ),
            ],
          ),
          primary: FilledButton.icon(
            key: const Key('device_enter'),
            onPressed: onEnter,
            icon: const Icon(Icons.open_in_full_rounded, size: 17),
            label: Text(session.desktopReadOnly ? '进入观看' : '显示远控窗口'),
          ),
          disconnect: TextButton.icon(
            key: const Key('device_disconnect'),
            onPressed: onDisconnect,
            style: TextButton.styleFrom(
              foregroundColor: p.errorFg,
              backgroundColor: p.errorBg,
            ),
            icon: const Icon(Icons.link_off_rounded, size: 17),
            label: const Text('断开连接'),
          ),
          actions: [
            if (onFiles != null)
              _Action(
                'device_overview_files',
                '文件传输',
                Icons.folder_open_rounded,
                onFiles,
              ),
            if (onTerminal != null)
              _Action(
                'device_overview_terminal',
                '终端',
                Icons.terminal_rounded,
                onTerminal,
              ),
            if (onPortForward != null)
              _Action(
                'device_overview_ports',
                '端口映射',
                Icons.lan_outlined,
                onPortForward,
              ),
          ],
          info: [
            _Info('连接方式', session.resolvedLinkLabel),
            if (ready) _Info('分辨率', '${session.width} × ${session.height}'),
            if (session.fps > 0) _Info('帧率', '${session.fps} fps'),
            if (session.rttMs > 0) _Info('往返延迟', '${session.rttMs} ms'),
          ],
        ),
      ),
    );
  }
}

class _Overview extends StatelessWidget {
  const _Overview({
    required this.name,
    required this.status,
    required this.online,
    this.leading,
    this.trailing,
    required this.media,
    this.mediaRatio = 16 / 9,
    this.mediaLabel,
    this.mediaIcon = Icons.circle,
    required this.primary,
    this.disconnect,
    required this.actions,
    this.onRestart,
    this.onShutdown,
    required this.info,
  });

  final String name, status;
  final bool online;
  final Widget? leading, trailing, disconnect;
  final Widget media, primary;
  final double mediaRatio;
  final String? mediaLabel;
  final IconData mediaIcon;
  final List<_Action> actions;
  final VoidCallback? onRestart, onShutdown;
  final List<_Info> info;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final scale = MediaQuery.textScalerOf(context).scale(14) / 14;
    final small = MediaQuery.sizeOf(context).width < YqTheme.desktopBreakpoint;
    return SingleChildScrollView(
      padding: EdgeInsets.symmetric(
        horizontal: small ? 14 : 36,
        vertical: small ? 14 : 32,
      ),
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 1040),
          child: LayoutBuilder(
            builder: (context, bounds) {
              final width = bounds.maxWidth;
              final split = width >= 620 * scale;
              final inset = split ? 16.0 : 10.0;
              final panelWidth = split
                  ? math.max(224 * scale, width * .30)
                  : 0.0;
              final previewHeight =
                  ((width - panelWidth - 2 * inset) / mediaRatio + 2 * inset)
                      .clamp(split ? 240.0 : 150.0, split ? 350.0 : 320.0);
              final preview = ColoredBox(
                color: p.cardSubtleBg,
                child: CustomPaint(
                  painter: DeviceDotPattern(p.textPrimary),
                  child: Stack(
                    children: [
                      Padding(
                        padding: EdgeInsets.all(inset),
                        child: Center(
                          child: AspectRatio(
                            aspectRatio: mediaRatio,
                            child: media,
                          ),
                        ),
                      ),
                      if (mediaLabel != null)
                        Positioned(
                          left: 12,
                          bottom: 12,
                          right: 12,
                          child: Align(
                            alignment: Alignment.centerLeft,
                            child: _MediaLabel(
                              icon: mediaIcon,
                              text: mediaLabel!,
                            ),
                          ),
                        ),
                    ],
                  ),
                ),
              );
              final controls = Container(
                alignment: Alignment.center,
                constraints: BoxConstraints(
                  minHeight: split ? previewHeight : 0,
                ),
                decoration: BoxDecoration(
                  border: split
                      ? Border(left: BorderSide(color: p.border))
                      : Border(top: BorderSide(color: p.border)),
                ),
                padding: EdgeInsets.all(split ? 22 : 14),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    ConstrainedBox(
                      constraints: const BoxConstraints(minHeight: 42),
                      child: primary,
                    ),
                    if (disconnect != null) ...[
                      const SizedBox(height: 5),
                      disconnect!,
                    ],
                    if (actions.isNotEmpty)
                      Divider(height: 26, color: p.border),
                    ...actions,
                    if (onRestart != null || onShutdown != null)
                      Divider(height: 22, color: p.border),
                    if (onRestart != null)
                      _Action(
                        'device_restart',
                        '重启',
                        Icons.restart_alt_rounded,
                        onRestart,
                      ),
                    if (onShutdown != null)
                      _Action(
                        'device_shutdown',
                        '关机',
                        Icons.power_settings_new_rounded,
                        onShutdown,
                        color: p.errorFg,
                      ),
                  ],
                ),
              );
              return Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(
                    children: [
                      ?leading,
                      Expanded(
                        child: Wrap(
                          spacing: 13,
                          runSpacing: 5,
                          crossAxisAlignment: WrapCrossAlignment.center,
                          children: [
                            Text(
                              name,
                              maxLines: 2,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                fontSize: small ? 21 : 27,
                                fontWeight: FontWeight.w700,
                                color: p.textPrimary,
                              ),
                            ),
                            Row(
                              mainAxisSize: MainAxisSize.min,
                              children: [
                                Icon(
                                  Icons.circle,
                                  size: 7,
                                  color: online ? YqTheme.emerald : p.textMuted,
                                ),
                                const SizedBox(width: 6),
                                Flexible(
                                  child: Text(
                                    status,
                                    style: TextStyle(
                                      color: p.textSecondary,
                                      fontSize: 13,
                                    ),
                                  ),
                                ),
                              ],
                            ),
                          ],
                        ),
                      ),
                      ?trailing,
                    ],
                  ),
                  SizedBox(height: small ? 14 : 22),
                  Container(
                    clipBehavior: Clip.antiAlias,
                    decoration: BoxDecoration(
                      color: p.cardBg,
                      borderRadius: BorderRadius.circular(13),
                      border: Border.all(color: p.border),
                    ),
                    child: split
                        ? Stack(
                            children: [
                              Positioned.fill(
                                right: panelWidth,
                                child: preview,
                              ),
                              Align(
                                alignment: Alignment.centerRight,
                                child: SizedBox(
                                  width: panelWidth,
                                  child: controls,
                                ),
                              ),
                            ],
                          )
                        : Column(
                            crossAxisAlignment: CrossAxisAlignment.stretch,
                            children: [
                              SizedBox(height: previewHeight, child: preview),
                              controls,
                            ],
                          ),
                  ),
                  SizedBox(height: small ? 18 : 28),
                  DecoratedBox(
                    decoration: BoxDecoration(
                      border: Border(bottom: BorderSide(color: p.border)),
                    ),
                    child: Align(
                      alignment: Alignment.centerLeft,
                      child: Container(
                        padding: const EdgeInsets.symmetric(vertical: 10),
                        decoration: BoxDecoration(
                          border: Border(
                            bottom: BorderSide(color: p.textPrimary, width: 2),
                          ),
                        ),
                        child: Text(
                          disconnect == null ? '设备信息' : '会话信息',
                          style: TextStyle(
                            color: p.textPrimary,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                      ),
                    ),
                  ),
                  const SizedBox(height: 10),
                  Wrap(
                    spacing: 48,
                    children: [
                      for (final row in info)
                        SizedBox(
                          width: split ? (width - 48) / 2 : width,
                          child: row,
                        ),
                    ],
                  ),
                ],
              );
            },
          ),
        ),
      ),
    );
  }
}

class _Info extends StatelessWidget {
  const _Info(this.label, this.value, [this.copy]);
  final String label, value;
  final VoidCallback? copy;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Container(
      constraints: const BoxConstraints(minHeight: 50),
      padding: const EdgeInsets.symmetric(vertical: 7),
      decoration: BoxDecoration(
        border: Border(bottom: BorderSide(color: p.border)),
      ),
      child: Row(
        children: [
          Expanded(
            flex: 2,
            child: Text(
              label,
              style: TextStyle(color: p.textSecondary, fontSize: 13),
            ),
          ),
          const SizedBox(width: 12),
          Expanded(
            flex: 5,
            child: Text(
              value,
              textAlign: TextAlign.end,
              style: TextStyle(color: p.textPrimary, fontSize: 13.5),
            ),
          ),
          if (copy != null)
            IconButton(
              tooltip: '复制设备 ID',
              onPressed: copy,
              visualDensity: VisualDensity.compact,
              icon: const Icon(Icons.copy_rounded, size: 15),
            ),
        ],
      ),
    );
  }
}

class _Action extends StatelessWidget {
  _Action(String id, this.label, this.icon, this.onTap, {this.color})
    : super(key: ValueKey(id));
  final String label;
  final IconData icon;
  final VoidCallback? onTap;
  final Color? color;

  @override
  Widget build(BuildContext context) => TextButton(
    onPressed: onTap,
    style: TextButton.styleFrom(
      minimumSize: const Size(0, 44),
      visualDensity: VisualDensity.standard,
      padding: const EdgeInsets.symmetric(vertical: 11, horizontal: 8),
      foregroundColor: color ?? YqTheme.paletteOf(context).textPrimary,
    ),
    child: Row(
      children: [
        Icon(icon, size: 17),
        const SizedBox(width: 12),
        Expanded(child: Text(label)),
        const Icon(Icons.chevron_right_rounded, size: 18),
      ],
    ),
  );
}

class _MediaLabel extends StatelessWidget {
  const _MediaLabel({required this.icon, required this.text});
  final IconData icon;
  final String text;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Container(
      decoration: BoxDecoration(
        color: p.cardBg,
        border: Border.all(color: p.border),
        borderRadius: BorderRadius.circular(7),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 6),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(
            icon,
            size: icon == Icons.circle ? 7 : 15,
            color: icon == Icons.circle ? YqTheme.emerald : p.textPrimary,
          ),
          const SizedBox(width: 7),
          Flexible(
            child: Text(
              text,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 12, color: p.textPrimary),
            ),
          ),
        ],
      ),
    );
  }
}
