import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/device_directory.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import '../widgets/device_overview.dart';
import '../widgets/dialogs.dart';
import '../widgets/transfer_progress_window.dart';
import 'access_setup_screen.dart';
import 'assist_screen.dart';
import 'controlled_session_screen.dart';
import 'devices_screen.dart';
import 'gnb_screen.dart';
import 'settings_screen.dart';

enum YqNavTab {
  assist('远程协助', Icons.cast_connected_outlined),
  gnb('GNB 内网', Icons.hub_outlined),
  devices('我的设备', Icons.devices_outlined),
  settings('设置', Icons.settings_outlined);

  const YqNavTab(this.label, this.icon);
  final String label;
  final IconData icon;
}

// Keep only identity across the HomeShell -> StreamScreen -> HomeShell swap.
// Always resolve the current row and permissions from the latest directory.
typedef _DeviceIdentity = (String, String, bool, String, String);

class HomeDeviceSelection {
  _DeviceIdentity? _value;
  bool get hasSelection => _value != null;
}

class HomeShell extends StatefulWidget {
  const HomeShell({
    super.key,
    required this.bridge,
    required this.themeMode,
    required this.onThemeModeChanged,
    required this.deviceSelection,
    this.initialRepair,
  });

  final YqFfiBridge bridge;
  final ThemeMode themeMode;
  final ValueChanged<ThemeMode> onThemeModeChanged;
  final HomeDeviceSelection deviceSelection;
  final YqRepairDestination? initialRepair;

  @override
  State<HomeShell> createState() => _HomeShellState();
}

class _HomeShellState extends State<HomeShell> {
  YqNavTab _currentTab = YqNavTab.assist;
  final _settingsKey = GlobalKey<SettingsScreenState>();
  YqSettingsSection _settingsSection = YqSettingsSection.general;
  bool _quickConnectOpen = false;
  DeviceListIndex? _directory;
  bool _initialPageChosen = false;
  int? _collapsedSession;
  _DeviceIdentity? get _selection => widget.deviceSelection._value;
  set _selection(_DeviceIdentity? value) =>
      widget.deviceSelection._value = value;

  _DeviceIdentity _identity(YqDeviceItem d) {
    final state = widget.bridge.state;
    return (
      state.serverUrl,
      state.account.username,
      state.account.loggedIn,
      d.id,
      d.effectiveTarget,
    );
  }

  void _selectDevice(YqDeviceItem? device) {
    _selectTab(YqNavTab.devices, device: device);
  }

