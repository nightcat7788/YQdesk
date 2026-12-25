import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import '../widgets/dialogs.dart';
import '../widgets/status_banner.dart';

class DevicesScreen extends StatefulWidget {
  const DevicesScreen({
    super.key,
    required this.bridge,
    required this.onOpenNetworkSettings,
  });

  final YqFfiBridge bridge;
  final VoidCallback onOpenNetworkSettings;

  @override
  State<DevicesScreen> createState() => _DevicesScreenState();
}

enum _DeviceFilter { all, online, wol }

class _DevicesScreenState extends State<DevicesScreen> {
  final TextEditingController _searchController = TextEditingController();
  String _query = '';
  bool _isGridView = true;
  _DeviceFilter _filter = _DeviceFilter.all;

  @override
  void dispose() {
    _searchController.dispose();
    super.dispose();
  }

  void _showSnack(String message) {
    if (!mounted || message.isEmpty) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(SnackBar(content: Text(message)));
  }

  Future<void> _openWolModal() async {
    final state = widget.bridge.state;
    final res = await showDialog<YqCommandResult>(
      context: context,
      builder: (_) => YqWolModalDialog(
        wolTargets: state.wolTargets,
        hasActiveSession: state.session.isActive,
        onWake:
            ({
              required String id,
              required String mac,
              required String broadcast,
              required bool viaActiveSession,
            }) => widget.bridge.wolWake(
              id: id,
              mac: mac,
              broadcast: broadcast,
              viaActiveSession: viaActiveSession,
            ),
      ),
    );
    if (res != null && mounted) {
      _showSnack(res.message.isNotEmpty ? res.message : '已发送 WOL 唤醒魔术包');
    }
  }

  Future<void> _openWolBindDialog(YqDeviceItem device) async {
    final res = await showDialog<YqCommandResult>(
      context: context,
      builder: (_) => YqWolBindDialog(
        device: device,
        onBind: (mac, broadcast) => widget.bridge.wolBind(
          id: device.id,
          name: device.name,
          mac: mac,
          broadcast: broadcast,
        ),
        onUnbind: () => widget.bridge.wolUnbind(device.id),
      ),
    );
    if (res != null && mounted) {
      _showSnack(res.message.isNotEmpty ? res.message : '已更新 MAC 绑定');
    }
  }

  void _wakeDevice(YqDeviceItem device) {
    final res = widget.bridge.wolWake(
      id: device.id,
      mac: device.mac,
      broadcast: device.broadcast,
      viaActiveSession: widget.bridge.state.session.isActive,
    );
    _showSnack(
      res.message.isNotEmpty
          ? res.message
          : (res.ok ? '已发送开机魔术包 (${device.mac})' : '唤醒失败'),
    );
  }

