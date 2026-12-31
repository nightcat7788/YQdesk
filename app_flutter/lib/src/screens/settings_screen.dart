import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/support_summary.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import '../widgets/connection_trace_panel.dart';
import '../widgets/status_banner.dart';

enum YqSettingsSection {
  machine('本机信息', Icons.computer_rounded),
  general('常规', Icons.tune_rounded),
  security('安全', Icons.verified_user_rounded),
  network('网络', Icons.hub_rounded),
  about('关于', Icons.info_outline_rounded);

  const YqSettingsSection(this.label, this.icon);
  final String label;
  final IconData icon;
}

class SettingsScreen extends StatefulWidget {
  const SettingsScreen({
    super.key,
    required this.bridge,
    required this.themeMode,
    required this.onThemeModeChanged,
    required this.section,
    required this.onSectionChanged,
  });

  final YqFfiBridge bridge;
  final ThemeMode themeMode;
  final ValueChanged<ThemeMode> onThemeModeChanged;
  final YqSettingsSection section;
  final ValueChanged<YqSettingsSection> onSectionChanged;

  @override
  State<SettingsScreen> createState() => SettingsScreenState();
}

class SettingsScreenState extends State<SettingsScreen> {
  final _gnbAnchor = GlobalKey();
  final _doctorAnchor = GlobalKey();
  final _routeAnchor = GlobalKey();

  void showGnbSection({required bool route}) {
    final target = (route ? _routeAnchor : _gnbAnchor).currentContext;
    if (target != null) {
      Scrollable.ensureVisible(
        target,
        duration: const Duration(milliseconds: 220),
      );
    }
  }

  late final TextEditingController _aliasController;
  late final TextEditingController _serverUrlController;
  late final TextEditingController _regCodeController;
  final TextEditingController _newPasswordController = TextEditingController();
  final TextEditingController _confirmPasswordController =
      TextEditingController();
  late final TextEditingController _gnbRoomIdController;
  final TextEditingController _gnbPasscodeController = TextEditingController();
  late final TextEditingController _gnbConfDirController;
  late final TextEditingController _gnbIndexAddrController;

  Timer? _recoveryPoll;
  YqCommandResult? _recovery;
  bool? _recoveryBlocked;

  bool _showRegCode = false;
  bool _showNewPassword = false;
  bool _showGnbPasscode = false;
  bool _aliasDirty = false;
  String? _aliasError;
  String? _aliasConfirmation;
  bool _networkDirty = false;
  bool _invalidDirectory = false;
  bool _securityDirty = false;
  bool _gnbDirty = false;
  String? _diagExportMessage;
  bool _diagExportError = false;
  String _diagExportPath = '';
  late String _gnbMode;
  late bool _authCode;
  late bool _authPrompt;
  late bool _authDual;
  late int _refreshMode;
  late bool _allowTerminal;

  bool get hasUnsavedChanges =>
      _aliasDirty ||
      _networkDirty ||
      _securityDirty ||
      _gnbDirty ||
      _newPasswordController.text.isNotEmpty ||
      _confirmPasswordController.text.isNotEmpty;

  @override
  void initState() {
    super.initState();
    final st = widget.bridge.state;
    _aliasController = TextEditingController(text: _savedAlias(st));
    _serverUrlController = TextEditingController(text: st.serverUrl);
    _regCodeController = TextEditingController(text: st.registrationCode);
    _gnbMode = st.gnb.mode;
    _gnbRoomIdController = TextEditingController(text: st.gnb.roomId);
    _gnbConfDirController = TextEditingController(text: st.gnb.customConfDir);
    _gnbIndexAddrController = TextEditingController(
      text: st.gnb.indexAddr.isNotEmpty
          ? st.gnb.indexAddr
          : kYqDefaultGnbIndexAddr,
    );
    _syncSecurityFromState(st.security);
    _syncDisplayRecovery();
  }

  @override
  void didUpdateWidget(covariant SettingsScreen oldWidget) {
    super.didUpdateWidget(oldWidget);
    _syncDisplayRecovery(bridgeChanged: oldWidget.bridge != widget.bridge);
    final st = widget.bridge.state;
    if (!_aliasDirty) {
      final nextAlias = _savedAlias(st);
      if (_aliasController.text != nextAlias) {
        _aliasController.text = nextAlias;
        _aliasConfirmation = null;
      }
    }
    if (!_networkDirty) {
      if (_serverUrlController.text != st.serverUrl) {
        _serverUrlController.text = st.serverUrl;
      }
      if (_regCodeController.text != st.registrationCode) {
        _regCodeController.text = st.registrationCode;
      }
    }
    if (!_securityDirty) {
      _syncSecurityFromState(st.security);
    }
    if (!_gnbDirty) {
      _syncGnbFromState(st.gnb);
    }
  }

  void _syncGnbFromState(YqGnbState gnb) {
    _gnbMode = gnb.mode;
    if (_gnbRoomIdController.text != gnb.roomId) {
      _gnbRoomIdController.text = gnb.roomId;
    }
    if (_gnbConfDirController.text != gnb.customConfDir) {
      _gnbConfDirController.text = gnb.customConfDir;
    }
    final nextIndex = gnb.indexAddr.isNotEmpty
        ? gnb.indexAddr
        : kYqDefaultGnbIndexAddr;
    if (_gnbIndexAddrController.text != nextIndex) {
      _gnbIndexAddrController.text = nextIndex;
    }
  }

  void _syncSecurityFromState(YqSecurityState sec) {
    _authCode = sec.authCode;
    _authPrompt = sec.authPrompt;
    _authDual = sec.authDual;
    _refreshMode = sec.refreshMode;
    _allowTerminal = sec.allowTerminal;
  }

  @override
  void dispose() {
    _recoveryPoll?.cancel();
    _aliasController.dispose();
    _serverUrlController.dispose();
    _regCodeController.dispose();
    _newPasswordController.dispose();
    _confirmPasswordController.dispose();
    _gnbRoomIdController.dispose();
    _gnbPasscodeController.dispose();
    _gnbConfDirController.dispose();
    _gnbIndexAddrController.dispose();
    super.dispose();
  }

  String _savedAlias(YqState state) =>
      state.machineAlias.isNotEmpty ? state.machineAlias : state.deviceName;

  void _saveAlias() {
    final res = widget.bridge.saveAlias(_aliasController.text.trim());
    if (!mounted) return;
    setState(() {
      _aliasDirty = !res.ok;
      _aliasError = res.ok
          ? null
          : (res.message.isEmpty ? '设备别名保存失败，请重试' : res.message);
      _aliasConfirmation = res.ok
          ? (widget.bridge.state.aliasStatus.isNotEmpty
                ? widget.bridge.state.aliasStatus
                : '已保存设备别名')
          : null;
    });
  }

  void _networkEdited(String _) {
    final state = widget.bridge.state;
    final changed =
        _serverUrlController.text != state.serverUrl ||
        _regCodeController.text != state.registrationCode;
    setState(() {
      _networkDirty = changed;
      _invalidDirectory = false;
    });
  }

  void _saveNetwork({bool restoreDefault = false}) {
    final url = restoreDefault
        ? kYqBuiltinServerUrl
        : _serverUrlController.text.trim();
    if (url.isNotEmpty && !isDirectoryAddress(url)) {
      setState(() => _invalidDirectory = true);
      return;
    }
    final result = widget.bridge.saveNetwork(
      serverUrl: url,
      registrationCode: restoreDefault || url.isEmpty
          ? ''
          : _regCodeController.text.trim(),
    );
    if (!mounted) return;
    if (result.ok) {
      setState(() {
        _networkDirty = false;
        _invalidDirectory = false;
        _showRegCode = false;
        if (restoreDefault || url.isEmpty) {
          _serverUrlController.text = url;
          _regCodeController.clear();
        }
      });
    } else if (widget.bridge.state.networkStatus.isEmpty) {
      ScaffoldMessenger.of(context)
        ..hideCurrentSnackBar()
        ..showSnackBar(
          SnackBar(
            content: Text(
              result.message.isNotEmpty ? result.message : '网络设置保存失败，请检查后重试',
            ),
          ),
        );
    }
  }

  void _editSecurity(VoidCallback edit) {
    final saved = widget.bridge.state.security;
    setState(() {
      edit();
      _securityDirty =
          _authCode != saved.authCode ||
          _authPrompt != saved.authPrompt ||
          _authDual != saved.authDual ||
          _refreshMode != saved.refreshMode ||
          _allowTerminal != saved.allowTerminal;
    });
  }

  void _saveSecurity({bool? autoTrust, bool? requirePassword}) {
    // Account switches take effect immediately. The policy card has its
    // own Save button and must remain a draft when either switch is used.
    final accountOnly = autoTrust != null || requirePassword != null;
    final saved = widget.bridge.state.security;
    final res = widget.bridge.saveSecurity(
      authCode: accountOnly ? saved.authCode : _authCode,
      authPrompt: accountOnly ? saved.authPrompt : _authPrompt,
      authDual: accountOnly ? saved.authDual : _authDual,
      refreshMode: accountOnly ? saved.refreshMode : _refreshMode,
      allowTerminal: accountOnly ? saved.allowTerminal : _allowTerminal,
      accountAutoTrust: autoTrust ?? saved.accountAutoTrust,
      accountRequirePassword: requirePassword ?? saved.accountRequirePassword,
    );
    if (!mounted) return;
    if (!accountOnly && res.ok) setState(() => _securityDirty = false);
    final fallback = res.ok
        ? (accountOnly ? '同账号互信设置已保存' : '安全策略已保存')
        : '保存失败，请重试';
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(
        SnackBar(
          content: Text(res.message.isNotEmpty ? res.message : fallback),
        ),
      );
  }

  Widget _discardButton(String name, VoidCallback discard) => TextButton.icon(
    key: Key('discard_${name}_button'),
    onPressed: () => setState(discard),
    icon: const Icon(Icons.undo_rounded, size: 17),
    label: const Text('撤销更改'),
  );