  @override
  void initState() {
    super.initState();
    final state = widget.bridge.state;
    final repair = widget.initialRepair;
    _currentTab = switch (repair) {
      YqRepairDestination.devices => YqNavTab.devices,
      YqRepairDestination.nearby => YqNavTab.assist,
      YqRepairDestination.gnb || YqRepairDestination.refresh => YqNavTab.gnb,
      YqRepairDestination.configure ||
      YqRepairDestination.route => YqNavTab.settings,
      null =>
        state.gnb.supported && state.networkRouteMode == 'gnb_first'
            ? YqNavTab.gnb
            : YqNavTab.assist,
    };
    if (repair != null) {
      _selection = null;
    } else if (_selection != null) {
      _initialPageChosen = true;
      _currentTab = YqNavTab.devices;
    }
    if (_currentTab == YqNavTab.settings) {
      _settingsSection = YqSettingsSection.network;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) {
          _settingsKey.currentState?.showGnbSection(
            route: repair == YqRepairDestination.route,
          );
        }
      });
    }
    if (repair == YqRepairDestination.refresh) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted || _currentTab != YqNavTab.gnb) return;
        final state = widget.bridge.state;
        if (state.session.isActive || state.gnb.busy || !state.usesGnbRoute) {
          return;
        }
        final result = widget.bridge.refreshGnb();
        if (!result.ok && mounted) {
          ScaffoldMessenger.of(context)
              .showSnackBar(const SnackBar(content: Text('刷新失败，请检查组网状态后重试')));
        }
      });
    }
    HardwareKeyboard.instance.addHandler(_handleGlobalKeyEvent);
  }

  @override
  void dispose() {
    HardwareKeyboard.instance.removeHandler(_handleGlobalKeyEvent);
    super.dispose();
  }

  bool _handleGlobalKeyEvent(KeyEvent event) {
    if (!mounted || _quickConnectOpen) return false;
    if (event is! KeyDownEvent) return false;
    _initialPageChosen = true;
    if (event.logicalKey != LogicalKeyboardKey.keyK) return false;
    final primaryModifier =
        HardwareKeyboard.instance.isControlPressed ||
        HardwareKeyboard.instance.isMetaPressed;
    if (!primaryModifier || HardwareKeyboard.instance.isAltPressed) {
      return false;
    }
    final state = widget.bridge.state;
    if (state.needsAccessSetup ||
        state.session.isActive ||
        state.prompt != null ||
        state.session.pinAlert != null) {
      return false;
    }
    final route = ModalRoute.of(context);
    if (route != null && !route.isCurrent) return false;

    _openQuickConnectPalette();
    return true;
  }

  Future<void> _openQuickConnectPalette() async {
    if (!mounted || _quickConnectOpen) return;
    _quickConnectOpen = true;
    try {
      final res = await showDialog<YqCommandResult>(
        context: context,
        builder: (_) => YqQuickConnectDialog(
          bridge: widget.bridge,
          beforeConnect: _currentTab == YqNavTab.settings
              ? _confirmLeaveSettings
              : null,
        ),
      );
      if (res != null && mounted && !res.ok && res.message.isNotEmpty) {
        ScaffoldMessenger.of(context)
          ..hideCurrentSnackBar()
          ..showSnackBar(SnackBar(content: Text(res.message)));
      }
    } finally {
      _quickConnectOpen = false;
    }
  }

  void _openNetworkSettings() {
    setState(() {
      _currentTab = YqNavTab.settings;
      _settingsSection = YqSettingsSection.network;
    });
  }

  void _openGnbSettings(bool route) {
    _openNetworkSettings();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) _settingsKey.currentState?.showGnbSection(route: route);
    });
  }

  Future<bool> _confirmLeaveSettings() async {
    if (_settingsKey.currentState?.hasUnsavedChanges != true) return true;
    final discard = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('放弃未保存的更改？'),
        content: const Text('离开设置后，尚未保存的内容将会丢失。'),
        actions: [
          TextButton(
            key: const Key('settings_keep_editing'),
            autofocus: true,
            onPressed: () => Navigator.of(context).pop(false),
            child: const Text('继续编辑'),
          ),
          FilledButton(
            key: const Key('settings_discard_changes'),
            onPressed: () => Navigator.of(context).pop(true),
            child: const Text('放弃更改'),
          ),
        ],
      ),
    );
    return discard == true;
  }

  Future<void> _selectTab(YqNavTab tab, {YqDeviceItem? device}) async {
    _initialPageChosen = true;
    // Capture the account and endpoint before a settings dialog can outlive them.
    final selection = device == null ? null : _identity(device);
    final switching = tab != _currentTab;
    if (switching && _currentTab == YqNavTab.settings) {
      if (!await _confirmLeaveSettings() || !mounted) return;
    }
    setState(() {
      _currentTab = tab;
      _selection = selection;
    });
    if ((tab == YqNavTab.devices && switching) || tab == YqNavTab.gnb) {
      widget.bridge.refresh();
    }
  }

  ThemeMode _nextThemeMode(ThemeMode current) {
    return switch (current) {
      ThemeMode.system => ThemeMode.light,
      ThemeMode.light => ThemeMode.dark,
      ThemeMode.dark => ThemeMode.system,
    };
  }

  void _cycleThemeMode() {
    widget.onThemeModeChanged(_nextThemeMode(widget.themeMode));
  }

  Future<void> _handleAccountAction() async {
    if (widget.bridge.state.account.loggedIn) {
      _selectTab(YqNavTab.devices);
      return;
    }
    await showDialog<YqCommandResult>(
      context: context,
      builder: (_) => YqAccountAuthDialog(bridge: widget.bridge),
    );
  }

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: widget.bridge,
      builder: (context, _) {
        final state = widget.bridge.state;
        final session = state.controlledSession;
        if (!state.beingControlled) _collapsedSession = null;
        final expanded =
            state.beingControlled &&
            session != null &&
            _collapsedSession != session.startedAtMs;
        return Stack(
          fit: StackFit.expand,
          children: [
            Offstage(
              offstage: expanded,
              child: ExcludeFocus(
                excluding: expanded,
                child: TickerMode(
                  enabled: !expanded,
                  child: _buildContent(context),
                ),
              ),
            ),
            if (expanded)
              ControlledSessionScreen(
                session: session,
                onCollapse: () =>
                    setState(() => _collapsedSession = session.startedAtMs),
                onDisconnect: () => _disconnectIncoming(session.startedAtMs),
              ),
            if (state.beingControlled)
              TransferProgressWindow(bridge: widget.bridge, controlled: true),
          ],
        );
      },
    );
  }

  void _disconnectIncoming(int? startedAtMs) {
    final current = widget.bridge.state;
    if (!current.beingControlled ||
        current.controlledSession?.startedAtMs != startedAtMs) {
      return;
    }
    final result = widget.bridge.disconnectControlled();
    if (!result.ok && mounted) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text(result.message.isEmpty ? '断开远程协助失败' : result.message),
        ),
      );
    }
  }

  Widget _buildContent(BuildContext context) {
    final state = widget.bridge.state;
    if (state.needsAccessSetup && !state.service.running) {
      return AccessSetupScreen(bridge: widget.bridge);
    }
    final p = YqTheme.paletteOf(context);
    final isDesktop =
        MediaQuery.sizeOf(context).width >= YqTheme.desktopBreakpoint;
    final online = widget.bridge.isNative && state.footerOnline;
    final status = widget.bridge.isNative ? state.footerStatus : '离线演示模式';

    if (!isDesktop && _currentTab != YqNavTab.devices) {
      _directory = null;
    } else if (_directory?.matches(state) != true) {
      _directory = DeviceListIndex(state);
    }
    final directory = _directory;
    // The first account directory can arrive after the initial frame. Stop
    // waiting as soon as the user starts working on the current page.
    if (!_initialPageChosen) {
      if (!isDesktop ||
          widget.initialRepair != null ||
          !state.account.loggedIn) {
        _initialPageChosen = true;
      } else {
        final first = directory!.desktopRows
            .where((d) => d.accountBound)
            .firstOrNull;
        if (first != null) {
          _initialPageChosen = true;
          _currentTab = YqNavTab.devices;
          _selection = _identity(first);
        }
      }
    }
    final selected = _currentTab != YqNavTab.devices || _selection == null
        ? null
        : directory?.rows
              .where(
                (d) =>
                    _identity(d) == _selection &&
                    !directory.directory.isSelf(d),
              )
              .firstOrNull;
    if (selected == null) _selection = null;

    final body = switch (_currentTab) {
      YqNavTab.assist => AssistScreen(bridge: widget.bridge),
      YqNavTab.gnb => GnbScreen(
        bridge: widget.bridge,
        onSettings: _openGnbSettings,
        onDevices: () => _selectTab(YqNavTab.devices),
      ),
      YqNavTab.devices => DevicesScreen(
        bridge: widget.bridge,
        onOpenNetworkSettings: _openNetworkSettings,
        directory: directory,
        selected: selected,
        onSelectDevice: _selectDevice,
      ),
      YqNavTab.settings => SettingsScreen(
        key: _settingsKey,
        bridge: widget.bridge,
        themeMode: widget.themeMode,
        onThemeModeChanged: widget.onThemeModeChanged,
        section: _settingsSection,
        onSectionChanged: (s) => setState(() => _settingsSection = s),
      ),
    };

    final incoming = state.controlledSession;
    final controlledCard = state.beingControlled && incoming != null
        ? ControlledSessionCard(
            session: incoming,
            onExpand: () => setState(() => _collapsedSession = null),
          )
        : null;

    final workspace = Column(
      children: [
        if (state.beingControlled && incoming == null)
          _BeingControlledStrip(
            onDisconnectAll: () => _disconnectIncoming(null),
          )
        else if (!isDesktop && controlledCard != null)
          controlledCard
        else
          const SizedBox.shrink(),
        if (isDesktop)
          _DesktopPrecisionTopBar(
            key: const Key('desktop_precision_top_bar'),
            currentTab: _currentTab,
            gnbRunning: state.gnb.running,
            gnbVirtualIp: state.gnb.virtualIp,
            onOpenGnb: () => _selectTab(YqNavTab.gnb),
            onOpenQuickConnect: _openQuickConnectPalette,
            themeMode: widget.themeMode,
            onToggleTheme: _cycleThemeMode,
            onRefresh:
                _currentTab == YqNavTab.settings ||
                    (_currentTab == YqNavTab.devices && selected == null)
                ? null
                : widget.bridge.refresh,
          ),
        Expanded(child: body),
      ],
    );

    if (isDesktop) {
      return Scaffold(
        backgroundColor: p.canvasBg,
        body: Listener(
          onPointerDown: (_) => _initialPageChosen = true,
          onPointerSignal: (_) => _initialPageChosen = true,
          child: Row(
            children: [
              _DesktopSidebar(
                key: const Key('desktop_sidebar'),
                controlledCard: controlledCard,
                currentTab: _currentTab,
                directory: directory,
                selected: selected,
                onSelectDevice: _selectDevice,
                account: state.account,
                footerOnline: online,
                footerStatus: status,
                onSelectTab: _selectTab,
                onAccountTap: _handleAccountAction,
              ),
              Expanded(child: workspace),
            ],
          ),
        ),
      );
    }

    return Scaffold(
      backgroundColor: p.canvasBg,
      appBar: AppBar(
        titleSpacing: 12,
        bottom: PreferredSize(
          preferredSize: const Size.fromHeight(1),
          child: Divider(height: 1, thickness: 1, color: p.border),
        ),
        title: Row(
          children: [
            const YqBrandMark(key: Key('mobile_brand_mark'), size: 28),
            const SizedBox(width: 8),
            Flexible(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    'YQdesk',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontFamily: YqTheme.uiFontFamily,
                      fontFamilyFallback: YqTheme.cjkFontFallback,
                      color: p.textPrimary,
                      fontSize: 16,
                      fontWeight: FontWeight.w800,
                    ),
                  ),
                  Text(
                    status.isEmpty ? (online ? '服务在线' : '未连接') : status,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      fontFamily: YqTheme.uiFontFamily,
                      fontFamilyFallback: YqTheme.cjkFontFallback,
                      color: online ? p.okFg : p.textSecondary,
                      fontSize: 11,
                    ),
                  ),
                ],
              ),
            ),
          ],
        ),
        actions: [
          if (_currentTab != YqNavTab.devices)
            IconButton(
              key: const Key('global_quick_connect_btn'),
              tooltip: '搜索并连接设备',
              onPressed: _openQuickConnectPalette,
              icon: const Icon(Icons.search_rounded, size: 22),
            ),
          Padding(
            padding: const EdgeInsets.only(right: 4),
            child: _MobileThemeToggleButton(
              key: const Key('mobile_theme_toggle'),
              themeMode: widget.themeMode,
              onTap: _cycleThemeMode,
            ),
          ),
          Padding(
            padding: const EdgeInsets.only(right: 4),
            child: _MobileAccountActionButton(
              key: const Key('account_mobile_action'),
              account: state.account,
              onTap: _handleAccountAction,
            ),
          ),
          const SizedBox(width: 6),
        ],
      ),
      body: workspace,
      bottomNavigationBar: DecoratedBox(
        decoration: BoxDecoration(
          border: Border(top: BorderSide(color: p.border, width: 1)),
        ),
        child: NavigationBar(
          key: const Key('mobile_navigation_bar'),
          selectedIndex: _currentTab.index,
          onDestinationSelected: (idx) => _selectTab(YqNavTab.values[idx]),
          destinations: YqNavTab.values
              .map(
                (tab) => NavigationDestination(
                  icon: Icon(tab.icon),
                  label: tab == YqNavTab.gnb ? '内网' : tab.label,
                ),
              )
              .toList(growable: false),
        ),
      ),
    );
  }
}

