import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/gnb_network.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import '../widgets/dialogs.dart';
import '../widgets/motion_primitives.dart';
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

enum _DeviceFilter { all, online, offline, wol, lan }

class _DevicesScreenState extends State<DevicesScreen> {
  final TextEditingController _searchController = TextEditingController();
  final FocusNode _searchFocus = FocusNode();
  bool _isGridView = true;
  _DeviceFilter _filter = _DeviceFilter.all;
  String? _selectedTag;

  static final _idSpaces = RegExp(r'[\s\u2009\u00A0]+');
  static final _groupedId = RegExp(r'\b(\d{3})[\s-]+(\d{3})[\s-]+(\d{3})\b');

  @override
  void initState() {
    super.initState();
    HardwareKeyboard.instance.addHandler(_handleSearchShortcut);
  }

  @override
  void dispose() {
    HardwareKeyboard.instance.removeHandler(_handleSearchShortcut);
    _searchFocus.dispose();
    _searchController.dispose();
    super.dispose();
  }

  bool _handleSearchShortcut(KeyEvent event) {
    if (event is! KeyDownEvent || _searchFocus.context == null) return false;
    final state = widget.bridge.state;
    if (ModalRoute.of(context)?.isCurrent == false ||
        state.session.isActive ||
        state.prompt != null ||
        state.session.pinAlert != null) {
      return false;
    }
    final keyboard = HardwareKeyboard.instance;
    if (event.logicalKey == LogicalKeyboardKey.keyF &&
        (keyboard.isControlPressed || keyboard.isMetaPressed) &&
        !keyboard.isAltPressed &&
        !keyboard.isShiftPressed) {
      _searchFocus.requestFocus();
      _searchController.selection = TextSelection(
        baseOffset: 0,
        extentOffset: _searchController.text.length,
      );
      return true;
    }
    if (event.logicalKey == LogicalKeyboardKey.escape &&
        _searchFocus.hasFocus &&
        _searchController.value.composing.isCollapsed) {
      if (_searchController.text.isEmpty) {
        _searchFocus.unfocus();
      } else {
        _clearSearch();
      }
      return true;
    }
    return false;
  }

  void _clearSearch({bool resetFilters = false}) {
    setState(() {
      _searchController.clear();
      if (resetFilters) {
        _filter = _DeviceFilter.all;
        _selectedTag = null;
      }
    });
    if (resetFilters) {
      _searchFocus.unfocus();
    } else {
      _searchFocus.requestFocus();
    }
  }

  void _showSnack(String message) {
    if (!mounted || message.isEmpty) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(SnackBar(content: Text(message)));
  }

  Future<void> _openAccountAuthDialog() async {
    final res = await showDialog<YqCommandResult>(
      context: context,
      builder: (_) => YqAccountAuthDialog(bridge: widget.bridge),
    );
    if (res != null && mounted && res.message.isNotEmpty) {
      _showSnack(res.message);
    }
  }

  void _bindLocalDevice() {
    final res = widget.bridge.accountBindLocal();
    if (res.message.isNotEmpty) {
      _showSnack(res.message);
    }
  }

  void _unbindLocalDevice() {
    final res = widget.bridge.accountUnbindLocal();
    if (res.message.isNotEmpty) {
      _showSnack(res.message);
    }
  }

  void _logoutAccount() {
    final res = widget.bridge.accountLogout();
    if (res.message.isNotEmpty) {
      _showSnack(res.message);
    }
  }

  Future<void> _openRenameDialog(YqDeviceItem device) async {
    final res = await showDialog<YqCommandResult>(
      context: context,
      builder: (_) => YqDeviceRenameDialog(
        device: device,
        onRename: (alias) =>
            widget.bridge.accountRenameDevice(device.id, alias),
      ),
    );
    if (res != null && mounted) {
      _showSnack(res.message.isNotEmpty ? res.message : '已更新设备备注');
    }
  }

  Future<void> _openTagsDialog(YqDeviceItem device) async {
    final res = await showDialog<YqCommandResult>(
      context: context,
      builder: (_) => YqDeviceTagsDialog(
        device: device,
        onSave: (tags) =>
            widget.bridge.setDeviceTags(id: device.id, tags: tags),
      ),
    );
    if (res != null && mounted) {
      _showSnack(res.message.isNotEmpty ? res.message : '已更新设备标签');
    }
  }

  Future<void> _openPasswordConnectDialog(
    YqDeviceItem device, {
    bool headlessTerminal = false,
    bool headlessFiles = false,
  }) async {
    final target = device.effectiveTarget;
    final res = await showDialog<YqCommandResult>(
      context: context,
      builder: (_) => YqPasswordConnectDialog(
        device: device,
        lanMode: device.isLan,
        headlessTerminal: headlessTerminal,
        headlessFiles: headlessFiles,
        onConnect: (code, permission) => widget.bridge.connect(
          target: target,
          code: code,
          permission: permission,
          headlessTerminal: headlessTerminal,
          headlessFiles: headlessFiles,
        ),
        onDirectConnect:
            device.isLan &&
                device.accountBound &&
                !widget.bridge.state.requiresAccountPassword
            ? () {
                final directRes = widget.bridge.connect(
                  target: target,
                  code: '',
                  permission: 'control',
                  headlessTerminal: headlessTerminal,
                  headlessFiles: headlessFiles,
                );
                if (!directRes.ok && directRes.message.isNotEmpty) {
                  _showSnack(directRes.message);
                }
              }
            : null,
      ),
    );
    if (res != null && mounted && res.message.isNotEmpty) {
      _showSnack(res.message);
    }
  }