  Widget _unsavedBadge(String name) {
    final p = YqTheme.paletteOf(context);
    return Container(
      key: Key('${name}_unsaved_badge'),
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
      decoration: BoxDecoration(
        color: p.warnBg,
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: p.warnBorder),
      ),
      child: Text(
        '未保存更改',
        style: TextStyle(
          color: p.warnFg,
          fontSize: 11.5,
          fontWeight: FontWeight.w700,
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isWide =
        MediaQuery.sizeOf(context).width >= YqTheme.desktopBreakpoint;

    return Padding(
      padding: EdgeInsets.all(isWide ? 24 : 14),
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 1080),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                '设置',
                style: TextStyle(
                  color: p.textPrimary,
                  fontSize: 22,
                  fontWeight: FontWeight.w800,
                ),
              ),
              const SizedBox(height: 16),
              if (!isWide) ...[
                SingleChildScrollView(
                  scrollDirection: Axis.horizontal,
                  child: Row(
                    children: YqSettingsSection.values
                        .map(
                          (sec) => Padding(
                            padding: const EdgeInsets.only(right: 8),
                            child: _SectionTabButton(
                              section: sec,
                              selected: widget.section == sec,
                              compact: true,
                              onTap: () => widget.onSectionChanged(sec),
                            ),
                          ),
                        )
                        .toList(growable: false),
                  ),
                ),
                const SizedBox(height: 16),
                Expanded(
                  child: SingleChildScrollView(
                    child: _buildCurrentSection(context),
                  ),
                ),
              ] else
                Expanded(
                  child: Row(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      SizedBox(
                        width: 204,
                        child: SingleChildScrollView(
                          child: Container(
                            key: const Key('settings_subnav_island'),
                            decoration: BoxDecoration(
                              color: p.cardBg,
                              gradient: YqTheme.glassCardGradient(
                                Theme.of(context).brightness == Brightness.dark,
                              ),
                              borderRadius: BorderRadius.circular(16),
                              border: Border.all(color: p.border, width: 1.0),
                              boxShadow: [
                                BoxShadow(
                                  color: p.cardShadow.withAlpha(
                                    Theme.of(context).brightness ==
                                            Brightness.dark
                                        ? 90
                                        : 20,
                                  ),
                                  blurRadius: 16,
                                  offset: const Offset(0, 4),
                                ),
                              ],
                            ),
                            child: ClipRRect(
                              borderRadius: BorderRadius.circular(16),
                              child: Stack(
                                children: [
                                  Padding(
                                    padding: const EdgeInsets.all(10),
                                    child: Column(
                                      mainAxisSize: MainAxisSize.min,
                                      children: YqSettingsSection.values
                                          .map(
                                            (sec) => Padding(
                                              padding: const EdgeInsets.only(
                                                bottom: 4,
                                              ),
                                              child: _SectionTabButton(
                                                section: sec,
                                                selected: widget.section == sec,
                                                compact: false,
                                                onTap: () => widget
                                                    .onSectionChanged(sec),
                                              ),
                                            ),
                                          )
                                          .toList(growable: false),
                                    ),
                                  ),
                                  Positioned(
                                    top: 0,
                                    left: 0,
                                    right: 0,
                                    child: IgnorePointer(
                                      child: Container(
                                        height: 1,
                                        color: YqTheme.glassSpecularHighlight(
                                          Theme.of(context).brightness ==
                                              Brightness.dark,
                                        ),
                                      ),
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          ),
                        ),
                      ),
                      const SizedBox(width: 20),
                      Expanded(
                        child: SingleChildScrollView(
                          child: _buildCurrentSection(context),
                        ),
                      ),
                    ],
                  ),
                ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildCurrentSection(BuildContext context) {
    final state = widget.bridge.state;
    switch (widget.section) {
      case YqSettingsSection.machine:
        return _buildMachineSection(context, state);
      case YqSettingsSection.general:
        return _buildGeneralSection(context, state);
      case YqSettingsSection.security:
        return _buildSecuritySection(context, state);
      case YqSettingsSection.network:
        return _buildNetworkSection(context, state);
      case YqSettingsSection.about:
        return _buildAboutSection(context);
    }
  }

  Widget _buildMachineSection(BuildContext context, YqState state) {
    final p = YqTheme.paletteOf(context);
    return YqSectionCard(
      title: '本机信息',
      subtitle: '配置该设备在目录服务器与伙伴列表中显示的易读别名',
      trailing: _aliasDirty ? _unsavedBadge('alias') : null,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Container(
            width: double.infinity,
            padding: const EdgeInsets.all(14),
            decoration: BoxDecoration(
              color: p.cardSubtleBg,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: p.border),
            ),
            child: Wrap(
              spacing: 12,
              runSpacing: 6,
              alignment: WrapAlignment.spaceBetween,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                Text(
                  '本机设备 ID',
                  style: TextStyle(
                    color: p.textSecondary,
                    fontSize: 13,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                SelectableText(
                  state.formattedDeviceId,
                  style: YqTheme.monoStyle(
                    color: p.textPrimary,
                    fontSize: 16,
                    fontWeight: FontWeight.w800,
                    letterSpacing: 0.8,
                  ),
                ),
              ],
            ),
          ),
          if (state.deviceHealth.trim().isNotEmpty) ...[
            const SizedBox(height: 10),
            Container(
              key: const Key('settings_local_device_health'),
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 11),
              decoration: BoxDecoration(
                color: p.cardSubtleBg,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(color: p.border),
              ),
              child: Row(
                children: [
                  Icon(Icons.memory_rounded, size: 17, color: p.infoFg),
                  const SizedBox(width: 8),
                  Text(
                    '硬件状态',
                    style: TextStyle(
                      color: p.textSecondary,
                      fontSize: 12.5,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  const SizedBox(width: 12),
                  Expanded(
                    child: Text(
                      state.deviceHealth.trim(),
                      textAlign: TextAlign.right,
                      maxLines: 2,
                      overflow: TextOverflow.ellipsis,
                      style: YqTheme.monoStyle(
                        color: p.textPrimary,
                        fontSize: 12.5,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ],
          const SizedBox(height: 16),
          TextField(
            key: const Key('machine_alias_field'),
            controller: _aliasController,
            onChanged: (value) {
              final changed = value != _savedAlias(widget.bridge.state);
              if (_aliasError == null && changed == _aliasDirty) return;
              setState(() {
                _aliasDirty = changed;
                _aliasError = null;
                _aliasConfirmation = null;
              });
            },
            onSubmitted: (_) => _saveAlias(),
            decoration: InputDecoration(
              labelText: '设备别名',
              hintText: '例如：办公室主力机',
              prefixIcon: const Icon(Icons.badge_outlined, size: 20),
              errorText: _aliasError,
            ),
          ),
          const SizedBox(height: 14),
          Wrap(
            spacing: 8,
            runSpacing: 6,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              FilledButton.icon(
                key: const Key('save_alias_button'),
                onPressed: _saveAlias,
                icon: const Icon(Icons.save_rounded, size: 17),
                label: const Text('保存设备别名'),
              ),
              if (_aliasDirty)
                _discardButton('alias', () {
                  _aliasController.text = _savedAlias(widget.bridge.state);
                  _aliasDirty = false;
                  _aliasError = null;
                }),
            ],
          ),
          if (_aliasConfirmation != null) ...[
            const SizedBox(height: 12),
            YqStatusBanner(
              kind: YqNetworkStatusKind.ok,
              message: _aliasConfirmation!,
            ),
          ],
        ],
      ),
    );
  }

  Widget _buildGeneralSection(BuildContext context, YqState state) {
    final p = YqTheme.paletteOf(context);
    return Column(
      children: [
        YqSectionCard(
          title: '外观与主题',
          subtitle: '支持高对比度浅色 / 深色 / 跟随系统三态主题，默认钛黑深色并自动保存偏好',
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                '主题模式',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 13,
                  fontWeight: FontWeight.w600,
                ),
              ),
              const SizedBox(height: 10),
              YqSegmentedPills<ThemeMode>(
                key: const Key('theme_mode_switcher'),
                value: widget.themeMode,
                onChanged: widget.onThemeModeChanged,
                options: const [
                  YqPillOption(
                    value: ThemeMode.system,
                    label: '跟随系统',
                    icon: Icons.brightness_auto_rounded,
                  ),
                  YqPillOption(
                    value: ThemeMode.light,
                    label: '浅色',
                    icon: Icons.light_mode_rounded,
                  ),
                  YqPillOption(
                    value: ThemeMode.dark,
                    label: '深色',
                    icon: Icons.dark_mode_rounded,
                  ),
                ],
              ),
            ],
          ),
        ),
        const SizedBox(height: 16),
        YqSectionCard(
          key: const Key('settings_stream_prefs_card'),
          title: '默认串流与手柄偏好',
          subtitle: '配置发起远控会话时的默认色彩采样、刷新率档位与 XInput 手柄透传',
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                '默认色彩采样模式',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 13,
                  fontWeight: FontWeight.w600,
                ),
              ),
              const SizedBox(height: 8),
              YqSegmentedPills<YqColorMode>(
                key: const Key('settings_default_color_switcher'),
                value: widget.bridge.defaultColorMode,
                onChanged: (mode) =>
                    widget.bridge.setDefaultStreamPreferences(colorMode: mode),
                options: const [
                  YqPillOption(
                    value: YqColorMode.yuv420,
                    label: 'YUV 4:2:0 均衡',
                    icon: Icons.speed_rounded,
                  ),
                  YqPillOption(
                    value: YqColorMode.yuv444,
                    label: 'YUV 4:4:4 真彩无损',
                    icon: Icons.auto_awesome_rounded,
                  ),
                ],
              ),
              const SizedBox(height: 14),
              Text(
                '默认目标帧率',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 13,
                  fontWeight: FontWeight.w600,
                ),
              ),
              const SizedBox(height: 8),
              YqSegmentedPills<int>(
                key: const Key('settings_default_fps_switcher'),
                value: widget.bridge.defaultTargetFps,
                onChanged: (fps) =>
                    widget.bridge.setDefaultStreamPreferences(targetFps: fps),
                options: const [
                  YqPillOption(value: 60, label: '60 Hz'),
                  YqPillOption(value: 120, label: '120 Hz'),
                  YqPillOption(value: 144, label: '144 Hz'),
                ],
              ),
              const SizedBox(height: 10),
              SwitchListTile(
                key: const Key('settings_default_gamepad_switch'),
                contentPadding: EdgeInsets.zero,
                title: Text(
                  '连接后自动开启 XInput 手柄透传',
                  style: TextStyle(
                    color: p.textPrimary,
                    fontSize: 14.5,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                subtitle: Text(
                  '自动将本机连接的 Xbox / XInput 手柄或虚拟手柄映射透传至被控端',
                  style: TextStyle(color: p.textSecondary, fontSize: 12.5),
                ),
                value: widget.bridge.defaultGamepadAutoEnable,
                onChanged: (v) => widget.bridge.setDefaultStreamPreferences(
                  gamepadAutoEnable: v,
                ),
              ),
            ],
          ),
        ),
        const SizedBox(height: 16),
        _buildVddCard(context, state.vdd),
        const SizedBox(height: 16),
        _buildAiSkillCard(context, state.aiSkill),
        const SizedBox(height: 16),
        YqSectionCard(
          title: '被控端显示',
          subtitle: '控制本机被远端接入时的桌面顶部安全提示条',
          child: SwitchListTile(
            contentPadding: EdgeInsets.zero,
            title: Text(
              '显示被控顶部提示条',
              style: TextStyle(
                color: p.textPrimary,
                fontSize: 14.5,
                fontWeight: FontWeight.w600,
              ),
            ),
            subtitle: Text(
              '当本机正在被远程协助时，在屏幕顶部醒目显示远控方名称与一键断开入口',
              style: TextStyle(color: p.textSecondary, fontSize: 12.5),
            ),
            value: state.overlayShow,
            onChanged: (v) => widget.bridge.setOverlayShow(v),
          ),
        ),
      ],
    );
  }

  // Only query on entry, explicit refresh or a change in local availability.
  // Bridge commands can notify listeners, so don't dispatch during build.
  void _syncDisplayRecovery({bool bridgeChanged = false}) {
    final state = widget.bridge.state;
    final blocked =
        defaultTargetPlatform == TargetPlatform.windows &&
            widget.section == YqSettingsSection.general
        ? state.beingControlled || state.vdd.busy
        : null;
    if (!bridgeChanged && blocked == _recoveryBlocked) return;
    _recoveryBlocked = blocked;
    _recoveryPoll?.cancel();
    _recovery = null;
    if (blocked != null) {
      WidgetsBinding.instance.addPostFrameCallback(
        (_) => _readDisplayRecovery(),
      );
    }
  }

  bool get _recovering => _recovery?.raw['busy'] == true;
  bool get _canRecover =>
      _recoveryBlocked == false &&
      !_recovering &&
      _recovery?.raw['canRetry'] == true;

  void _readDisplayRecovery() {
    if (!mounted || _recoveryBlocked == null) return;
    _showDisplayRecovery(
      widget.bridge.displayRecoveryStatus(),
      wasRunning: _recovering,
    );
  }

  void _showDisplayRecovery(
    YqCommandResult result, {
    required bool wasRunning,
  }) {
    _recoveryPoll?.cancel();
    final raw = result.raw;
    final pending = raw['supported'] == true && raw['pending'] == true;
    setState(() => _recovery = pending ? result : null);
    if (_recovering) {
      _recoveryPoll = Timer(
        const Duration(milliseconds: 400),
        _readDisplayRecovery,
      );
    } else if (wasRunning && !pending) {
      final restored = result.ok && raw['restored'] == true;
      final fallback = restored ? '本机显示布局已恢复' : '未能确认恢复结果，请重新检测';
      ScaffoldMessenger.of(context)
        ..hideCurrentSnackBar()
        ..showSnackBar(
          SnackBar(
            content: Text(
              result.message.isNotEmpty ? result.message : fallback,
            ),
          ),
        );
    }
  }

  Future<void> _confirmDisplayRecovery() async {
    final current = _recovery;
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('恢复本机显示布局？'),
        content: const Text('将尝试恢复远控前的显示设置，屏幕可能短暂闪烁。请先接好原来的显示器和扩展坞。'),
        actions: [
          TextButton(
            autofocus: true,
            onPressed: () => Navigator.of(context).pop(false),
            child: const Text('取消'),
          ),
          FilledButton(
            key: const Key('display_recovery_confirm'),
            onPressed: () => Navigator.of(context).pop(true),
            child: const Text('确认恢复'),
          ),
        ],
      ),
    );
    if (!mounted || confirmed != true || current != _recovery || !_canRecover) {
      return;
    }
    _showDisplayRecovery(
      widget.bridge.retryDisplayRecovery(),
      wasRunning: true,
    );
  }

  Widget _displayRecoveryBanner(YqCommandResult result) {
    final raw = result.raw;
    final failures = raw['failedAttempts'];
    final count = failures is int && failures > 0 ? '（已失败 $failures 次）' : '';
    final message = result.message.trim();
    return YqStatusBanner(
      key: const Key('display_recovery_banner'),
      kind: result.ok ? YqNetworkStatusKind.info : YqNetworkStatusKind.error,
      title: _recovering ? null : '本机显示布局待恢复$count',
      message: [
        if (raw['paused'] == true && !message.contains('暂停') && !_recovering)
          '已暂停自动恢复。',
        if (message.isNotEmpty)
          message
        else
          _recovering ? '正在恢复本机显示布局…' : '请接好原来的显示器后重新检测。',
      ].join(),
    );
  }

  Widget _buildVddCard(BuildContext context, YqVddState vdd) {
    final p = YqTheme.paletteOf(context);
    final backendLabel = vdd.backend.trim().isNotEmpty
        ? vdd.backend.trim()
        : 'MttVDD';
    final badgeLabel = vdd.busy
        ? '正在下载/安装驱动…'
        : (vdd.installed ? '已就绪 · $backendLabel' : '未安装虚拟屏驱动');
    final badgeBg = vdd.busy
        ? p.infoBg
        : (vdd.installed ? p.okBg : p.cardSubtleBg);
    final badgeBorder = vdd.busy
        ? p.infoBorder
        : (vdd.installed ? p.okBorder : p.borderStrong);
    final badgeFg = vdd.busy
        ? p.infoFg
        : (vdd.installed ? p.okFg : p.textSecondary);
    final badgeIcon = vdd.busy
        ? Icons.downloading_rounded
        : (vdd.installed ? Icons.check_circle_rounded : Icons.monitor_rounded);

    final msg = vdd.statusMessage.trim();
    final bannerKind =
        (msg.contains('失败') ||
            msg.contains('错误') ||
            msg.contains('拒绝') ||
            msg.contains('不匹配') ||
            msg.contains('超时'))
        ? YqNetworkStatusKind.error
        : (vdd.installed && !vdd.busy
              ? YqNetworkStatusKind.ok
              : YqNetworkStatusKind.info);

    return YqSectionCard(
      key: const Key('settings_vdd_card'),
      title: '虚拟显示器与无屏远控',
      subtitle: '支持主控自适应零黑边分辨率、无显示器/合盖主机保底远控与无线扩展副屏；本地离线包优先，缺失时自动下载 SHA-256 校验的开源签名 MttVDD 驱动',
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Container(
            key: const Key('vdd_status_badge'),
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 7),
            decoration: BoxDecoration(
              color: badgeBg,
              borderRadius: BorderRadius.circular(999),
              border: Border.all(color: badgeBorder, width: 1.3),
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(badgeIcon, size: 16, color: badgeBorder),
                const SizedBox(width: 8),
                Flexible(
                  child: Text(
                    badgeLabel,
                    style: TextStyle(
                      color: badgeFg,
                      fontSize: 12.5,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
              ],
            ),
          ),
          if (msg.isNotEmpty) ...[
            const SizedBox(height: 12),
            YqStatusBanner(
              key: const Key('vdd_status_banner'),
              kind: bannerKind,
              message: msg,
            ),
          ],
          if (_recovery case final result?) ...[
            const SizedBox(height: 12),
            _displayRecoveryBanner(result),
          ],
          const SizedBox(height: 14),
          Wrap(
            spacing: 10,
            runSpacing: 10,
            children: [
              if (_canRecover)
                FilledButton.icon(
                  key: const Key('display_recovery_retry'),
                  onPressed: _confirmDisplayRecovery,
                  icon: const Icon(Icons.restore_rounded, size: 17),
                  label: const Text('恢复显示布局'),
                ),
              OutlinedButton.icon(
                key: const Key('vdd_refresh_btn'),
                onPressed: vdd.busy
                    ? null
                    : () {
                        widget.bridge.vddRefresh();
                        _readDisplayRecovery();
                      },
                icon: const Icon(Icons.refresh_rounded, size: 17),
                label: const Text('重新检测'),
              ),
              if (!vdd.installed || vdd.busy)
                FilledButton.icon(
                  key: const Key('vdd_install_btn'),
                  onPressed: vdd.busy || _recovering
                      ? null
                      : () => widget.bridge.vddInstall(),
                  icon: vdd.busy
                      ? _buildSpinner(p.textMuted)
                      : const Icon(
                          Icons.download_for_offline_rounded,
                          size: 17,
                        ),
                  label: Text(vdd.busy ? '正在下载/安装…' : '安装驱动'),
                ),
            ],
          ),
        ],
      ),
    );
  }

  void _copyAiCliPath(String rawPath) {
    final trimmed = rawPath.trim();
    if (trimmed.isEmpty) return;
    Clipboard.setData(ClipboardData(text: trimmed));
    if (!mounted) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(
        SnackBar(
          content: Text('已复制 CLI 路径：$trimmed'),
          duration: const Duration(seconds: 2),
        ),
      );
  }

  Widget _buildAiSkillCard(BuildContext context, YqAiSkillState ai) {
    final p = YqTheme.paletteOf(context);
    final hasInstalled = ai.installedTargets.isNotEmpty;
    final trimmedCliPath = ai.cliPath.trim();
    final hasCliPath = trimmedCliPath.isNotEmpty;
    final auditText = ai.lastAuditSummary.trim();
    final statusMsg = ai.statusMessage.trim();
    final bannerKind = ai.resolvedStatusKind;

    final cliBadgeBg = ai.cliFound ? p.okBg : p.warnBg;
    final cliBadgeBorder = ai.cliFound ? p.okBorder : p.warnBorder;
    final cliBadgeFg = ai.cliFound ? p.okFg : p.warnFg;
    final cliBadgeIcon = ai.cliFound
        ? Icons.check_circle_rounded
        : Icons.warning_amber_rounded;
    final cliBadgeLabel = ai.cliFound ? 'yq-cli 已就绪' : '未检测到 yq-cli';

    const quickCommands = <String>[
      'yq-cli devices',
      'yq-cli shot',
      'yq-cli ui tree',
    ];

    Widget buildOutlinedAction({
      required Key key,
      required String label,
      required IconData icon,
      required VoidCallback? onPressed,
    }) {
      return OutlinedButton(
        key: key,
        onPressed: onPressed,
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(icon, size: 17),
            const SizedBox(width: 8),
            Flexible(child: Text(label, softWrap: true)),
          ],
        ),
      );
    }

