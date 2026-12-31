import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/device_directory.dart';
import '../models/gnb_network.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import '../widgets/device_link_artwork.dart';
import '../widgets/dialogs.dart';

/// The shell listens to bridge snapshots. No second polling loop or command
/// is needed just to visit the network.
class GnbScreen extends StatefulWidget {
  const GnbScreen({
    super.key,
    required this.bridge,
    required this.onSettings,
    required this.onDevices,
  });

  final YqFfiBridge bridge;
  final ValueChanged<bool> onSettings;
  final VoidCallback onDevices;

  @override
  State<GnbScreen> createState() => _GnbScreenState();
}

class _GnbScreenState extends State<GnbScreen> {
  final _search = TextEditingController();
  DeviceDirectory? _directory;
  late List<GnbNode> _nodes;
  late int _directCount;

  @override
  void dispose() {
    _search.dispose();
    super.dispose();
  }

  void _refresh() {
    final result = widget.bridge.refreshGnb();
    if (!result.ok) {
      _feedback(
        context,
        result.message.isEmpty ? '暂时无法刷新内网状态' : result.message,
      );
    }
  }

  Future<void> _connect(DeviceAccess access) async {
    final result = await requestDeviceConnection(
      context,
      widget.bridge,
      access,
      alwaysPrompt: true,
      viaGnb: true,
      headlessFiles: !access.canDesktop,
    );
    if (mounted && result != null && !result.ok) {
      _feedback(context, result.message);
    }
  }

  @override
  Widget build(BuildContext context) {
    final state = widget.bridge.state;
    final g = state.gnb;
    // Keep a single sorted snapshot through search edits. Any new native
    // state invalidates the bindings, including route and identity conflicts.
    final previous = _directory;
    final DeviceDirectory directory;
    if (previous == null || !identical(previous.state, state)) {
      directory = _directory = DeviceDirectory(state);
      _nodes = directory.overlay.nodes;
      _directCount = _nodes.where((n) => n.direct).length;
    } else {
      directory = previous;
    }
    final nodes = _nodes;
    final query = _search.text.trim();
    final visible = query.isEmpty
        ? nodes
        : nodes.where((n) => n.matches(query)).toList(growable: false);
    final count = _directCount;
    final p = YqTheme.paletteOf(context);
    final compact =
        MediaQuery.sizeOf(context).width < YqTheme.desktopBreakpoint;
    final header = _Overview(
      g: g,
      count: count,
      usesGnbRoute: state.usesGnbRoute,
      onSettings: widget.onSettings,
      onDevices: widget.onDevices,
      onRefresh: _refresh,
    );
    final search = TextField(
      key: const Key('gnb_search'),
      controller: _search,
      onChanged: (_) => setState(() {}),
      decoration: InputDecoration(
        isDense: true,
        hintText: '搜索设备、编号或内网 IP',
        hintStyle: TextStyle(fontSize: 13, color: p.textMuted),
        prefixIcon: const Icon(Icons.search_rounded, size: 20),
        suffixIcon: _search.text.isEmpty
            ? null
            : IconButton(
                tooltip: '清空搜索',
                onPressed: () => setState(_search.clear),
                icon: const Icon(Icons.close_rounded, size: 18),
              ),
      ),
    );
    final title = Text(
      '内网节点  ${nodes.length}',
      style: TextStyle(
        color: p.textPrimary,
        fontSize: 17,
        fontWeight: FontWeight.w700,
      ),
    );
    return Align(
      alignment: Alignment.topCenter,
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 1120),
        child: ListView.builder(
          key: const PageStorageKey('gnb_node_list'),
          padding: EdgeInsets.all(compact ? 14 : 24),
          keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
          itemCount: 2 + (visible.isEmpty ? 1 : visible.length),
          itemBuilder: (context, index) {
            if (index == 0) return header;
            if (index == 1) {
              return Padding(
                padding: const EdgeInsets.only(top: 24, bottom: 12),
                child: LayoutBuilder(
                  builder: (context, box) {
                    if (nodes.isEmpty && _search.text.isEmpty) return title;
                    if (box.maxWidth < 540) {
                      return Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [title, const SizedBox(height: 10), search],
                      );
                    }
                    return Row(
                      children: [
                        Expanded(child: title),
                        SizedBox(width: 310, child: search),
                      ],
                    );
                  },
                ),
              );
            }
            if (visible.isEmpty) {
              final noMatch = _search.text.isNotEmpty;
              return _Panel(
                child: Column(
                  children: [
                    Icon(
                      noMatch
                          ? Icons.search_off_rounded
                          : Icons.devices_rounded,
                      size: 32,
                      color: p.textMuted,
                    ),
                    const SizedBox(height: 12),
                    Text(
                      noMatch ? '没有匹配的节点' : '还没有内网节点',
                      style: TextStyle(
                        color: p.textPrimary,
                        fontSize: 16,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    const SizedBox(height: 6),
                    Text(
                      noMatch
                          ? '试试其他设备名称或 IP。'
                          : g.running
                          ? '请让另一台设备加入相同的网络，并确认两端都已启动 YQdesk。'
                          : '已发现的局域网设备和账号设备仍可在「我的设备」中查看。',
                      textAlign: TextAlign.center,
                      style: TextStyle(color: p.textSecondary),
                    ),
                    if (!noMatch && g.supported)
                      TextButton(
                        onPressed: widget.onDevices,
                        child: const Text('查看我的设备'),
                      ),
                  ],
                ),
              );
            }
            final node = visible[index - 2];
            return Padding(
              key: ValueKey(node.ip),
              padding: const EdgeInsets.only(bottom: 10),
              child: _NodeCard(
                node: node,
                busy: g.busy,
                standard: !state.usesGnbRoute,
                access: directory.lookup(node.device?.effectiveTarget ?? ''),
                onConnect: _connect,
                onDevices: widget.onDevices,
              ),
            );
          },
        ),
      ),
    );
  }
}

