import 'dart:math' as math;

import 'package:flutter/foundation.dart' show defaultTargetPlatform;
import 'package:material_ui/material_ui.dart';

import '../models/device_directory.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import 'device_cover.dart';

IconData devicePlatformIcon(String platform) {
  final os = platform.toLowerCase();
  if (os.contains('mac')) return Icons.laptop_mac_rounded;
  if (os.contains('linux')) return Icons.terminal_rounded;
  if (os.contains('android')) return Icons.phone_android_rounded;
  if (os.contains('ios')) return Icons.phone_iphone_rounded;
  return Icons.desktop_windows_rounded;
}

class DeviceSidebarList extends StatelessWidget {
  const DeviceSidebarList({
    super.key,
    required this.index,
    required this.selected,
    required this.onSelect,
  });

  final DeviceListIndex index;
  final YqDeviceItem? selected;
  final ValueChanged<YqDeviceItem?> onSelect;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final rows = index.desktopRows;
    return Padding(
      padding: const EdgeInsets.only(left: 10, bottom: 10),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (rows.isNotEmpty)
            ConstrainedBox(
              constraints: const BoxConstraints(maxHeight: 224),
              child: ListView.builder(
                key: const Key('sidebar_desktop_devices'),
                padding: EdgeInsets.zero,
                primary: false,
                shrinkWrap: true,
                itemCount: rows.length,
                itemBuilder: (context, i) {
                  final d = rows[i];
                  final name = index.directory.access(d).displayName;
                  final active = d == selected;
                  return Semantics(
                    selected: active,
                    button: true,
                    label: '在线',
                    child: Material(
                      color: active ? p.navActiveBg : Colors.transparent,
                      borderRadius: BorderRadius.circular(9),
                      child: InkWell(
                        key: Key('sidebar_device_${d.id}'),
                        borderRadius: BorderRadius.circular(9),
                        onTap: () => onSelect(d),
                        child: Padding(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 9,
                            vertical: 10,
                          ),
                          child: Row(
                            children: [
                              const Icon(
                                Icons.circle,
                                size: 7,
                                color: YqTheme.emerald,
                              ),
                              const SizedBox(width: 9),
                              Icon(
                                devicePlatformIcon(d.platform),
                                size: 18,
                                color: p.navActiveFg,
                              ),
                              const SizedBox(width: 8),
                              Expanded(
                                child: Tooltip(
                                  message: name,
                                  child: RichText(
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    textScaler: MediaQuery.textScalerOf(
                                      context,
                                    ),
                                    text: TextSpan(
                                      text: name,
                                      style: Theme.of(context)
                                          .textTheme
                                          .bodyMedium
                                          ?.copyWith(
                                            fontWeight: active
                                                ? FontWeight.w700
                                                : FontWeight.w500,
                                            color: active
                                                ? p.navActiveFg
                                                : p.textPrimary,
                                          ),
                                    ),
                                  ),
                                ),
                              ),
                              if (d.controlled)
                                Icon(
                                  Icons.cast_connected_rounded,
                                  size: 15,
                                  color: p.navActiveFg,
                                ),
                            ],
                          ),
                        ),
                      ),
                    ),
                  );
                },
              ),
            ),
          TextButton.icon(
            key: const Key('sidebar_all_devices'),
            style: TextButton.styleFrom(
              alignment: Alignment.centerLeft,
              foregroundColor: p.textSecondary,
            ),
            onPressed: () => onSelect(null),
            icon: const Icon(Icons.grid_view_rounded, size: 17),
            label: const Text('全部设备'),
          ),
        ],
      ),
    );
  }
}

/// A directory entry has no frame or viewing grant. Only the session below
/// can render the live surface.
class DeviceOverview extends StatelessWidget {
  const DeviceOverview({
    super.key,
    required this.access,
    required this.onBack,
    required this.onEnter,
    required this.onPreview,
    required this.onFiles,
    required this.onTerminal,
    required this.onCopyId,
    required this.onWake,
    required this.onEditTags,
    required this.onRename,
  });

