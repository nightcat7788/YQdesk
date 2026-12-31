import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/device_directory.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import '../widgets/device_overview.dart';
import '../widgets/dialogs.dart';
import 'access_setup_screen.dart';
import 'assist_screen.dart';
import 'devices_screen.dart';
import 'gnb_screen.dart';
import 'settings_screen.dart';

enum YqNavTab {
  assist('远程协助', '连接其他设备，或将本机信息分享给信任的人', Icons.connected_tv_rounded),
  gnb('GNB 内网', '查看组网状态，连接内网设备', Icons.hub_rounded),
  devices('我的设备', '管理账号设备和局域网设备', Icons.devices_rounded),
  settings('设置', '管理外观、访问权限和网络', Icons.settings_rounded);

  const YqNavTab(this.label, this.subtitle, this.icon);
  final String label;
  final String subtitle;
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
      builder: (context, _) => _buildContent(context),
    );
  }

  Widget _buildContent(BuildContext context) {
    final state = widget.bridge.state;
    if (state.needsAccessSetup && !state.service.running) {
      return AccessSetupScreen(bridge: widget.bridge);
    }
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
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

    final controlledBanner = state.beingControlled
        ? _BeingControlledStrip(onDisconnectAll: widget.bridge.disconnectAll)
        : const SizedBox.shrink();

    final canvasStack = Stack(
      fit: StackFit.expand,
      children: [
        Positioned.fill(
          child: IgnorePointer(
            key: const Key('home_ambient_glow_layer'),
            child: DecoratedBox(
              decoration: BoxDecoration(
                gradient: RadialGradient(
                  center: const Alignment(-0.55, -1.08),
                  radius: 1.25,
                  colors: isDark
                      ? const [
                          Color(0x14476997),
                          Color(0x0634547E),
                          Colors.transparent,
                        ]
                      : const [Color(0x09476997), Colors.transparent],
                  stops: isDark ? const [0.0, 0.44, 1.0] : const [0.0, 1.0],
                ),
              ),
            ),
          ),
        ),
        Column(
          children: [
            controlledBanner,
            if (isDesktop)
              _DesktopPrecisionTopBar(
                key: const Key('desktop_precision_top_bar'),
                currentTab: _currentTab,
                gnbRunning: state.gnb.running,
                gnbVirtualIp: state.gnb.virtualIp,
                onOpenGnb: () => _selectTab(YqNavTab.gnb),
                onOpenQuickConnect: _openQuickConnectPalette,
              ),
            Expanded(child: body),
          ],
        ),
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
                currentTab: _currentTab,
                directory: directory,
                selected: selected,
                onSelectDevice: _selectDevice,
                account: state.account,
                themeMode: widget.themeMode,
                footerOnline: online,
                footerStatus: status,
                onSelectTab: _selectTab,
                onToggleTheme: _cycleThemeMode,
                onAccountTap: _handleAccountAction,
              ),
              Expanded(child: canvasStack),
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
      body: canvasStack,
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
    required this.currentTab,
    required this.directory,
    required this.selected,
    required this.onSelectDevice,
    required this.account,
    required this.themeMode,
    required this.footerOnline,
    required this.footerStatus,
    required this.onSelectTab,
    required this.onToggleTheme,
    required this.onAccountTap,
  });

  final YqNavTab currentTab;
  final DeviceListIndex? directory;
  final YqDeviceItem? selected;
  final ValueChanged<YqDeviceItem?> onSelectDevice;
  final YqAccountState account;
  final ThemeMode themeMode;
  final bool footerOnline;
  final String footerStatus;
  final ValueChanged<YqNavTab> onSelectTab;
  final VoidCallback onToggleTheme;
  final VoidCallback onAccountTap;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final specular = YqTheme.glassSpecularHighlight(isDark);
    const radius = BorderRadius.all(Radius.circular(20));

    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 12, 4, 12),
      child: Container(
        width: 224,
        decoration: BoxDecoration(
          color: p.sidebarBg,
          gradient: LinearGradient(
            begin: Alignment.topCenter,
            end: Alignment.bottomCenter,
            colors: [p.sidebarBg, p.cardSubtleBg],
          ),
          borderRadius: radius,
          border: Border.all(color: p.border, width: 1.0),
          boxShadow: [
            BoxShadow(
              color: p.cardShadow,
              blurRadius: isDark ? 20 : 14,
              offset: const Offset(0, 6),
            ),
          ],
        ),
        child: ClipRRect(
          borderRadius: radius,
          child: Stack(
            children: [
              LayoutBuilder(
                builder: (context, constraints) {
                  return SingleChildScrollView(
                    padding: const EdgeInsets.fromLTRB(13, 18, 13, 14),
                    child: ConstrainedBox(
                      constraints: BoxConstraints(
                        minHeight: math.max(0.0, constraints.maxHeight - 32.0),
                      ),
                      child: Column(
                        mainAxisAlignment: MainAxisAlignment.spaceBetween,
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          Column(
                            mainAxisSize: MainAxisSize.min,
                            crossAxisAlignment: CrossAxisAlignment.stretch,
                            children: [
                              const Padding(
                                padding: EdgeInsets.symmetric(vertical: 2),
                                child: YqBrandLogo(
                                  key: Key('sidebar_brand_mark'),
                                ),
                              ),
                              const SizedBox(height: 22),
                              for (final tab in const [
                                YqNavTab.devices,
                                YqNavTab.assist,
                                YqNavTab.gnb,
                                YqNavTab.settings,
                              ]) ...[
                                Padding(
                                  padding: const EdgeInsets.only(bottom: 6),
                                  child: _SidebarNavItem(
                                    tab: tab,
                                    selected:
                                        tab == currentTab && selected == null,
                                    onTap: () => onSelectTab(tab),
                                  ),
                                ),
                                if (tab == YqNavTab.devices &&
                                    directory != null &&
                                    directory!.rows.isNotEmpty)
                                  DeviceSidebarList(
                                    index: directory!,
                                    selected: selected,
                                    onSelect: onSelectDevice,
                                  ),
                              ],
                            ],
                          ),
                          Column(
                            mainAxisSize: MainAxisSize.min,
                            crossAxisAlignment: CrossAxisAlignment.stretch,
                            children: [
                              const SizedBox(height: 12),
                              Divider(
                                height: 18,
                                color: p.border.withAlpha(190),
                              ),
                              _SidebarThemeToggle(
                                key: const Key('sidebar_theme_toggle'),
                                themeMode: themeMode,
                                onTap: onToggleTheme,
                              ),
                              const SizedBox(height: 8),
                              _AccountSidebarCard(
                                key: const Key('account_sidebar_card'),
                                account: account,
                                onTap: onAccountTap,
                              ),
                              const SizedBox(height: 8),
                              _FooterStatusPill(
                                online: footerOnline,
                                label: footerStatus.isNotEmpty
                                    ? footerStatus
                                    : (footerOnline ? '服务运行正常' : '离线模式'),
                                fullWidth: true,
                              ),
                            ],
                          ),
                        ],
                      ),
                    ),
                  );
                },
              ),
              Positioned(
                top: 0,
                left: 0,
                right: 0,
                child: IgnorePointer(
                  child: Container(
                    height: 1,
                    decoration: BoxDecoration(
                      gradient: LinearGradient(
                        colors: [
                          specular.withAlpha(0),
                          specular,
                          specular,
                          specular.withAlpha(0),
                        ],
                        stops: const [0.0, 0.08, 0.92, 1.0],
                      ),
                    ),
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _DesktopPrecisionTopBar extends StatefulWidget {
  const _DesktopPrecisionTopBar({
    super.key,
    required this.currentTab,
    required this.gnbRunning,
    required this.gnbVirtualIp,
    required this.onOpenGnb,
    required this.onOpenQuickConnect,
  });

  final YqNavTab currentTab;
  final bool gnbRunning;
  final String gnbVirtualIp;
  final VoidCallback onOpenGnb;
  final VoidCallback onOpenQuickConnect;

  @override
  State<_DesktopPrecisionTopBar> createState() =>
      _DesktopPrecisionTopBarState();
}

class _DesktopPrecisionTopBarState extends State<_DesktopPrecisionTopBar> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final showSubtitle = MediaQuery.sizeOf(context).width >= 1060;
    final shortcut = Theme.of(context).platform == TargetPlatform.macOS
        ? '⌘ K'
        : 'Ctrl+K';

    return Container(
      height: 58,
      padding: const EdgeInsets.symmetric(horizontal: 20),
      decoration: BoxDecoration(
        color: p.canvasBg.withAlpha(isDark ? 225 : 235),
        border: Border(bottom: BorderSide(color: p.border, width: 1.0)),
      ),
      child: Row(
        children: [
          Icon(widget.currentTab.icon, size: 17, color: p.navActiveFg),
          const SizedBox(width: 8),
          Text(
            widget.currentTab.label,
            style: TextStyle(
              color: p.textPrimary,
              fontSize: 16,
              fontWeight: FontWeight.w700,
              letterSpacing: 0.15,
            ),
          ),
          if (showSubtitle) ...[
            const SizedBox(width: 10),
            Container(width: 1, height: 13, color: p.border),
            const SizedBox(width: 10),
            Expanded(
              child: Text(
                widget.currentTab.subtitle,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 12.5,
                  fontWeight: FontWeight.w500,
                ),
              ),
            ),
          ] else
            const Spacer(),
          if (widget.currentTab != YqNavTab.gnb &&
              widget.gnbRunning &&
              widget.gnbVirtualIp.isNotEmpty &&
              showSubtitle) ...[
            const SizedBox(width: 8),
            ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 205),
              child: Tooltip(
                message: '查看 GNB 内网',
                child: InkWell(
                  key: const Key('open_gnb_status'),
                  onTap: widget.onOpenGnb,
                  borderRadius: BorderRadius.circular(12),
                  child: _FooterStatusPill(
                    online: true,
                    label: 'GNB · ${widget.gnbVirtualIp}',
                  ),
                ),
              ),
            ),
            const SizedBox(width: 10),
          ],
          if (widget.currentTab != YqNavTab.devices)
            MouseRegion(
              cursor: SystemMouseCursors.click,
              onEnter: (_) => setState(() => _hovered = true),
              onExit: (_) => setState(() => _hovered = false),
              child: Material(
                color: _hovered ? p.cardHoverBg : p.cardSubtleBg,
                borderRadius: BorderRadius.circular(10),
                child: InkWell(
                  key: const Key('global_quick_connect_btn'),
                  borderRadius: BorderRadius.circular(10),
                  hoverColor: Colors.transparent,
                  onTap: widget.onOpenQuickConnect,
                  child: AnimatedContainer(
                    duration: const Duration(milliseconds: 140),
                    padding: const EdgeInsets.symmetric(
                      horizontal: 11,
                      vertical: 8,
                    ),
                    decoration: BoxDecoration(
                      borderRadius: BorderRadius.circular(10),
                      border: Border.all(
                        color: _hovered
                            ? p.navActiveBorder.withAlpha(180)
                            : p.borderStrong,
                        width: 1.0,
                      ),
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Icon(
                          Icons.search_rounded,
                          size: 14.5,
                          color: _hovered ? p.navActiveFg : p.textSecondary,
                        ),
                        const SizedBox(width: 6),
                        Text(
                          '搜索并连接设备',
                          style: TextStyle(
                            color: _hovered ? p.textPrimary : p.textSecondary,
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                        const SizedBox(width: 8),
                        Container(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 5.5,
                            vertical: 1.5,
                          ),
                          decoration: BoxDecoration(
                            color: p.cardBg,
                            borderRadius: BorderRadius.circular(5),
                            border: Border.all(color: p.border),
                          ),
                          child: Text(
                            shortcut,
                            style: YqTheme.monoStyle(
                              color: p.textMuted,
                              fontSize: 10.2,
                              fontWeight: FontWeight.w700,
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            ),
        ],
      ),
    );
  }
}

class _SidebarNavItem extends StatefulWidget {
  const _SidebarNavItem({
    required this.tab,
    required this.selected,
    required this.onTap,
  });

  final YqNavTab tab;
  final bool selected;
  final VoidCallback onTap;

  @override
  State<_SidebarNavItem> createState() => _SidebarNavItemState();
}

class _SidebarNavItemState extends State<_SidebarNavItem> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final selected = widget.selected;
    final borderColor = selected
        ? p.navActiveBorder.withAlpha(isDark ? 160 : 120)
        : (_hovered ? p.border : Colors.transparent);

    return MouseRegion(
      cursor: SystemMouseCursors.click,
      onEnter: (_) => setState(() => _hovered = true),
      onExit: (_) => setState(() => _hovered = false),
      child: AnimatedContainer(
        duration: const Duration(milliseconds: 160),
        curve: Curves.easeOutCubic,
        decoration: BoxDecoration(
          color: selected
              ? null
              : (_hovered ? p.cardHoverBg : Colors.transparent),
          gradient: selected
              ? LinearGradient(
                  begin: Alignment.centerLeft,
                  end: Alignment.centerRight,
                  colors: [
                    p.navActiveBg,
                    p.navActiveBg.withAlpha(isDark ? 175 : 210),
                  ],
                )
              : null,
          borderRadius: BorderRadius.circular(11),
          border: Border.all(color: borderColor, width: 1.0),
        ),
        child: Material(
          color: Colors.transparent,
          borderRadius: BorderRadius.circular(11),
          child: InkWell(
            key: Key('nav_item_${widget.tab.name}'),
            borderRadius: BorderRadius.circular(11),
            hoverColor: Colors.transparent,
            onTap: widget.onTap,
            child: Padding(
              padding: const EdgeInsets.symmetric(
                horizontal: 12,
                vertical: 10.5,
              ),
              child: Row(
                children: [
                  AnimatedContainer(
                    duration: const Duration(milliseconds: 160),
                    width: 3.0,
                    height: selected ? 18 : 0,
                    margin: EdgeInsets.only(right: selected ? 10 : 0),
                    decoration: BoxDecoration(
                      color: p.navActiveBorder,
                      borderRadius: BorderRadius.circular(99),
                    ),
                  ),
                  Icon(
                    widget.tab.icon,
                    size: 19.5,
                    color: selected
                        ? p.navActiveFg
                        : (_hovered ? p.textPrimary : p.textSecondary),
                  ),
                  const SizedBox(width: 11),
                  Expanded(
                    child: Text(
                      widget.tab.label,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        color: selected ? p.navActiveFg : p.textPrimary,
                        fontSize: 13.8,
                        fontWeight: selected
                            ? FontWeight.w700
                            : FontWeight.w500,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

IconData _themeModeIcon(ThemeMode mode) {
  return switch (mode) {
    ThemeMode.system => Icons.brightness_auto_rounded,
    ThemeMode.light => Icons.light_mode_rounded,
    ThemeMode.dark => Icons.dark_mode_rounded,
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

class _SidebarThemeToggle extends StatefulWidget {
  const _SidebarThemeToggle({
    super.key,
    required this.themeMode,
    required this.onTap,
  });

  final ThemeMode themeMode;
  final VoidCallback onTap;

  @override
  State<_SidebarThemeToggle> createState() => _SidebarThemeToggleState();
}

class _SidebarThemeToggleState extends State<_SidebarThemeToggle> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    return Tooltip(
      message: _themeModeTooltip(widget.themeMode),
      child: MouseRegion(
        cursor: SystemMouseCursors.click,
        onEnter: (_) => setState(() => _hovered = true),
        onExit: (_) => setState(() => _hovered = false),
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 160),
          curve: Curves.easeOutCubic,
          decoration: BoxDecoration(
            color: _hovered ? p.cardHoverBg : p.cardSubtleBg,
            borderRadius: BorderRadius.circular(10),
            border: Border.all(
              color: _hovered
                  ? p.navActiveBorder.withAlpha(isDark ? 150 : 120)
                  : p.border,
              width: 1.0,
            ),
          ),
          child: Material(
            color: Colors.transparent,
            borderRadius: BorderRadius.circular(10),
            child: InkWell(
              borderRadius: BorderRadius.circular(10),
              hoverColor: Colors.transparent,
              onTap: widget.onTap,
              child: Padding(
                padding: const EdgeInsets.symmetric(
                  horizontal: 11,
                  vertical: 8.5,
                ),
                child: Row(
                  children: [
                    Icon(
                      _themeModeIcon(widget.themeMode),
                      size: 16.5,
                      color: _hovered ? p.navActiveFg : p.textSecondary,
                    ),
                    const SizedBox(width: 9),
                    Expanded(
                      child: Text(
                        _themeModeLabel(widget.themeMode),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          color: p.textPrimary,
                          fontSize: 12.5,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ),
                    Icon(
                      Icons.swap_horiz_rounded,
                      size: 15,
                      color: p.textMuted,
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

class _AccountSidebarCard extends StatefulWidget {
  const _AccountSidebarCard({
    super.key,
    required this.account,
    required this.onTap,
  });

  final YqAccountState account;
  final VoidCallback onTap;

  @override
  State<_AccountSidebarCard> createState() => _AccountSidebarCardState();
}

class _AccountSidebarCardState extends State<_AccountSidebarCard> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final account = widget.account;
    final initial = account.username.trim().isNotEmpty
        ? account.username.trim().substring(0, 1).toUpperCase()
        : 'U';
    final specular = YqTheme.glassSpecularHighlight(isDark);

    return MouseRegion(
      cursor: SystemMouseCursors.click,
      onEnter: (_) => setState(() => _hovered = true),
      onExit: (_) => setState(() => _hovered = false),
      child: AnimatedContainer(
        duration: const Duration(milliseconds: 160),
        curve: Curves.easeOutCubic,
        width: double.infinity,
        decoration: BoxDecoration(
          color: account.loggedIn
              ? p.navActiveBg
              : (_hovered ? p.cardHoverBg : p.cardSubtleBg),
          borderRadius: BorderRadius.circular(11),
          border: Border.all(
            color: account.loggedIn
                ? (_hovered
                      ? p.navActiveBorder
                      : p.navActiveBorder.withAlpha(150))
                : (_hovered ? p.navActiveBorder.withAlpha(135) : p.border),
            width: 1.0,
          ),
          boxShadow: [
            BoxShadow(
              color: _hovered
                  ? (account.loggedIn
                        ? p.navActiveBorder.withAlpha(38)
                        : p.cardShadow)
                  : p.cardShadow.withAlpha(isDark ? 60 : 14),
              blurRadius: _hovered ? 12 : 8,
              offset: const Offset(0, 2),
            ),
          ],
        ),
        child: ClipRRect(
          borderRadius: BorderRadius.circular(11),
          child: Stack(
            children: [
              Material(
                color: Colors.transparent,
                borderRadius: BorderRadius.circular(11),
                child: InkWell(
                  borderRadius: BorderRadius.circular(11),
                  hoverColor: Colors.transparent,
                  onTap: widget.onTap,
                  child: Padding(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 10,
                      vertical: 9.5,
                    ),
                    child: Row(
                      children: [
                        Container(
                          width: 31,
                          height: 31,
                          decoration: BoxDecoration(
                            gradient: account.loggedIn
                                ? YqTheme.uuAccentGradient
                                : null,
                            color: account.loggedIn ? null : p.cardBg,
                            shape: BoxShape.circle,
                            border: Border.all(
                              color: account.loggedIn
                                  ? p.navActiveBorder
                                  : p.borderStrong,
                              width: 1.0,
                            ),
                          ),
                          alignment: Alignment.center,
                          child: account.loggedIn
                              ? Text(
                                  initial,
                                  style: const TextStyle(
                                    color: Colors.white,
                                    fontSize: 13,
                                    fontWeight: FontWeight.w800,
                                  ),
                                )
                              : Icon(
                                  Icons.person_outline_rounded,
                                  size: 17,
                                  color: p.textSecondary,
                                ),
                        ),
                        const SizedBox(width: 9),
                        Expanded(
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              Text(
                                account.loggedIn
                                    ? account.username
                                    : '登录 / 注册账号',
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: TextStyle(
                                  color: p.textPrimary,
                                  fontSize: 12.5,
                                  fontWeight: FontWeight.w700,
                                ),
                              ),
                              const SizedBox(height: 2),
                              Row(
                                children: [
                                  if (account.loggedIn) ...[
                                    Container(
                                      width: 6.5,
                                      height: 6.5,
                                      decoration: BoxDecoration(
                                        shape: BoxShape.circle,
                                        color: account.thisDeviceBound
                                            ? YqTheme.emerald
                                            : const Color(0xFFD1AB73),
                                        boxShadow: account.thisDeviceBound
                                            ? [
                                                BoxShadow(
                                                  color: YqTheme.emerald
                                                      .withAlpha(140),
                                                  blurRadius: 5,
                                                ),
                                              ]
                                            : null,
                                      ),
                                    ),
                                    const SizedBox(width: 5),
                                  ],
                                  Expanded(
                                    child: Text(
                                      account.loggedIn
                                          ? (account.thisDeviceBound
                                                ? '已绑定'
                                                : '未绑定')
                                          : '多设备同步 · 免密直连',
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: TextStyle(
                                        color: account.loggedIn
                                            ? (account.thisDeviceBound
                                                  ? p.okFg
                                                  : p.warnFg)
                                            : p.textMuted,
                                        fontSize: 11,
                                        fontWeight: FontWeight.w600,
                                      ),
                                    ),
                                  ),
                                ],
                              ),
                            ],
                          ),
                        ),
                        Icon(
                          Icons.chevron_right_rounded,
                          size: 16,
                          color: p.textMuted,
                        ),
                      ],
                    ),
                  ),
                ),
              ),
              Positioned(
                top: 0,
                left: 0,
                right: 0,
                child: IgnorePointer(
                  child: Container(
                    height: 1,
                    decoration: BoxDecoration(
                      gradient: LinearGradient(
                        colors: [
                          specular.withAlpha(0),
                          specular,
                          specular.withAlpha(0),
                        ],
                      ),
                    ),
                  ),
                ),
              ),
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

class _FooterStatusPill extends StatelessWidget {
  const _FooterStatusPill({
    required this.online,
    required this.label,
    this.fullWidth = false,
  });

  final bool online;
  final String label;
  final bool fullWidth;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final dotColor = online ? YqTheme.emerald : const Color(0xFFD1AB73);
    final specular = YqTheme.glassSpecularHighlight(isDark);

    return Container(
      width: fullWidth ? double.infinity : null,
      decoration: BoxDecoration(
        color: online ? p.okBg.withAlpha(isDark ? 150 : 190) : p.cardSubtleBg,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(
          color: online ? p.okBorder.withAlpha(isDark ? 140 : 120) : p.border,
          width: 1.0,
        ),
      ),
      child: ClipRRect(
        borderRadius: BorderRadius.circular(10),
        child: Stack(
          children: [
            Padding(
              padding: EdgeInsets.symmetric(
                horizontal: fullWidth ? 11 : 8,
                vertical: fullWidth ? 8 : 6,
              ),
              child: Row(
                mainAxisSize: fullWidth ? MainAxisSize.max : MainAxisSize.min,
                children: [
                  Container(
                    width: 12,
                    height: 12,
                    decoration: BoxDecoration(
                      shape: BoxShape.circle,
                      color: dotColor.withAlpha(40),
                    ),
                    alignment: Alignment.center,
                    child: Container(
                      width: 6.5,
                      height: 6.5,
                      decoration: BoxDecoration(
                        shape: BoxShape.circle,
                        color: dotColor,
                        boxShadow: [
                          BoxShadow(
                            color: dotColor.withAlpha(online ? 60 : 30),
                            blurRadius: 6,
                          ),
                        ],
                      ),
                    ),
                  ),
                  const SizedBox(width: 7),
                  Flexible(
                    child: Text(
                      label,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        color: online ? p.okFg : p.textSecondary,
                        fontSize: 11.8,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                  ),
                ],
              ),
            ),
            if (fullWidth)
              Positioned(
                top: 0,
                left: 0,
                right: 0,
                child: IgnorePointer(
                  child: Container(
                    height: 1,
                    decoration: BoxDecoration(
                      gradient: LinearGradient(
                        colors: [
                          specular.withAlpha(0),
                          specular,
                          specular.withAlpha(0),
                        ],
                      ),
                    ),
                  ),
                ),
              ),
          ],
        ),
      ),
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