  Future<void> _confirmUnbindDevice(YqDeviceItem device) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) {
        final p = YqTheme.paletteOf(ctx);
        final label = device.name.isNotEmpty
            ? device.name
            : formatGroupedDeviceId(device.id);
        return AlertDialog(
          key: const Key('device_unbind_confirm_dialog'),
          title: const Text(
            '从账号移除设备？',
            style: TextStyle(fontSize: 17, fontWeight: FontWeight.w700),
          ),
          content: Text(
            '确认将「$label」从当前账号中移除吗？移除后该设备将不再同步至设备列表，并立即撤销同账号免密直连授权。',
            style: TextStyle(
              color: p.textSecondary,
              fontSize: 14,
              height: 1.45,
            ),
          ),
          actions: [
            OutlinedButton(
              onPressed: () => Navigator.of(ctx).pop(false),
              child: const Text('取消'),
            ),
            FilledButton(
              key: const Key('device_unbind_confirm_btn'),
              style: FilledButton.styleFrom(
                backgroundColor: p.errorBorder,
                foregroundColor: Colors.white,
              ),
              onPressed: () => Navigator.of(ctx).pop(true),
              child: const Text('确认移除'),
            ),
          ],
        );
      },
    );
    if (confirmed == true && mounted) {
      final res = widget.bridge.accountUnbindDevice(device.id);
      _showSnack(res.message.isNotEmpty ? res.message : '已从账号移除该设备');
    }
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

  void _copyDeviceId(String id) {
    if (id.isEmpty) return;
    Clipboard.setData(ClipboardData(text: id));
    _showSnack('已复制设备 ID');
  }

  void _copyGnbIp(String ip) {
    final trimmed = ip.trim();
    if (trimmed.isEmpty) return;
    Clipboard.setData(ClipboardData(text: trimmed));
    _showSnack('已复制 GNB 地址 ($trimmed)');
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
    final selfId = state.deviceId.replaceAll(_idSpaces, '');
    bool isSelfDevice(YqDeviceItem d) {
      if (d.isSelf) return true;
      final id = d.id.replaceAll(_idSpaces, '');
      return selfId.isNotEmpty && id == selfId;
    }

    final visibleDevices =
        state.devices.where((d) {
          final id = d.id.replaceAll(_idSpaces, '');
          if (id == 'local') return false;
          // When logged in, display ALL bound devices under the account
          // (including this machine, online peers, and offline peers).
          if (!state.account.loggedIn && isSelfDevice(d)) return false;
          return true;
        }).toList()..sort((a, b) {
          if (a.online != b.online) return a.online ? -1 : 1;
          final aSelf = isSelfDevice(a);
          final bSelf = isSelfDevice(b);
          if (aSelf != bSelf) return aSelf ? -1 : 1;
          return a.name.toLowerCase().compareTo(b.name.toLowerCase());
        });

    final onlineCount = visibleDevices.where((d) => d.online).length;
    final offlineCount = visibleDevices.length - onlineCount;
    final wolCount = visibleDevices.where((d) => d.mac.isNotEmpty).length;
    final lanCount = visibleDevices.where((d) => d.isLan).length;
    final availableTags = <String>{
      for (final d in visibleDevices)
        for (final t in d.tags)
          if (t.trim().isNotEmpty) t.trim(),
    }.toList()..sort();
    if (_selectedTag != null && !availableTags.contains(_selectedTag)) {
      _selectedTag = null;
    }
    final activeTag = _selectedTag;

    final overlay = GnbNetwork(state);
    final lanIps = <String, String>{
      for (final lan in state.lanDevices)
        if (lan.gnbIp.trim().isNotEmpty) ...{
          lan.id: lan.gnbIp.trim(),
          if (lan.shortId.isNotEmpty) lan.shortId: lan.gnbIp.trim(),
        },
    };
    ({String ip, bool direct, int latencyMs}) resolveDeviceGnbInfo(
      YqDeviceItem d,
    ) {
      if (isSelfDevice(d)) {
        final selfGnbIp = d.gnbIp.trim().isNotEmpty
            ? d.gnbIp.trim()
            : ((state.gnb.running || state.gnb.enabled)
                  ? state.gnb.virtualIp.trim()
                  : '');
        return (ip: selfGnbIp, direct: state.gnb.running, latencyMs: 0);
      }

      final ip = d.gnbIp.trim().isNotEmpty
          ? d.gnbIp.trim()
          : lanIps[d.lanTarget] ?? lanIps[d.id] ?? '';
      final node = overlay.at(ip);
      final direct = node?.direct == true && d.gnbDirect != false;
      return (
        ip: ip,
        direct: direct,
        latencyMs: direct ? node?.peer?.latencyMs ?? 0 : 0,
      );
    }

    // Treat a pasted 3-3-3 ID as one term. Its fragments must stay in order
    // even if other fields happen to contain the same groups of digits.
    final query = _searchController.text.trim();
    final terms = query
        .toLowerCase()
        .replaceAllMapped(_groupedId, (m) => '${m[1]}${m[2]}${m[3]}')
        .split(_idSpaces);
    final isFiltered =
        query.isNotEmpty || activeTag != null || _filter != _DeviceFilter.all;
    final filtered = visibleDevices
        .where((d) {
          if (_filter == _DeviceFilter.online && !d.online) return false;
          if (_filter == _DeviceFilter.offline && d.online) return false;
          if (_filter == _DeviceFilter.wol && d.mac.isEmpty) return false;
          if (_filter == _DeviceFilter.lan && !d.isLan) return false;
          if (activeTag != null && !d.tags.any((t) => t.trim() == activeTag)) {
            return false;
          }
          if (query.isEmpty) return true;
          final fields = [
            d.id.replaceAll(_idSpaces, ''),
            d.name,
            d.alias,
            d.hostname,
            d.platform,
            d.lanAddr,
            resolveDeviceGnbInfo(d).ip,
            ...d.tags,
          ].join(' ').toLowerCase();
          return terms.every(fields.contains);
        })
        .toList(growable: false);

    final isCompact = MediaQuery.sizeOf(context).width < 600;

    return SingleChildScrollView(
      padding: EdgeInsets.all(isCompact ? 12 : 24),
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 1080),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              _buildHeader(context),
              SizedBox(height: isCompact ? 10 : 16),
              YqWaterfallItem(
                index: 0,
                child: _buildAccountBanner(
                  context,
                  state.account,
                  totalDevices: visibleDevices.length,
                  onlineCount: onlineCount,
                  offlineCount: offlineCount,
                  compact: isCompact,
                ),
              ),
              if (state.service.running &&
                  state.account.loggedIn &&
                  state.account.thisDeviceBound &&
                  !state.service.accountBound) ...[
                SizedBox(height: isCompact ? 10 : 14),
                YqStatusBanner(
                  kind: YqNetworkStatusKind.info,
                  title: '后台系统服务尚未同步账号免密授权',
                  message: '当前由无人值守系统服务托管被控连接，点击一键同步即可完成账号免密直连授权与服务升级。',
                  trailing: FilledButton.tonal(
                    key: const Key('devices_service_sync_account_btn'),
                    onPressed: state.service.busy
                        ? null
                        : () {
                            final res = widget.bridge.serviceSync();
                            if (res.message.isNotEmpty) {
                              _showSnack(res.message);
                            }
                          },
                    child: const Text('一键同步服务'),
                  ),
                ),
              ],
              if (state.networkStatusKind == YqNetworkStatusKind.error &&
                  state.networkStatus.isNotEmpty) ...[
                SizedBox(height: isCompact ? 10 : 16),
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
              SizedBox(height: isCompact ? 10 : 18),
              if (widget.bridge.isLoading)
                _buildLoadingState(context)
              else if (visibleDevices.isEmpty)
                _buildEmptyState(context, state.account)
              else ...[
                _buildSearchBar(context, compact: isCompact),
                const SizedBox(height: 10),
                Wrap(
                  spacing: 8,
                  runSpacing: 6,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    ChoiceChip(
                      key: const Key('devices_filter_all'),
                      label: Text('全部 (${visibleDevices.length})'),
                      selected:
                          _filter == _DeviceFilter.all && activeTag == null,
                      onSelected: (_) => setState(() {
                        _filter = _DeviceFilter.all;
                        _selectedTag = null;
                      }),
                    ),
                    ChoiceChip(
                      key: const Key('devices_filter_online'),
                      label: Text('在线 ($onlineCount)'),
                      selected: _filter == _DeviceFilter.online,
                      onSelected: (_) =>
                          setState(() => _filter = _DeviceFilter.online),
                    ),
                    ChoiceChip(
                      key: const Key('devices_filter_offline'),
                      label: Text('离线 ($offlineCount)'),
                      selected: _filter == _DeviceFilter.offline,
                      onSelected: (_) =>
                          setState(() => _filter = _DeviceFilter.offline),
                    ),
                    ChoiceChip(
                      key: const Key('devices_filter_wol'),
                      label: Text('支持 WOL ($wolCount)'),
                      selected: _filter == _DeviceFilter.wol,
                      onSelected: (_) =>
                          setState(() => _filter = _DeviceFilter.wol),
                    ),
                    ChoiceChip(
                      key: const Key('devices_filter_lan'),
                      label: Text('局域网 ($lanCount)'),
                      selected: _filter == _DeviceFilter.lan,
                      onSelected: (_) =>
                          setState(() => _filter = _DeviceFilter.lan),
                    ),
                    if (isFiltered && filtered.isNotEmpty)
                      Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          const SizedBox(width: 6),
                          Semantics(
                            liveRegion: true,
                            child: Text(
                              '匹配 ${filtered.length} 台',
                              key: const Key('devices_match_count'),
                              style: TextStyle(
                                fontSize: 13,
                                fontWeight: FontWeight.w600,
                                color: p.textSecondary,
                              ),
                            ),
                          ),
                          TextButton(
                            key: const Key('devices_reset_filters'),
                            onPressed: () => _clearSearch(resetFilters: true),
                            child: const Text('重置筛选'),
                          ),
                        ],
                      ),
                  ],
                ),
                if (availableTags.isNotEmpty) ...[
                  const SizedBox(height: 10),
                  Wrap(
                    key: const Key('devices_tag_filter_bar'),
                    spacing: 6,
                    runSpacing: 6,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: [
                      Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Icon(
                            Icons.sell_outlined,
                            size: 14,
                            color: p.textMuted,
                          ),
                          const SizedBox(width: 4),
                          Text(
                            '标签筛选：',
                            style: TextStyle(
                              color: p.textMuted,
                              fontSize: 12,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                        ],
                      ),
                      ...availableTags.map((tag) {
                        final selected = activeTag == tag;
                        final tagColor = YqTagColorSpec.resolve(context, tag);
                        return FilterChip(
                          key: Key('device_tag_filter_$tag'),
                          visualDensity: VisualDensity.compact,
                          materialTapTargetSize:
                              MaterialTapTargetSize.shrinkWrap,
                          selectedColor: tagColor.bg,
                          checkmarkColor: tagColor.fg,
                          side: BorderSide(
                            color: selected ? tagColor.border : p.border,
                            width: selected ? 1.3 : 1.0,
                          ),
                          label: Text(
                            tag,
                            style: TextStyle(
                              color: selected ? tagColor.fg : p.textSecondary,
                              fontSize: 12,
                              fontWeight: selected
                                  ? FontWeight.w700
                                  : FontWeight.w600,
                            ),
                          ),
                          selected: selected,
                          onSelected: (_) => setState(() {
                            _selectedTag = selected ? null : tag;
                          }),
                        );
                      }),
                    ],
                  ),
                ],
                SizedBox(height: isCompact ? 10 : 16),
                if (filtered.isEmpty)
                  YqSectionCard(
                    child: Padding(
                      padding: const EdgeInsets.symmetric(vertical: 20),
                      child: Center(
                        child: Column(
                          children: [
                            Icon(
                              Icons.search_off_rounded,
                              color: p.textMuted,
                              size: 28,
                            ),
                            const SizedBox(height: 8),
                            Semantics(
                              liveRegion: true,
                              child: Text(
                                query.isNotEmpty
                                    ? '没有匹配“$query”的设备'
                                    : '当前筛选条件下暂无设备',
                                maxLines: 2,
                                overflow: TextOverflow.ellipsis,
                                textAlign: TextAlign.center,
                                style: TextStyle(
                                  color: p.textPrimary,
                                  fontWeight: FontWeight.w600,
                                  fontSize: 15,
                                ),
                              ),
                            ),
                            const SizedBox(height: 8),
                            OutlinedButton.icon(
                              key: const Key('devices_reset_filters'),
                              onPressed: () => _clearSearch(resetFilters: true),
                              icon: const Icon(
                                Icons.restart_alt_rounded,
                                size: 18,
                              ),
                              label: const Text('重置筛选'),
                            ),
                          ],
                        ),
                      ),
                    ),
                  )
                else if (_isGridView)
                  LayoutBuilder(
                    builder: (context, c) {
                      final cols = c.maxWidth >= 720 ? 2 : 1;
                      final spacing = isCompact ? 10.0 : 14.0;
                      final cardW = math.max(
                        1.0,
                        (c.maxWidth - spacing * (cols - 1)) / cols,
                      );
                      return Wrap(
                        key: const Key('devices_grid_view'),
                        spacing: spacing,
                        runSpacing: spacing,
                        children: [
                          for (var i = 0; i < filtered.length; i++)
                            SizedBox(
                              width: cardW,
                              child: YqWaterfallItem(
                                key: ValueKey<String>(
                                  'dev_grid_wf_${filtered[i].id}',
                                ),
                                index: i,
                                child: Builder(
                                  builder: (_) {
                                    final gnbInfo = resolveDeviceGnbInfo(
                                      filtered[i],
                                    );
                                    return _DeviceWallCard(
                                      device: filtered[i],
                                      gnbIp: gnbInfo.ip,
                                      gnbDirect: gnbInfo.direct,
                                      gnbLatencyMs: gnbInfo.latencyMs,
                                      onCopyGnbIp: gnbInfo.ip.isNotEmpty
                                          ? () => _copyGnbIp(gnbInfo.ip)
                                          : null,
                                      isSelf: isSelfDevice(filtered[i]),
                                      localDeviceHealth: state.deviceHealth,
                                      isGrid: true,
                                      compact: isCompact,
                                      requirePassword:
                                          state.requiresAccountPassword,
                                      onConnect:
                                          (
                                            permission, {
                                            bool headlessTerminal = false,
                                            bool headlessFiles = false,
                                          }) {
                                            final device = filtered[i];
                                            final res = widget.bridge.connect(
                                              target: device.effectiveTarget,
                                              code: '',
                                              permission: permission,
                                              headlessTerminal:
                                                  headlessTerminal,
                                              headlessFiles: headlessFiles,
                                            );
                                            if (!res.ok &&
                                                res.message.isNotEmpty) {
                                              _showSnack(res.message);
                                            }
                                          },
                                      onEditTags: () =>
                                          _openTagsDialog(filtered[i]),
                                      onBindMac: () =>
                                          _openWolBindDialog(filtered[i]),
                                      onWake: () => _wakeDevice(filtered[i]),
                                      onRename: () =>
                                          _openRenameDialog(filtered[i]),
                                      onPasswordConnect: () =>
                                          _openPasswordConnectDialog(
                                            filtered[i],
                                          ),
                                      onPasswordTerminalConnect: () =>
                                          _openPasswordConnectDialog(
                                            filtered[i],
                                            headlessTerminal: true,
                                          ),
                                      onPasswordFilesConnect: () =>
                                          _openPasswordConnectDialog(
                                            filtered[i],
                                            headlessFiles: true,
                                          ),
                                      onCopyId: () =>
                                          _copyDeviceId(filtered[i].id),
                                      onUnbindDevice: isSelfDevice(filtered[i])
                                          ? _unbindLocalDevice
                                          : () => _confirmUnbindDevice(
                                              filtered[i],
                                            ),
                                    );
                                  },
                                ),
                              ),
                            ),
                        ],
                      );
                    },
                  )
                else
                  Column(
                    key: const Key('devices_list_view'),
                    children: [
                      for (var i = 0; i < filtered.length; i++)
                        Padding(
                          padding: const EdgeInsets.only(bottom: 12),
                          child: YqWaterfallItem(
                            key: ValueKey<String>(
                              'dev_list_wf_${filtered[i].id}',
                            ),
                            index: i,
                            child: Builder(
                              builder: (_) {
                                final gnbInfo = resolveDeviceGnbInfo(
                                  filtered[i],
                                );
                                return _DeviceWallCard(
                                  device: filtered[i],
                                  gnbIp: gnbInfo.ip,
                                  gnbDirect: gnbInfo.direct,
                                  gnbLatencyMs: gnbInfo.latencyMs,
                                  onCopyGnbIp: gnbInfo.ip.isNotEmpty
                                      ? () => _copyGnbIp(gnbInfo.ip)
                                      : null,
                                  isSelf: isSelfDevice(filtered[i]),
                                  localDeviceHealth: state.deviceHealth,
                                  isGrid: false,
                                  compact: isCompact,
                                  requirePassword:
                                      state.requiresAccountPassword,
                                  onConnect:
                                      (
                                        permission, {
                                        bool headlessTerminal = false,
                                        bool headlessFiles = false,
                                      }) {
                                        final device = filtered[i];
                                        final res = widget.bridge.connect(
                                          target: device.effectiveTarget,
                                          code: '',
                                          permission: permission,
                                          headlessTerminal: headlessTerminal,
                                          headlessFiles: headlessFiles,
                                        );
                                        if (!res.ok && res.message.isNotEmpty) {
                                          _showSnack(res.message);
                                        }
                                      },
                                  onEditTags: () =>
                                      _openTagsDialog(filtered[i]),
                                  onBindMac: () =>
                                      _openWolBindDialog(filtered[i]),
                                  onWake: () => _wakeDevice(filtered[i]),
                                  onRename: () =>
                                      _openRenameDialog(filtered[i]),
                                  onPasswordConnect: () =>
                                      _openPasswordConnectDialog(filtered[i]),
                                  onPasswordTerminalConnect: () =>
                                      _openPasswordConnectDialog(
                                        filtered[i],
                                        headlessTerminal: true,
                                      ),
                                  onPasswordFilesConnect: () =>
                                      _openPasswordConnectDialog(
                                        filtered[i],
                                        headlessFiles: true,
                                      ),
                                  onCopyId: () => _copyDeviceId(filtered[i].id),
                                  onUnbindDevice: isSelfDevice(filtered[i])
                                      ? _unbindLocalDevice
                                      : () => _confirmUnbindDevice(filtered[i]),
                                );
                              },
                            ),
                          ),
                        ),
                    ],
                  ),
              ],
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildHeader(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return LayoutBuilder(
      builder: (context, constraints) {
        final compact = constraints.maxWidth < 650;
        Widget action(
          IconData icon,
          String label,
          VoidCallback onPressed, {
          Key? key,
        }) {
          if (compact) {
            return IconButton.outlined(
              key: key,
              tooltip: label,
              onPressed: onPressed,
              icon: Icon(icon, size: 18),
            );
          }
          return OutlinedButton.icon(
            key: key,
            onPressed: onPressed,
            icon: Icon(icon, size: 16),
            label: Text(label),
          );
        }

        return SizedBox(
          width: double.infinity,
          child: Wrap(
            spacing: 10,
            runSpacing: 8,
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
                      fontSize: compact ? 19 : 22,
                      fontWeight: FontWeight.w800,
                    ),
                  ),
                  if (constraints.maxWidth >= 840) ...[
                    const SizedBox(height: 4),
                    Text(
                      '从账号和局域网中查找设备，远程连接或传输文件。',
                      style: TextStyle(color: p.textSecondary, fontSize: 13.5),
                    ),
                  ],
                ],
              ),
              Wrap(
                spacing: 8,
                runSpacing: 6,
                children: [
                  action(
                    Icons.power_settings_new_rounded,
                    '远程唤醒 (WOL)',
                    _openWolModal,
                    key: const Key('devices_wol_button'),
                  ),
                  action(
                    Icons.dns_rounded,
                    '目录服务器',
                    widget.onOpenNetworkSettings,
                  ),
                  action(Icons.refresh_rounded, '刷新', widget.bridge.refresh),
                ],
              ),
            ],
          ),
        );
      },
    );
  }

  Widget _buildSearchBar(BuildContext context, {required bool compact}) {
    final p = YqTheme.paletteOf(context);
    final mac = Theme.of(context).platform == TargetPlatform.macOS;
    Widget viewButton(bool grid) {
      final selected = grid == _isGridView;
      return IconButton(
        key: Key(grid ? 'devices_view_grid_btn' : 'devices_view_list_btn'),
        tooltip: grid ? '网格视图' : '列表视图',
        isSelected: selected,
        style: IconButton.styleFrom(
          foregroundColor: selected ? p.navActiveFg : p.textSecondary,
          backgroundColor: selected ? p.navActiveBg : Colors.transparent,
          shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
          minimumSize: Size.square(compact ? 40 : 36),
          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        ),
        onPressed: () => setState(() => _isGridView = grid),
        icon: Icon(
          grid ? Icons.grid_view_rounded : Icons.view_list_rounded,
          size: 19,
        ),
      );
    }

    return Row(
      children: [
        Expanded(
          child: TextField(
            key: const Key('devices_search_field'),
            controller: _searchController,
            focusNode: _searchFocus,
            textInputAction: TextInputAction.search,
            autocorrect: false,
            onChanged: (_) => setState(() {}),
            decoration: InputDecoration(
              hintText: compact ? '搜索设备' : '搜索名称、设备 ID、标签或 IP，空格可组合多个关键词',
              hintMaxLines: 1,
              prefixIcon: const Icon(Icons.search_rounded, size: 20),
              suffixIcon: _searchController.text.isNotEmpty
                  ? IconButton(
                      key: const Key('devices_clear_search'),
                      tooltip: '清空搜索',
                      onPressed: _clearSearch,
                      icon: const Icon(Icons.close_rounded, size: 18),
                    )
                  : compact
                  ? null
                  : Padding(
                      padding: const EdgeInsets.symmetric(horizontal: 12),
                      child: Center(
                        widthFactor: 1,
                        child: Text(
                          mac ? '⌘ F' : 'Ctrl + F',
                          style: TextStyle(fontSize: 12, color: p.textMuted),
                        ),
                      ),
                    ),
            ),
          ),
        ),
        SizedBox(width: compact ? 8 : 12),
        Container(
          padding: const EdgeInsets.all(2),
          decoration: BoxDecoration(
            color: p.cardSubtleBg,
            borderRadius: BorderRadius.circular(10),
            border: Border.all(color: p.border),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [viewButton(true), viewButton(false)],
          ),
        ),
      ],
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

  Widget _buildAccountBanner(
    BuildContext context,
    YqAccountState account, {
    int totalDevices = 0,
    int onlineCount = 0,
    int offlineCount = 0,
    bool compact = false,
  }) {
    final p = YqTheme.paletteOf(context);
    final initial = account.username.trim().isNotEmpty
        ? account.username.trim().substring(0, 1).toUpperCase()
        : 'U';

    if (!account.loggedIn) {
      return YqSectionCard(
        key: const Key('devices_account_banner'),
        padding: compact
            ? const EdgeInsets.symmetric(horizontal: 12, vertical: 10)
            : const EdgeInsets.all(18),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Wrap(
              spacing: 10,
              runSpacing: 8,
              alignment: WrapAlignment.spaceBetween,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Container(
                      width: compact ? 32 : 42,
                      height: compact ? 32 : 42,
                      decoration: BoxDecoration(
                        gradient: YqTheme.uuAccentGradient,
                        borderRadius: BorderRadius.circular(compact ? 9 : 12),
                      ),
                      child: Icon(
                        Icons.cloud_sync_rounded,
                        color: Colors.white,
                        size: compact ? 18 : 22,
                      ),
                    ),
                    const SizedBox(width: 10),
                    Flexible(
                      child: ConstrainedBox(
                        constraints: const BoxConstraints(maxWidth: 540),
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            Text(
                              compact ? '同步设备' : '登录后同步设备',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                color: p.textPrimary,
                                fontSize: compact ? 13.5 : 15,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                            if (!compact) ...[
                              const SizedBox(height: 3),
                              Text(
                                '同步设备备注和唤醒信息，快速连接同一账号下已绑定的设备。',
                                style: TextStyle(
                                  color: p.textSecondary,
                                  fontSize: 12.5,
                                  height: 1.4,
                                ),
                              ),
                            ],
                          ],
                        ),
                      ),
                    ),
                  ],
                ),
                FilledButton.icon(
                  key: const Key('devices_login_button'),
                  style: compact
                      ? FilledButton.styleFrom(
                          visualDensity: VisualDensity.compact,
                          padding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 6,
                          ),
                        )
                      : null,
                  onPressed: account.busy ? null : _openAccountAuthDialog,
                  icon: const Icon(Icons.login_rounded, size: 16),
                  label: const Text('登录 / 注册账号'),
                ),
              ],
            ),
            if (account.busy) ...[
              const SizedBox(height: 10),
              const LinearProgressIndicator(
                key: Key('devices_account_busy_indicator'),
                minHeight: 3,
              ),
            ],
            if (account.statusMessage.isNotEmpty) ...[
              const SizedBox(height: 10),
              YqStatusBanner(
                key: const Key('devices_account_status_banner'),
                kind: account.statusKind == YqNetworkStatusKind.none
                    ? YqNetworkStatusKind.info
                    : account.statusKind,
                message: account.statusMessage,
              ),
            ],
          ],
        ),
      );
    }

    return YqSectionCard(
      key: const Key('devices_account_banner'),
      padding: compact
          ? const EdgeInsets.symmetric(horizontal: 12, vertical: 10)
          : const EdgeInsets.all(18),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Wrap(
            spacing: 14,
            runSpacing: 12,
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Container(
                    width: 42,
                    height: 42,
                    decoration: const BoxDecoration(
                      gradient: YqTheme.uuAccentGradient,
                      shape: BoxShape.circle,
                    ),
                    alignment: Alignment.center,
                    child: Text(
                      initial,
                      style: const TextStyle(
                        color: Colors.white,
                        fontSize: 17,
                        fontWeight: FontWeight.w800,
                      ),
                    ),
                  ),
                  const SizedBox(width: 12),
                  Flexible(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Wrap(
                          spacing: 8,
                          runSpacing: 4,
                          crossAxisAlignment: WrapCrossAlignment.center,
                          children: [
                            Text(
                              account.username,
                              style: TextStyle(
                                color: p.textPrimary,
                                fontSize: 15.5,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                            _StatusChip(
                              key: const Key('devices_local_bound_chip'),
                              label: account.thisDeviceBound
                                  ? '本机已绑定'
                                  : '本机未绑定',
                              bg: account.thisDeviceBound ? p.okBg : p.warnBg,
                              border: account.thisDeviceBound
                                  ? p.okBorder
                                  : p.warnBorder,
                              fg: account.thisDeviceBound ? p.okFg : p.warnFg,
                            ),
                          ],
                        ),
                        const SizedBox(height: 4),
                        Text(
                          '账号下共 $totalDevices 台设备（在线 $onlineCount · 离线 $offlineCount）${account.requirePassword ? ' · 本机已启用连接密码二次校验' : ''}',
                          style: TextStyle(
                            color: p.textSecondary,
                            fontSize: 12.5,
                          ),
                        ),
                      ],
                    ),
                  ),
                ],
              ),
              Wrap(
                spacing: 8,
                runSpacing: 8,
                children: [
                  if (!account.thisDeviceBound)
                    FilledButton.icon(
                      key: const Key('devices_bind_local_btn'),
                      onPressed: account.busy ? null : _bindLocalDevice,
                      icon: const Icon(Icons.link_rounded, size: 17),
                      label: const Text('一键绑定本机'),
                    )
                  else
                    OutlinedButton.icon(
                      key: const Key('devices_unbind_local_btn'),
                      onPressed: account.busy ? null : _unbindLocalDevice,
                      icon: const Icon(Icons.link_off_rounded, size: 17),
                      label: const Text('解绑本机'),
                    ),
                  OutlinedButton.icon(
                    key: const Key('devices_logout_btn'),
                    onPressed: account.busy ? null : _logoutAccount,
                    icon: const Icon(Icons.logout_rounded, size: 17),
                    label: const Text('退出登录'),
                  ),
                ],
              ),
            ],
          ),
          if (account.busy) ...[
            const SizedBox(height: 12),
            const LinearProgressIndicator(
              key: Key('devices_account_busy_indicator'),
              minHeight: 3,
            ),
          ],
          if (account.statusMessage.isNotEmpty) ...[
            const SizedBox(height: 12),
            YqStatusBanner(
              key: const Key('devices_account_status_banner'),
              kind: account.statusKind == YqNetworkStatusKind.none
                  ? YqNetworkStatusKind.info
                  : account.statusKind,
              message: account.statusMessage,
            ),
          ],
        ],
      ),
    );
  }

  Widget _buildEmptyState(BuildContext context, YqAccountState account) {
    final p = YqTheme.paletteOf(context);
    if (account.loggedIn) {
      return YqSectionCard(
        padding: const EdgeInsets.symmetric(horizontal: 28, vertical: 38),
        child: Center(
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 460),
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
                  '当前账号下暂无其他设备',
                  style: TextStyle(
                    color: p.textPrimary,
                    fontSize: 17,
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 8),
                Text(
                  '当前账号下暂无其他设备 · 在其他电脑或手机登录同一账号并勾选绑定本机，设备会自动出现在此列表',
                  textAlign: TextAlign.center,
                  style: TextStyle(
                    color: p.textSecondary,
                    fontSize: 13.5,
                    height: 1.5,
                  ),
                ),
                const SizedBox(height: 18),
                Wrap(
                  spacing: 10,
                  runSpacing: 10,
                  alignment: WrapAlignment.center,
                  children: [
                    if (!account.thisDeviceBound)
                      FilledButton.icon(
                        onPressed: account.busy ? null : _bindLocalDevice,
                        icon: const Icon(Icons.link_rounded, size: 18),
                        label: const Text('一键绑定本机'),
                      ),
                    OutlinedButton.icon(
                      key: const Key('empty_devices_go_network_button'),
                      onPressed: widget.onOpenNetworkSettings,
                      icon: const Icon(
                        Icons.settings_ethernet_rounded,
                        size: 18,
                      ),
                      label: const Text('前往设置 › 网络'),
                    ),
                  ],
                ),
              ],
            ),
          ),
        ),
      );
    }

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

