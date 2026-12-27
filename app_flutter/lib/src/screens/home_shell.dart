import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import '../widgets/dialogs.dart';
import 'assist_screen.dart';
import 'devices_screen.dart';
import 'settings_screen.dart';

enum YqNavTab {
  assist('远程协助', '本机识别码与伙伴远控驾驶舱', Icons.connect_without_contact_rounded),
  devices('我的设备', '目录与局域网受控设备矩阵', Icons.devices_rounded),
  settings('设置', '安全策略、网络与 OpenGNB 参数', Icons.settings_rounded);

  const YqNavTab(this.label, this.subtitle, this.icon);
  final String label;
  final String subtitle;
  final IconData icon;
}

class HomeShell extends StatefulWidget {
  const HomeShell({
    super.key,
    required this.bridge,
    required this.themeMode,
    required this.onThemeModeChanged,
  });

  final YqFfiBridge bridge;
  final ThemeMode themeMode;
  final ValueChanged<ThemeMode> onThemeModeChanged;

  @override
  State<HomeShell> createState() => _HomeShellState();
}

class _HomeShellState extends State<HomeShell> {
  YqNavTab _currentTab = YqNavTab.assist;
  YqSettingsSection _settingsSection = YqSettingsSection.general;
  bool _quickConnectOpen = false;