    return YqSectionCard(
      key: const Key('settings_ai_skill_card'),
      title: 'AI Agent 与命令行集成',
      subtitle: '通过独立 yq-cli 命令行实现同账号免密直连、无焦点 UI Automation 桌面操控与截屏，并一键配置 Claude Code、Codex 与 Antigravity 技能包',
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Wrap(
            spacing: 8,
            runSpacing: 8,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Container(
                key: const Key('ai_skill_cli_badge'),
                padding: const EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: 7,
                ),
                decoration: BoxDecoration(
                  color: cliBadgeBg,
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: cliBadgeBorder, width: 1.3),
                ),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Icon(cliBadgeIcon, size: 16, color: cliBadgeBorder),
                    const SizedBox(width: 8),
                    Flexible(
                      child: Text(
                        cliBadgeLabel,
                        style: TextStyle(
                          color: cliBadgeFg,
                          fontSize: 12.5,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                  ],
                ),
              ),
              if (!hasInstalled)
                Container(
                  key: const Key('ai_skill_targets_empty_badge'),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 11,
                    vertical: 6.5,
                  ),
                  decoration: BoxDecoration(
                    color: p.cardSubtleBg,
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(color: p.border, width: 1.2),
                  ),
                  child: Text(
                    '尚未安装 AI Skill',
                    style: TextStyle(
                      color: p.textMuted,
                      fontSize: 12,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                )
              else
                ...ai.installedTargets.map(
                  (target) => Container(
                    key: Key('ai_skill_target_badge_$target'),
                    padding: const EdgeInsets.symmetric(
                      horizontal: 11,
                      vertical: 6.5,
                    ),
                    decoration: BoxDecoration(
                      color: p.navActiveBg,
                      borderRadius: BorderRadius.circular(999),
                      border: Border.all(color: p.navActiveBorder, width: 1.25),
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Icon(
                          Icons.auto_awesome_rounded,
                          size: 14,
                          color: p.navActiveFg,
                        ),
                        const SizedBox(width: 6),
                        Flexible(
                          child: Text(
                            target,
                            overflow: TextOverflow.ellipsis,
                            style: TextStyle(
                              color: p.navActiveFg,
                              fontSize: 12,
                              fontWeight: FontWeight.w700,
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
            ],
          ),
          const SizedBox(height: 12),
          Container(
            key: const Key('ai_skill_cli_path_box'),
            width: double.infinity,
            padding: const EdgeInsets.symmetric(horizontal: 13, vertical: 11),
            decoration: BoxDecoration(
              color: p.cardSubtleBg,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: p.border),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  'CLI 可执行文件路径',
                  style: TextStyle(
                    color: p.textMuted,
                    fontSize: 11.5,
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 4),
                SelectableText(
                  hasCliPath ? trimmedCliPath : '未检测到本机 yq-cli 可执行文件路径',
                  style: YqTheme.monoStyle(
                    color: hasCliPath ? p.textPrimary : p.textMuted,
                    fontSize: 12.5,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                const SizedBox(height: 10),
                Text(
                  '快速命令示例',
                  style: TextStyle(
                    color: p.textMuted,
                    fontSize: 11.5,
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 6),
                Wrap(
                  key: const Key('ai_skill_quick_commands'),
                  spacing: 8,
                  runSpacing: 6,
                  children: quickCommands
                      .map(
                        (cmd) => Container(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 9,
                            vertical: 4,
                          ),
                          decoration: BoxDecoration(
                            color: p.cardBg,
                            borderRadius: BorderRadius.circular(7),
                            border: Border.all(color: p.border),
                          ),
                          child: Text(
                            cmd,
                            style: YqTheme.monoStyle(
                              color: p.textSecondary,
                              fontSize: 12,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                        ),
                      )
                      .toList(growable: false),
                ),
              ],
            ),
          ),
          if (auditText.isNotEmpty) ...[
            const SizedBox(height: 12),
            Container(
              key: const Key('ai_skill_audit_strip'),
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 13, vertical: 10),
              decoration: BoxDecoration(
                color: p.cardSubtleBg,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(
                  color: p.infoBorder.withAlpha(150),
                  width: 1.2,
                ),
              ),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Padding(
                    padding: const EdgeInsets.only(top: 1),
                    child: Icon(
                      Icons.policy_rounded,
                      size: 17,
                      color: p.infoFg,
                    ),
                  ),
                  const SizedBox(width: 9),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          '最近一次被控 AI / CLI 审计记录',
                          style: TextStyle(
                            color: p.textSecondary,
                            fontSize: 11.5,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                        const SizedBox(height: 3),
                        Text(
                          auditText,
                          style: YqTheme.monoStyle(
                            color: p.textPrimary,
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                      ],
                    ),
                  ),
                ],
              ),
            ),
          ],
          if (statusMsg.isNotEmpty &&
              bannerKind != YqNetworkStatusKind.none) ...[
            const SizedBox(height: 12),
            YqStatusBanner(
              key: const Key('ai_skill_status_banner'),
              kind: bannerKind,
              message: statusMsg,
            ),
          ],
          const SizedBox(height: 14),
          Wrap(
            spacing: 10,
            runSpacing: 10,
            children: [
              _buildPrimaryActionBtn(
                context,
                key: const Key('ai_skill_install_btn'),
                label: hasInstalled ? '重新同步 AI Skill' : '一键安装 AI Skill',
                icon: hasInstalled
                    ? Icons.sync_rounded
                    : Icons.auto_fix_high_rounded,
                busy: ai.busy,
                onPressed: () => widget.bridge.installAiSkill(),
              ),
              buildOutlinedAction(
                key: const Key('ai_skill_copy_cli_btn'),
                label: '复制 CLI 路径',
                icon: Icons.copy_rounded,
                onPressed: hasCliPath
                    ? () => _copyAiCliPath(trimmedCliPath)
                    : null,
              ),
              buildOutlinedAction(
                key: const Key('ai_skill_refresh_btn'),
                label: '刷新状态',
                icon: Icons.refresh_rounded,
                onPressed: ai.busy
                    ? null
                    : () => widget.bridge.refreshAiSkill(),
              ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildSecuritySection(BuildContext context, YqState state) {
    final p = YqTheme.paletteOf(context);
    return Column(
      children: [
        _buildServiceManagementCard(context, state.service),
        const SizedBox(height: 16),
        YqSectionCard(
          key: const Key('security_account_trust_card'),
          title: '同账号多设备互信',
          subtitle: '已绑定设备的免密连接与密码验证。此处更改立即生效。',
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              YqCheckTile(
                key: const Key('security_account_auto_trust'),
                value: state.security.accountAutoTrust,
                title: '允许同账号绑定设备免密直连',
                subtitle: '同账号下的已绑定设备发起远控时自动授信，无需每次输入验证码或弹窗同意',
                onChanged: (v) => _saveSecurity(autoTrust: v),
              ),
              const SizedBox(height: 10),
              YqCheckTile(
                key: const Key('security_account_require_password'),
                value: state.security.accountRequirePassword,
                title: '同账号连接仍要求验证本机固定访问密码',
                subtitle: '适用于高敏感设备：开启后即使同账号设备也需通过「凭密码连接」输入本机固定密码',
                onChanged: (v) => _saveSecurity(requirePassword: v),
              ),
            ],
          ),
        ),
        const SizedBox(height: 16),
        YqSectionCard(
          title: '远控认证策略',
          subtitle: '选择本机接受远程协助时的验证方式与临时验证码刷新周期',
          trailing: _securityDirty ? _unsavedBadge('security') : null,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              YqCheckTile(
                value: _authCode,
                title: '允许使用访问验证码直接接入',
                subtitle: '远端输入正确验证码即可通过验证',
                onChanged: (v) => _editSecurity(() => _authCode = v),
              ),
              const SizedBox(height: 10),
              YqCheckTile(
                value: _authPrompt,
                title: '允许通过本机弹窗手动同意',
                subtitle: '收到连接请求时弹出授权框，可按次选择“控制桌面”或“仅观看”',
                onChanged: (v) => _editSecurity(() => _authPrompt = v),
              ),
              const SizedBox(height: 10),
              YqCheckTile(
                value: _authDual,
                title: '启用双重认证（验证码 + 弹窗同意）',
                subtitle: '最高安全级别：远端既要提供正确验证码，又必须经本机手动确认',
                onChanged: (v) => _editSecurity(() => _authDual = v),
              ),
              const SizedBox(height: 10),
              YqCheckTile(
                key: const Key('security_allow_terminal_tile'),
                value: _allowTerminal,
                title: '允许远程终端（PowerShell / Bash）',
                subtitle: '开启后允许具备完全控制权限的主控端打开加密远程终端；仅观看会话始终禁止访问终端',
                onChanged: (v) => _editSecurity(() => _allowTerminal = v),
              ),
              const SizedBox(height: 16),
              Text(
                '临时验证码刷新策略',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 13,
                  fontWeight: FontWeight.w600,
                ),
              ),
              const SizedBox(height: 8),
              YqSegmentedPills<int>(
                value: _refreshMode,
                onChanged: (v) => _editSecurity(() => _refreshMode = v),
                options: const [
                  YqPillOption(value: 0, label: '仅手动刷新'),
                  YqPillOption(value: 1, label: '每日自动刷新'),
                  YqPillOption(value: 2, label: '每次连接后刷新'),
                ],
              ),
              const SizedBox(height: 16),
              Wrap(
                spacing: 8,
                runSpacing: 6,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  FilledButton.icon(
                    key: const Key('save_security_button'),
                    onPressed: _saveSecurity,
                    icon: const Icon(Icons.shield_rounded, size: 17),
                    label: const Text('保存安全策略'),
                  ),
                  if (_securityDirty)
                    _discardButton('security', () {
                      _syncSecurityFromState(widget.bridge.state.security);
                      _securityDirty = false;
                    }),
                ],
              ),
            ],
          ),
        ),
        const SizedBox(height: 16),
        YqSectionCard(
          title: '固定访问密码',
          subtitle: '设置无人值守访问密码，或一键生成高强度随机密码',
          trailing: OutlinedButton.icon(
            onPressed: () {
              final pw = widget.bridge.generatePassword();
              if (pw != null) {
                setState(() {
                  _newPasswordController.text = pw;
                  _confirmPasswordController.text = pw;
                  _showNewPassword = true;
                });
              }
            },
            icon: const Icon(Icons.auto_awesome_rounded, size: 16),
            label: const Text('生成随机密码'),
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              TextField(
                key: const Key('settings_new_password'),
                controller: _newPasswordController,
                obscureText: !_showNewPassword,
                autocorrect: false,
                enableSuggestions: false,
                decoration: InputDecoration(
                  labelText: '新访问密码',
                  hintText: '至少 12 位字符',
                  suffixIcon: IconButton(
                    onPressed: () =>
                        setState(() => _showNewPassword = !_showNewPassword),
                    icon: Icon(
                      _showNewPassword
                          ? Icons.visibility_off_rounded
                          : Icons.visibility_rounded,
                    ),
                  ),
                ),
              ),
              const SizedBox(height: 10),
              TextField(
                key: const Key('settings_confirm_password'),
                controller: _confirmPasswordController,
                obscureText: !_showNewPassword,
                autocorrect: false,
                enableSuggestions: false,
                decoration: const InputDecoration(
                  labelText: '确认新密码',
                  hintText: '再次输入以确认',
                ),
              ),
              const SizedBox(height: 14),
              FilledButton(
                key: const Key('settings_update_password'),
                onPressed: () {
                  final result = widget.bridge.changePassword(
                    password: _newPasswordController.text,
                    confirm: _confirmPasswordController.text,
                  );
                  if (result.ok) {
                    _newPasswordController.clear();
                    _confirmPasswordController.clear();
                    setState(() => _showNewPassword = false);
                  }
                },
                child: const Text('更新访问密码'),
              ),
              if (state.security.passwordStatus.isNotEmpty) ...[
                const SizedBox(height: 12),
                YqStatusBanner(
                  key: const Key('password_status_banner'),
                  kind:
                      (state.security.passwordStatus.contains('已更新') ||
                          state.security.passwordStatus.contains('成功'))
                      ? YqNetworkStatusKind.ok
                      : YqNetworkStatusKind.error,
                  message: state.security.passwordStatus,
                ),
              ],
            ],
          ),
        ),
        const SizedBox(height: 16),
        YqSectionCard(
          title: '可信设备管理',
          subtitle: '已授信的主控端设备可免弹窗直接接入，随时可撤销信任',
          child: state.security.trustedDevices.isEmpty
              ? Text(
                  '当前没有已信任的远端设备。',
                  style: TextStyle(color: p.textSecondary, fontSize: 13.5),
                )
              : Column(
                  children: state.security.trustedDevices
                      .map(
                        (dev) => Container(
                          margin: const EdgeInsets.only(bottom: 10),
                          padding: const EdgeInsets.symmetric(
                            horizontal: 14,
                            vertical: 12,
                          ),
                          decoration: BoxDecoration(
                            color: p.cardSubtleBg,
                            borderRadius: BorderRadius.circular(10),
                            border: Border.all(color: p.border),
                          ),
                          child: Row(
                            children: [
                              Icon(
                                Icons.verified_rounded,
                                color: p.okFg,
                                size: 20,
                              ),
                              const SizedBox(width: 12),
                              Expanded(
                                child: Column(
                                  crossAxisAlignment: CrossAxisAlignment.start,
                                  children: [
                                    Text(
                                      dev.name.isNotEmpty ? dev.name : dev.key,
                                      style: TextStyle(
                                        color: p.textPrimary,
                                        fontSize: 14,
                                        fontWeight: FontWeight.w600,
                                      ),
                                    ),
                                    Text(
                                      '权限：${dev.permission.isNotEmpty ? dev.permission : "控制桌面"} · ${dev.key}',
                                      style: TextStyle(
                                        color: p.textSecondary,
                                        fontSize: 12,
                                      ),
                                    ),
                                  ],
                                ),
                              ),
                              OutlinedButton(
                                onPressed: () =>
                                    widget.bridge.untrustDevice(dev.key),
                                child: const Text('移除'),
                              ),
                            ],
                          ),
                        ),
                      )
                      .toList(growable: false),
                ),
        ),
      ],
    );
  }

  Widget _buildServiceManagementCard(BuildContext context, YqServiceState svc) {
    final p = YqTheme.paletteOf(context);
    final isBusy =
        svc.busy ||
        svc.state == YqServicePhase.starting ||
        svc.state == YqServicePhase.stopping;
    final isRunning = svc.running || svc.state == YqServicePhase.running;

    late final Color badgeBg;
    late final Color badgeBorder;
    late final Color badgeFg;
    late final String badgeLabel;
    IconData? badgeIcon;

    if (!svc.supported) {
      badgeBg = p.cardSubtleBg;
      badgeBorder = p.border;
      badgeFg = p.textMuted;
      badgeLabel = '当前系统不支持';
      badgeIcon = Icons.block_rounded;
    } else if (isBusy) {
      badgeBg = p.infoBg;
      badgeBorder = p.infoBorder;
      badgeFg = p.infoFg;
      badgeLabel = '处理中...';
      badgeIcon = null;
    } else if (isRunning) {
      badgeBg = p.okBg;
      badgeBorder = p.okBorder;
      badgeFg = p.okFg;
      badgeLabel = '运行中 · 已开启 UAC 与锁屏穿透';
      badgeIcon = Icons.verified_user_rounded;
    } else if (svc.installed) {
      badgeBg = p.warnBg;
      badgeBorder = p.warnBorder;
      badgeFg = p.warnFg;
      badgeLabel = '已安装 · 未运行';
      badgeIcon = Icons.pause_circle_outline_rounded;
    } else {
      badgeBg = p.cardSubtleBg;
      badgeBorder = p.borderStrong;
      badgeFg = p.textSecondary;
      badgeLabel = '未安装（便携模式）';
      badgeIcon = Icons.laptop_windows_rounded;
    }

    Widget buildPrimaryBtn({
      required Key key,
      required String label,
      required IconData icon,
      required VoidCallback onPressed,
    }) => _buildPrimaryActionBtn(
      context,
      key: key,
      label: label,
      icon: icon,
      busy: isBusy,
      onPressed: onPressed,
    );

    Widget buildOutlinedBtn({
      required Key key,
      required String label,
      required IconData icon,
      required VoidCallback onPressed,
      bool danger = false,
    }) {
      return OutlinedButton(
        key: key,
        onPressed: isBusy ? null : onPressed,
        style: danger
            ? OutlinedButton.styleFrom(
                foregroundColor: p.errorFg,
                side: BorderSide(color: p.errorBorder, width: 1.3),
              )
            : null,
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(icon, size: 17),
            const SizedBox(width: 8),
            Flexible(child: Text(label, softWrap: true)),
          ],
        ),
      );
    }