enum _DeviceCardMenuAction {
  headlessFiles,
  viewOnly,
  passwordConnect,
  editTags,
  bindMac,
  rename,
  copyId,
  unbind,
}

class _DeviceWallCard extends StatelessWidget {
  const _DeviceWallCard({
    required this.device,
    this.gnbIp = '',
    this.gnbDirect = true,
    this.gnbLatencyMs = 0,
    this.onCopyGnbIp,
    this.isSelf = false,
    this.localDeviceHealth = '',
    required this.isGrid,
    this.compact = false,
    this.requirePassword = false,
    required this.onConnect,
    required this.onEditTags,
    required this.onBindMac,
    required this.onWake,
    required this.onRename,
    required this.onPasswordConnect,
    required this.onPasswordTerminalConnect,
    required this.onPasswordFilesConnect,
    required this.onCopyId,
    required this.onUnbindDevice,
  });

  final YqDeviceItem device;
  final String gnbIp;
  final bool gnbDirect;
  final int gnbLatencyMs;
  final VoidCallback? onCopyGnbIp;
  final bool isSelf;
  final String localDeviceHealth;
  final bool isGrid;
  final bool compact;
  final bool requirePassword;
  final void Function(
    String permission, {
    bool headlessTerminal,
    bool headlessFiles,
  })
  onConnect;
  final VoidCallback onEditTags;
  final VoidCallback onBindMac;
  final VoidCallback onWake;
  final VoidCallback onRename;
  final VoidCallback onPasswordConnect;
  final VoidCallback onPasswordTerminalConnect;
  final VoidCallback onPasswordFilesConnect;
  final VoidCallback onCopyId;
  final VoidCallback onUnbindDevice;