class _DesktopSidebar extends StatelessWidget {
  const _DesktopSidebar({
    super.key,
    this.controlledCard,
    required this.currentTab,
    required this.directory,
    required this.selected,
    required this.onSelectDevice,
    required this.account,
    required this.footerOnline,
    required this.footerStatus,
    required this.onSelectTab,
    required this.onAccountTap,
  });

  final Widget? controlledCard;
  final YqNavTab currentTab;
  final DeviceListIndex? directory;
  final YqDeviceItem? selected;
  final ValueChanged<YqDeviceItem?> onSelectDevice;
  final YqAccountState account;
  final bool footerOnline;
  final String footerStatus;
  final ValueChanged<YqNavTab> onSelectTab;
  final VoidCallback onAccountTap;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final index = directory;
    Widget item(YqNavTab tab) {
      final active = currentTab == tab;
      return Semantics(
        selected: active,
        button: true,
        child: Material(
          color: active ? p.navActiveBg : Colors.transparent,
          borderRadius: BorderRadius.circular(9),
          child: InkWell(
            key: Key('nav_item_${tab.name}'),
            borderRadius: BorderRadius.circular(9),
            onTap: () => onSelectTab(tab),
            child: SizedBox(
              height: 40,
              child: Row(
                children: [
                  const SizedBox(width: 12),
                  Icon(
                    tab.icon,
                    size: 18,
                    color: active ? p.navActiveFg : p.textSecondary,
                  ),
                  const SizedBox(width: 12),
                  Expanded(
                    child: Text(
                      tab.label,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        color: p.textPrimary,
                        fontSize: 14,
                        fontWeight: active ? FontWeight.w600 : FontWeight.w400,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      );
    }

    return Container(
      width: (MediaQuery.sizeOf(context).width * .18).clamp(220.0, 252.0),
      decoration: BoxDecoration(
        color: p.sidebarBg,
        border: Border(right: BorderSide(color: p.border)),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 12),
      child: LayoutBuilder(
        builder: (context, constraints) => SingleChildScrollView(
          primary: false,
          child: SizedBox(
            height: math.max(
              controlledCard == null ? 472 : 578,
              constraints.maxHeight,
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                const SizedBox(
                  height: 60,
                  child: Padding(
                    padding: EdgeInsets.only(left: 10),
                    child: Align(
                      alignment: Alignment.centerLeft,
                      child: YqBrandLogo(
                        key: Key('sidebar_brand_mark'),
                        height: 23,
                      ),
                    ),
                  ),
                ),
                ?controlledCard,
                const SizedBox(height: 10),
                item(YqNavTab.devices),
                item(YqNavTab.assist),
                item(YqNavTab.gnb),
                const Divider(height: 26),
                Expanded(
                  child: index != null && index.rows.isNotEmpty
                      ? _OnlineDevices(
                          key: ValueKey((account.loggedIn, account.username)),
                          index: index,
                          selected: selected,
                          onSelect: onSelectDevice,
                        )
                      : const SizedBox.shrink(),
                ),
                Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 12,
                    vertical: 7,
                  ),
                  child: _ServiceStatus(
                    online: footerOnline,
                    label: footerStatus.isNotEmpty
                        ? footerStatus
                        : (footerOnline ? '服务运行正常' : '离线模式'),
                  ),
                ),
                item(YqNavTab.settings),
                const Divider(height: 15),
                _AccountSidebarCard(
                  key: const Key('account_sidebar_card'),
                  account: account,
                  onTap: onAccountTap,
                ),
                const SizedBox(height: 10),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

class _OnlineDevices extends StatefulWidget {
  const _OnlineDevices({
    super.key,
    required this.index,
    required this.selected,
    required this.onSelect,
  });

  final DeviceListIndex index;
  final YqDeviceItem? selected;
  final ValueChanged<YqDeviceItem?> onSelect;

  @override
  State<_OnlineDevices> createState() => _OnlineDevicesState();
}

class _OnlineDevicesState extends State<_OnlineDevices> {
  final _query = TextEditingController();

  @override
  void dispose() {
    _query.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Column(
      children: [
        TextField(
          key: const Key('sidebar_device_search'),
          controller: _query,
          style: TextStyle(fontSize: 13, color: p.textPrimary),
          decoration: InputDecoration(
            isDense: true,
            hintText: '搜索在线设备',
            contentPadding: const EdgeInsets.symmetric(vertical: 9),
            prefixIcon: const Icon(Icons.search, size: 17),
            prefixIconConstraints: const BoxConstraints.tightFor(width: 34),
            suffixIconConstraints: const BoxConstraints.tightFor(
              width: 32,
              height: 32,
            ),
            suffixIcon: _query.text.isEmpty
                ? null
                : IconButton(
                    key: const Key('sidebar_search_clear'),
                    padding: EdgeInsets.zero,
                    tooltip: '清除搜索',
                    icon: const Icon(Icons.close, size: 16),
                    onPressed: () => setState(_query.clear),
                  ),
          ),
          onChanged: (_) => setState(() {}),
        ),
        const SizedBox(height: 4),
        Expanded(
          child: DeviceSidebarList(
            index: widget.index,
            selected: widget.selected,
            onSelect: widget.onSelect,
            query: _query.text,
          ),
        ),
      ],
    );
  }
}

class _DesktopPrecisionTopBar extends StatelessWidget {
  const _DesktopPrecisionTopBar({
    super.key,
    required this.currentTab,
    required this.gnbRunning,
    required this.gnbVirtualIp,
    required this.onOpenGnb,
    required this.onOpenQuickConnect,
    required this.themeMode,
    required this.onToggleTheme,
    required this.onRefresh,
  });

  final YqNavTab currentTab;
  final bool gnbRunning;
  final String gnbVirtualIp;
  final VoidCallback onOpenGnb;
  final VoidCallback onOpenQuickConnect;
  final ThemeMode themeMode;
  final VoidCallback onToggleTheme;
  final VoidCallback? onRefresh;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final wide =
        MediaQuery.sizeOf(context).width >= 1060 &&
        MediaQuery.textScalerOf(context).scale(14) <= 18;
    final shortcut = Theme.of(context).platform == TargetPlatform.macOS
        ? '⌘ K'
        : 'Ctrl+K';
    return Container(
      height: 60,
      padding: const EdgeInsets.only(left: 28, right: 16),
      decoration: BoxDecoration(
        color: p.canvasBg,
        border: Border(bottom: BorderSide(color: p.border)),
      ),
      child: Row(
        children: [
          Expanded(
            child: Text(
              currentTab.label,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(
                color: p.textPrimary,
                fontSize: 16,
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
          if (currentTab != YqNavTab.gnb &&
              gnbRunning &&
              gnbVirtualIp.isNotEmpty &&
              wide)
            Padding(
              padding: const EdgeInsets.only(right: 16),
              child: Tooltip(
                message: '查看 GNB 内网',
                child: InkWell(
                  key: const Key('open_gnb_status'),
                  onTap: onOpenGnb,
                  child: ConstrainedBox(
                    constraints: const BoxConstraints(maxWidth: 180),
                    child: _ServiceStatus(
                      online: true,
                      label: 'GNB · $gnbVirtualIp',
                    ),
                  ),
                ),
              ),
            ),
          if (currentTab != YqNavTab.devices)
            OutlinedButton.icon(
              key: const Key('global_quick_connect_btn'),
              onPressed: onOpenQuickConnect,
              icon: const Icon(Icons.search, size: 16),
              style: OutlinedButton.styleFrom(
                padding: const EdgeInsets.symmetric(horizontal: 12),
                minimumSize: const Size(0, 34),
              ),
              label: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text(wide ? '搜索并连接设备' : '快速连接'),
                  if (wide) ...[
                    const SizedBox(width: 14),
                    Text(
                      shortcut,
                      style: TextStyle(fontSize: 12, color: p.textMuted),
                    ),
                  ],
                ],
              ),
            ),
          if (onRefresh != null)
            IconButton(
              tooltip: '刷新设备列表',
              onPressed: onRefresh,
              icon: Icon(
                Icons.refresh_rounded,
                size: 19,
                color: p.textSecondary,
              ),
            ),
          const VerticalDivider(indent: 21, endIndent: 21, width: 22),
          Tooltip(
            message: _themeModeTooltip(themeMode),
            child: TextButton(
              key: const Key('sidebar_theme_toggle'),
              onPressed: onToggleTheme,
              style: TextButton.styleFrom(
                foregroundColor: p.textPrimary,
                minimumSize: const Size(36, 36),
                padding: const EdgeInsets.symmetric(horizontal: 8),
              ),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Icon(_themeModeIcon(themeMode), size: 18),
                  if (wide) ...[
                    const SizedBox(width: 7),
                    Text(
                      _themeModeLabel(themeMode),
                      style: const TextStyle(fontSize: 12),
                    ),
                  ],
                ],
              ),
            ),
          ),
        ],
      ),
    );
  }
}

IconData _themeModeIcon(ThemeMode mode) {
  return switch (mode) {
    ThemeMode.system => Icons.brightness_auto_rounded,
    ThemeMode.light => Icons.light_mode_outlined,
    ThemeMode.dark => Icons.dark_mode_outlined,
  };
}

String _themeModeLabel(ThemeMode mode) {
  return switch (mode) {
    ThemeMode.system => '外观 · 自动',
    ThemeMode.light => '外观 · 浅色',
    ThemeMode.dark => '外观 · 深色',
  };
}

String _themeModeTooltip(ThemeMode mode) {
  return switch (mode) {
    ThemeMode.system => '当前主题：跟随系统（点击切换为浅色）',
    ThemeMode.light => '当前主题：浅色模式（点击切换为深色）',
    ThemeMode.dark => '当前主题：深色模式（点击切换为跟随系统）',
  };
}

class _MobileThemeToggleButton extends StatelessWidget {
  const _MobileThemeToggleButton({
    super.key,
    required this.themeMode,
    required this.onTap,
  });

  final ThemeMode themeMode;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Tooltip(
      message: _themeModeTooltip(themeMode),
      child: Material(
        color: p.cardSubtleBg,
        borderRadius: BorderRadius.circular(9),
        child: InkWell(
          borderRadius: BorderRadius.circular(9),
          onTap: onTap,
          child: Container(
            width: 32,
            height: 32,
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(9),
              border: Border.all(color: p.border, width: 1.0),
            ),
            alignment: Alignment.center,
            child: Icon(
              _themeModeIcon(themeMode),
              size: 17,
              color: p.textSecondary,
            ),
          ),
        ),
      ),
    );
  }
}

class _AccountSidebarCard extends StatelessWidget {
  const _AccountSidebarCard({
    super.key,
    required this.account,
    required this.onTap,
  });
  final YqAccountState account;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final user = account.username.trim();
    return Material(
      color: Colors.transparent,
      child: InkWell(
        borderRadius: BorderRadius.circular(8),
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 9),
          child: Row(
            children: [
              CircleAvatar(
                radius: 15,
                backgroundColor: account.loggedIn
                    ? YqTheme.actionFill
                    : p.navActiveBg,
                foregroundColor: account.loggedIn
                    ? Colors.white
                    : p.textSecondary,
                child: account.loggedIn && user.isNotEmpty
                    ? Text(
                        user.characters.first.toUpperCase(),
                        style: const TextStyle(
                          fontSize: 14,
                          fontWeight: FontWeight.w600,
                        ),
                      )
                    : const Icon(Icons.person_outline_rounded, size: 18),
              ),
              const SizedBox(width: 10),
              Expanded(
                child: Text(
                  account.loggedIn ? user : '登录 / 注册账号',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    color: p.textPrimary,
                    fontWeight: FontWeight.w600,
                    fontSize: 13,
                  ),
                ),
              ),
              if (account.loggedIn)
                Text(
                  account.thisDeviceBound ? '已绑定' : '未绑定',
                  style: TextStyle(
                    color: account.thisDeviceBound ? p.okFg : p.warnFg,
                    fontSize: 11,
                  ),
                ),
              const SizedBox(width: 6),
              Icon(Icons.unfold_more, size: 16, color: p.textSecondary),
            ],
          ),
        ),
      ),
    );
  }
}

class _MobileAccountActionButton extends StatelessWidget {
  const _MobileAccountActionButton({
    super.key,
    required this.account,
    required this.onTap,
  });

  final YqAccountState account;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final initial = account.username.trim().isNotEmpty
        ? account.username.trim().substring(0, 1).toUpperCase()
        : 'U';

    return ConstrainedBox(
      constraints: const BoxConstraints(maxWidth: 84),
      child: Material(
        color: account.loggedIn ? p.navActiveBg : p.cardSubtleBg,
        borderRadius: BorderRadius.circular(10),
        child: InkWell(
          borderRadius: BorderRadius.circular(10),
          onTap: onTap,
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 5),
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(10),
              border: Border.all(
                color: account.loggedIn
                    ? p.navActiveBorder.withAlpha(150)
                    : p.border,
                width: 1.0,
              ),
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                if (account.loggedIn)
                  Stack(
                    clipBehavior: Clip.none,
                    children: [
                      Container(
                        width: 20,
                        height: 20,
                        decoration: const BoxDecoration(
                          gradient: YqTheme.uuAccentGradient,
                          shape: BoxShape.circle,
                        ),
                        alignment: Alignment.center,
                        child: Text(
                          initial,
                          style: const TextStyle(
                            color: Colors.white,
                            fontSize: 10.5,
                            fontWeight: FontWeight.w800,
                          ),
                        ),
                      ),
                      Positioned(
                        right: -2,
                        bottom: -1,
                        child: Container(
                          width: 7,
                          height: 7,
                          decoration: BoxDecoration(
                            shape: BoxShape.circle,
                            color: account.thisDeviceBound
                                ? YqTheme.emerald
                                : const Color(0xFFD1AB73),
                            border: Border.all(color: p.cardBg, width: 1),
                          ),
                        ),
                      ),
                    ],
                  )
                else
                  Icon(
                    Icons.person_outline_rounded,
                    size: 16,
                    color: p.textSecondary,
                  ),
                const SizedBox(width: 5),
                Flexible(
                  child: Text(
                    account.loggedIn ? account.username : '登录',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      color: account.loggedIn ? p.navActiveFg : p.textPrimary,
                      fontSize: 11.5,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

class _ServiceStatus extends StatelessWidget {
  const _ServiceStatus({required this.online, required this.label});
  final bool online;
  final String label;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Icon(
          Icons.circle,
          size: 7,
          color: online ? YqTheme.emerald : p.textMuted,
        ),
        const SizedBox(width: 7),
        Flexible(
          child: Tooltip(
            message: label,
            child: Text(
              label,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(fontSize: 12, color: p.textSecondary),
            ),
          ),
        ),
      ],
    );
  }
}

class _BeingControlledStrip extends StatelessWidget {
  const _BeingControlledStrip({required this.onDisconnectAll});

  final VoidCallback onDisconnectAll;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.symmetric(horizontal: 18, vertical: 10),
      decoration: BoxDecoration(
        color: p.warnBg,
        border: Border(bottom: BorderSide(color: p.warnBorder, width: 1.0)),
      ),
      child: Row(
        children: [
          Icon(Icons.cast_connected_rounded, color: p.warnBorder, size: 19),
          const SizedBox(width: 10),
          Expanded(
            child: Text(
              '本机有远程协助会话正在进行',
              style: TextStyle(
                color: p.warnFg,
                fontSize: 13.5,
                fontWeight: FontWeight.w700,
              ),
            ),
          ),
          FilledButton(
            style: FilledButton.styleFrom(
              backgroundColor: YqTheme.dangerFill,
              foregroundColor: Colors.white,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            ),
            onPressed: onDisconnectAll,
            child: const Text('全部断开'),
          ),
        ],
      ),
    );
  }
}