  @override
  Widget build(BuildContext context) {
    final state = widget.bridge.state;
    final p = YqTheme.paletteOf(context);
    final selfId = state.deviceId.replaceAll(RegExp(r'[\s\u2009\u00A0]+'), '');
    final remoteDevices = state.devices
        .where((d) {
          final id = d.id.replaceAll(RegExp(r'[\s\u2009\u00A0]+'), '');
          if (id == 'local') return false;
          if (selfId.isNotEmpty && id == selfId) return false;
          return true;
        })
        .toList(growable: false);
    final filtered = remoteDevices
        .where((d) {
          if (_filter == _DeviceFilter.online && !d.online) return false;
          if (_filter == _DeviceFilter.wol && d.mac.isEmpty) return false;
          if (_query.isEmpty) return true;
          final q = _query.toLowerCase();
          return d.name.toLowerCase().contains(q) ||
              d.id.toLowerCase().contains(q) ||
              d.platform.toLowerCase().contains(q);
        })
        .toList(growable: false);

    return SingleChildScrollView(
      padding: const EdgeInsets.all(24),
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 1080),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Wrap(
                spacing: 12,
                runSpacing: 12,
                alignment: WrapAlignment.spaceBetween,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        '我的设备',
                        style: TextStyle(
                          color: p.textPrimary,
                          fontSize: 22,
                          fontWeight: FontWeight.w800,
                        ),
                      ),
                      const SizedBox(height: 4),
                      Text(
                        '展示目录服务器与局域网发现到的全部受控设备，支持一键发起远控。',
                        style: TextStyle(
                          color: p.textSecondary,
                          fontSize: 13.5,
                        ),
                      ),
                    ],
                  ),
                  Wrap(
                    spacing: 8,
                    runSpacing: 8,
                    children: [
                      OutlinedButton.icon(
                        key: const Key('devices_wol_button'),
                        onPressed: _openWolModal,
                        icon: const Icon(
                          Icons.power_settings_new_rounded,
                          size: 17,
                        ),
                        label: const Text('远程唤醒 (WOL)'),
                      ),
                      OutlinedButton.icon(
                        onPressed: widget.onOpenNetworkSettings,
                        icon: const Icon(Icons.dns_rounded, size: 17),
                        label: const Text('目录服务器'),
                      ),
                      OutlinedButton.icon(
                        onPressed: widget.bridge.refresh,
                        icon: const Icon(Icons.refresh_rounded, size: 17),
                        label: const Text('刷新'),
                      ),
                    ],
                  ),
                ],
              ),
              if (state.networkStatusKind == YqNetworkStatusKind.error &&
                  state.networkStatus.isNotEmpty) ...[
                const SizedBox(height: 16),
                YqStatusBanner(
                  kind: YqNetworkStatusKind.error,
                  title: '目录服务连接异常',
                  message: state.networkStatus,
                  trailing: TextButton(
                    onPressed: widget.onOpenNetworkSettings,
                    child: const Text('去检查'),
                  ),
                ),
              ],
              const SizedBox(height: 18),
              if (widget.bridge.isLoading)
                _buildLoadingState(context)
              else if (remoteDevices.isEmpty)
                _buildEmptyState(context)
              else ...[
                Wrap(
                  spacing: 12,
                  runSpacing: 10,
                  alignment: WrapAlignment.spaceBetween,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    SizedBox(
                      width: 320,
                      child: TextField(
                        key: const Key('devices_search_field'),
                        controller: _searchController,
                        onChanged: (v) => setState(() => _query = v.trim()),
                        decoration: const InputDecoration(
                          hintText: '搜索设备名称、设备 ID 或系统平台',
                          prefixIcon: Icon(Icons.search_rounded, size: 20),
                        ),
                      ),
                    ),
                    Wrap(
                      spacing: 8,
                      runSpacing: 8,
                      crossAxisAlignment: WrapCrossAlignment.center,
                      children: [
                        ChoiceChip(
                          key: const Key('devices_filter_all'),
                          label: Text('全部 (${remoteDevices.length})'),
                          selected: _filter == _DeviceFilter.all,
                          onSelected: (_) =>
                              setState(() => _filter = _DeviceFilter.all),
                        ),
                        ChoiceChip(
                          key: const Key('devices_filter_online'),
                          label: Text(
                            '在线 (${remoteDevices.where((d) => d.online).length})',
                          ),
                          selected: _filter == _DeviceFilter.online,
                          onSelected: (_) =>
                              setState(() => _filter = _DeviceFilter.online),
                        ),
                        ChoiceChip(
                          key: const Key('devices_filter_wol'),
                          label: Text(
                            '支持 WOL (${remoteDevices.where((d) => d.mac.isNotEmpty).length})',
                          ),
                          selected: _filter == _DeviceFilter.wol,
                          onSelected: (_) =>
                              setState(() => _filter = _DeviceFilter.wol),
                        ),
                        Container(
                          padding: const EdgeInsets.all(2),
                          decoration: BoxDecoration(
                            color: p.cardSubtleBg,
                            borderRadius: BorderRadius.circular(10),
                            border: Border.all(color: p.border),
                          ),
                          child: Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              IconButton(
                                key: const Key('devices_view_grid_btn'),
                                tooltip: '网格视图',
                                visualDensity: VisualDensity.compact,
                                color: _isGridView
                                    ? YqTheme.primary
                                    : p.textMuted,
                                onPressed: () =>
                                    setState(() => _isGridView = true),
                                icon: const Icon(
                                  Icons.grid_view_rounded,
                                  size: 18,
                                ),
                              ),
                              IconButton(
                                key: const Key('devices_view_list_btn'),
                                tooltip: '列表视图',
                                visualDensity: VisualDensity.compact,
                                color: !_isGridView
                                    ? YqTheme.primary
                                    : p.textMuted,
                                onPressed: () =>
                                    setState(() => _isGridView = false),
                                icon: const Icon(
                                  Icons.view_list_rounded,
                                  size: 19,
                                ),
                              ),
                            ],
                          ),
                        ),
                      ],
                    ),
                  ],
                ),
                const SizedBox(height: 16),
                if (filtered.isEmpty)
                  YqSectionCard(
                    child: Padding(
                      padding: const EdgeInsets.symmetric(vertical: 20),
                      child: Center(
                        child: Text(
                          _query.isNotEmpty
                              ? '没有匹配“$_query”的设备'
                              : '当前筛选条件下暂无设备',
                          style: TextStyle(
                            color: p.textSecondary,
                            fontSize: 14,
                          ),
                        ),
                      ),
                    ),
                  )
                else if (_isGridView)
                  LayoutBuilder(
                    builder: (context, c) {
                      final cols = c.maxWidth >= 720 ? 2 : 1;
                      const spacing = 14.0;
                      final cardW =
                          (c.maxWidth - spacing * (cols - 1)) / cols;
                      return Wrap(
                        key: const Key('devices_grid_view'),
                        spacing: spacing,
                        runSpacing: spacing,
                        children: filtered
                            .map(
                              (device) => SizedBox(
                                width: cardW,
                                child: _DeviceWallCard(
                                  device: device,
                                  isGrid: true,
                                  onConnect:
                                      (
                                        permission, {
                                        bool headlessTerminal = false,
                                      }) => widget.bridge.connect(
                                        target: device.id,
                                        code: '',
                                        permission: permission,
                                        headlessTerminal: headlessTerminal,
                                      ),
                                  onBindMac: () => _openWolBindDialog(device),
                                  onWake: () => _wakeDevice(device),
                                ),
                              ),
                            )
                            .toList(growable: false),
                      );
                    },
                  )
                else
                  Column(
                    key: const Key('devices_list_view'),
                    children: filtered
                        .map(
                          (device) => Padding(
                            padding: const EdgeInsets.only(bottom: 12),
                            child: _DeviceWallCard(
                              device: device,
                              isGrid: false,
                              onConnect:
                                  (
                                    permission, {
                                    bool headlessTerminal = false,
                                  }) => widget.bridge.connect(
                                    target: device.id,
                                    code: '',
                                    permission: permission,
                                    headlessTerminal: headlessTerminal,
                                  ),
                              onBindMac: () => _openWolBindDialog(device),
                              onWake: () => _wakeDevice(device),
                            ),
                          ),
                        )
                        .toList(growable: false),
                  ),
              ],
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildLoadingState(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return YqSectionCard(
      child: Column(
        children: List.generate(
          3,
          (i) => Container(
            height: 58,
            margin: EdgeInsets.only(bottom: i == 2 ? 0 : 12),
            decoration: BoxDecoration(
              color: p.cardSubtleBg,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: p.border),
            ),
            padding: const EdgeInsets.symmetric(horizontal: 14),
            child: Row(
              children: [
                const SizedBox(
                  width: 18,
                  height: 18,
                  child: CircularProgressIndicator(strokeWidth: 2),
                ),
                const SizedBox(width: 14),
                Text(
                  '正在同步在线设备列表...',
                  style: TextStyle(color: p.textSecondary, fontSize: 13.5),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildEmptyState(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return YqSectionCard(
      padding: const EdgeInsets.symmetric(horizontal: 28, vertical: 38),
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 440),
          child: Column(
            children: [
              Container(
                width: 60,
                height: 60,
                decoration: BoxDecoration(
                  color: p.navActiveBg,
                  borderRadius: BorderRadius.circular(16),
                  border: Border.all(color: p.navActiveBorder.withAlpha(110)),
                ),
                child: Icon(
                  Icons.devices_other_rounded,
                  size: 30,
                  color: p.navActiveFg,
                ),
              ),
              const SizedBox(height: 16),
              Text(
                '暂无可管理的目录设备',
                style: TextStyle(
                  color: p.textPrimary,
                  fontSize: 17,
                  fontWeight: FontWeight.w700,
                ),
              ),
              const SizedBox(height: 8),
              Text(
                '请在「设置 › 网络」配置目录服务器地址与注册码，或开启局域网自动发现，在线设备会实时出现在此列表。',
                textAlign: TextAlign.center,
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 13.5,
                  height: 1.5,
                ),
              ),
              const SizedBox(height: 18),
              FilledButton.icon(
                key: const Key('empty_devices_go_network_button'),
                onPressed: widget.onOpenNetworkSettings,
                icon: const Icon(Icons.settings_ethernet_rounded, size: 18),
                label: const Text('前往设置 › 网络'),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _DeviceWallCard extends StatelessWidget {
  const _DeviceWallCard({
    required this.device,
    required this.isGrid,
    required this.onConnect,
    required this.onBindMac,
    required this.onWake,
  });

  final YqDeviceItem device;
  final bool isGrid;
  final void Function(String permission, {bool headlessTerminal}) onConnect;
  final VoidCallback onBindMac;
  final VoidCallback onWake;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final hasMac = device.mac.isNotEmpty;
    final osLabel = device.platform.isNotEmpty ? device.platform : '桌面设备';

    final identityBlock = Row(
      mainAxisSize: isGrid ? MainAxisSize.max : MainAxisSize.min,
      children: [
        Container(
          width: 46,
          height: 46,
          decoration: BoxDecoration(
            gradient: device.online
                ? YqTheme.uuAccentGradient
                : null,
            color: device.online ? null : p.cardSubtleBg,
            borderRadius: BorderRadius.circular(13),
            border: Border.all(
              color: device.online ? p.navActiveBorder : p.border,
            ),
          ),
          child: Icon(
            _iconForPlatform(device.platform),
            color: device.online ? Colors.white : p.textMuted,
            size: 23,
          ),
        ),
        const SizedBox(width: 14),
        Expanded(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Wrap(
                spacing: 6,
                runSpacing: 4,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  Text(
                    device.name.isNotEmpty ? device.name : device.id,
                    style: TextStyle(
                      color: p.textPrimary,
                      fontSize: 15,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                  _StatusChip(
                    label: device.online ? '在线' : '离线',
                    bg: device.online ? p.okBg : p.cardSubtleBg,
                    border: device.online ? p.okBorder : p.borderStrong,
                    fg: device.online ? p.okFg : p.textMuted,
                  ),
                  _StatusChip(
                    label: osLabel,
                    bg: p.infoBg,
                    border: p.infoBorder.withAlpha(140),
                    fg: p.infoFg,
                  ),
                  if (device.controlled)
                    _StatusChip(
                      label: '远控中',
                      bg: p.warnBg,
                      border: p.warnBorder,
                      fg: p.warnFg,
                    ),
                ],
              ),
              const SizedBox(height: 5),
              Wrap(
                spacing: 8,
                runSpacing: 4,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  Text(
                    formatGroupedDeviceId(device.id),
                    style: TextStyle(
                      color: p.textSecondary,
                      fontFamily: 'Consolas',
                      fontSize: 12.5,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  Text(
                    device.online ? 'QUIC · 低延迟就绪' : '离线待唤醒',
                    style: TextStyle(
                      color: device.online ? p.okFg : p.textMuted,
                      fontSize: 11.5,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  if (hasMac)
                    _StatusChip(
                      key: Key('device_mac_badge_${device.id}'),
                      label: 'MAC ${device.mac}',
                      bg: p.infoBg,
                      border: p.infoBorder,
                      fg: p.infoFg,
                    ),
                ],
              ),
            ],
          ),
        ),
      ],
    );

    final actionsBlock = Wrap(
      spacing: 8,
      runSpacing: 8,
      children: [
        OutlinedButton.icon(
          key: Key('device_bind_mac_${device.id}'),
          onPressed: onBindMac,
          icon: const Icon(Icons.memory_rounded, size: 15),
          label: Text(hasMac ? '编辑 MAC' : '绑定 MAC'),
        ),
        if (device.online) ...[
          OutlinedButton(
            onPressed: () => onConnect('view'),
            child: const Text('仅观看'),
          ),
          OutlinedButton.icon(
            key: Key('device_terminal_${device.id}'),
            onPressed: () => onConnect('control', headlessTerminal: true),
            icon: const Icon(Icons.terminal_rounded, size: 16),
            label: const Text('轻量终端'),
          ),
          FilledButton.icon(
            key: Key('device_desktop_${device.id}'),
            onPressed: () => onConnect('control', headlessTerminal: false),
            icon: const Icon(Icons.desktop_windows_rounded, size: 16),
            label: const Text('远程桌面'),
          ),
        ] else if (hasMac)
          FilledButton.icon(
            key: Key('device_wol_wake_${device.id}'),
            onPressed: onWake,
            icon: const Icon(Icons.power_settings_new_rounded, size: 16),
            label: const Text('一键开机 (WOL)'),
          ),
      ],
    );

    return Card(
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 18, vertical: 15),
        child: isGrid
            ? Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  identityBlock,
                  const Divider(height: 22),
                  actionsBlock,
                ],
              )
            : Wrap(
                spacing: 14,
                runSpacing: 12,
                alignment: WrapAlignment.spaceBetween,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  ConstrainedBox(
                    constraints: const BoxConstraints(maxWidth: 480),
                    child: identityBlock,
                  ),
                  actionsBlock,
                ],
              ),
      ),
    );
  }

  IconData _iconForPlatform(String platform) {
    final lower = platform.toLowerCase();
    if (lower.contains('mac')) return Icons.laptop_mac_rounded;
    if (lower.contains('linux')) return Icons.terminal_rounded;
    if (lower.contains('android')) return Icons.phone_android_rounded;
    if (lower.contains('ios')) return Icons.phone_iphone_rounded;
    return Icons.desktop_windows_rounded;
  }
}

class _StatusChip extends StatelessWidget {
  const _StatusChip({
    super.key,
    required this.label,
    required this.bg,
    required this.border,
    required this.fg,
  });

  final String label;
  final Color bg;
  final Color border;
  final Color fg;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
      decoration: BoxDecoration(
        color: bg,
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: border),
      ),
      child: Text(
        label,
        style: TextStyle(color: fg, fontSize: 11, fontWeight: FontWeight.w700),
      ),
    );
  }
}