    return YqSectionCard(
      key: const Key('service_management_card'),
      title: '无人值守系统服务（穿透 UAC 与锁屏）',
      subtitle: '开机登录前远控解锁 Windows 锁屏、远程操控 UAC 管理员提权弹窗、关闭主界面后台 7×24 待机，并自动继承当前 9 位设备 ID 与访问密码',
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Container(
            key: const Key('service_status_badge'),
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 7),
            decoration: BoxDecoration(
              color: badgeBg,
              borderRadius: BorderRadius.circular(999),
              border: Border.all(color: badgeBorder, width: 1.3),
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                if (badgeIcon != null)
                  Icon(badgeIcon, size: 16, color: badgeBorder)
                else
                  _buildSpinner(badgeBorder),
                const SizedBox(width: 8),
                Flexible(
                  child: Text(
                    badgeLabel,
                    style: TextStyle(
                      color: badgeFg,
                      fontSize: 12.5,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
              ],
            ),
          ),
          if (svc.supported && isRunning) ...[
            const SizedBox(height: 12),
            Container(
              key: const Key('service_telemetry_strip'),
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
              decoration: BoxDecoration(
                color: p.cardSubtleBg,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(color: p.border),
              ),
              child: Wrap(
                spacing: 10,
                runSpacing: 6,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Icon(
                        Icons.desktop_windows_rounded,
                        size: 15,
                        color: p.okFg,
                      ),
                      const SizedBox(width: 6),
                      Text(
                        '守护会话 ID: ${svc.consoleSessionId}',
                        style: TextStyle(
                          color: p.textPrimary,
                          fontSize: 12.5,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ],
                  ),
                  Text(
                    '·',
                    style: TextStyle(
                      color: p.textMuted,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                  Text(
                    '活跃输入桌面: ${svc.activeDesktop.isNotEmpty ? svc.activeDesktop : 'Default'}',
                    style: TextStyle(
                      color: p.textSecondary,
                      fontSize: 12.5,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ],
              ),
            ),
          ],
          if (!svc.supported) ...[
            const SizedBox(height: 12),
            const YqStatusBanner(
              key: Key('service_unsupported_banner'),
              kind: YqNetworkStatusKind.info,
              message: '仅 Windows 被控端支持 SYSTEM 无人值守服务',
            ),
          ],
          if (svc.supported && !svc.binaryFound) ...[
            const SizedBox(height: 12),
            const YqStatusBanner(
              key: Key('service_binary_missing_banner'),
              kind: YqNetworkStatusKind.error,
              message: '未检测到同目录 yq-service.exe 服务组件',
            ),
          ],
          if (svc.statusMessage.isNotEmpty) ...[
            const SizedBox(height: 12),
            YqStatusBanner(
              key: const Key('service_status_banner'),
              kind: svc.statusKind == YqNetworkStatusKind.none
                  ? YqNetworkStatusKind.info
                  : svc.statusKind,
              message: svc.statusMessage,
            ),
          ],
          if (svc.supported) ...[
            const SizedBox(height: 14),
            Wrap(
              spacing: 10,
              runSpacing: 10,
              children: [
                if (!svc.installed && !isRunning)
                  buildPrimaryBtn(
                    key: const Key('service_install_btn'),
                    label: '一键安装并启动服务（需管理员授权）',
                    icon: Icons.admin_panel_settings_rounded,
                    onPressed: () => widget.bridge.serviceInstall(),
                  )
                else if (isRunning) ...[
                  buildPrimaryBtn(
                    key: const Key('service_sync_btn'),
                    label: '同步当前配置到服务',
                    icon: Icons.sync_rounded,
                    onPressed: () => widget.bridge.serviceSync(),
                  ),
                  buildOutlinedBtn(
                    key: const Key('service_stop_btn'),
                    label: '停止服务',
                    icon: Icons.stop_circle_outlined,
                    onPressed: () => widget.bridge.serviceStop(),
                  ),
                  buildOutlinedBtn(
                    key: const Key('service_uninstall_btn'),
                    label: '卸载服务',
                    icon: Icons.delete_outline_rounded,
                    danger: true,
                    onPressed: () => widget.bridge.serviceUninstall(),
                  ),
                ] else ...[
                  buildPrimaryBtn(
                    key: const Key('service_start_btn'),
                    label: '启动服务',
                    icon: Icons.play_arrow_rounded,
                    onPressed: () => widget.bridge.serviceStart(),
                  ),
                  buildOutlinedBtn(
                    key: const Key('service_uninstall_btn'),
                    label: '卸载服务',
                    icon: Icons.delete_outline_rounded,
                    danger: true,
                    onPressed: () => widget.bridge.serviceUninstall(),
                  ),
                ],
              ],
            ),
          ],
        ],
      ),
    );
  }

  Widget _buildNetworkSection(BuildContext context, YqState state) {
    final p = YqTheme.paletteOf(context);
    return Column(
      children: [
        KeyedSubtree(
          key: _routeAnchor,
          child: _buildRouteModeCard(context, state),
        ),
        const SizedBox(height: 16),
        YqSectionCard(
          title: '目录服务器',
          subtitle: '用于账号登录、设备发现和身份验证。',
          trailing: _networkDirty ? _unsavedBadge('network') : null,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              TextField(
                key: const Key('network_server_url_field'),
                controller: _serverUrlController,
                keyboardType: TextInputType.url,
                autocorrect: false,
                enableSuggestions: false,
                onChanged: (value) {
                  _regCodeController.clear();
                  _showRegCode = false;
                  _networkEdited(value);
                },
                decoration: const InputDecoration(
                  labelText: '服务器地址 (Server URL)',
                  hintText: kYqBuiltinServerUrl,
                  helperText: '更改地址会清除注册码。留空可停用目录服务。',
                  helperMaxLines: 3,
                  prefixIcon: Icon(Icons.cloud_outlined, size: 20),
                ),
              ),
              const SizedBox(height: 12),
              TextField(
                key: const Key('network_reg_code_field'),
                controller: _regCodeController,
                autocorrect: false,
                enableSuggestions: false,
                onChanged: _networkEdited,
                obscureText: !_showRegCode,
                decoration: InputDecoration(
                  labelText: '服务器注册码',
                  hintText: '使用内置默认服务器时自动匹配，自建私有服时填写',
                  helperText: state.account.loggedIn
                      ? '已登录账号（${state.account.username}），连接时将优先通过账号会话自动完成目录鉴权'
                      : null,
                  prefixIcon: const Icon(Icons.key_rounded, size: 20),
                  suffixIcon: IconButton(
                    tooltip: _showRegCode ? '隐藏注册码' : '显示注册码',
                    onPressed: () =>
                        setState(() => _showRegCode = !_showRegCode),
                    icon: Icon(
                      _showRegCode
                          ? Icons.visibility_off_rounded
                          : Icons.visibility_rounded,
                    ),
                  ),
                ),
              ),
              const SizedBox(height: 16),
              Wrap(
                spacing: 12,
                runSpacing: 8,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  FilledButton.icon(
                    key: const Key('save_network_button'),
                    onPressed: _saveNetwork,
                    icon: const Icon(Icons.link_rounded, size: 18),
                    label: const Text('保存并连接'),
                  ),
                  OutlinedButton.icon(
                    key: const Key('restore_default_server_button'),
                    onPressed: () => _saveNetwork(restoreDefault: true),
                    icon: const Icon(Icons.auto_fix_high_rounded, size: 17),
                    label: const Text('恢复默认服务器'),
                  ),
                  if (_networkDirty)
                    _discardButton('network', () {
                      final saved = widget.bridge.state;
                      _serverUrlController.text = saved.serverUrl;
                      _regCodeController.text = saved.registrationCode;
                      _showRegCode = false;
                      _invalidDirectory = false;
                      _networkDirty = false;
                    }),
                ],
              ),
              if (_invalidDirectory) ...[
                const SizedBox(height: 14),
                const YqStatusBanner(
                  key: Key('network_status_banner'),
                  kind: YqNetworkStatusKind.error,
                  title: '服务器注册失败',
                  message: '请输入完整的 HTTP 或 HTTPS 地址，去除账号、密码和查询参数。',
                ),
              ] else if (state.networkStatus.isNotEmpty) ...[
                const SizedBox(height: 14),
                YqStatusBanner(
                  key: const Key('network_status_banner'),
                  kind: state.networkStatusKind,
                  title: switch (state.networkStatusKind) {
                    YqNetworkStatusKind.ok => '服务器注册成功',
                    YqNetworkStatusKind.error => '服务器注册失败',
                    YqNetworkStatusKind.info ||
                    YqNetworkStatusKind.none => '网络连接状态',
                  },
                  message: state.networkStatus,
                ),
                if (state.networkStatusKind == YqNetworkStatusKind.error)
                  TextButton.icon(
                    key: const Key('registration_run_doctor'),
                    icon: const Icon(Icons.network_check_rounded),
                    label: Text(state.doctor.running ? '正在诊断…' : '运行网络诊断'),
                    onPressed: state.doctor.running
                        ? null
                        : () {
                            widget.bridge.runNetworkDoctor();
                            final target = _doctorAnchor.currentContext;
                            if (target != null) {
                              Scrollable.ensureVisible(target, alignment: 0.08);
                            }
                          },
                  ),
              ],
            ],
          ),
        ),
        const SizedBox(height: 16),
        YqSectionCard(
          title: '局域网发现',
          subtitle: '同网段内免服务器自动发现并直连其他 YQdesk 设备',
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              SwitchListTile(
                contentPadding: EdgeInsets.zero,
                title: Text(
                  '启用局域网自动发现',
                  style: TextStyle(
                    color: p.textPrimary,
                    fontSize: 14.5,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                subtitle: Text(
                  state.discoveryStatus.isNotEmpty
                      ? state.discoveryStatus
                      : '广播与监听局域网内的在线 YQdesk 节点',
                  style: TextStyle(color: p.textSecondary, fontSize: 12.5),
                ),
                value: state.lanDiscovery,
                onChanged: (v) => widget.bridge.setLanDiscovery(v),
              ),
              Divider(height: 16, color: p.border),
              SwitchListTile(
                key: const Key('settings_direct_physical_nic_switch'),
                contentPadding: EdgeInsets.zero,
                title: Text(
                  '优先使用物理网卡',
                  style: TextStyle(
                    color: p.textPrimary,
                    fontSize: 14.5,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                subtitle: Text(
                  state.directPhysicalNic
                      ? (state.gnb.running && state.usesGnbRoute
                            ? 'GNB 运行中，同时监听物理网卡和虚拟网卡。'
                            : '局域网连接优先使用物理网卡，绕过代理的虚拟网卡。')
                      : '使用系统默认路由。代理影响局域网连接时可开启。',
                  style: TextStyle(color: p.textSecondary, fontSize: 12.5),
                ),
                value: state.directPhysicalNic,
                onChanged: (v) {
                  final res = widget.bridge.setDirectPhysicalNic(v);
                  if (res.message.isNotEmpty) {
                    ScaffoldMessenger.of(context)
                      ..hideCurrentSnackBar()
                      ..showSnackBar(SnackBar(content: Text(res.message)));
                  }
                },
              ),
            ],
          ),
        ),
        const SizedBox(height: 16),
        KeyedSubtree(key: _gnbAnchor, child: _buildGnbCard(context, state)),
        const SizedBox(height: 16),
        KeyedSubtree(
          key: _doctorAnchor,
          child: _buildNetworkDoctorCard(
            context,
            state.doctor,
            state.connectionTrace,
          ),
        ),
      ],
    );
  }