class _Overview extends StatelessWidget {
  const _Overview({
    required this.g,
    required this.count,
    required this.usesGnbRoute,
    required this.onSettings,
    required this.onDevices,
    required this.onRefresh,
  });

  final YqGnbState g;
  final int count;
  final bool usesGnbRoute;
  final ValueChanged<bool> onSettings;
  final VoidCallback onDevices;
  final VoidCallback onRefresh;

  (String, String) get _description {
    if (g.busy) return ('正在更新组网状态', '更新完成后可以选择设备。');
    if (g.running) {
      if (!usesGnbRoute) {
        return ('仅使用局域网直连', '跨网连接请在「连接方式」中选择「GNB 跨网」。');
      }
      if (count > 0) {
        return ('已打通 $count 个内网节点', '优先局域网直连，无法直连时尝试 GNB 跨网。连接后会显示实际线路。');
      }
      return ('内网运行中', '等待对端打通。请确认对方已开启 GNB。同一局域网可直接连接。');
    }
    if (!g.supported) return ('此平台暂不支持 GNB 组网', '可以连接同一局域网内的设备。');
    if (!g.binaryFound || !g.wintunFound) {
      final missing = [
        if (!g.binaryFound) 'gnb.exe',
        if (!g.wintunFound) 'wintun.dll',
      ].join(' 和 ');
      return ('组网组件不完整', '未检测到 $missing。请使用包含 OpenGNB 组件的受信任安装包。');
    }
    if (g.enabled &&
        g.statusKind == 'error' &&
        g.statusMessage.trim().isNotEmpty) {
      return ('内网尚未就绪', g.statusMessage.trim());
    }
    if (g.enabled) return ('内网尚未就绪', '请检查组网配置和运行状态，确认两端使用同一网络。');
    return ('将异地设备接入同一内网', '用同一账号组网，或与伙伴加入同一房间。也可以导入已有的 OpenGNB 配置。');
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final (title, subtitle) = _description;
    final mode = switch (g.mode) {
      'room' => '房间组网',
      'custom_conf' => '自定义配置',
      _ => '同账号组网',
    };
    final route = usesGnbRoute ? YqSessionRoute.gnb : YqSessionRoute.lan;
    final ready = g.running && !g.busy && usesGnbRoute;
    final supported = g.supported || g.running;
    final configureRoute = g.running && !usesGnbRoute;
    final content = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            Icon(
              Icons.hub_rounded,
              size: 22,
              color: ready ? p.okFg : p.navActiveFg,
            ),
            const SizedBox(width: 9),
            Expanded(
              child: Text(
                supported ? 'GNB 内网   ·   $mode' : 'GNB 内网',
                style: TextStyle(
                  color: ready ? p.okFg : p.navActiveFg,
                  fontWeight: FontWeight.w700,
                ),
              ),
            ),
            if (supported)
              IconButton(
                key: const Key('gnb_refresh_status'),
                tooltip: '刷新内网状态',
                onPressed: g.busy ? null : onRefresh,
                icon: g.busy
                    ? const SizedBox.square(
                        dimension: 18,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.refresh_rounded, size: 21),
              ),
          ],
        ),
        const SizedBox(height: 10),
        Text(
          title,
          style: TextStyle(
            fontSize: 23,
            height: 1.32,
            fontWeight: FontWeight.w800,
            color: p.textPrimary,
          ),
        ),
        const SizedBox(height: 7),
        Text(
          subtitle,
          style: TextStyle(color: p.textSecondary, height: 1.6, fontSize: 13.5),
        ),
        const SizedBox(height: 16),
        Wrap(
          spacing: 12,
          runSpacing: 6,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: [
            if (g.virtualIp.trim().isNotEmpty)
              _Address(
                ip: g.virtualIp.trim(),
                label: g.running ? '本机' : '上次分配',
              ),
            if (supported)
              TextButton.icon(
                key: const Key('gnb_policy'),
                onPressed: g.busy ? null : () => onSettings(true),
                icon: const Icon(Icons.alt_route_rounded, size: 17),
                label: Text(route.connectionLabel),
              ),
            if (!supported)
              FilledButton(onPressed: onDevices, child: const Text('查看我的设备'))
            else if (!g.running || configureRoute)
              FilledButton(
                key: const Key('gnb_setup'),
                onPressed: g.busy ? null : () => onSettings(configureRoute),
                child: Text(
                  configureRoute
                      ? '调整连接方式'
                      : (!g.binaryFound || !g.wintunFound)
                      ? '检查组件'
                      : '配置内网',
                ),
              ),
            if (g.running)
              OutlinedButton(
                key: const Key('gnb_manage'),
                onPressed: g.busy ? null : () => onSettings(false),
                child: const Text('管理内网'),
              ),
          ],
        ),
      ],
    );
    return _Panel(
      tint: ready ? p.okBg : p.navActiveBg,
      child: LayoutBuilder(
        builder: (context, box) {
          if (!ready || count == 0 || box.maxWidth < 780) return content;
          return Row(
            children: [
              Expanded(child: content),
              const SizedBox(width: 24),
              ExcludeSemantics(
                child: CustomPaint(
                  size: const Size(165, 164),
                  painter: YqDeviceLinkArtwork(
                    Theme.of(context).brightness == Brightness.dark,
                  ),
                ),
              ),
            ],
          );
        },
      ),
    );
  }
}