  static String _formatRelativeLastSeen(int unixMs) {
    final nowMs = DateTime.now().millisecondsSinceEpoch;
    final diffMs = (nowMs - unixMs).clamp(0, 1 << 52);
    final diffSec = diffMs ~/ 1000;
    if (diffSec < 60) return '最后在线 刚刚';
    final diffMin = diffSec ~/ 60;
    if (diffMin < 60) return '最后在线 $diffMin 分钟前';
    final diffHour = diffMin ~/ 60;
    if (diffHour < 24) return '最后在线 $diffHour 小时前';
    final diffDay = diffHour ~/ 24;
    return '最后在线 $diffDay 天前';
  }

  Widget _buildMenuRow(
    IconData icon,
    String label,
    Color color, {
    bool bold = false,
  }) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Icon(icon, size: 17, color: color),
        const SizedBox(width: 10),
        Text(
          label,
          style: TextStyle(
            color: color,
            fontSize: 13.5,
            fontWeight: bold ? FontWeight.w700 : FontWeight.w500,
          ),
        ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final hasMac = device.mac.isNotEmpty;
    final osLabel = device.platform.isNotEmpty ? device.platform : '桌面设备';
    final effectiveHealth = device.healthSummary.trim().isNotEmpty
        ? device.healthSummary.trim()
        : (isSelf ? localDeviceHealth.trim() : '');
    final resolvedGnbIp = (gnbIp.isNotEmpty ? gnbIp : device.gnbIp).trim();
    final onlineDotColor = device.online ? YqTheme.emerald : p.borderStrong;

    final moreMenu = PopupMenuButton<_DeviceCardMenuAction>(
      key: Key('device_more_menu_${device.id}'),
      tooltip: '更多操作',
      padding: EdgeInsets.zero,
      constraints: const BoxConstraints(minWidth: 168),
      icon: Container(
        width: 32,
        height: 32,
        decoration: BoxDecoration(
          color: p.cardSubtleBg,
          borderRadius: BorderRadius.circular(9),
          border: Border.all(color: p.border),
        ),
        alignment: Alignment.center,
        child: Icon(Icons.more_horiz_rounded, size: 19, color: p.textSecondary),
      ),
      onSelected: (action) {
        switch (action) {
          case _DeviceCardMenuAction.headlessFiles:
            if ((device.isLan && !device.accountBound) || requirePassword) {
              onPasswordFilesConnect();
            } else {
              onConnect('control', headlessFiles: true);
            }
          case _DeviceCardMenuAction.viewOnly:
            if (device.isLan && !device.accountBound) {
              onPasswordConnect();
            } else {
              onConnect('view');
            }
          case _DeviceCardMenuAction.passwordConnect:
            onPasswordConnect();
          case _DeviceCardMenuAction.editTags:
            onEditTags();
          case _DeviceCardMenuAction.bindMac:
            onBindMac();
          case _DeviceCardMenuAction.rename:
            onRename();
          case _DeviceCardMenuAction.copyId:
            onCopyId();
          case _DeviceCardMenuAction.unbind:
            onUnbindDevice();
        }
      },
      itemBuilder: (context) => [
        if (!isSelf && device.online) ...[
          PopupMenuItem<_DeviceCardMenuAction>(
            key: Key('device_menu_headless_files_${device.id}'),
            value: _DeviceCardMenuAction.headlessFiles,
            child: _buildMenuRow(
              Icons.folder_copy_outlined,
              '后台文件',
              p.textPrimary,
            ),
          ),
          PopupMenuItem<_DeviceCardMenuAction>(
            value: _DeviceCardMenuAction.viewOnly,
            child: _buildMenuRow(
              Icons.visibility_outlined,
              '仅观看',
              p.textPrimary,
            ),
          ),
          PopupMenuItem<_DeviceCardMenuAction>(
            key: Key('device_pw_connect_${device.id}'),
            value: _DeviceCardMenuAction.passwordConnect,
            child: _buildMenuRow(
              Icons.password_rounded,
              '凭密码连接',
              p.textPrimary,
            ),
          ),
        ],
        PopupMenuItem<_DeviceCardMenuAction>(
          key: Key('device_menu_tags_${device.id}'),
          value: _DeviceCardMenuAction.editTags,
          child: _buildMenuRow(Icons.sell_outlined, '编辑标签', p.textPrimary),
        ),
        PopupMenuItem<_DeviceCardMenuAction>(
          key: Key('device_bind_mac_${device.id}'),
          value: _DeviceCardMenuAction.bindMac,
          child: _buildMenuRow(
            Icons.memory_rounded,
            hasMac ? '编辑 MAC' : '绑定 MAC',
            p.textPrimary,
          ),
        ),
        if (device.accountBound)
          PopupMenuItem<_DeviceCardMenuAction>(
            key: Key('device_rename_${device.id}'),
            value: _DeviceCardMenuAction.rename,
            child: _buildMenuRow(Icons.edit_outlined, '修改备注', p.textPrimary),
          ),
        PopupMenuItem<_DeviceCardMenuAction>(
          value: _DeviceCardMenuAction.copyId,
          child: _buildMenuRow(Icons.copy_rounded, '复制设备 ID', p.textPrimary),
        ),
        if (device.accountBound) ...[
          const PopupMenuDivider(),
          PopupMenuItem<_DeviceCardMenuAction>(
            key: Key('device_unbind_${device.id}'),
            value: _DeviceCardMenuAction.unbind,
            child: _buildMenuRow(
              Icons.link_off_rounded,
              isSelf ? '解绑本机' : '从账号移除',
              p.errorFg,
              bold: true,
            ),
          ),
        ],
      ],
    );

    final identityBlock = GestureDetector(
      key: Key('device_card_identity_${device.id}'),
      behavior: HitTestBehavior.opaque,
      onDoubleTap: (!isSelf && device.online)
          ? () {
              final isPureLan = device.isLan && !device.accountBound;
              if (isPureLan) {
                onPasswordConnect();
              } else {
                onConnect('control', headlessTerminal: false);
              }
            }
          : null,
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: isGrid ? MainAxisSize.max : MainAxisSize.min,
        children: [
          Stack(
            clipBehavior: Clip.none,
            children: [
              Container(
                width: 42,
                height: 42,
                decoration: BoxDecoration(
                  gradient: device.online
                      ? LinearGradient(
                          begin: Alignment.topLeft,
                          end: Alignment.bottomRight,
                          colors: isDark
                              ? const [Color(0xFF2B190E), Color(0xFF1F150E)]
                              : const [Color(0xFFFFF3EB), Color(0xFFFDE6D4)],
                        )
                      : null,
                  color: device.online ? null : p.cardSubtleBg,
                  borderRadius: BorderRadius.circular(11),
                  border: Border.all(
                    color: device.online
                        ? p.navActiveBorder.withAlpha(isDark ? 155 : 125)
                        : p.border,
                    width: 1.0,
                  ),
                ),
                child: Icon(
                  _iconForPlatform(device.platform),
                  color: device.online ? p.navActiveFg : p.textMuted,
                  size: 21,
                ),
              ),
              Positioned(
                right: -2,
                bottom: -2,
                child: Container(
                  width: 12.5,
                  height: 12.5,
                  decoration: BoxDecoration(
                    shape: BoxShape.circle,
                    color: onlineDotColor,
                    border: Border.all(color: p.cardBg, width: 2.0),
                    boxShadow: device.online
                        ? [
                            BoxShadow(
                              color: YqTheme.emerald.withAlpha(180),
                              blurRadius: 6,
                              spreadRadius: 0.8,
                            ),
                          ]
                        : null,
                  ),
                ),
              ),
            ],
          ),
          const SizedBox(width: 12),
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
                        fontSize: 14.8,
                        fontWeight: FontWeight.w700,
                        letterSpacing: 0.1,
                      ),
                    ),
                    if (isSelf)
                      _StatusChip(
                        key: Key('device_self_badge_${device.id}'),
                        label: '本机',
                        bg: p.navActiveBg,
                        border: p.navActiveBorder.withAlpha(140),
                        fg: p.navActiveFg,
                      ),
                    if (device.accountBound)
                      _StatusChip(
                        key: Key('device_account_badge_${device.id}'),
                        label: '同账号',
                        bg: p.cardSubtleBg,
                        border: p.border,
                        fg: p.textSecondary,
                      ),
                    if (device.isLan)
                      _StatusChip(
                        key: Key('device_lan_badge_${device.id}'),
                        label: '局域网',
                        bg: p.okBg,
                        border: p.okBorder,
                        fg: p.okFg,
                      ),
                    if (resolvedGnbIp.isNotEmpty && isSelf)
                      Tooltip(
                        message: gnbDirect
                            ? '本机 OpenGNB 虚拟网卡已就绪：$resolvedGnbIp'
                            : '本机 OpenGNB 已分配虚拟地址 $resolvedGnbIp（尚未就绪）',
                        child: _StatusChip(
                          key: Key('device_gnb_self_badge_${device.id}'),
                          label: gnbDirect ? 'GNB 本机' : 'GNB 未就绪',
                          bg: gnbDirect ? p.okBg : p.warnBg,
                          border: gnbDirect ? p.okBorder : p.warnBorder,
                          fg: gnbDirect ? p.okFg : p.warnFg,
                          glowDot: gnbDirect,
                        ),
                      ),
                    if (resolvedGnbIp.isNotEmpty && !isSelf && gnbDirect)
                      Tooltip(
                        message: gnbLatencyMs > 0
                            ? 'OpenGNB 虚拟专网已打通：$resolvedGnbIp（$gnbLatencyMs ms）'
                            : 'OpenGNB 虚拟专网直连：$resolvedGnbIp',
                        child: _StatusChip(
                          key: Key('device_gnb_badge_${device.id}'),
                          label: 'GNB 直连',
                          bg: p.okBg,
                          border: p.okBorder,
                          fg: p.okFg,
                          glowDot: true,
                        ),
                      ),
                    if (resolvedGnbIp.isNotEmpty && !isSelf && !gnbDirect)
                      Tooltip(
                        message: 'OpenGNB 已分配虚拟地址 $resolvedGnbIp，尚未确认打通',
                        child: _StatusChip(
                          key: Key('device_gnb_punching_badge_${device.id}'),
                          label: 'GNB 已分配',
                          bg: p.warnBg,
                          border: p.warnBorder,
                          fg: p.warnFg,
                        ),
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
                  spacing: 6,
                  runSpacing: 4,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    Text(
                      device.isLan &&
                              device.id.startsWith('lan:') &&
                              device.lanIp.isNotEmpty
                          ? device.lanIp
                          : formatGroupedDeviceId(device.id),
                      style: YqTheme.monoStyle(
                        color: p.textSecondary,
                        fontSize: 12.2,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    if (device.isLan &&
                        !device.id.startsWith('lan:') &&
                        device.lanIp.isNotEmpty)
                      Text(
                        device.lanIp,
                        style: YqTheme.monoStyle(
                          color: p.okFg,
                          fontSize: 11.8,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    if (resolvedGnbIp.isNotEmpty)
                      Tooltip(
                        message: isSelf
                            ? '本机 GNB 虚拟地址：$resolvedGnbIp（点击复制）'
                            : (gnbDirect
                                  ? 'OpenGNB 已打通：$resolvedGnbIp（点击复制）'
                                  : 'OpenGNB 虚拟地址：$resolvedGnbIp · 尚未确认打通（点击复制）'),
                        child: InkWell(
                          key: Key('device_gnb_ip_chip_${device.id}'),
                          borderRadius: BorderRadius.circular(999),
                          onTap: onCopyGnbIp,
                          child: Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 7,
                              vertical: 2,
                            ),
                            decoration: BoxDecoration(
                              color: gnbDirect ? p.okBg : p.warnBg,
                              borderRadius: BorderRadius.circular(999),
                              border: Border.all(
                                color: (gnbDirect ? p.okBorder : p.warnBorder)
                                    .withAlpha(180),
                                width: 1.0,
                              ),
                            ),
                            child: Row(
                              mainAxisSize: MainAxisSize.min,
                              children: [
                                if (gnbDirect) ...[
                                  Container(
                                    width: 5,
                                    height: 5,
                                    decoration: BoxDecoration(
                                      shape: BoxShape.circle,
                                      color: p.okBorder,
                                      boxShadow: [
                                        BoxShadow(
                                          color: p.okBorder.withAlpha(160),
                                          blurRadius: 5,
                                        ),
                                      ],
                                    ),
                                  ),
                                  const SizedBox(width: 4),
                                ],
                                Text(
                                  'GNB',
                                  style: TextStyle(
                                    color: (gnbDirect ? p.okFg : p.warnFg)
                                        .withAlpha(200),
                                    fontSize: 9.8,
                                    fontWeight: FontWeight.w800,
                                  ),
                                ),
                                const SizedBox(width: 4),
                                Flexible(
                                  child: Text(
                                    resolvedGnbIp,
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    style: YqTheme.monoStyle(
                                      color: gnbDirect ? p.okFg : p.warnFg,
                                      fontSize: 10.8,
                                      fontWeight: FontWeight.w700,
                                    ),
                                  ),
                                ),
                                if (!isSelf &&
                                    gnbDirect &&
                                    gnbLatencyMs > 0) ...[
                                  const SizedBox(width: 4),
                                  Text(
                                    '${gnbLatencyMs}ms',
                                    style: YqTheme.monoStyle(
                                      color: p.okFg.withAlpha(210),
                                      fontSize: 10,
                                      fontWeight: FontWeight.w600,
                                    ),
                                  ),
                                ],
                              ],
                            ),
                          ),
                        ),
                      ),
                    Text(
                      '· $osLabel ·',
                      style: TextStyle(
                        color: p.textMuted,
                        fontSize: 11.5,
                        fontWeight: FontWeight.w500,
                      ),
                    ),
                    Text(
                      device.online
                          ? 'QUIC · 低延迟就绪'
                          : (device.lastSeenUnixMs > 0
                                ? _formatRelativeLastSeen(device.lastSeenUnixMs)
                                : hasMac
                                ? '离线待唤醒'
                                : '离线'),
                      style: TextStyle(
                        color: device.online ? p.okFg : p.textMuted,
                        fontSize: 11.5,
                        fontWeight: FontWeight.w600,
                        height: 1.7,
                      ),
                    ),
                    if (hasMac)
                      _StatusChip(
                        key: Key('device_mac_badge_${device.id}'),
                        label: 'MAC ${device.mac}',
                        bg: p.cardSubtleBg,
                        border: p.border,
                        fg: p.textSecondary,
                        mono: true,
                      ),
                  ],
                ),
                if (effectiveHealth.isNotEmpty) ...[
                  const SizedBox(height: 5),
                  Container(
                    key: Key('device_health_${device.id}'),
                    padding: const EdgeInsets.symmetric(
                      horizontal: 7,
                      vertical: 2.5,
                    ),
                    decoration: BoxDecoration(
                      color: p.cardSubtleBg,
                      borderRadius: BorderRadius.circular(6),
                      border: Border.all(color: p.border, width: 1.0),
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Icon(
                          Icons.speed_rounded,
                          size: 12.5,
                          color: p.textMuted,
                        ),
                        const SizedBox(width: 4),
                        Flexible(
                          child: Text(
                            effectiveHealth,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: YqTheme.monoStyle(
                              color: p.textSecondary,
                              fontSize: 10.8,
                              fontWeight: FontWeight.w500,
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                ],
                if (device.tags.isNotEmpty) ...[
                  const SizedBox(height: 6),
                  Wrap(
                    key: Key('device_tags_wrap_${device.id}'),
                    spacing: 5,
                    runSpacing: 4,
                    children: device.tags
                        .map(
                          (tag) => YqDeviceTagCapsule(
                            key: Key('device_tag_${device.id}_$tag'),
                            tag: tag,
                          ),
                        )
                        .toList(growable: false),
                  ),
                ],
              ],
            ),
          ),
        ],
      ),
    );

    final outlinedStyle = OutlinedButton.styleFrom(
      visualDensity: VisualDensity.compact,
      padding: EdgeInsets.symmetric(
        horizontal: compact ? 9 : 12,
        vertical: compact ? 7 : 9,
      ),
      textStyle: const TextStyle(
        fontFamily: YqTheme.uiFontFamily,
        fontFamilyFallback: YqTheme.cjkFontFallback,
        fontSize: 12.8,
        fontWeight: FontWeight.w600,
      ),
    );
    final filledStyle = FilledButton.styleFrom(
      visualDensity: VisualDensity.compact,
      padding: EdgeInsets.symmetric(
        horizontal: compact ? 9 : 12,
        vertical: compact ? 7 : 9,
      ),
      textStyle: const TextStyle(
        fontFamily: YqTheme.uiFontFamily,
        fontFamilyFallback: YqTheme.cjkFontFallback,
        fontSize: 12.8,
        fontWeight: FontWeight.w700,
      ),
    );

    Widget? primaryActions;
    if (!isSelf && device.online) {
      final isPureLan = device.isLan && !device.accountBound;
      final desktopBtn = FilledButton.icon(
        key: Key('device_desktop_${device.id}'),
        style: filledStyle,
        onPressed: isPureLan
            ? onPasswordConnect
            : () => onConnect('control', headlessTerminal: false),
        icon: Icon(
          isPureLan ? Icons.password_rounded : Icons.desktop_windows_rounded,
          size: 16,
        ),
        label: Text(
          isPureLan ? '验证码连接' : '远程桌面',
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
        ),
      );
      final terminalBtn = OutlinedButton.icon(
        key: Key('device_terminal_${device.id}'),
        style: outlinedStyle,
        onPressed: isPureLan
            ? onPasswordTerminalConnect
            : () => onConnect('control', headlessTerminal: true),
        icon: const Icon(Icons.terminal_rounded, size: 16),
        label: const Text('轻量终端', maxLines: 1, overflow: TextOverflow.ellipsis),
      );
      primaryActions = isGrid
          ? Row(
              children: [
                Expanded(child: desktopBtn),
                const SizedBox(width: 8),
                Expanded(child: terminalBtn),
              ],
            )
          : Wrap(
              spacing: 8,
              runSpacing: 8,
              children: [desktopBtn, terminalBtn],
            );
    } else if (!isSelf && hasMac) {
      final wolBtn = FilledButton.icon(
        key: Key('device_wol_wake_${device.id}'),
        style: filledStyle,
        onPressed: onWake,
        icon: const Icon(Icons.power_settings_new_rounded, size: 16),
        label: const Text('一键开机 (WOL)'),
      );
      primaryActions = isGrid
          ? SizedBox(width: double.infinity, child: wolBtn)
          : wolBtn;
    } else if (!isSelf) {
      primaryActions = Align(
        alignment: Alignment.centerLeft,
        child: OutlinedButton.icon(
          style: OutlinedButton.styleFrom(
            visualDensity: VisualDensity.compact,
            padding: const EdgeInsets.symmetric(horizontal: 11, vertical: 8),
          ),
          onPressed: onBindMac,
          icon: const Icon(Icons.memory_rounded, size: 15),
          label: const Text('绑定网卡'),
        ),
      );
    }

    return YqHoverCard(
      key: Key('device_card_${device.id}'),
      elevated: true,
      borderRadius: 14,
      padding: EdgeInsets.symmetric(
        horizontal: compact ? 12 : 16,
        vertical: compact ? 12 : 14,
      ),
      child: isGrid
          ? Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Expanded(child: identityBlock),
                    const SizedBox(width: 6),
                    moreMenu,
                  ],
                ),
                if (primaryActions != null) ...[
                  Divider(
                    height: compact ? 14 : 18,
                    color: p.border.withAlpha(185),
                  ),
                  primaryActions,
                ],
              ],
            )
          : Row(
              crossAxisAlignment: CrossAxisAlignment.center,
              children: [
                Expanded(
                  child: Wrap(
                    spacing: 14,
                    runSpacing: 10,
                    alignment: WrapAlignment.spaceBetween,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: [
                      ConstrainedBox(
                        constraints: const BoxConstraints(maxWidth: 480),
                        child: identityBlock,
                      ),
                      ?primaryActions,
                    ],
                  ),
                ),
                const SizedBox(width: 8),
                moreMenu,
              ],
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
    this.mono = false,
    this.glowDot = false,
  });

  final String label;
  final Color bg;
  final Color border;
  final Color fg;
  final bool mono;
  final bool glowDot;

  @override
  Widget build(BuildContext context) {
    final textWidget = Text(
      label,
      maxLines: 1,
      overflow: TextOverflow.ellipsis,
      style: mono
          ? YqTheme.monoStyle(
              color: fg,
              fontSize: 10.5,
              fontWeight: FontWeight.w600,
            )
          : TextStyle(color: fg, fontSize: 10.5, fontWeight: FontWeight.w700),
    );

    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
      decoration: BoxDecoration(
        color: bg,
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: border.withAlpha(180), width: 1.0),
      ),
      child: glowDot
          ? Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Container(
                  width: 5,
                  height: 5,
                  decoration: BoxDecoration(
                    shape: BoxShape.circle,
                    color: border,
                    boxShadow: [
                      BoxShadow(color: border.withAlpha(160), blurRadius: 5),
                    ],
                  ),
                ),
                const SizedBox(width: 4.5),
                Flexible(child: textWidget),
              ],
            )
          : textWidget,
    );
  }
}