  final DeviceAccess access;
  final VoidCallback onBack, onEnter, onPreview, onFiles, onTerminal;
  final VoidCallback onCopyId, onWake, onEditTags, onRename;

  @override
  Widget build(BuildContext context) {
    final d = access.device;
    final p = YqTheme.paletteOf(context);
    final wake = !d.online && d.mac.isNotEmpty;
    final platform = switch (d.platform.toLowerCase()) {
      'windows' => 'Windows',
      'linux' => 'Linux',
      'android' => 'Android',
      'ios' => 'iOS',
      '' => '桌面设备',
      _ => DeviceAccess.platformLabel(d.platform),
    };
    return _Overview(
      name: access.displayName,
      status: !d.online
          ? '离线'
          : d.controlled
          ? '远控中'
          : '在线',
      online: d.online,
      leading: TextButton.icon(
        key: const Key('device_back_to_all'),
        onPressed: onBack,
        icon: const Icon(Icons.arrow_back_rounded, size: 18),
        label: const Text('全部设备'),
      ),
      trailing: PopupMenuButton<VoidCallback>(
        tooltip: '更多操作',
        icon: const Icon(Icons.more_vert_rounded),
        onSelected: (callback) => callback(),
        itemBuilder: (_) => [
          if (!d.id.startsWith('lan:'))
            PopupMenuItem(value: onCopyId, child: const Text('复制设备 ID')),
          if (d.accountBound)
            PopupMenuItem(value: onRename, child: const Text('修改备注')),
          PopupMenuItem(value: onEditTags, child: const Text('编辑标签')),
        ],
      ),
      media: AspectRatio(
        aspectRatio: MediaQuery.sizeOf(context).width < 900 ? 1.75 : 2.45,
        child: Stack(
          fit: StackFit.expand,
          children: [
            DeviceCover(platform: d.platform, deviceId: d.id),
            DecoratedBox(
              decoration: BoxDecoration(
                gradient: LinearGradient(
                  begin: Alignment.topCenter,
                  end: Alignment.bottomCenter,
                  colors: [
                    Colors.transparent,
                    Colors.black.withAlpha(d.online ? 94 : 165),
                  ],
                ),
              ),
            ),
            Positioned(
              left: 16,
              top: 14,
              child: _MediaLabel(
                icon: devicePlatformIcon(d.platform),
                text: '$platform · 默认封面',
              ),
            ),
            Align(
              alignment: const Alignment(0, .60),
              child: access.canDesktop || wake
                  ? FilledButton.icon(
                      key: const Key('device_enter'),
                      style: FilledButton.styleFrom(
                        backgroundColor: Colors.white,
                        foregroundColor: const Color(0xff172e50),
                        padding: const EdgeInsets.symmetric(
                          vertical: 15,
                          horizontal: 26,
                        ),
                        shape: RoundedRectangleBorder(
                          borderRadius: BorderRadius.circular(12),
                        ),
                      ),
                      onPressed: wake ? onWake : onEnter,
                      iconAlignment: IconAlignment.end,
                      icon: Icon(
                        wake
                            ? Icons.power_settings_new_rounded
                            : Icons.arrow_forward_rounded,
                        size: 19,
                      ),
                      label: Text(
                        wake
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
                      style: const TextStyle(
                        color: Colors.white,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
            ),
          ],
        ),
      ),
      actions: [
        _Action(
          'device_preview',
          '桌面预览',
          Icons.visibility_outlined,
          access.canDesktop ? onPreview : null,
        ),
        _Action(
          'device_overview_files',
          '文件传输',
          Icons.folder_open_rounded,
          access.canConnect ? onFiles : null,
        ),
        _Action(
          'device_overview_terminal',
          '终端',
          Icons.terminal_rounded,
          access.canConnect ? onTerminal : null,
        ),
      ],
      footer: Wrap(
        spacing: 20,
        runSpacing: 10,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: [
          if (!d.id.startsWith('lan:'))
            TextButton.icon(
              onPressed: onCopyId,
              icon: const Icon(Icons.copy_rounded, size: 15),
              label: Text('ID  ${formatGroupedDeviceId(d.id)}'),
            ),
          if (access.lan)
            Text('局域网  ${d.lanIp}', style: TextStyle(color: p.textSecondary)),
          if (access.gnbIp.isNotEmpty)
            Text(
              '${access.gnbLabel}  ${access.gnbIp}',
              style: TextStyle(color: p.textSecondary),
            ),
          if (d.tags.isNotEmpty)
            Text(
              d.tags.join('  ·  '),
              style: TextStyle(color: p.textSecondary),
            ),
        ],
      ),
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
  });

  final YqSessionState session;
  final int? textureId;
  final bool hasFrame;
  final VoidCallback? onRetry;
  final VoidCallback onEnter, onDisconnect;
  final VoidCallback? onFiles, onTerminal, onPortForward;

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
          status: '已连接',
          online: true,
          leading: Row(
            children: [
              Icon(
                Icons.cast_connected_rounded,
                color: p.navActiveFg,
                size: 19,
              ),
              const SizedBox(width: 9),
              Expanded(
                child: Text(
                  session.desktopReadOnly ? '仅观看 · 桌面预览' : '远控中 · 桌面预览',
                  style: TextStyle(
                    color: p.navActiveFg,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
            ],
          ),
          trailing: OutlinedButton(
            key: const Key('device_disconnect'),
            onPressed: onDisconnect,
            child: const Text('断开连接'),
          ),
          media: LayoutBuilder(
            builder: (context, constraints) {
              final ratio = mountTexture
                  ? session.width / session.height
                  : 16 / 9;
              return SizedBox(
                height: math.min(
                  constraints.maxWidth / ratio,
                  MediaQuery.sizeOf(context).height * .58,
                ),
                child: ColoredBox(
                  color: const Color(0xff0b1421),
                  child: Stack(
                    alignment: Alignment.center,
                    children: [
                      if (mountTexture)
                        IgnorePointer(
                          child: AspectRatio(
                            aspectRatio: ratio,
                            child: Texture(
                              key: const Key('device_live_texture'),
                              textureId: textureId!,
                              filterQuality: FilterQuality.medium,
                            ),
                          ),
                        ),
                      if (!ready)
                        Column(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            Text(
                              session.notice.startsWith('画面恢复失败')
                                  ? session.notice
                                  : textureId == null && hasFrame
                                  ? '当前无法显示桌面画面'
                                  : '等待桌面画面…',
                              maxLines: 2,
                              overflow: TextOverflow.ellipsis,
                              style: const TextStyle(color: Colors.white70),
                            ),
                            if (onRetry != null)
                              TextButton(
                                key: const Key('retry_desktop_video'),
                                onPressed: onRetry,
                                child: const Text('重试画面'),
                              ),
                          ],
                        ),
                      if (ready)
                        const Positioned(
                          left: 14,
                          top: 14,
                          child: _MediaLabel(icon: Icons.circle, text: '实时画面'),
                        ),
                    ],
                  ),
                ),
              );
            },
          ),
          actions: [
            _Action(
              'device_enter',
              session.desktopReadOnly ? '进入观看' : '显示远控窗口',
              Icons.open_in_full_rounded,
              onEnter,
            ),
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
          footer: Text(
            [
              session.resolvedLinkLabel,
              if (ready) '${session.width} × ${session.height}',
              if (session.fps > 0) '${session.fps} fps',
              if (session.rttMs > 0) '${session.rttMs} ms',
            ].join('    ·    '),
            style: TextStyle(color: p.textSecondary),
          ),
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
    required this.leading,
    required this.trailing,
    required this.media,
    required this.actions,
    required this.footer,
  });
  final String name, status;
  final bool online;
  final Widget leading, trailing, media, footer;
  final List<_Action> actions;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return LayoutBuilder(
      builder: (context, bounds) {
        final small = bounds.maxWidth < 620;
        final scale = MediaQuery.textScalerOf(context).scale(14) / 14;
        return SingleChildScrollView(
          padding: EdgeInsets.symmetric(
            horizontal: small ? 14 : 36,
            vertical: small ? 12 : 25,
          ),
          child: Center(
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 1040),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Align(alignment: Alignment.centerLeft, child: leading),
                  const SizedBox(height: 12),
                  Row(
                    children: [
                      DecoratedBox(
                        decoration: BoxDecoration(
                          color: online ? p.okBg : p.cardSubtleBg,
                          borderRadius: BorderRadius.circular(30),
                          border: Border.all(
                            color: online ? p.okBorder : p.border,
                          ),
                        ),
                        child: Padding(
                          padding: const EdgeInsets.symmetric(
                            vertical: 6,
                            horizontal: 10,
                          ),
                          child: Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              Icon(
                                Icons.circle,
                                size: 8,
                                color: online ? YqTheme.emerald : p.textMuted,
                              ),
                              const SizedBox(width: 6),
                              Text(
                                status,
                                style: TextStyle(
                                  color: online ? p.okFg : p.textSecondary,
                                  fontSize: 13,
                                  fontWeight: FontWeight.w600,
                                ),
                              ),
                            ],
                          ),
                        ),
                      ),
                      const SizedBox(width: 13),
                      Expanded(
                        child: Text(
                          name,
                          maxLines: 2,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontSize: small ? 21 : 29,
                            fontWeight: FontWeight.w700,
                            color: p.textPrimary,
                          ),
                        ),
                      ),
                      trailing,
                    ],
                  ),
                  SizedBox(height: small ? 14 : 24),
                  Container(
                    clipBehavior: Clip.antiAlias,
                    decoration: BoxDecoration(
                      color: p.cardBg,
                      borderRadius: BorderRadius.circular(15),
                      border: Border.all(color: p.border),
                      boxShadow: [
                        BoxShadow(
                          color: p.cardShadow,
                          blurRadius: 18,
                          offset: const Offset(0, 6),
                        ),
                      ],
                    ),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        media,
                        LayoutBuilder(
                          builder: (context, constraints) {
                            final width = constraints.maxWidth / scale;
                            final columns = width >= 94 * actions.length
                                ? actions.length
                                : actions.length == 4 && width >= 188
                                ? 2
                                : 1;
                            return Wrap(
                              children: [
                                for (final action in actions)
                                  SizedBox(
                                    width: constraints.maxWidth / columns,
                                    child: action,
                                  ),
                              ],
                            );
                          },
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(height: 14),
                  footer,
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}

class _Action extends StatelessWidget {
  _Action(String id, this.label, this.icon, this.onTap)
    : super(key: ValueKey(id));
  final String label;
  final IconData icon;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) => LayoutBuilder(
    builder: (context, bounds) {
      final stacked =
          bounds.maxWidth < MediaQuery.textScalerOf(context).scale(145);
      return TextButton(
        onPressed: onTap,
        style: TextButton.styleFrom(
          padding: const EdgeInsets.symmetric(vertical: 12, horizontal: 4),
          minimumSize: const Size(0, 62),
          foregroundColor: YqTheme.paletteOf(context).textPrimary,
          shape: const RoundedRectangleBorder(),
        ),
        child: Flex(
          direction: stacked ? Axis.vertical : Axis.horizontal,
          mainAxisSize: MainAxisSize.min,
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            Icon(icon, size: 19),
            const SizedBox(width: 8, height: 5),
            Text(label, textAlign: TextAlign.center),
          ],
        ),
      );
    },
  );
}

class _MediaLabel extends StatelessWidget {
  const _MediaLabel({required this.icon, required this.text});
  final IconData icon;
  final String text;

  @override
  Widget build(BuildContext context) => DecoratedBox(
    decoration: BoxDecoration(
      color: Colors.black54,
      borderRadius: BorderRadius.circular(8),
    ),
    child: Padding(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(icon, size: 15, color: Colors.white),
          const SizedBox(width: 7),
          Text(text, style: const TextStyle(fontSize: 12, color: Colors.white)),
        ],
      ),
    ),
  );
}