  @override
  void initState() {
    super.initState();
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
    if (event.logicalKey != LogicalKeyboardKey.keyK) return false;
    final primaryModifier =
        HardwareKeyboard.instance.isControlPressed ||
        HardwareKeyboard.instance.isMetaPressed;
    if (!primaryModifier || HardwareKeyboard.instance.isAltPressed) {
      return false;
    }
    final state = widget.bridge.state;
    if (state.session.isActive ||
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
        builder: (_) => YqQuickConnectDialog(bridge: widget.bridge),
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

  void _selectTab(YqNavTab tab) {
    setState(() => _currentTab = tab);
    if (tab == YqNavTab.devices) {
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
    final state = widget.bridge.state;
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final isDesktop =
        MediaQuery.sizeOf(context).width >= YqTheme.desktopBreakpoint;

    final body = switch (_currentTab) {
      YqNavTab.assist => AssistScreen(bridge: widget.bridge),
      YqNavTab.devices => DevicesScreen(
        bridge: widget.bridge,
        onOpenNetworkSettings: _openNetworkSettings,
      ),
      YqNavTab.settings => SettingsScreen(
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
                          Color(0x14EA580C),
                          Color(0x06C2410C),
                          Colors.transparent,
                        ]
                      : const [
                          Color(0x0AEA580C),
                          Colors.transparent,
                        ],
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
                footerOnline: state.footerOnline,
                footerStatus: state.footerStatus,
                gnbRunning: state.gnb.running,
                gnbVirtualIp: state.gnb.virtualIp,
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
        body: Row(
          children: [
            _DesktopSidebar(
              key: const Key('desktop_sidebar'),
              currentTab: _currentTab,
              account: state.account,
              themeMode: widget.themeMode,
              footerOnline: state.footerOnline,
              footerStatus: state.footerStatus,
              onSelectTab: _selectTab,
              onToggleTheme: _cycleThemeMode,
              onAccountTap: _handleAccountAction,
            ),
            Expanded(child: canvasStack),
          ],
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
        title: const Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            YqBrandMark(key: Key('mobile_brand_mark'), size: 28),
            SizedBox(width: 8),
            Flexible(
              child: Text(
                'YQdesk',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ],
        ),
        actions: [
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
          Padding(
            padding: const EdgeInsets.only(right: 8),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 102),
              child: _FooterStatusPill(
                online: state.footerOnline,
                label: state.footerStatus.isNotEmpty
                    ? state.footerStatus
                    : (state.footerOnline ? '服务在线' : '未连接'),
              ),
            ),
          ),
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
                  label: tab.label,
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
    required this.account,
    required this.themeMode,
    required this.footerOnline,
    required this.footerStatus,
    required this.onSelectTab,
    required this.onToggleTheme,
    required this.onAccountTap,
  });

  final YqNavTab currentTab;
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
            colors: isDark
                ? const [Color(0xFF1A1B1F), Color(0xFF151619)]
                : const [Color(0xFFFCFBF9), Color(0xFFF6F4EE)],
          ),
          borderRadius: radius,
          border: Border.all(color: p.border, width: 1.0),
          boxShadow: [
            BoxShadow(
              color: p.cardShadow.withAlpha(isDark ? 95 : 22),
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
                              Row(
                                children: [
                                  const YqBrandMark(
                                    key: Key('sidebar_brand_mark'),
                                    size: 36,
                                  ),
                                  const SizedBox(width: 10),
                                  Expanded(
                                    child: Column(
                                      crossAxisAlignment:
                                          CrossAxisAlignment.start,
                                      children: [
                                        Row(
                                          children: [
                                            Flexible(
                                              child: Text(
                                                'YQdesk',
                                                maxLines: 1,
                                                overflow: TextOverflow.ellipsis,
                                                style: TextStyle(
                                                  color: p.textPrimary,
                                                  fontSize: 16.5,
                                                  fontWeight: FontWeight.w800,
                                                  letterSpacing: 0.25,
                                                ),
                                              ),
                                            ),
                                            const SizedBox(width: 6),
                                            Container(
                                              padding:
                                                  const EdgeInsets.symmetric(
                                                    horizontal: 5.5,
                                                    vertical: 1.5,
                                                  ),
                                              decoration: BoxDecoration(
                                                color: p.navActiveBg,
                                                borderRadius:
                                                    BorderRadius.circular(5),
                                                border: Border.all(
                                                  color: p.navActiveBorder
                                                      .withAlpha(140),
                                                  width: 1.0,
                                                ),
                                              ),
                                              child: Text(
                                                'PRO',
                                                style: YqTheme.monoStyle(
                                                  color: p.navActiveFg,
                                                  fontSize: 9.5,
                                                  fontWeight: FontWeight.w800,
                                                  letterSpacing: 0.4,
                                                ),
                                              ),
                                            ),
                                          ],
                                        ),
                                        const SizedBox(height: 1),
                                        Text(
                                          '4:4:4 · 144Hz',
                                          maxLines: 1,
                                          overflow: TextOverflow.ellipsis,
                                          style: YqTheme.monoStyle(
                                            color: p.textMuted,
                                            fontSize: 10.8,
                                            fontWeight: FontWeight.w600,
                                          ),
                                        ),
                                      ],
                                    ),
                                  ),
                                ],
                              ),
                              const SizedBox(height: 22),
                              ...YqNavTab.values.map(
                                (tab) => Padding(
                                  padding: const EdgeInsets.only(bottom: 6),
                                  child: _SidebarNavItem(
                                    tab: tab,
                                    selected: tab == currentTab,
                                    onTap: () => onSelectTab(tab),
                                  ),
                                ),
                              ),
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
    required this.footerOnline,
    required this.footerStatus,
    required this.gnbRunning,
    required this.gnbVirtualIp,
    required this.onOpenQuickConnect,
  });

  final YqNavTab currentTab;
  final bool footerOnline;
  final String footerStatus;
  final bool gnbRunning;
  final String gnbVirtualIp;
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
    final telemetryLabel = widget.gnbRunning && widget.gnbVirtualIp.isNotEmpty
        ? 'GNB · ${widget.gnbVirtualIp}'
        : (widget.footerOnline ? '通道在线' : '离线模式');
    final telemetryOnline = widget.gnbRunning || widget.footerOnline;

    return Container(
      height: 46,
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
              fontSize: 13.8,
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
                  color: p.textMuted,
                  fontSize: 12,
                  fontWeight: FontWeight.w500,
                ),
              ),
            ),
          ] else
            const Spacer(),
          const SizedBox(width: 12),
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 4.5),
            decoration: BoxDecoration(
              color: telemetryOnline
                  ? p.okBg.withAlpha(isDark ? 160 : 210)
                  : p.cardSubtleBg,
              borderRadius: BorderRadius.circular(999),
              border: Border.all(
                color: telemetryOnline
                    ? p.okBorder.withAlpha(isDark ? 150 : 130)
                    : p.border,
              ),
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Container(
                  width: 6,
                  height: 6,
                  decoration: BoxDecoration(
                    shape: BoxShape.circle,
                    color: telemetryOnline
                        ? YqTheme.emerald
                        : const Color(0xFFF59E0B),
                  ),
                ),
                const SizedBox(width: 6),
                Text(
                  telemetryLabel,
                  style: YqTheme.monoStyle(
                    color: telemetryOnline ? p.okFg : p.textSecondary,
                    fontSize: 11,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(width: 10),
          MouseRegion(
            cursor: SystemMouseCursors.click,
            onEnter: (_) => setState(() => _hovered = true),
            onExit: (_) => setState(() => _hovered = false),
            child: Material(
              color: _hovered ? p.cardHoverBg : p.cardSubtleBg,
              borderRadius: BorderRadius.circular(999),
              child: InkWell(
                key: const Key('global_quick_connect_btn'),
                borderRadius: BorderRadius.circular(999),
                hoverColor: Colors.transparent,
                onTap: widget.onOpenQuickConnect,
                child: AnimatedContainer(
                  duration: const Duration(milliseconds: 140),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 11,
                    vertical: 5.5,
                  ),
                  decoration: BoxDecoration(
                    borderRadius: BorderRadius.circular(999),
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
                        '速连搜索',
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
                          'Ctrl+K',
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
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10.5),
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
                                            : const Color(0xFFF59E0B),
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
                                : const Color(0xFFF59E0B),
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
    final dotColor = online ? YqTheme.emerald : const Color(0xFFF59E0B);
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
                            color: dotColor.withAlpha(online ? 160 : 95),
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
              '当前本机正在被远程协助控制中',
              style: TextStyle(
                color: p.warnFg,
                fontSize: 13.5,
                fontWeight: FontWeight.w700,
              ),
            ),
          ),
          FilledButton(
            style: FilledButton.styleFrom(
              backgroundColor: p.errorBorder,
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