class _NodeCard extends StatelessWidget {
  const _NodeCard({
    required this.node,
    required this.onConnect,
    required this.access,
    required this.onDevices,
    required this.standard,
    required this.busy,
  });
  final GnbNode node;
  final DeviceAccess? access;
  final ValueChanged<DeviceAccess> onConnect;
  final VoidCallback onDevices;
  final bool standard;
  final bool busy;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final device = node.device;
    final latency = node.peer?.latencyMs ?? 0;
    final status = node.conflict
        ? '请核对设备身份'
        : node.direct
        ? '已打通'
        : '地址已分配，待验证';
    final meta = [
      status,
      if (node.direct && latency > 0) '$latency ms',
      if (device != null && device.platform.isNotEmpty)
        DeviceAccess.platformLabel(device.platform),
      if (device != null && !device.online) '设备离线',
      if (node.canConnect && access?.desktopUnavailable != null)
        access!.desktopUnavailable!,
      if (device == null && !node.conflict) '未匹配 YQdesk 设备',
      if (node.direct && !node.canConnect && busy)
        '更新中'
      else if (node.direct && standard)
        '仅允许局域网直连',
    ].join('  ·  ');
    final details = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          node.name,
          maxLines: 2,
          overflow: TextOverflow.ellipsis,
          style: TextStyle(
            color: p.textPrimary,
            fontSize: 16,
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 4),
        Text(
          meta,
          style: TextStyle(
            color: node.direct ? p.okFg : p.textSecondary,
            fontSize: 13,
            height: 1.5,
          ),
        ),
      ],
    );
    final actions = Wrap(
      spacing: 12,
      runSpacing: 4,
      crossAxisAlignment: WrapCrossAlignment.center,
      children: [
        _Address(ip: node.ip),
        if (node.canConnect &&
            access?.gnbReady == true &&
            access?.canConnect == true)
          FilledButton.icon(
            key: ValueKey('gnb_connect_${node.ip}'),
            onPressed: () => onConnect(access!),
            icon: Icon(
              access!.canDesktop
                  ? Icons.connected_tv_rounded
                  : Icons.folder_open,
              size: 18,
            ),
            label: Text(access!.canDesktop ? '连接' : '后台文件'),
          )
        else if (device == null || !device.online)
          TextButton(onPressed: onDevices, child: const Text('查看设备')),
      ],
    );
    return _Panel(
      child: LayoutBuilder(
        builder: (context, constraints) {
          final compact =
              constraints.maxWidth < 610 ||
              MediaQuery.textScalerOf(context).scale(14) > 17;
          final summary = Row(
            children: [
              DecoratedBox(
                decoration: BoxDecoration(
                  color: node.direct ? p.okBg : p.cardSubtleBg,
                  borderRadius: BorderRadius.circular(12),
                ),
                child: Padding(
                  padding: const EdgeInsets.all(10),
                  child: Icon(
                    device == null
                        ? Icons.lan_outlined
                        : Icons.desktop_windows_rounded,
                    color: node.direct ? p.okFg : p.textSecondary,
                    size: 21,
                  ),
                ),
              ),
              const SizedBox(width: 12),
              Expanded(child: details),
            ],
          );
          if (compact) {
            return Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [summary, const SizedBox(height: 12), actions],
            );
          }
          return Row(
            children: [
              Expanded(child: summary),
              const SizedBox(width: 14),
              actions,
            ],
          );
        },
      ),
    );
  }
}