  Widget _buildRouteModeCard(BuildContext context, YqState state) {
    final p = YqTheme.paletteOf(context);
    final gnb = state.gnb;
    final activeMode = state.usesGnbRoute ? 'gnb_first' : 'standard';
    final (summaryText, configureLabel) = switch (activeMode) {
      'standard' => ('仅连接同一局域网内的设备。', null),
      _ when gnb.running => ('优先局域网直连，无法直连时尝试 GNB 跨网。', null),
      _ when !gnb.supported => ('此平台暂不支持 GNB 组网，目前只能使用局域网直连。', null),
      _ when !gnb.binaryFound || !gnb.wintunFound => (
        '本机缺少 GNB 组件，目前仅可局域网直连。请检查安装情况。',
        '检查组件',
      ),
      _ when gnb.enabled => ('GNB 尚未就绪，目前仅可局域网直连。请检查两端的组网状态。', '检查 GNB 配置'),
      _ => ('目前仅可局域网直连。跨网连接需两端启用 GNB 并加入同一网络。', '配置 GNB'),
    };

    const options = <(String, YqSessionRoute, IconData, Key)>[
      (
        'standard',
        YqSessionRoute.lan,
        Icons.lan_outlined,
        Key('route_mode_standard_btn'),
      ),
      (
        'gnb_first',
        YqSessionRoute.gnb,
        Icons.hub_rounded,
        Key('route_mode_gnb_first_btn'),
      ),
    ];

    return YqSectionCard(
      key: const Key('network_route_mode_card'),
      title: '连接方式',
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Wrap(
            key: const Key('network_route_mode_selector'),
            spacing: 8,
            runSpacing: 8,
            children: [
              for (final (mode, route, icon, btnKey) in options)
                ChoiceChip(
                  key: btnKey,
                  selected: activeMode == mode,
                  avatar: Icon(
                    icon,
                    size: 16,
                    color: activeMode == mode ? p.navActiveFg : p.textSecondary,
                  ),
                  label: Text(
                    route.connectionLabel,
                    style: TextStyle(
                      fontSize: 13,
                      fontWeight: activeMode == mode
                          ? FontWeight.w700
                          : FontWeight.w500,
                    ),
                  ),
                  onSelected: (_) {
                    // A legacy "auto" choice can still be pinned explicitly.
                    if (state.networkRouteMode == mode) return;
                    final res = widget.bridge.setNetworkRouteMode(mode);
                    if (!res.ok && res.message.isNotEmpty) {
                      ScaffoldMessenger.of(context)
                        ..hideCurrentSnackBar()
                        ..showSnackBar(SnackBar(content: Text(res.message)));
                    }
                  },
                ),
            ],
          ),
          const SizedBox(height: 10),
          Text(
            summaryText,
            style: TextStyle(
              color: p.textSecondary,
              fontSize: 12.5,
              height: 1.45,
            ),
          ),
          if (configureLabel != null)
            TextButton.icon(
              key: const Key('route_mode_configure_gnb'),
              onPressed: () => showGnbSection(route: false),
              icon: const Icon(Icons.settings_outlined, size: 16),
              label: Text(configureLabel),
            ),
        ],
      ),
    );
  }

  void _gnbEdited(String _) {
    final saved = widget.bridge.state.gnb;
    final index = saved.indexAddr.isEmpty
        ? kYqDefaultGnbIndexAddr
        : saved.indexAddr;
    final changed =
        _gnbMode != saved.mode ||
        _gnbRoomIdController.text != saved.roomId ||
        _gnbPasscodeController.text.isNotEmpty ||
        _gnbConfDirController.text != saved.customConfDir ||
        _gnbIndexAddrController.text != index;
    if (changed != _gnbDirty) setState(() => _gnbDirty = changed);
  }

  void _submitGnb({required bool enabled}) {
    final submittedPasscode = _gnbPasscodeController.text.trim();
    final res = widget.bridge.saveAndToggleGnb(
      enabled: enabled,
      mode: _gnbMode,
      roomId: _gnbRoomIdController.text.trim(),
      passcode: submittedPasscode,
      customConfDir: _gnbConfDirController.text.trim(),
      indexAddr: _gnbIndexAddrController.text.trim(),
    );
    if (res.ok) {
      setState(() {
        _gnbDirty = false;
        _showGnbPasscode = false;
        if (submittedPasscode.isNotEmpty) {
          _gnbPasscodeController.clear();
        }
      });
    }
  }

  static String _formatGnbBytes(int bytes) => formatYqBytes(bytes);

  Widget _buildGnbCard(BuildContext context, YqState state) {
    final p = YqTheme.paletteOf(context);
    final gnb = state.gnb;
    final widePills = MediaQuery.sizeOf(context).width >= 720;

    late final Color topBadgeBg;
    late final Color topBadgeBorder;
    late final Color topBadgeFg;
    late final IconData topBadgeIcon;
    late final String topBadgeLabel;

    if (gnb.running) {
      final ipLabel = gnb.virtualIp.isNotEmpty ? gnb.virtualIp : '分配中';
      topBadgeBg = p.okBg;
      topBadgeBorder = p.okBorder;
      topBadgeFg = p.okFg;
      topBadgeIcon = Icons.hub_rounded;
      topBadgeLabel =
          '已启用 · 本机 $ipLabel (Node ${gnb.localNodeId}) · 直连 ${gnb.directPeerCount} 台';
    } else if (!gnb.supported) {
      topBadgeBg = p.warnBg;
      topBadgeBorder = p.warnBorder;
      topBadgeFg = p.warnFg;
      topBadgeIcon = Icons.warning_amber_rounded;
      topBadgeLabel = '当前平台暂不支持 OpenGNB 虚拟网卡';
    } else if (!gnb.binaryFound || !gnb.wintunFound) {
      topBadgeBg = p.errorBg;
      topBadgeBorder = p.errorBorder;
      topBadgeFg = p.errorFg;
      topBadgeIcon = Icons.error_outline_rounded;
      topBadgeLabel = !gnb.binaryFound && !gnb.wintunFound
          ? '组件缺失：未检测到 gnb.exe 与 wintun.dll'
          : (!gnb.binaryFound
                ? '组件缺失：未检测到 gnb.exe 组件'
                : '组件缺失：未检测到 wintun.dll 签名驱动');
    } else {
      topBadgeBg = p.okBg;
      topBadgeBorder = p.okBorder;
      topBadgeFg = p.okFg;
      topBadgeIcon = Icons.verified_rounded;
      topBadgeLabel = 'WinTun 签名驱动就绪';
    }

    return YqSectionCard(
      key: const Key('network_gnb_card'),
      title: 'GNB 组网',
      subtitle: '两端加入同一网络后，可在「GNB 内网」查看设备和连接状态。',
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Wrap(
            spacing: 8,
            runSpacing: 8,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Container(
                key: const Key('gnb_top_status_badge'),
                padding: const EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: 7,
                ),
                decoration: BoxDecoration(
                  color: topBadgeBg,
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: topBadgeBorder, width: 1.3),
                ),
                child: Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Icon(topBadgeIcon, size: 16, color: topBadgeBorder),
                    const SizedBox(width: 8),
                    Flexible(
                      child: Text(
                        topBadgeLabel,
                        style: gnb.running
                            ? YqTheme.monoStyle(
                                color: topBadgeFg,
                                fontSize: 12.2,
                                fontWeight: FontWeight.w700,
                              )
                            : TextStyle(
                                color: topBadgeFg,
                                fontSize: 12.5,
                                fontWeight: FontWeight.w700,
                              ),
                      ),
                    ),
                  ],
                ),
              ),
              if (gnb.serviceManaged)
                Container(
                  key: const Key('gnb_service_managed_badge'),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 11,
                    vertical: 6.5,
                  ),
                  decoration: BoxDecoration(
                    color: p.infoBg,
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(color: p.infoBorder, width: 1.25),
                  ),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Icon(Icons.shield_outlined, size: 14, color: p.infoFg),
                      const SizedBox(width: 6),
                      Flexible(
                        child: Text(
                          '服务免 UAC 托管',
                          style: TextStyle(
                            color: p.infoFg,
                            fontSize: 12,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
            ],
          ),
          const SizedBox(height: 12),
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
            decoration: BoxDecoration(
              color: p.cardSubtleBg,
              borderRadius: BorderRadius.circular(12),
              border: Border.all(color: p.border),
            ),
            child: Row(
              children: [
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        '启用 GNB',
                        style: TextStyle(
                          color: p.textPrimary,
                          fontSize: 14,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                      const SizedBox(height: 2),
                      Text(
                        state.networkRouteMode == 'standard'
                            ? '跨网连接请在「连接方式」中选择「GNB 跨网」。'
                            : gnb.serviceManaged
                            ? '虚拟网卡由 YQdesk 系统服务管理。'
                            : '开启后为本机分配虚拟内网地址。',
                        style: TextStyle(
                          color: p.textSecondary,
                          fontSize: 12.5,
                          height: 1.35,
                        ),
                      ),
                    ],
                  ),
                ),
                const SizedBox(width: 8),
                Switch(
                  key: const Key('gnb_enable_switch'),
                  value: gnb.enabled,
                  onChanged: gnb.busy
                      ? null
                      : (next) => _submitGnb(enabled: next),
                ),
              ],
            ),
          ),
          const SizedBox(height: 14),
          Text(
            '组网模式',
            style: TextStyle(
              color: p.textSecondary,
              fontSize: 12.5,
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 8),
          YqSegmentedPills<String>(
            key: const Key('gnb_mode_selector'),
            expand: widePills,
            value: _gnbMode,
            onChanged: (nextMode) {
              if (gnb.busy) return;
              setState(() => _gnbMode = nextMode);
              _gnbEdited(nextMode);
            },
            options: const [
              YqPillOption(
                value: 'account',
                label: '同账号自动组网',
                icon: Icons.verified_user_outlined,
              ),
              YqPillOption(
                value: 'room',
                label: '房间号组网',
                icon: Icons.meeting_room_outlined,
              ),
              YqPillOption(
                value: 'custom_conf',
                label: '自定义 conf 目录',
                icon: Icons.folder_open_rounded,
              ),
            ],
          ),
          const SizedBox(height: 14),
          if (_gnbMode == 'account')
            Container(
              key: const Key('gnb_account_mode_info'),
              padding: const EdgeInsets.symmetric(horizontal: 13, vertical: 12),
              decoration: BoxDecoration(
                color: p.cardSubtleBg,
                borderRadius: BorderRadius.circular(11),
                border: Border.all(color: p.border),
              ),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Icon(
                    Icons.auto_awesome_rounded,
                    size: 18,
                    color: p.navActiveFg,
                  ),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Text(
                      state.account.loggedIn
                          ? '零配置说明：已登录账号（${state.account.username}），开启后自动同步当前登录账号下所有设备的虚拟网段 10.199.0.x 与节点路由，无需手动填写房间或密钥。'
                          : '零配置说明：自动同步当前登录账号下所有设备虚拟网段 10.199.0.x 并自动协调唯一节点 ID；建议先在「我的设备」登录账号，或改用「房间号组网」。',
                      style: TextStyle(
                        color: p.textSecondary,
                        fontSize: 12.5,
                        height: 1.45,
                      ),
                    ),
                  ),
                ],
              ),
            )
          else if (_gnbMode == 'room') ...[
            TextField(
              key: const Key('gnb_room_id_field'),
              controller: _gnbRoomIdController,
              enabled: !gnb.busy,
              onChanged: _gnbEdited,
              decoration: const InputDecoration(
                labelText: '组网房间号 (Room ID)',
                hintText: '例如：team-studio-01（1~32 位字母/数字/连字符）',
                helperMaxLines: 3,
                prefixIcon: Icon(Icons.tag_rounded, size: 20),
              ),
            ),
            const SizedBox(height: 12),
            TextField(
              key: const Key('gnb_passcode_field'),
              controller: _gnbPasscodeController,
              enabled: !gnb.busy,
              obscureText: !_showGnbPasscode,
              onChanged: _gnbEdited,
              decoration: InputDecoration(
                labelText: '组网口令 (Passcode)',
                hintText: gnb.passcodeSet
                    ? '已设置口令，留空保持原口令'
                    : '输入房间组网口令（仅本地派生 SHA-256 凭证）',
                helperText: gnb.passcodeSet
                    ? '已设置口令，留空保持原口令；口令仅用于本地派生房间摘要与端到端加密，明文永不上云'
                    : '相同房间号与口令的设备将自动分配 10.199.1.x 虚拟内网地址，服务端不存储明文口令',
                helperMaxLines: 3,
                prefixIcon: const Icon(Icons.lock_outline_rounded, size: 20),
                suffixIcon: IconButton(
                  tooltip: _showGnbPasscode ? '隐藏口令' : '显示口令',
                  onPressed: () =>
                      setState(() => _showGnbPasscode = !_showGnbPasscode),
                  icon: Icon(
                    _showGnbPasscode
                        ? Icons.visibility_off_rounded
                        : Icons.visibility_rounded,
                  ),
                ),
              ),
            ),
          ] else if (_gnbMode == 'custom_conf') ...[
            TextField(
              key: const Key('gnb_conf_dir_field'),
              controller: _gnbConfDirController,
              enabled: !gnb.busy,
              onChanged: _gnbEdited,
              decoration: const InputDecoration(
                labelText: '自定义配置目录 (conf/<NodeID>)',
                hintText: r'例如：C:\YQdesk\gnb\conf\1001',
                helperText: '目录内需包含合法的 node.conf 与 route.conf 节点配置文件',
                helperMaxLines: 3,
                prefixIcon: Icon(Icons.folder_outlined, size: 20),
              ),
            ),
          ],
          const SizedBox(height: 12),
          TextField(
            key: const Key('gnb_index_addr_field'),
            controller: _gnbIndexAddrController,
            enabled: !gnb.busy,
            onChanged: _gnbEdited,
            decoration: const InputDecoration(
              labelText: 'Public Index 寻址服务器',
              hintText: kYqDefaultGnbIndexAddr,
              helperText: '仅协助多端口对称 NAT 打洞寻址（零业务流量中转），默认 107.172.127.175/9001',
              helperMaxLines: 3,
              prefixIcon: Icon(Icons.public_rounded, size: 20),
            ),
          ),
          const SizedBox(height: 16),
          Wrap(
            spacing: 10,
            runSpacing: 8,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              _buildPrimaryActionBtn(
                context,
                key: const Key('gnb_apply_btn'),
                label: gnb.busy ? '正在应用组网…' : (gnb.enabled ? '保存并应用' : '保存并启用'),
                icon: Icons.hub_rounded,
                busy: gnb.busy,
                onPressed: () => _submitGnb(enabled: true),
              ),
              OutlinedButton(
                key: const Key('gnb_refresh_btn'),
                onPressed: gnb.busy ? null : () => widget.bridge.refreshGnb(),
                child: const Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Icon(Icons.refresh_rounded, size: 17),
                    SizedBox(width: 8),
                    Flexible(child: Text('刷新状态', softWrap: true)),
                  ],
                ),
              ),
              if (_gnbDirty && !gnb.busy)
                _discardButton('gnb', () {
                  _syncGnbFromState(widget.bridge.state.gnb);
                  _gnbPasscodeController.clear();
                  _showGnbPasscode = false;
                  _gnbDirty = false;
                }),
            ],
          ),
          if (gnb.statusMessage.trim().isNotEmpty &&
              gnb.resolvedStatusKind != YqNetworkStatusKind.none) ...[
            const SizedBox(height: 14),
            YqStatusBanner(
              key: const Key('gnb_status_banner'),
              kind: gnb.resolvedStatusKind,
              message: gnb.statusMessage,
            ),
          ],
          if (gnb.running && gnb.peers.isNotEmpty) ...[
            const SizedBox(height: 16),
            Text(
              '组网节点 (${gnb.peers.length})',
              style: TextStyle(
                color: p.textPrimary,
                fontSize: 13.5,
                fontWeight: FontWeight.w700,
              ),
            ),
            const SizedBox(height: 8),
            for (var i = 0; i < gnb.peers.length; i++) ...[
              if (i > 0) const SizedBox(height: 8),
              _buildGnbPeerRow(context, gnb.peers[i]),
            ],
          ],
        ],
      ),
    );
  }

  Widget _buildGnbPeerRow(BuildContext context, YqGnbPeer peer) {
    final p = YqTheme.paletteOf(context);
    final hasLabel = peer.label.trim().isNotEmpty;
    final badgeBg = peer.direct ? p.okBg : p.warnBg;
    final badgeBorder = peer.direct ? p.okBorder : p.warnBorder;
    final badgeFg = peer.direct ? p.okFg : p.warnFg;
    final badgeText = peer.direct ? 'P2P 直连' : '打洞寻址中';
    final latencyText = peer.latencyMs > 0 ? '${peer.latencyMs} ms' : '-- ms';
    final trafficText =
        '↓ ${_formatGnbBytes(peer.rxBytes)} · ↑ ${_formatGnbBytes(peer.txBytes)}';

    return Container(
      key: Key('gnb_peer_row_${peer.nodeId}'),
      padding: const EdgeInsets.symmetric(horizontal: 13, vertical: 11),
      decoration: BoxDecoration(
        color: p.cardSubtleBg,
        borderRadius: BorderRadius.circular(11),
        border: Border.all(color: p.border),
      ),
      child: Wrap(
        spacing: 10,
        runSpacing: 8,
        alignment: WrapAlignment.spaceBetween,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: [
          Wrap(
            spacing: 8,
            runSpacing: 4,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              if (hasLabel)
                Text(
                  peer.label.trim(),
                  style: TextStyle(
                    color: p.textPrimary,
                    fontSize: 13.5,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
                decoration: BoxDecoration(
                  color: p.cardBg,
                  borderRadius: BorderRadius.circular(6),
                  border: Border.all(color: p.border),
                ),
                child: Text(
                  'Node ${peer.nodeId}',
                  style: YqTheme.monoStyle(
                    color: p.textSecondary,
                    fontSize: 11.5,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
              if (peer.virtualIp.isNotEmpty)
                Text(
                  peer.virtualIp,
                  style: YqTheme.monoStyle(
                    color: p.okFg,
                    fontSize: 12.5,
                    fontWeight: FontWeight.w700,
                  ),
                ),
            ],
          ),
          Wrap(
            spacing: 8,
            runSpacing: 4,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
                decoration: BoxDecoration(
                  color: badgeBg,
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: badgeBorder.withAlpha(180)),
                ),
                child: Text(
                  badgeText,
                  style: TextStyle(
                    color: badgeFg,
                    fontSize: 11,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              Container(
                padding: const EdgeInsets.symmetric(
                  horizontal: 8,
                  vertical: 2.5,
                ),
                decoration: BoxDecoration(
                  color: peer.direct ? p.okBg : p.cardBg,
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(
                    color: peer.direct ? p.okBorder.withAlpha(165) : p.border,
                    width: 1.0,
                  ),
                ),
                child: Text(
                  latencyText,
                  style: YqTheme.monoStyle(
                    color: peer.direct ? p.okFg : p.textSecondary,
                    fontSize: 11.8,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              Text(
                trafficText,
                style: YqTheme.monoStyle(
                  color: p.textMuted,
                  fontSize: 11.5,
                  fontWeight: FontWeight.w500,
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildSpinner(Color color) => SizedBox(
    width: 15,
    height: 15,
    child: CircularProgressIndicator(strokeWidth: 2, color: color),
  );

  Widget _buildPrimaryActionBtn(
    BuildContext context, {
    required Key key,
    required String label,
    required IconData icon,
    required bool busy,
    required VoidCallback onPressed,
  }) {
    final p = YqTheme.paletteOf(context);
    final onPrimary = Theme.of(context).colorScheme.onPrimary;
    return FilledButton(
      key: key,
      onPressed: busy ? null : onPressed,
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          busy
              ? _buildSpinner(p.textMuted)
              : Icon(icon, size: 17, color: onPrimary),
          const SizedBox(width: 8),
          Flexible(child: Text(label, softWrap: true)),
        ],
      ),
    );
  }

  Widget _buildNetworkDoctorCard(
    BuildContext context,
    YqNetworkDoctorState doctor,
    YqConnectionTrace? trace,
  ) {
    final p = YqTheme.paletteOf(context);
    final isCompact = MediaQuery.sizeOf(context).width < 560;
    final hasResult = doctor.hasResult;
    final btnLabel = doctor.running
        ? '正在探测链路…'
        : (hasResult ? '重新诊断' : '开始网络诊断');
    final btnIcon = hasResult
        ? Icons.refresh_rounded
        : Icons.network_check_rounded;

    final runBtn = _buildPrimaryActionBtn(
      context,
      key: const Key('network_doctor_run_btn'),
      label: btnLabel,
      icon: btnIcon,
      busy: doctor.running,
      onPressed: () => widget.bridge.runNetworkDoctor(),
    );

    return YqSectionCard(
      key: const Key('network_doctor_card'),
      title: '网络诊断',
      subtitle: '检查本机的局域网、目录服务和 GNB 状态。实际线路以连接记录为准。',
      trailing: isCompact ? null : runBtn,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (isCompact) ...[runBtn, const SizedBox(height: 14)],
          ConnectionTracePanel(trace: trace),
          const SizedBox(height: 12),
          if (doctor.running)
            Container(
              key: const Key('network_doctor_loading_state'),
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 13),
              decoration: BoxDecoration(
                color: p.infoBg,
                borderRadius: BorderRadius.circular(12),
                border: Border.all(color: p.infoBorder, width: 1.3),
              ),
              child: Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Padding(
                    padding: const EdgeInsets.only(top: 2),
                    child: _buildSpinner(p.infoBorder),
                  ),
                  const SizedBox(width: 12),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          '正在检查网络环境…',
                          style: TextStyle(
                            color: p.infoFg,
                            fontSize: 13.5,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                        const SizedBox(height: 4),
                        Text(
                          '正在检查局域网发现、目录服务和 GNB 组网状态。',
                          style: TextStyle(
                            color: p.infoFg,
                            fontSize: 12.5,
                            height: 1.4,
                          ),
                        ),
                      ],
                    ),
                  ),
                ],
              ),
            )
          else if (!hasResult)
            Container(
              key: const Key('network_doctor_empty_state'),
              width: double.infinity,
              padding: const EdgeInsets.all(14),
              decoration: BoxDecoration(
                color: p.cardSubtleBg,
                borderRadius: BorderRadius.circular(12),
                border: Border.all(color: p.border),
              ),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Row(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Padding(
                        padding: const EdgeInsets.only(top: 1),
                        child: Icon(
                          Icons.radar_rounded,
                          size: 19,
                          color: p.infoFg,
                        ),
                      ),
                      const SizedBox(width: 10),
                      Expanded(
                        child: Text(
                          '连接遇到问题时，可运行诊断并查看以下各项结果。',
                          style: TextStyle(
                            color: p.textSecondary,
                            fontSize: 13,
                            height: 1.45,
                            fontWeight: FontWeight.w500,
                          ),
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 10),
                  Wrap(
                    spacing: 8,
                    runSpacing: 6,
                    children:
                        const [
                              '物理网卡 IPv4',
                              '局域网发现',
                              '目录服务',
                              'GNB 运行状态',
                              'GNB 节点',
                              '代理 / TUN',
                            ]
                            .map(
                              (chip) => Container(
                                padding: const EdgeInsets.symmetric(
                                  horizontal: 9,
                                  vertical: 4,
                                ),
                                decoration: BoxDecoration(
                                  color: p.cardBg,
                                  borderRadius: BorderRadius.circular(999),
                                  border: Border.all(color: p.border),
                                ),
                                child: Text(
                                  chip,
                                  style: TextStyle(
                                    color: p.textMuted,
                                    fontSize: 11.5,
                                    fontWeight: FontWeight.w600,
                                  ),
                                ),
                              ),
                            )
                            .toList(growable: false),
                  ),
                ],
              ),
            )
          else ...[
            _buildNetworkDoctorSummaryBanner(context, doctor),
            if (doctor.proxyRulesSnippet.trim().isNotEmpty ||
                doctor.routerAiPrompt.trim().isNotEmpty) ...[
              const SizedBox(height: 10),
              Wrap(
                spacing: 8,
                runSpacing: 8,
                children: [
                  if (doctor.proxyRulesSnippet.trim().isNotEmpty)
                    OutlinedButton.icon(
                      key: const Key('network_doctor_copy_proxy_rules_btn'),
                      style: OutlinedButton.styleFrom(
                        foregroundColor: p.textPrimary,
                        side: BorderSide(color: p.borderStrong),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 9,
                        ),
                      ),
                      onPressed: () {
                        Clipboard.setData(
                          ClipboardData(text: doctor.proxyRulesSnippet),
                        );
                        ScaffoldMessenger.of(context)
                          ..hideCurrentSnackBar()
                          ..showSnackBar(
                            const SnackBar(
                              content: Text('已复制 Clash / Mihomo / Surge 直连规则'),
                            ),
                          );
                      },
                      icon: const Icon(Icons.alt_route_rounded, size: 16),
                      label: const Text('复制代理直连规则'),
                    ),
                  if (doctor.routerAiPrompt.trim().isNotEmpty)
                    OutlinedButton.icon(
                      key: const Key('network_doctor_copy_ai_prompt_btn'),
                      style: OutlinedButton.styleFrom(
                        foregroundColor: p.navActiveFg,
                        side: BorderSide(color: p.navActiveBorder),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 9,
                        ),
                      ),
                      onPressed: () {
                        Clipboard.setData(
                          ClipboardData(text: doctor.routerAiPrompt),
                        );
                        ScaffoldMessenger.of(context)
                          ..hideCurrentSnackBar()
                          ..showSnackBar(
                            const SnackBar(content: Text('已复制网络排障 AI 提示词')),
                          );
                      },
                      icon: const Icon(Icons.auto_awesome_rounded, size: 16),
                      label: const Text('复制排障 AI 提示词'),
                    ),
                ],
              ),
            ],
            if (doctor.items.isNotEmpty) ...[
              const SizedBox(height: 12),
              for (var i = 0; i < doctor.items.length; i++) ...[
                if (i > 0) const SizedBox(height: 8),
                _buildNetworkDoctorItemRow(context, doctor.items[i]),
              ],
            ],
          ],
        ],
      ),
    );
  }

  Widget _buildNetworkDoctorSummaryBanner(
    BuildContext context,
    YqNetworkDoctorState doctor,
  ) {
    final p = YqTheme.paletteOf(context);
    final grade = doctor.grade.trim().toLowerCase();

    late final YqNetworkStatusKind bannerKind;
    late final String fallbackTitle;
    late final String fallbackAdvice;
    late final String badgeLabel;
    late final Color badgeBg;
    late final Color badgeBorder;
    late final Color badgeFg;

    switch (grade) {
      case 'good':
        bannerKind = YqNetworkStatusKind.ok;
        fallbackTitle = '网络链路优良';
        fallbackAdvice = '网络探测正常。连接后可在会话中查看实际线路。';
        badgeLabel = '优良';
        badgeBg = p.okBg;
        badgeBorder = p.okBorder;
        badgeFg = p.okFg;
      case 'fair':
        bannerKind = YqNetworkStatusKind.info;
        fallbackTitle = '网络链路一般';
        fallbackAdvice = '部分探测未通过，请检查局域网或 GNB 组网状态。';
        badgeLabel = '一般';
        badgeBg = p.warnBg;
        badgeBorder = p.warnBorder;
        badgeFg = p.warnFg;
      case 'poor':
      case 'error':
      default:
        final hasErrorItem = doctor.items.any((e) => e.status == 'error');
        if (grade == 'poor' || grade == 'error' || hasErrorItem) {
          bannerKind = YqNetworkStatusKind.error;
          fallbackTitle = '网络链路受限';
          fallbackAdvice = '请检查服务器地址、本地防火墙或 UDP/HTTPS 出站策略。';
          badgeLabel = '受限';
          badgeBg = p.errorBg;
          badgeBorder = p.errorBorder;
          badgeFg = p.errorFg;
        } else {
          bannerKind = YqNetworkStatusKind.info;
          fallbackTitle = '网络诊断已完成';
          fallbackAdvice = '请查看下方各项链路探测详情。';
          badgeLabel = '一般';
          badgeBg = p.warnBg;
          badgeBorder = p.warnBorder;
          badgeFg = p.warnFg;
        }
    }

    final summaryText = doctor.summary.trim();
    final adviceText = doctor.advice.trim();
    late final String bannerTitle;
    late final String bannerMessage;
    if (summaryText.isNotEmpty && adviceText.isNotEmpty) {
      bannerTitle = summaryText;
      bannerMessage = adviceText;
    } else if (summaryText.isNotEmpty) {
      bannerTitle = fallbackTitle;
      bannerMessage = summaryText;
    } else if (adviceText.isNotEmpty) {
      bannerTitle = fallbackTitle;
      bannerMessage = adviceText;
    } else {
      bannerTitle = fallbackTitle;
      bannerMessage = fallbackAdvice;
    }

    return YqStatusBanner(
      key: const Key('network_doctor_summary_banner'),
      kind: bannerKind,
      title: bannerTitle,
      message: bannerMessage,
      trailing: Container(
        padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 3),
        decoration: BoxDecoration(
          color: badgeBg,
          borderRadius: BorderRadius.circular(999),
          border: Border.all(color: badgeBorder, width: 1.2),
        ),
        child: Text(
          badgeLabel,
          style: TextStyle(
            color: badgeFg,
            fontSize: 11.5,
            fontWeight: FontWeight.w700,
          ),
        ),
      ),
    );
  }

  Widget _buildNetworkDoctorItemRow(BuildContext context, YqDoctorItem item) {
    final p = YqTheme.paletteOf(context);
    late final Color statusBg;
    late final Color statusBorder;
    late final Color statusFg;
    late final IconData statusIcon;

    switch (item.status) {
      case 'ok':
        statusBg = p.okBg;
        statusBorder = p.okBorder;
        statusFg = p.okFg;
        statusIcon = Icons.check_circle_rounded;
      case 'warn':
        statusBg = p.warnBg;
        statusBorder = p.warnBorder;
        statusFg = p.warnFg;
        statusIcon = Icons.warning_amber_rounded;
      case 'error':
      default:
        statusBg = p.errorBg;
        statusBorder = p.errorBorder;
        statusFg = p.errorFg;
        statusIcon = Icons.error_rounded;
    }

    final resolvedLabel = item.label.trim().isNotEmpty
        ? item.label.trim()
        : switch (item.id) {
            'lan_interface' => '物理局域网 IPv4',
            'directory' => '目录服务',
            'gnb_runtime' => 'GNB 运行状态',
            'gnb_peer' => 'GNB 节点',
            'lan_beacon' => '局域网发现 (UDP 48710)',
            'proxy_tun' => '代理 / TUN 与直连穿透',
            _ => item.id,
          };
    final detailText = item.detail.trim();

    return Container(
      key: Key('network_doctor_item_${item.id}'),
      width: double.infinity,
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 11),
      decoration: BoxDecoration(
        color: p.cardSubtleBg,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: p.border),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Padding(
            padding: const EdgeInsets.only(top: 2),
            child: Container(
              width: 22,
              height: 22,
              decoration: BoxDecoration(
                color: statusBg,
                shape: BoxShape.circle,
                border: Border.all(color: statusBorder, width: 1.2),
              ),
              child: Icon(statusIcon, size: 14, color: statusBorder),
            ),
          ),
          const SizedBox(width: 11),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Wrap(
                  spacing: 8,
                  runSpacing: 6,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    Text(
                      resolvedLabel,
                      style: TextStyle(
                        color: p.textPrimary,
                        fontSize: 13.5,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    if (item.latencyMs > 0)
                      Container(
                        key: Key('network_doctor_latency_${item.id}'),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 8,
                          vertical: 2,
                        ),
                        decoration: BoxDecoration(
                          color: statusBg,
                          borderRadius: BorderRadius.circular(999),
                          border: Border.all(
                            color: statusBorder.withAlpha(160),
                            width: 1.1,
                          ),
                        ),
                        child: Text(
                          '${item.latencyMs} ms',
                          style: YqTheme.monoStyle(
                            color: statusFg,
                            fontSize: 11.5,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                      ),
                  ],
                ),
                if (detailText.isNotEmpty) ...[
                  const SizedBox(height: 4),
                  Text(
                    detailText,
                    style: TextStyle(
                      color: p.textSecondary,
                      fontSize: 12.5,
                      height: 1.38,
                    ),
                  ),
                ],
              ],
            ),
          ),
        ],
      ),
    );
  }

  Future<void> _copySupportSummary() async {
    final summary = buildSupportSummary(
      widget.bridge.state,
      native: widget.bridge.isNative,
    );
    var message = '已复制支持摘要，可粘贴给团队管理员';
    try {
      await Clipboard.setData(ClipboardData(text: summary));
    } on PlatformException {
      message = '无法复制支持摘要，请检查剪贴板权限后重试';
    }
    if (!mounted) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(SnackBar(content: Text(message)));
  }

  Widget _buildAboutSection(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final state = widget.bridge.state;
    return YqSectionCard(
      title: '关于 YQdesk',
      subtitle: '版本信息、使用许可与故障排查',
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Container(
            width: double.infinity,
            padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 14),
            decoration: BoxDecoration(
              gradient: YqTheme.uuHeroGradient(isDark),
              borderRadius: BorderRadius.circular(12),
              border: Border.all(color: p.border, width: 1.0),
            ),
            child: Row(
              children: [
                const YqBrandMark(key: Key('about_brand_mark'), size: 46),
                const SizedBox(width: 14),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Wrap(
                        spacing: 8,
                        runSpacing: 4,
                        crossAxisAlignment: WrapCrossAlignment.center,
                        children: [
                          Text(
                            'YQdesk',
                            style: TextStyle(
                              color: p.textPrimary,
                              fontSize: 17,
                              fontWeight: FontWeight.w800,
                              letterSpacing: 0.25,
                            ),
                          ),
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 7,
                              vertical: 2,
                            ),
                            decoration: BoxDecoration(
                              color: p.navActiveBg,
                              borderRadius: BorderRadius.circular(999),
                              border: Border.all(
                                color: p.navActiveBorder.withAlpha(140),
                                width: 1.0,
                              ),
                            ),
                            child: Text(
                              'Build $clientBuild',
                              style: YqTheme.monoStyle(
                                color: p.navActiveFg,
                                fontSize: 10.5,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                          ),
                        ],
                      ),
                      const SizedBox(height: 3),
                      Text(
                        '远程桌面、文件传输与终端',
                        style: TextStyle(
                          color: p.textSecondary,
                          fontSize: 12.2,
                        ),
                      ),
                    ],
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 16),
          const _AboutRow(
            label: '客户端版本',
            value: 'v$clientVersion-flutter',
            mono: true,
          ),
          const Divider(height: 20),
          _AboutRow(
            label: '原生内核状态',
            value: widget.bridge.isNative ? '运行正常' : '离线演示模式',
          ),
          const Divider(height: 20),
          _AboutRow(label: '目录服务器', value: directoryType(state)),
          const Divider(height: 20),
          _AboutRow(label: '接收远程访问', value: state.allowRemote ? '允许' : '关闭'),
          const SizedBox(height: 8),
          TextButton.icon(
            key: const Key('settings_licenses_btn'),
            onPressed: () => showLicensePage(
              context: context,
              applicationName: 'YQdesk',
              applicationVersion: '$clientVersion+$clientBuild',
              applicationIcon: const YqBrandMark(size: 42),
            ),
            icon: const Icon(Icons.description_outlined, size: 17),
            label: const Text('开源许可'),
          ),
          const Divider(height: 24),
          Text(
            '联系技术支持',
            style: TextStyle(
              color: p.textPrimary,
              fontSize: 16,
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(height: 8),
          Text(
            '复制版本和运行状态，连同问题发生时间、操作步骤交给团队管理员。摘要不包含设备 ID、服务器地址或凭据。',
            style: TextStyle(color: p.textSecondary, fontSize: 13, height: 1.5),
          ),
          const SizedBox(height: 14),
          FilledButton.icon(
            key: const Key('settings_copy_support_btn'),
            onPressed: _copySupportSummary,
            icon: const Icon(Icons.copy_rounded, size: 17),
            label: const Text('复制支持摘要'),
          ),
          const SizedBox(height: 18),
          Text(
            '如需进一步排查，可将诊断包导出到本机。包内可能包含设备名称、网络地址和近期日志，请检查后再分享。',
            style: TextStyle(color: p.textSecondary, fontSize: 13, height: 1.5),
          ),
          const SizedBox(height: 12),
          Wrap(
            spacing: 10,
            runSpacing: 8,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              OutlinedButton.icon(
                key: const Key('settings_export_diag_btn'),
                onPressed: () {
                  final res = widget.bridge.exportDiagnosticBundle();
                  final msg = res.message.trim();
                  const prefix = '已导出脱敏诊断包：';
                  final extractedPath = msg.startsWith(prefix)
                      ? msg.substring(prefix.length).trim()
                      : '';
                  setState(() {
                    _diagExportError = !res.ok;
                    _diagExportMessage = msg.isNotEmpty
                        ? msg
                        : (res.ok ? '已导出脱敏诊断包' : '导出脱敏诊断包失败');
                    _diagExportPath = res.ok ? extractedPath : '';
                  });
                },
                icon: const Icon(Icons.archive_outlined, size: 17),
                label: const Text('导出脱敏诊断包 (.zip)'),
              ),
              if (_diagExportPath.isNotEmpty)
                OutlinedButton.icon(
                  key: const Key('settings_open_diag_loc_btn'),
                  onPressed: () =>
                      widget.bridge.fileOpenLocation(_diagExportPath),
                  icon: const Icon(Icons.folder_open_rounded, size: 16),
                  label: const Text('打开所在位置'),
                ),
            ],
          ),
          if (_diagExportMessage != null) ...[
            const SizedBox(height: 10),
            Container(
              key: const Key('settings_diag_result_banner'),
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 9),
              decoration: BoxDecoration(
                color: _diagExportError ? p.errorBg : p.navActiveBg,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(
                  color: _diagExportError
                      ? p.errorBorder
                      : p.navActiveBorder.withAlpha(140),
                ),
              ),
              child: Text(
                _diagExportMessage!,
                style: YqTheme.monoStyle(
                  color: _diagExportError ? p.errorFg : p.textPrimary,
                  fontSize: 12,
                ),
              ),
            ),
          ],
        ],
      ),
    );
  }
}

