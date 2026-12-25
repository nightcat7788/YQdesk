import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import '../widgets/dialogs.dart';
import 'assist_screen.dart';
import 'devices_screen.dart';
import 'settings_screen.dart';

enum YqNavTab {
  assist('远程协助', Icons.connect_without_contact_rounded),
  devices('我的设备', Icons.devices_rounded),
  settings('设置', Icons.settings_rounded);

  const YqNavTab(this.label, this.icon);
  final String label;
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

    if (isDesktop) {
      return Scaffold(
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
            VerticalDivider(width: 1, thickness: 1, color: p.border),
            Expanded(
              child: Column(
                children: [
                  controlledBanner,
                  Expanded(child: body),
                ],
              ),
            ),
          ],
        ),
      );
    }

    return Scaffold(
      appBar: AppBar(
        titleSpacing: 12,
        title: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Container(
              width: 28,
              height: 28,
              decoration: BoxDecoration(
                gradient: YqTheme.uuAccentGradient,
                borderRadius: BorderRadius.circular(8),
                boxShadow: const [
                  BoxShadow(
                    color: Color(0x443370FF),
                    blurRadius: 8,
                    offset: Offset(0, 2),
                  ),
                ],
              ),
              child: const Icon(
                Icons.desktop_windows_rounded,
                color: Colors.white,
                size: 16,
              ),
            ),
            const SizedBox(width: 8),
            const Flexible(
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
      body: Column(
        children: [
          controlledBanner,
          Expanded(child: body),
        ],
      ),
      bottomNavigationBar: NavigationBar(
        key: const Key('mobile_navigation_bar'),
        selectedIndex: _currentTab.index,
        onDestinationSelected: (idx) => _selectTab(YqNavTab.values[idx]),
        destinations: YqNavTab.values
            .map(
              (tab) =>
                  NavigationDestination(icon: Icon(tab.icon), label: tab.label),
            )
            .toList(growable: false),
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
    return Container(
      width: 224,
      color: p.sidebarBg,
      padding: const EdgeInsets.fromLTRB(14, 20, 14, 16),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              Container(
                width: 38,
                height: 38,
                decoration: BoxDecoration(
                  gradient: YqTheme.uuAccentGradient,
                  borderRadius: BorderRadius.circular(11),
                  boxShadow: const [
                    BoxShadow(
                      color: Color(0x553370FF),
                      blurRadius: 12,
                      offset: Offset(0, 3),
                    ),
                  ],
                ),
                child: const Icon(
                  Icons.desktop_windows_rounded,
                  color: Colors.white,
                  size: 20,
                ),
              ),
              const SizedBox(width: 10),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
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
                              fontSize: 17,
                              fontWeight: FontWeight.w800,
                              letterSpacing: 0.3,
                            ),
                          ),
                        ),
                        const SizedBox(width: 6),
                        Container(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 5,
                            vertical: 1,
                          ),
                          decoration: BoxDecoration(
                            color: p.navActiveBg,
                            borderRadius: BorderRadius.circular(5),
                            border: Border.all(
                              color: p.navActiveBorder.withAlpha(140),
                            ),
                          ),
                          child: Text(
                            'PRO',
                            style: TextStyle(
                              color: p.navActiveFg,
                              fontSize: 9.5,
                              fontWeight: FontWeight.w800,
                            ),
                          ),
                        ),
                      ],
                    ),
                    Text(
                      '4:4:4 · 144Hz',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(color: p.textMuted, fontSize: 11),
                    ),
                  ],
                ),
              ),
            ],
          ),
          const SizedBox(height: 24),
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
          const Spacer(),
          Divider(height: 20, color: p.border.withAlpha(170)),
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
    final selected = widget.selected;
    final bg = selected
        ? p.navActiveBg
        : (_hovered ? p.cardHoverBg : Colors.transparent);
    final borderColor = selected
        ? p.navActiveBorder
        : (_hovered ? p.border : Colors.transparent);

    return MouseRegion(
      cursor: SystemMouseCursors.click,
      onEnter: (_) => setState(() => _hovered = true),
      onExit: (_) => setState(() => _hovered = false),
      child: AnimatedContainer(
        duration: const Duration(milliseconds: 160),
        curve: Curves.easeOutCubic,
        decoration: BoxDecoration(
          color: bg,
          borderRadius: BorderRadius.circular(11),
          border: Border.all(color: borderColor, width: selected ? 1.4 : 1.1),
          boxShadow: selected
              ? [
                  BoxShadow(
                    color: p.navActiveBorder.withAlpha(45),
                    blurRadius: 12,
                    offset: const Offset(0, 2),
                  ),
                ]
              : null,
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
              padding: const EdgeInsets.symmetric(horizontal: 13, vertical: 11),
              child: Row(
                children: [
                  AnimatedContainer(
                    duration: const Duration(milliseconds: 160),
                    width: 3,
                    height: selected ? 18 : 0,
                    margin: EdgeInsets.only(right: selected ? 9 : 0),
                    decoration: BoxDecoration(
                      color: p.navActiveBorder,
                      borderRadius: BorderRadius.circular(99),
                    ),
                  ),
                  Icon(
                    widget.tab.icon,
                    size: 20,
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
                        fontSize: 14,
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
              color: _hovered ? p.navActiveBorder.withAlpha(150) : p.border,
              width: 1.15,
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
                  vertical: 9,
                ),
                child: Row(
                  children: [
                    Icon(
                      _themeModeIcon(widget.themeMode),
                      size: 17,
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
              border: Border.all(color: p.border),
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
    final account = widget.account;
    final initial = account.username.trim().isNotEmpty
        ? account.username.trim().substring(0, 1).toUpperCase()
        : 'U';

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
                      : p.navActiveBorder.withAlpha(170))
                : (_hovered ? p.navActiveBorder.withAlpha(150) : p.border),
            width: 1.25,
          ),
          boxShadow: _hovered
              ? [
                  BoxShadow(
                    color: account.loggedIn
                        ? p.navActiveBorder.withAlpha(45)
                        : p.cardShadow,
                    blurRadius: 12,
                    offset: const Offset(0, 3),
                  ),
                ]
              : null,
        ),
        child: Material(
          color: Colors.transparent,
          borderRadius: BorderRadius.circular(11),
          child: InkWell(
            borderRadius: BorderRadius.circular(11),
            hoverColor: Colors.transparent,
            onTap: widget.onTap,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 10),
              child: Row(
                children: [
                  Container(
                    width: 32,
                    height: 32,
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
                      ),
                    ),
                    alignment: Alignment.center,
                    child: account.loggedIn
                        ? Text(
                            initial,
                            style: const TextStyle(
                              color: Colors.white,
                              fontSize: 13.5,
                              fontWeight: FontWeight.w800,
                            ),
                          )
                        : Icon(
                            Icons.person_outline_rounded,
                            size: 18,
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
                          account.loggedIn ? account.username : '登录 / 注册账号',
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
                                width: 7,
                                height: 7,
                                decoration: BoxDecoration(
                                  shape: BoxShape.circle,
                                  color: account.thisDeviceBound
                                      ? const Color(0xFF16A34A)
                                      : const Color(0xFFF59E0B),
                                ),
                              ),
                              const SizedBox(width: 5),
                            ],
                            Expanded(
                              child: Text(
                                account.loggedIn
                                    ? (account.thisDeviceBound ? '已绑定' : '未绑定')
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
                    ? p.navActiveBorder.withAlpha(160)
                    : p.border,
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
                                ? const Color(0xFF16A34A)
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
    final dotColor = online ? const Color(0xFF16A34A) : const Color(0xFFF59E0B);
    return Container(
      width: fullWidth ? double.infinity : null,
      padding: EdgeInsets.symmetric(
        horizontal: fullWidth ? 11 : 8,
        vertical: fullWidth ? 8 : 6,
      ),
      decoration: BoxDecoration(
        color: p.cardSubtleBg,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: p.border),
      ),
      child: Row(
        mainAxisSize: fullWidth ? MainAxisSize.max : MainAxisSize.min,
        children: [
          Container(
            width: 12,
            height: 12,
            decoration: BoxDecoration(
              shape: BoxShape.circle,
              color: dotColor.withAlpha(42),
            ),
            alignment: Alignment.center,
            child: Container(
              width: 7,
              height: 7,
              decoration: BoxDecoration(
                shape: BoxShape.circle,
                color: dotColor,
                boxShadow: [
                  BoxShadow(color: dotColor.withAlpha(110), blurRadius: 4),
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
                color: p.textSecondary,
                fontSize: 12,
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
        ],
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
        border: Border(bottom: BorderSide(color: p.warnBorder, width: 1.4)),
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
