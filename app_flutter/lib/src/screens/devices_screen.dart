import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/device_directory.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import '../widgets/device_overview.dart';
import '../widgets/dialogs.dart';
import '../widgets/motion_primitives.dart';
import '../widgets/status_banner.dart';

class DevicesScreen extends StatefulWidget {
  const DevicesScreen({
    super.key,
    required this.bridge,
    required this.onOpenNetworkSettings,
    this.directory,
    this.selected,
    this.onSelectDevice,
  });

  final YqFfiBridge bridge;
  final VoidCallback onOpenNetworkSettings;
  final DeviceListIndex? directory;
  final YqDeviceItem? selected;
  final ValueChanged<YqDeviceItem?>? onSelectDevice;

  @override
  State<DevicesScreen> createState() => _DevicesScreenState();
}

enum _DeviceFilter { all, online, offline, wol, lan, gnb }

class _DevicesScreenState extends State<DevicesScreen> {
  final TextEditingController _searchController = TextEditingController();
  final FocusNode _searchFocus = FocusNode();
  bool? _gridView;
  bool get _isGridView =>
      _gridView ?? MediaQuery.sizeOf(context).width < YqTheme.desktopBreakpoint;
  DeviceListIndex? _listIndex;
  _DeviceFilter _filter = _DeviceFilter.all;
  String? _selectedTag;
  // Rows can change position as discovery or search updates. Never associate
  // expanded diagnostics with the previous occupant of a list index.
  (String, String, String)? _expanded;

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
    if (event is! KeyDownEvent) return false;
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
      if (widget.selected != null) {
        widget.onSelectDevice?.call(null);
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) _focusSearch();
        });
      } else {
        if (_searchFocus.context == null) return false;
        _focusSearch();
      }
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

  void _focusSearch() {
    final field = _searchFocus.context;
    if (field == null) return;
    _searchFocus.requestFocus();
    Scrollable.ensureVisible(field, alignment: 0.15);
    _searchController.selection = TextSelection(
      baseOffset: 0,
      extentOffset: _searchController.text.length,
    );
  }

  void _clearSearch({bool resetFilters = false}) {
    setState(() {
      _expanded = null;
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

  Future<void> _openDevice(
    DeviceAccess access,
    String permission, {
    RemotePowerAction? powerAction,
    bool headlessTerminal = false,
    bool headlessFiles = false,
    bool alwaysPrompt = false,
    bool preview = false,
  }) async {
    final res = await requestDeviceConnection(
      context,
      widget.bridge,
      access,
      permission: permission,
      powerAction: powerAction,
      alwaysPrompt: alwaysPrompt,
      preview: preview,
      headlessTerminal: headlessTerminal,
      headlessFiles: headlessFiles,
    );
    if (res != null && !res.ok && mounted) _showSnack(res.message);
  }

  Future<void> _confirmUnbindDevice(YqDeviceItem device) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (ctx) {
        final p = YqTheme.paletteOf(ctx);
        final label = device.name.isNotEmpty
            ? device.cardName(isSelf: false)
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
                backgroundColor: YqTheme.dangerFill,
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
    final previous = _listIndex;
    final index =
        widget.directory ??
        (previous != null && previous.matches(state)
            ? previous
            : (_listIndex = DeviceListIndex(state)));
    final resolve = index.directory.access;
    final bridge = widget.bridge;
    final hasWindow = bridge.managingSessionWindow && state.session.isActive;
    // A LAN peer label may be a non-unique display name. Use the dial target.
    final activeDevice = hasWindow
        ? index.directory.lookup(
            bridge.lastConnectTarget.isEmpty
                ? state.session.peerLabel
                : bridge.lastConnectTarget,
          )
        : null;
    VoidCallback? showWindowFor(DeviceAccess access) {
      if (access.isSelf || access.device != activeDevice?.device) return null;
      return () async {
        if (!await bridge.videoTexture.sessionWindowAction('show') && mounted) {
          _showSnack('暂时无法显示远控窗口，请稍后重试');
        }
      };
    }

    final selected = widget.selected;
    if (selected != null && widget.onSelectDevice != null) {
      final access = resolve(selected);
      final showWindow = showWindowFor(access);
      final powerId = bridge.powerSessionId;
      VoidCallback? power(RemotePowerAction action) {
        if (!selected.online ||
            access.isSelf ||
            !access.canDesktop ||
            DeviceAccess.macViewOnly ||
            isMacPlatform(selected.platform)) {
          return null;
        }
        if (!state.session.isActive) {
          return () => _openDevice(access, 'control', powerAction: action);
        }
        if (showWindow == null || powerId.isEmpty) return null;
        return () {
          if (bridge.powerSessionId != powerId) return;
          confirmRemotePower(context, bridge, (
            action: action,
            name: access.displayName,
          ));
        };
      }

      return DeviceOverview(
        key: const Key('device_overview'),
        access: access,
        hasWindow: hasWindow,
        onShowWindow: showWindow,
        onRestart: power(RemotePowerAction.restart),
        onShutdown: power(RemotePowerAction.shutdown),
        onBack: () => widget.onSelectDevice!(null),
        onEnter: () => _openDevice(access, 'control'),
        onPreview: () => _openDevice(access, 'view', preview: true),
        onFiles: () => _openDevice(access, 'control', headlessFiles: true),
        onTerminal: () =>
            _openDevice(access, 'control', headlessTerminal: true),
        onCopyId: () => _copyDeviceId(selected.id),
        onWake: () => _wakeDevice(selected),
        onEditTags: () => _openTagsDialog(selected),
        onRename: () => _openRenameDialog(selected),
      );
    }
    final visibleDevices = index.rows;
    final onlineCount = index.online;
    final offlineCount = visibleDevices.length - onlineCount;
    final wolCount = index.wol;
    final lanCount = index.lan;
    final availableTags = index.availableTags;
    if (_selectedTag != null && !availableTags.contains(_selectedTag)) {
      _selectedTag = null;
    }
    final activeTag = _selectedTag;

    bool gnbAvailable(YqDeviceItem d) =>
        resolve(d).canConnect && resolve(d).gnbReady;

    final showGnbFilter =
        _filter == _DeviceFilter.gnb ||
        (state.gnb.running && state.networkRouteMode != 'standard');
    final gnbCount = index.gnb;

    // Treat a pasted 3-3-3 ID as one term. Its fragments must stay in order
    // even if other fields happen to contain the same groups of digits.
    final query = _searchController.text.trim();
    final terms = query
        .toLowerCase()
        .replaceAllMapped(_groupedId, (m) => '${m[1]}${m[2]}${m[3]}')
        .split(_idSpaces);
    final isFiltered =
        query.isNotEmpty || activeTag != null || _filter != _DeviceFilter.all;
    final filtered = !isFiltered
        ? visibleDevices
        : visibleDevices
              .where((d) {
                if (_filter == _DeviceFilter.online && !d.online) return false;
                if (_filter == _DeviceFilter.offline && d.online) return false;
                if (_filter == _DeviceFilter.wol && d.mac.isEmpty) return false;
                if (_filter == _DeviceFilter.lan && !resolve(d).lan) {
                  return false;
                }
                if (_filter == _DeviceFilter.gnb && !gnbAvailable(d)) {
                  return false;
                }
                if (activeTag != null &&
                    !d.tags.any((t) => t.trim() == activeTag)) {
                  return false;
                }
                if (query.isEmpty) return true;
                return terms.every(index.searchText(d).contains);
              })
              .toList(growable: false);

    final isCompact = MediaQuery.sizeOf(context).width < 600;
    final pagePadding = isCompact ? 12.0 : 36.0;
    const maxWidth = 1040.0;
    Widget filterTab(_DeviceFilter type, String label, int count) {
      final all = type == _DeviceFilter.all;
      final selected = _filter == type && (!all || activeTag == null);
      return Semantics(
        selected: selected,
        child: InkWell(
          key: Key('devices_filter_${type.name}'),
          onTap: () => setState(() {
            _expanded = null;
            _filter = type;
            if (all) _selectedTag = null;
          }),
          child: Container(
            padding: EdgeInsets.symmetric(
              horizontal: isCompact ? 4 : 2,
              vertical: 12,
            ),
            decoration: BoxDecoration(
              border: Border(
                bottom: BorderSide(
                  color: selected ? p.textPrimary : Colors.transparent,
                  width: 2,
                ),
              ),
            ),
            child: Text(
              '$label ($count)',
              style: TextStyle(
                fontSize: isCompact ? 12 : 13,
                fontWeight: selected ? FontWeight.w700 : FontWeight.w500,
                color: selected ? p.textPrimary : p.textSecondary,
              ),
            ),
          ),
        ),
      );
    }

    final header = Padding(
      padding: EdgeInsets.fromLTRB(pagePadding, pagePadding, pagePadding, 0),
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: maxWidth),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              _buildHeader(
                context,
                search: !widget.bridge.isLoading && visibleDevices.isNotEmpty,
              ),
              SizedBox(height: isCompact ? 6 : 10),
              YqWaterfallItem(
                index: 0,
                child: _buildAccountBanner(
                  context,
                  state.account,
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
                  message: '当前由无人值守系统服务托管被控连接，点击一键同步完成账号免密直连授权；服务程序升级请使用新版安装器。',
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
              SizedBox(height: isCompact ? 10 : 12),
              if (widget.bridge.isLoading)
                _buildLoadingState(context)
              else if (visibleDevices.isEmpty)
                _buildEmptyState(context, state.account)
              else ...[
                Container(
                  width: double.infinity,
                  decoration: BoxDecoration(
                    border: Border(bottom: BorderSide(color: p.border)),
                  ),
                  child: Wrap(
                    spacing: isCompact ? 6 : 25,
                    runSpacing: 0,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: [
                      filterTab(_DeviceFilter.all, '全部', visibleDevices.length),
                      filterTab(_DeviceFilter.online, '在线', onlineCount),
                      if (!isCompact ||
                          offlineCount > 0 ||
                          _filter == _DeviceFilter.offline)
                        filterTab(_DeviceFilter.offline, '离线', offlineCount),
                      filterTab(_DeviceFilter.lan, '局域网', lanCount),
                      if (showGnbFilter)
                        filterTab(_DeviceFilter.gnb, 'GNB 可用', gnbCount),
                      if (wolCount > 0 || _filter == _DeviceFilter.wol)
                        filterTab(_DeviceFilter.wol, '支持 WOL', wolCount),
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
                            '标签',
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
                            _expanded = null;
                            _selectedTag = selected ? null : tag;
                          }),
                        );
                      }),
                    ],
                  ),
                ],
                SizedBox(height: isCompact || !_isGridView ? 8 : 16),
                if (!_isGridView && filtered.isNotEmpty)
                  LayoutBuilder(
                    builder: (context, bounds) {
                      if (!_DeviceColumns.fits(context, bounds.maxWidth)) {
                        return const SizedBox.shrink();
                      }
                      return Container(
                        key: const Key('devices_list_header'),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 8,
                          vertical: 11,
                        ),
                        decoration: BoxDecoration(
                          border: Border(bottom: BorderSide(color: p.border)),
                        ),
                        child: DefaultTextStyle(
                          style: Theme.of(context).textTheme.bodySmall!
                              .copyWith(
                                color: p.textSecondary,
                                fontWeight: FontWeight.w500,
                              ),
                          child: const _DeviceColumns(
                            identity: Text('设备'),
                            system: Text('系统'),
                            status: Text('状态'),
                            actions: Text('操作', textAlign: TextAlign.end),
                          ),
                        ),
                      );
                    },
                  ),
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
                  ),
              ],
            ],
          ),
        ),
      ),
    );

    Widget cardAt(int index, double width) {
      final device = filtered[index];
      final self = resolve(device).isSelf;
      final status = resolve(device);
      final row = (state.account.username, device.id, device.effectiveTarget);
      return _DeviceWallCard(
        key: ValueKey(device.id),
        access: status,
        hasWindow: hasWindow,
        onShowWindow: showWindowFor(status),
        onOverview: self || widget.onSelectDevice == null
            ? null
            : () => widget.onSelectDevice!(device),
        onCopyGnbIp: status.gnbIp.isEmpty
            ? null
            : () => _copyGnbIp(status.gnbIp),
        localLanIp: state.localLanIp,
        localDeviceHealth: state.deviceHealth,
        isGrid: _isGridView,
        split: !_isGridView && _DeviceColumns.fits(context, width),
        expanded: _expanded == row,
        toggle: () => setState(() => _expanded = _expanded == row ? null : row),
        compact: isCompact,
        onConnect:
            (
              permission, {
              bool headlessTerminal = false,
              bool headlessFiles = false,
              bool alwaysPrompt = false,
            }) => _openDevice(
              status,
              permission,
              headlessTerminal: headlessTerminal,
              headlessFiles: headlessFiles,
              alwaysPrompt: alwaysPrompt,
            ),
        onEditTags: () => _openTagsDialog(device),
        onBindMac: () => _openWolBindDialog(device),
        onWake: () => _wakeDevice(device),
        onRename: () => _openRenameDialog(device),
        onCopyId: () => _copyDeviceId(device.id),
        onUnbindDevice: self
            ? _unbindLocalDevice
            : () => _confirmUnbindDevice(device),
      );
    }

    return CustomScrollView(
      key: const Key('devices_scroll_view'),
      slivers: [
        SliverToBoxAdapter(child: header),
        if (!widget.bridge.isLoading && filtered.isNotEmpty)
          SliverLayoutBuilder(
            builder: (context, constraints) {
              final inset = math.max(
                pagePadding,
                (constraints.crossAxisExtent - maxWidth) / 2,
              );
              final width = math.max(
                0.0,
                constraints.crossAxisExtent - 2 * inset,
              );
              final gap = !_isGridView
                  ? 0.0
                  : isCompact
                  ? 10.0
                  : 14.0;
              final twoColumns = _isGridView && width >= 720;
              final cardWidth = twoColumns ? (width - gap) / 2 : width;
              // One desktop row or a small group of stacked cards at a
              // time. Let each group size itself for tags and large text.
              final batchSize = !_isGridView
                  ? 1
                  : twoColumns
                  ? 2
                  : 3;
              return SliverPadding(
                padding: EdgeInsets.fromLTRB(inset, 0, inset, pagePadding),
                sliver: SliverList.builder(
                  key: Key(
                    _isGridView ? 'devices_grid_view' : 'devices_list_view',
                  ),
                  itemCount: (filtered.length / batchSize).ceil(),
                  itemBuilder: (context, batch) {
                    final first = batch * batchSize;
                    final end = math.min(first + batchSize, filtered.length);
                    return Padding(
                      padding: EdgeInsets.only(bottom: gap),
                      child: Wrap(
                        spacing: gap,
                        runSpacing: gap,
                        children: [
                          for (var i = first; i < end; i++)
                            SizedBox(
                              width: cardWidth,
                              child: cardAt(i, cardWidth),
                            ),
                        ],
                      ),
                    );
                  },
                ),
              );
            },
          ),
      ],
    );
  }

  Widget _buildHeader(BuildContext context, {required bool search}) {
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
          shape: const RoundedRectangleBorder(),
          minimumSize: const Size.square(36),
          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        ),
        onPressed: () => setState(() {
          _expanded = null;
          _gridView = grid;
        }),
        icon: Icon(
          grid ? Icons.grid_view_outlined : Icons.format_list_bulleted,
          size: 18,
        ),
      );
    }

    return LayoutBuilder(
      builder: (context, bounds) {
        final scaler = MediaQuery.textScalerOf(context);
        final stacked = bounds.maxWidth < scaler.scale(535);
        final compact = bounds.maxWidth < scaler.scale(770);
        final showShortcuts = bounds.maxWidth >= scaler.scale(880);
        final mode = widget.bridge.state.usesGnbRoute
            ? '局域网优先 · 跨网使用 GNB'
            : '仅使用局域网直连';
        final tools = Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            if (compact) ...[
              IconButton(
                tooltip: '目录服务器 · $mode',
                onPressed: widget.onOpenNetworkSettings,
                icon: const Icon(Icons.dns_outlined, size: 18),
              ),
              IconButton(
                key: const Key('devices_wol_button'),
                tooltip: '远程唤醒 (WOL)',
                onPressed: _openWolModal,
                icon: const Icon(Icons.power_settings_new_rounded, size: 18),
              ),
            ] else ...[
              Tooltip(
                message: mode,
                child: OutlinedButton.icon(
                  onPressed: widget.onOpenNetworkSettings,
                  icon: const Icon(Icons.dns_outlined, size: 16),
                  label: const Text('目录服务器'),
                ),
              ),
              const SizedBox(width: 10),
              FilledButton.icon(
                key: const Key('devices_wol_button'),
                onPressed: _openWolModal,
                icon: const Icon(Icons.power_settings_new_rounded, size: 16),
                label: const Text('远程唤醒 (WOL)'),
              ),
            ],
            IconButton(
              tooltip: '刷新',
              onPressed: widget.bridge.refresh,
              icon: const Icon(Icons.refresh_rounded, size: 19),
            ),
          ],
        );
        final views = Container(
          clipBehavior: Clip.antiAlias,
          decoration: BoxDecoration(
            color: p.cardBg,
            borderRadius: BorderRadius.circular(7),
            border: Border.all(color: p.border),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [viewButton(false), viewButton(true)],
          ),
        );
        final field = TextField(
          key: const Key('devices_search_field'),
          controller: _searchController,
          focusNode: _searchFocus,
          textInputAction: TextInputAction.search,
          autocorrect: false,
          style: const TextStyle(fontSize: 14),
          onChanged: (_) => setState(() => _expanded = null),
          decoration: InputDecoration(
            hintText: compact ? '搜索设备' : '搜索设备名称、ID、标签或 IP',
            hintMaxLines: 1,
            isDense: true,
            prefixIconConstraints: const BoxConstraints(
              minWidth: 38,
              minHeight: 38,
            ),
            suffixIconConstraints: const BoxConstraints(minHeight: 38),
            prefixIcon: const Icon(Icons.search_rounded, size: 20),
            suffixIcon: _searchController.text.isNotEmpty
                ? IconButton(
                    key: const Key('devices_clear_search'),
                    tooltip: '清空搜索',
                    onPressed: _clearSearch,
                    icon: const Icon(Icons.close_rounded, size: 18),
                  )
                : !showShortcuts
                ? null
                : Padding(
                    padding: const EdgeInsets.symmetric(horizontal: 12),
                    child: Center(
                      widthFactor: 1,
                      child: Text(
                        mac ? '⌘ F  ·  快连 ⌘ K' : 'Ctrl + F  ·  快连 Ctrl + K',
                        style: TextStyle(fontSize: 12, color: p.textMuted),
                      ),
                    ),
                  ),
          ),
        );
        if (!search || stacked) {
          return Column(
            children: [
              Row(
                children: [
                  Expanded(
                    child: Text(
                      mode,
                      style: TextStyle(color: p.textSecondary, fontSize: 12.5),
                    ),
                  ),
                  tools,
                ],
              ),
              if (search) ...[
                const SizedBox(height: 8),
                Row(
                  children: [
                    Expanded(child: field),
                    const SizedBox(width: 10),
                    views,
                  ],
                ),
              ],
            ],
          );
        }
        return Row(
          children: [
            Expanded(
              child: Align(
                alignment: Alignment.centerLeft,
                child: ConstrainedBox(
                  constraints: const BoxConstraints(maxWidth: 410),
                  child: field,
                ),
              ),
            ),
            const SizedBox(width: 16),
            tools,
            const SizedBox(width: 6),
            views,
          ],
        );
      },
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
    bool compact = false,
  }) {
    final p = YqTheme.paletteOf(context);
    final initial = account.username.trim().isNotEmpty
        ? account.username.trim().characters.first.toUpperCase()
        : 'U';

    if (!account.loggedIn) {
      return Padding(
        key: const Key('devices_account_banner'),
        padding: const EdgeInsets.symmetric(vertical: 3),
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
                      width: 32,
                      height: 32,
                      decoration: BoxDecoration(
                        color: p.navActiveBg,
                        borderRadius: BorderRadius.circular(compact ? 9 : 12),
                      ),
                      child: Icon(
                        Icons.cloud_sync_outlined,
                        color: p.navActiveFg,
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

    return Padding(
      key: const Key('devices_account_banner'),
      padding: const EdgeInsets.symmetric(vertical: 3),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Wrap(
            spacing: compact ? 8 : 14,
            runSpacing: compact ? 4 : 12,
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Container(
                    width: 28,
                    height: 28,
                    decoration: BoxDecoration(
                      color: p.navActiveBg,
                      shape: BoxShape.circle,
                    ),
                    alignment: Alignment.center,
                    child: Text(
                      initial,
                      style: TextStyle(
                        color: p.navActiveFg,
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
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                color: p.textPrimary,
                                fontSize: 14,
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
                        if (account.requirePassword) ...[
                          const SizedBox(height: 4),
                          Text(
                            '本机已启用连接密码二次校验',
                            style: TextStyle(
                              color: p.textSecondary,
                              fontSize: 12.5,
                            ),
                          ),
                        ],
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
                  else if (compact)
                    IconButton(
                      key: const Key('devices_unbind_local_btn'),
                      tooltip: '解绑本机',
                      onPressed: account.busy ? null : _unbindLocalDevice,
                      icon: const Icon(Icons.link_off_rounded, size: 19),
                    )
                  else
                    TextButton.icon(
                      key: const Key('devices_unbind_local_btn'),
                      style: TextButton.styleFrom(
                        foregroundColor: p.textSecondary,
                      ),
                      onPressed: account.busy ? null : _unbindLocalDevice,
                      icon: const Icon(Icons.link_off_rounded, size: 17),
                      label: const Text('解绑本机'),
                    ),
                  if (compact)
                    IconButton(
                      key: const Key('devices_logout_btn'),
                      tooltip: '退出登录',
                      onPressed: account.busy ? null : _logoutAccount,
                      icon: const Icon(Icons.logout_rounded, size: 19),
                    )
                  else
                    TextButton.icon(
                      key: const Key('devices_logout_btn'),
                      style: TextButton.styleFrom(
                        foregroundColor: p.textSecondary,
                      ),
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
  overview,
  headlessFiles,
  viewOnly,
  passwordConnect,
  editTags,
  bindMac,
  rename,
  copyId,
  unbind,
}

class _DeviceColumns extends StatelessWidget {
  const _DeviceColumns({
    required this.identity,
    required this.system,
    required this.status,
    required this.actions,
  });

  final Widget identity, system, status, actions;

  static bool fits(BuildContext context, double width) =>
      width >= 800 && MediaQuery.textScalerOf(context).scale(14) <= 15;

  @override
  Widget build(BuildContext context) => Row(
    children: [
      Expanded(flex: 6, child: identity),
      Expanded(flex: 3, child: system),
      Expanded(flex: 5, child: status),
      SizedBox(width: 316, child: actions),
    ],
  );
}

class _DeviceWallCard extends StatelessWidget {
  const _DeviceWallCard({
    super.key,
    required this.access,
    required this.hasWindow,
    required this.onShowWindow,
    required this.onOverview,
    this.onCopyGnbIp,
    required this.localLanIp,
    this.localDeviceHealth = '',
    required this.isGrid,
    required this.split,
    required this.expanded,
    required this.toggle,
    this.compact = false,
    required this.onConnect,
    required this.onEditTags,
    required this.onBindMac,
    required this.onWake,
    required this.onRename,
    required this.onCopyId,
    required this.onUnbindDevice,
  });

  final DeviceAccess access;
  final bool hasWindow;
  final VoidCallback? onShowWindow;
  final VoidCallback? onOverview;
  final VoidCallback? onCopyGnbIp;
  final String localLanIp;
  final String localDeviceHealth;
  final bool isGrid;
  final bool split;
  final bool expanded;
  final VoidCallback toggle;
  final bool compact;
  final void Function(
    String permission, {
    bool headlessTerminal,
    bool headlessFiles,
    bool alwaysPrompt,
  })
  onConnect;
  final VoidCallback onEditTags;
  final VoidCallback onBindMac;
  final VoidCallback onWake;
  final VoidCallback onRename;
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

    final device = access.device;
    final isSelf = access.isSelf;
    final gnbDirect = access.gnbReady;
    final gnbLatencyMs = access.latencyMs;
    final hasMac = device.mac.isNotEmpty;
    final osLabel = devicePlatformLabel(device.platform);
    final effectiveHealth = device.healthSummary.trim().isNotEmpty
        ? device.healthSummary.trim()
        : (isSelf ? localDeviceHealth.trim() : '');
    final resolvedGnbIp = access.gnbIp;
    // Self is not a discovery result. This address is display-only and must
    // never make the card a LAN target or contribute to the LAN filter.
    final lanIp = isSelf ? localLanIp.trim() : (access.lan ? device.lanIp : '');
    final showLanAsId =
        !isSelf && device.id.startsWith('lan:') && lanIp.isNotEmpty;
    final unverifiedGnb = resolvedGnbIp.isNotEmpty && !gnbDirect;
    final onlineDotColor = device.online ? YqTheme.emerald : p.borderStrong;
    final isPureLan = access.lan && !device.accountBound;
    final canOpen = onShowWindow != null || (access.canDesktop && !hasWindow);
    final openDesktop = onShowWindow ?? () => onConnect('control');

    final moreMenu = PopupMenuButton<_DeviceCardMenuAction>(
      key: Key('device_more_menu_${device.id}'),
      tooltip: '更多操作',
      padding: EdgeInsets.zero,
      constraints: const BoxConstraints(minWidth: 168),
      icon: Icon(Icons.more_horiz_rounded, size: 20, color: p.textPrimary),
      onSelected: (action) {
        switch (action) {
          case _DeviceCardMenuAction.overview:
            onOverview?.call();
          case _DeviceCardMenuAction.headlessFiles:
            onConnect('control', headlessFiles: true);
          case _DeviceCardMenuAction.viewOnly:
            onConnect('view');
          case _DeviceCardMenuAction.passwordConnect:
            onConnect('control', alwaysPrompt: true);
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
        if (onOverview != null)
          PopupMenuItem<_DeviceCardMenuAction>(
            key: Key('device_menu_overview_${device.id}'),
            value: _DeviceCardMenuAction.overview,
            child: _buildMenuRow(
              Icons.desktop_windows_outlined,
              '设备概览',
              p.textPrimary,
            ),
          ),
        if (access.canConnect && !hasWindow)
          PopupMenuItem<_DeviceCardMenuAction>(
            key: Key('device_menu_headless_files_${device.id}'),
            value: _DeviceCardMenuAction.headlessFiles,
            child: _buildMenuRow(
              Icons.folder_copy_outlined,
              '后台文件',
              p.textPrimary,
            ),
          ),
        if (access.canDesktop && !hasWindow) ...[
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

    // Candidate addresses are informational until the session selects a path.
    // Let the address wrap onto its own line at large text scales.
    Widget addressLine({
      Key? key,
      required String label,
      required String address,
      required Color color,
      int probeMs = 0,
    }) {
      return Padding(
        padding: const EdgeInsets.only(top: 5, bottom: 1),
        child: Wrap(
          spacing: 8,
          runSpacing: 3,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: [
            ConstrainedBox(
              constraints: const BoxConstraints(minWidth: 64),
              child: Text(
                label,
                key: key,
                style: TextStyle(
                  color: color,
                  fontSize: 12,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ),
            if (address.isNotEmpty)
              Text(
                address,
                style: YqTheme.monoStyle(
                  color: p.textPrimary,
                  fontSize: 12.2,
                  fontWeight: FontWeight.w600,
                ),
              ),
            if (probeMs > 0)
              Text(
                '${probeMs}ms',
                style: TextStyle(color: p.textSecondary, fontSize: 11),
              ),
          ],
        ),
      );
    }

    final routeLines = <Widget>[
      if (lanIp.isNotEmpty || access.lan)
        addressLine(
          key: isSelf ? null : Key('device_lan_badge_${device.id}'),
          label: access.canConnect ? '局域网已发现' : '局域网',
          address: lanIp,
          color: access.canConnect ? p.navActiveFg : p.textSecondary,
        ),
      if (resolvedGnbIp.isNotEmpty)
        Tooltip(
          key: isSelf
              ? Key('device_gnb_self_badge_${device.id}')
              : unverifiedGnb
              ? Key('device_gnb_punching_badge_${device.id}')
              : null,
          message: access.awaitingGnbVerification
              ? '地址已分配，待验证。点击复制 GNB 虚拟地址 $resolvedGnbIp'
              : '复制 GNB 虚拟地址 $resolvedGnbIp${!isSelf && gnbDirect && gnbLatencyMs > 0 ? ' · 节点探测 $gnbLatencyMs ms' : ''}',
          child: InkWell(
            key: Key('device_gnb_ip_chip_${device.id}'),
            borderRadius: BorderRadius.circular(6),
            onTap: onCopyGnbIp,
            child: addressLine(
              key: !isSelf && gnbDirect
                  ? Key('device_gnb_badge_${device.id}')
                  : null,
              label: access.gnbLabel,
              address: resolvedGnbIp,
              color: unverifiedGnb
                  ? p.warnFg
                  : isSelf
                  ? p.textSecondary
                  : p.okFg,
              probeMs: !isSelf && gnbDirect ? gnbLatencyMs : 0,
            ),
          ),
        ),
    ];
    final hasDetails =
        effectiveHealth.isNotEmpty || device.tags.isNotEmpty || hasMac;
    final detailLines = <Widget>[
      if (isGrid || expanded) ...[
        if (hasMac)
          _StatusChip(
            key: Key('device_mac_badge_${device.id}'),
            label: 'MAC ${device.mac}',
            bg: p.cardSubtleBg,
            border: p.border,
            fg: p.textSecondary,
            mono: true,
          ),
        if (effectiveHealth.isNotEmpty)
          Tooltip(
            key: Key('device_health_${device.id}'),
            message: effectiveHealth,
            child: Padding(
              padding: const EdgeInsets.only(top: 5),
              child: Text(
                effectiveHealth,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(color: p.textMuted, fontSize: 11.5),
              ),
            ),
          ),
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
    ];

    final status = isSelf
        ? _StatusChip(
            key: Key('device_self_badge_${device.id}'),
            label: '本机',
            bg: p.navActiveBg,
            border: p.navActiveBorder.withAlpha(140),
            fg: p.navActiveFg,
          )
        : Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(Icons.circle, size: 7, color: onlineDotColor),
              const SizedBox(width: 6),
              Flexible(
                child: Text(
                  device.online
                      ? '在线'
                      : device.lastSeenUnixMs > 0
                      ? _formatRelativeLastSeen(device.lastSeenUnixMs)
                      : hasMac
                      ? '离线待唤醒'
                      : '离线',
                  key: Key('device_presence_${device.id}'),
                  style: TextStyle(color: p.textSecondary, fontSize: 12.5),
                ),
              ),
            ],
          );

    final identity = GestureDetector(
      key: Key('device_card_identity_${device.id}'),
      behavior: HitTestBehavior.opaque,
      onTap: compact
          ? (canOpen ? openDesktop : null)
          : (access.canDesktop || onShowWindow != null ? onOverview : null),
      onDoubleTap: canOpen && !compact ? openDesktop : null,
      child: Row(
        crossAxisAlignment: split
            ? CrossAxisAlignment.center
            : CrossAxisAlignment.start,
        children: [
          Container(
            width: split ? 34 : 38,
            height: split ? 34 : 38,
            decoration: BoxDecoration(
              color: p.cardSubtleBg,
              borderRadius: BorderRadius.circular(8),
            ),
            child: Icon(
              devicePlatformIcon(device.platform),
              color: p.navActiveFg,
              size: 20,
            ),
          ),
          const SizedBox(width: 10),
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
                      access.displayName,
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        color: p.textPrimary,
                        fontSize: split ? 14 : 15,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    if (!split) status,
                  ],
                ),
                const SizedBox(height: 4),
                DefaultTextStyle.merge(
                  style: TextStyle(color: p.textSecondary, fontSize: 12),
                  child: Wrap(
                    spacing: 8,
                    runSpacing: 4,
                    crossAxisAlignment: WrapCrossAlignment.center,
                    children: [
                      if (!showLanAsId)
                        Text(
                          formatGroupedDeviceId(device.id),
                          style: YqTheme.monoStyle(
                            color: p.textSecondary,
                            fontSize: 12,
                            fontWeight: FontWeight.w400,
                          ),
                        ),
                      if (!split) Text(osLabel),
                      if (device.accountBound && !isSelf)
                        Text(
                          '同账号',
                          key: Key('device_account_badge_${device.id}'),
                        ),
                    ],
                  ),
                ),
                if (!split) ...routeLines,
                if (device.online &&
                    !isSelf &&
                    access.desktopUnavailable != null)
                  Padding(
                    padding: const EdgeInsets.only(top: 5),
                    child: Text(
                      access.desktopUnavailable!,
                      style: TextStyle(
                        color: access.canConnect ? p.textSecondary : p.warnFg,
                        fontSize: 12,
                      ),
                    ),
                  ),
                if (isGrid) ...detailLines,
              ],
            ),
          ),
        ],
      ),
    );

    final identityBlock = canOpen && !compact
        ? MouseRegion(
            cursor: SystemMouseCursors.click,
            child: Tooltip(
              message: onShowWindow != null
                  ? '双击显示远控窗口'
                  : isPureLan
                  ? '双击输入验证码连接'
                  : '双击打开远程桌面',
              waitDuration: const Duration(milliseconds: 550),
              child: identity,
            ),
          )
        : identity;

    final outlinedStyle = OutlinedButton.styleFrom(
      visualDensity: VisualDensity.compact,
      minimumSize: Size(0, compact ? 48 : 40),
      padding: EdgeInsets.symmetric(
        horizontal: compact || split ? 9 : 12,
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
      backgroundColor: split ? p.cardBg : null,
      foregroundColor: split ? p.textPrimary : null,
      side: split ? BorderSide(color: p.border) : null,
      visualDensity: VisualDensity.compact,
      minimumSize: Size(0, compact ? 48 : 40),
      padding: EdgeInsets.symmetric(
        horizontal: compact || split ? 9 : 12,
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
    if (!isSelf && (device.online || onShowWindow != null)) {
      // For a platform without desktop support, present the operations that
      // still work. Authorization and target validation use the same path.
      final filesOnly =
          !access.canDesktop && access.canConnect && onShowWindow == null;
      final primaryBtn = filesOnly
          ? FilledButton.icon(
              key: Key('device_files_${device.id}'),
              style: filledStyle,
              onPressed: hasWindow
                  ? null
                  : () => onConnect('control', headlessFiles: true),
              icon: const Icon(Icons.folder_open_rounded, size: 16),
              label: const Text(
                '文件传输',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            )
          : FilledButton.icon(
              key: Key('device_desktop_${device.id}'),
              style: filledStyle,
              onPressed: canOpen ? openDesktop : null,
              icon: Icon(
                isPureLan && onShowWindow == null
                    ? Icons.password_rounded
                    : split
                    ? Icons.north_east_rounded
                    : Icons.desktop_windows_outlined,
                size: 16,
              ),
              label: Text(
                onShowWindow != null
                    ? '显示远控窗口'
                    : isPureLan
                    ? '验证码连接'
                    : DeviceAccess.macViewOnly
                    ? '观看桌面'
                    : access.needsMacHandshake
                    ? '尝试远程桌面'
                    : '远程桌面',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            );
      final terminalBtn = OutlinedButton.icon(
        key: Key('device_terminal_${device.id}'),
        style: outlinedStyle,
        onPressed: access.canConnect && !hasWindow
            ? () => onConnect('control', headlessTerminal: true)
            : null,
        icon: const Icon(Icons.terminal_rounded, size: 16),
        label: const Text('轻量终端', maxLines: 1, overflow: TextOverflow.ellipsis),
      );
      primaryActions = isGrid || compact || split
          ? Row(
              children: [
                Expanded(child: primaryBtn),
                const SizedBox(width: 8),
                Expanded(child: terminalBtn),
              ],
            )
          : Wrap(
              spacing: 8,
              runSpacing: 8,
              children: [primaryBtn, terminalBtn],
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
        alignment: split ? Alignment.centerRight : Alignment.centerLeft,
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

    final showToggle = !isGrid && hasDetails;
    final toggleButton = showToggle
        ? IconButton(
            key: Key('device_details_${device.id}'),
            visualDensity: VisualDensity.compact,
            tooltip: expanded ? '收起设备详情' : '查看设备详情',
            onPressed: toggle,
            icon: Icon(
              expanded ? Icons.expand_less_rounded : Icons.expand_more_rounded,
              color: p.textSecondary,
              size: 20,
            ),
          )
        : null;
    final tools = compact && showToggle
        ? Column(
            mainAxisSize: MainAxisSize.min,
            children: [moreMenu, ?toggleButton],
          )
        : Row(
            mainAxisSize: MainAxisSize.min,
            children: [?toggleButton, moreMenu],
          );

    final content = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        if (split)
          _DeviceColumns(
            identity: Padding(
              padding: const EdgeInsets.only(right: 12),
              child: identityBlock,
            ),
            system: Text(
              osLabel,
              style: TextStyle(color: p.textSecondary, fontSize: 13.5),
            ),
            status: Padding(
              padding: const EdgeInsets.only(right: 10),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [status, ...routeLines],
              ),
            ),
            actions: Row(
              children: [
                Expanded(
                  child: Align(
                    alignment: Alignment.centerRight,
                    child: primaryActions,
                  ),
                ),
                tools,
              ],
            ),
          )
        else
          Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Expanded(child: identityBlock),
              const SizedBox(width: 6),
              tools,
            ],
          ),
        if (!isGrid && expanded && hasDetails)
          Padding(
            key: Key('device_details_panel_${device.id}'),
            padding: EdgeInsets.only(left: compact ? 0 : 54, top: 6, bottom: 4),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: detailLines,
            ),
          ),
        if (!split && primaryActions != null) ...[
          SizedBox(height: isGrid ? 12 : 6),
          primaryActions,
        ],
      ],
    );
    if (isGrid) {
      return YqHoverCard(
        key: Key('device_card_${device.id}'),
        backgroundColor: p.cardBg,
        borderRadius: 11,
        padding: EdgeInsets.all(compact ? 12 : 16),
        child: content,
      );
    }
    return Container(
      key: Key('device_card_${device.id}'),
      decoration: BoxDecoration(
        border: Border(bottom: BorderSide(color: p.border)),
      ),
      padding: EdgeInsets.symmetric(
        horizontal: split ? 8 : 4,
        vertical: split ? 11 : 13,
      ),
      child: content,
    );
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
  });

  final String label;
  final Color bg;
  final Color border;
  final Color fg;
  final bool mono;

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
        borderRadius: BorderRadius.circular(5),
        border: Border.all(color: border.withAlpha(180), width: 1.0),
      ),
      child: textWidget,
    );
  }
}