class _SectionTabButton extends StatefulWidget {
  const _SectionTabButton({
    required this.section,
    required this.selected,
    required this.compact,
    required this.onTap,
  });

  final YqSettingsSection section;
  final bool selected;
  final bool compact;
  final VoidCallback onTap;

  @override
  State<_SectionTabButton> createState() => _SectionTabButtonState();
}

class _SectionTabButtonState extends State<_SectionTabButton> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final selected = widget.selected;
    final compact = widget.compact;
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
        duration: const Duration(milliseconds: 150),
        curve: Curves.easeOutCubic,
        width: compact ? null : double.infinity,
        decoration: BoxDecoration(
          color: bg,
          borderRadius: BorderRadius.circular(10),
          border: Border.all(
            color: selected ? borderColor.withAlpha(160) : borderColor,
            width: 1.0,
          ),
        ),
        child: Material(
          color: Colors.transparent,
          borderRadius: BorderRadius.circular(10),
          child: InkWell(
            key: Key('settings_tab_${widget.section.name}'),
            borderRadius: BorderRadius.circular(10),
            hoverColor: Colors.transparent,
            onTap: widget.onTap,
            child: Padding(
              padding: EdgeInsets.symmetric(
                horizontal: compact ? 14 : 12,
                vertical: compact ? 9 : 11,
              ),
              child: Row(
                mainAxisSize: compact ? MainAxisSize.min : MainAxisSize.max,
                children: [
                  if (!compact)
                    AnimatedContainer(
                      duration: const Duration(milliseconds: 150),
                      width: 3.0,
                      height: selected ? 16 : 0,
                      margin: EdgeInsets.only(right: selected ? 9 : 0),
                      decoration: BoxDecoration(
                        color: p.navActiveBorder,
                        borderRadius: BorderRadius.circular(99),
                      ),
                    ),
                  Icon(
                    widget.section.icon,
                    size: 18,
                    color: selected
                        ? p.navActiveFg
                        : (_hovered ? p.textPrimary : p.textSecondary),
                  ),
                  const SizedBox(width: 9),
                  Text(
                    widget.section.label,
                    style: TextStyle(
                      color: selected ? p.navActiveFg : p.textPrimary,
                      fontSize: 13.5,
                      fontWeight: selected ? FontWeight.w700 : FontWeight.w500,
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

class _AboutRow extends StatelessWidget {
  const _AboutRow({
    required this.label,
    required this.value,
    this.mono = false,
  });

  final String label;
  final String value;
  final bool mono;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        SizedBox(
          width: 112,
          child: Text(
            label,
            style: TextStyle(
              color: p.textSecondary,
              fontSize: 13,
              fontWeight: FontWeight.w600,
            ),
          ),
        ),
        Expanded(
          child: Text(
            value,
            style: mono
                ? YqTheme.monoStyle(
                    color: p.textPrimary,
                    fontSize: 13.2,
                    fontWeight: FontWeight.w700,
                  )
                : TextStyle(
                    color: p.textPrimary,
                    fontSize: 13.5,
                    fontWeight: FontWeight.w600,
                  ),
          ),
        ),
      ],
    );
  }
}
