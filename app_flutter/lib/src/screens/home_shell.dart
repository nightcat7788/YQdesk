import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../theme/yq_theme.dart';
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
        ? _BeingControlledStrip(
            onDisconnectAll: widget.bridge.disconnectAll,
          )
        : const SizedBox.shrink();

    if (isDesktop) {
      return Scaffold(
        body: Row(
          children: [
            _DesktopSidebar(
              key: const Key('desktop_sidebar'),
              currentTab: _currentTab,
              footerOnline: state.footerOnline,
              footerStatus: state.footerStatus,
              onSelectTab: (tab) => setState(() => _currentTab = tab),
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
        title: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Container(
              width: 28,
              height: 28,
              decoration: BoxDecoration(
                color: YqTheme.primary,
                borderRadius: BorderRadius.circular(8),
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
            padding: const EdgeInsets.only(right: 12),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 185),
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
        onDestinationSelected: (idx) =>
            setState(() => _currentTab = YqNavTab.values[idx]),
        destinations: YqNavTab.values
            .map(
              (tab) => NavigationDestination(
                icon: Icon(tab.icon),
                label: tab.label,
              ),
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
    required this.footerOnline,
    required this.footerStatus,
    required this.onSelectTab,
  });

  final YqNavTab currentTab;
  final bool footerOnline;
  final String footerStatus;
  final ValueChanged<YqNavTab> onSelectTab;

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
                width: 36,
                height: 36,
                decoration: BoxDecoration(
                  color: YqTheme.primary,
                  borderRadius: BorderRadius.circular(10),
                ),
                child: const Icon(
                  Icons.desktop_windows_rounded,
                  color: Colors.white,
                  size: 20,
                ),
              ),
              const SizedBox(width: 10),
              Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    'YQdesk',
                    style: TextStyle(
                      color: p.textPrimary,
                      fontSize: 17,
                      fontWeight: FontWeight.w800,
                      letterSpacing: 0.3,
                    ),
                  ),
                  Text(
                    '极速安全远控',
                    style: TextStyle(color: p.textMuted, fontSize: 11.5),
                  ),
                ],
              ),
            ],
          ),
          const SizedBox(height: 24),
          ...YqNavTab.values.map((tab) {
            final selected = tab == currentTab;
            return Padding(
              padding: const EdgeInsets.only(bottom: 6),
              child: Material(
                color: selected ? p.navActiveBg : Colors.transparent,
                borderRadius: BorderRadius.circular(11),
                child: InkWell(
                  key: Key('nav_item_${tab.name}'),
                  borderRadius: BorderRadius.circular(11),
                  onTap: () => onSelectTab(tab),
                  child: Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 13,
                      vertical: 11,
                    ),
                    decoration: BoxDecoration(
                      borderRadius: BorderRadius.circular(11),
                      border: Border.all(
                        color: selected
                            ? p.navActiveBorder
                            : Colors.transparent,
                        width: 1.4,
                      ),
                    ),
                    child: Row(
                      children: [
                        Icon(
                          tab.icon,
                          size: 20,
                          color: selected ? p.navActiveFg : p.textSecondary,
                        ),
                        const SizedBox(width: 11),
                        Text(
                          tab.label,
                          style: TextStyle(
                            color: selected ? p.navActiveFg : p.textPrimary,
                            fontSize: 14,
                            fontWeight: selected
                                ? FontWeight.w700
                                : FontWeight.w500,
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            );
          }),
          const Spacer(),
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
    return Container(
      width: fullWidth ? double.infinity : null,
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
      decoration: BoxDecoration(
        color: p.cardSubtleBg,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: p.border),
      ),
      child: Row(
        mainAxisSize: fullWidth ? MainAxisSize.max : MainAxisSize.min,
        children: [
          Container(
            width: 8,
            height: 8,
            decoration: BoxDecoration(
              shape: BoxShape.circle,
              color: online ? const Color(0xFF16A34A) : const Color(0xFFF59E0B),
            ),
          ),
          const SizedBox(width: 8),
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