class _Panel extends StatelessWidget {
  const _Panel({required this.child, this.tint});
  final Widget child;
  final Color? tint;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Container(
      padding: EdgeInsets.all(tint == null ? 16 : 20),
      decoration: BoxDecoration(
        color: p.cardBg,
        borderRadius: BorderRadius.circular(18),
        border: Border.all(color: p.border),
        gradient: tint == null
            ? null
            : LinearGradient(
                begin: Alignment.topRight,
                end: Alignment.bottomLeft,
                colors: [
                  Color.alphaBlend(tint!.withValues(alpha: 0.54), p.cardBg),
                  p.cardBg,
                ],
              ),
      ),
      child: child,
    );
  }
}

class _Address extends StatelessWidget {
  const _Address({required this.ip, this.label = ''});
  final String ip;
  final String label;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Tooltip(
      message: '复制内网地址 $ip',
      child: TextButton.icon(
        style: TextButton.styleFrom(
          backgroundColor: p.cardSubtleBg,
          foregroundColor: p.textPrimary,
        ),
        onPressed: () async {
          try {
            await Clipboard.setData(ClipboardData(text: ip));
            if (context.mounted) _feedback(context, '已复制 $ip');
          } on PlatformException {
            if (context.mounted) _feedback(context, '无法复制，请检查剪贴板权限');
          }
        },
        icon: const Icon(Icons.copy_rounded, size: 15),
        label: Text(
          label.isEmpty ? ip : '$label  $ip',
          style: const TextStyle(fontSize: 13),
        ),
      ),
    );
  }
}

void _feedback(BuildContext context, String message) {
  ScaffoldMessenger.of(context)
    ..hideCurrentSnackBar()
    ..showSnackBar(SnackBar(content: Text(message)));
}
