import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' show ImageFilter;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

class _PortServicePreset {
  const _PortServicePreset({
    required this.port,
    required this.label,
    required this.icon,
  });

  final int port;
  final String label;
  final IconData icon;
}

const List<_PortServicePreset> _kPortServicePresets = <_PortServicePreset>[
  _PortServicePreset(
    port: 3000,
    label: 'Web 3000',
    icon: Icons.web_rounded,
  ),
  _PortServicePreset(
    port: 8080,
    label: 'HTTP 8080',
    icon: Icons.http_rounded,
  ),
  _PortServicePreset(
    port: 22,
    label: 'SSH 22',
    icon: Icons.terminal_rounded,
  ),
  _PortServicePreset(
    port: 3389,
    label: 'RDP 3389',
    icon: Icons.desktop_windows_rounded,
  ),
  _PortServicePreset(
    port: 5432,
    label: 'Postgres 5432',
    icon: Icons.storage_rounded,
  ),
  _PortServicePreset(
    port: 6379,
    label: 'Redis 6379',
    icon: Icons.memory_rounded,
  ),
];

/// Responsive liquid-glass slide-over TCP-over-QUIC Port Mapping Drawer
/// (`>= 600px` right drawer, `< 600px` bottom sheet) with 6 one-click common
/// service presets, `1..=65535` port validation, rule toggle/delete, in-place
/// `127.0.0.1:<port>` copy capsule, live connection & byte counters, and strict
/// FocusNode isolation.
class YqPortForwardDrawer extends StatefulWidget {
  const YqPortForwardDrawer({
    super.key,
    required this.session,
    required this.rules,
    required this.onAddRule,
    required this.onToggleRule,
    required this.onRemoveRule,
    required this.onTextInputFocusChanged,
    required this.onClose,
  });

  final YqSessionState session;
  final List<YqPortForwardRule> rules;
  final YqCommandResult Function({
    required String name,
    required int localPort,
    required String remoteHost,
    required int remotePort,
  })
  onAddRule;
  final void Function(String id, bool enabled) onToggleRule;
  final ValueChanged<String> onRemoveRule;
  final ValueChanged<bool> onTextInputFocusChanged;
  final VoidCallback onClose;

  @override
  State<YqPortForwardDrawer> createState() => _YqPortForwardDrawerState();
}

class _YqPortForwardDrawerState extends State<YqPortForwardDrawer> {
  final TextEditingController _nameController = TextEditingController();
  final TextEditingController _localPortController = TextEditingController();
  final TextEditingController _remoteHostController = TextEditingController(
    text: '127.0.0.1',
  );
  final TextEditingController _remotePortController = TextEditingController();

  final FocusNode _nameFocus = FocusNode(debugLabel: 'PfName');
  final FocusNode _localPortFocus = FocusNode(debugLabel: 'PfLocalPort');
  final FocusNode _remoteHostFocus = FocusNode(debugLabel: 'PfRemoteHost');
  final FocusNode _remotePortFocus = FocusNode(debugLabel: 'PfRemotePort');

  String _validationError = '';
  int? _activePresetPort;
  String? _copiedRuleId;
  Timer? _copiedTimer;

  bool get _anyFieldFocused =>
      _nameFocus.hasFocus ||
      _localPortFocus.hasFocus ||
      _remoteHostFocus.hasFocus ||
      _remotePortFocus.hasFocus;

  @override
  void initState() {
    super.initState();
    for (final node in [
      _nameFocus,
      _localPortFocus,
      _remoteHostFocus,
      _remotePortFocus,
    ]) {
      node.addListener(_syncFocus);
    }
  }

  void _syncFocus() {
    widget.onTextInputFocusChanged(_anyFieldFocused);
  }

  @override
  void dispose() {
    _copiedTimer?.cancel();
    for (final node in [
      _nameFocus,
      _localPortFocus,
      _remoteHostFocus,
      _remotePortFocus,
    ]) {
      node.removeListener(_syncFocus);
      node.dispose();
    }
    _nameController.dispose();
    _localPortController.dispose();
    _remoteHostController.dispose();
    _remotePortController.dispose();
    super.dispose();
  }

  void _applyServicePreset(_PortServicePreset preset) {
    final portText = '${preset.port}';
    setState(() {
      _activePresetPort = preset.port;
      _validationError = '';
      _nameController.text = preset.label;
      _localPortController.text = portText;
      _remotePortController.text = portText;
      if (_remoteHostController.text.trim().isEmpty) {
        _remoteHostController.text = '127.0.0.1';
      }
    });
  }

  Future<void> _copyLocalAddress(String ruleId, String addr) async {
    await Clipboard.setData(ClipboardData(text: addr));
    if (!mounted) return;
    _copiedTimer?.cancel();
    setState(() => _copiedRuleId = ruleId);
    _copiedTimer = Timer(const Duration(milliseconds: 1500), () {
      if (mounted && _copiedRuleId == ruleId) {
        setState(() => _copiedRuleId = null);
      }
    });
  }

  void _submitAddRule() {
    final localPort = int.tryParse(_localPortController.text.trim()) ?? 0;
    final remotePort = int.tryParse(_remotePortController.text.trim()) ?? 0;
    final remoteHost = _remoteHostController.text.trim();
    if (localPort < 1 || localPort > 65535) {
      setState(() => _validationError = '本机监听端口必须在 1 到 65535 之间');
      return;
    }
    if (remotePort < 1 || remotePort > 65535) {
      setState(() => _validationError = '远端目标端口必须在 1 到 65535 之间');
      return;
    }
    if (remoteHost.isEmpty) {
      setState(() => _validationError = '远端目标主机不能为空（默认 127.0.0.1）');
      return;
    }

    final res = widget.onAddRule(
      name: _nameController.text.trim(),
      localPort: localPort,
      remoteHost: remoteHost,
      remotePort: remotePort,
    );
    if (res.ok) {
      setState(() {
        _validationError = '';
        _activePresetPort = null;
        _nameController.clear();
        _localPortController.clear();
        _remotePortController.clear();
      });
    } else {
      setState(() {
        _validationError =
            res.message.isNotEmpty ? res.message : '添加端口映射规则失败';
      });
    }
  }

  String _formatBytes(int bytes) {
    const int kKiB = 1024;
    const int kMiB = 1024 * 1024;
    const int kGiB = 1024 * 1024 * 1024;
    const int kTiB = 1024 * 1024 * 1024 * 1024;
    if (bytes < kKiB) return '${bytes}B';
    if (bytes < kMiB) return '${(bytes / kKiB).toStringAsFixed(1)}KB';
    if (bytes < kGiB) return '${(bytes / kMiB).toStringAsFixed(1)}MB';
    if (bytes < kTiB) return '${(bytes / kGiB).toStringAsFixed(2)}GB';
    return '${(bytes / kTiB).toStringAsFixed(2)}TB';
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final screenSize = MediaQuery.sizeOf(context);
    final isDesktop = screenSize.width >= 600;
    final canOperate =
        !widget.session.readOnly && widget.session.portForwardSupported;
    final radius = isDesktop
        ? const BorderRadius.horizontal(left: Radius.circular(18))
        : const BorderRadius.vertical(top: Radius.circular(18));
    final specular = YqTheme.glassSpecularHighlight(isDark);
    final surfaceFill = isDark
        ? const Color(0xF017181B)
        : const Color(0xF5FCFBF9);

    final panel = ClipRRect(
      borderRadius: radius,
      child: BackdropFilter(
        filter: ImageFilter.blur(sigmaX: 18, sigmaY: 18),
        child: Material(
          key: const Key('port_forward_drawer'),
          color: surfaceFill,
          elevation: 18,
          shadowColor: p.cardShadow,
          child: DecoratedBox(
            decoration: BoxDecoration(
              borderRadius: radius,
              border: Border(
                left: isDesktop
                    ? BorderSide(color: p.borderStrong, width: 1.0)
                    : BorderSide.none,
                top: isDesktop
                    ? BorderSide.none
                    : BorderSide(color: p.borderStrong, width: 1.0),
              ),
            ),
            child: Stack(
              children: [
                Column(
                  children: [
                    // Header
                    Container(
                      padding: const EdgeInsets.fromLTRB(16, 11, 10, 11),
                      decoration: BoxDecoration(
                        gradient: YqTheme.uuHeroGradient(isDark),
                        border: Border(bottom: BorderSide(color: p.border)),
                      ),
                      child: Row(
                        children: [
                          Container(
                            width: 28,
                            height: 28,
                            decoration: BoxDecoration(
                              gradient: const LinearGradient(
                                colors: [Color(0xFFF97316), Color(0xFFEA580C)],
                              ),
                              borderRadius: BorderRadius.circular(8),
                            ),
                            child: const Icon(
                              Icons.lan_rounded,
                              size: 15,
                              color: Colors.white,
                            ),
                          ),
                          const SizedBox(width: 9),
                          Expanded(
                            child: Text(
                              'QUIC 端口映射 (TCP 隧道)',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                color: p.textPrimary,
                                fontSize: 14,
                                fontWeight: FontWeight.w800,
                              ),
                            ),
                          ),
                          IconButton(
                            key: const Key('pf_close_btn'),
                            onPressed: () {
                              FocusScope.of(context).unfocus();
                              widget.onTextInputFocusChanged(false);
                              widget.onClose();
                            },
                            icon: Icon(
                              Icons.close_rounded,
                              size: 18,
                              color: p.textSecondary,
                            ),
                          ),
                        ],
                      ),
                    ),

                    // Body
                    Expanded(
                      child: SingleChildScrollView(
                        padding: const EdgeInsets.fromLTRB(12, 10, 12, 14),
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            if (widget.session.readOnly)
                              _infoStrip(
                                '仅观看模式禁止新建或启用 TCP 端口映射隧道',
                                p: p,
                                isWarn: true,
                              )
                            else if (!widget.session.portForwardSupported)
                              _infoStrip(
                                '远端节点暂不支持端口映射协议',
                                p: p,
                                isWarn: true,
                              )
                            else
                              _infoStrip(
                                '通过 QUIC 多路复用加密隧道将远端端口安全映射到本机 127.0.0.1',
                                p: p,
                              ),
                            const SizedBox(height: 10),

                            // Add-rule card + 6 high-frequency service preset chips
                            Container(
                              padding: const EdgeInsets.all(11),
                              decoration: BoxDecoration(
                                gradient: YqTheme.glassCardGradient(isDark),
                                borderRadius: BorderRadius.circular(13),
                                border: Border.all(color: p.border),
                              ),
                              child: Column(
                                crossAxisAlignment: CrossAxisAlignment.stretch,
                                children: [
                                  Row(
                                    children: [
                                      Text(
                                        '新建映射规则',
                                        style: TextStyle(
                                          color: p.textPrimary,
                                          fontSize: 12.5,
                                          fontWeight: FontWeight.w700,
                                        ),
                                      ),
                                      const SizedBox(width: 6),
                                      Text(
                                        '· 常用服务一键预设',
                                        style: TextStyle(
                                          color: p.textMuted,
                                          fontSize: 11,
                                          fontWeight: FontWeight.w600,
                                        ),
                                      ),
                                    ],
                                  ),
                                  const SizedBox(height: 7),
                                  Wrap(
                                    spacing: 6,
                                    runSpacing: 5,
                                    children: [
                                      for (final preset
                                          in _kPortServicePresets)
                                        _PresetServiceChip(
                                          key: Key('pf_preset_${preset.port}'),
                                          preset: preset,
                                          selected:
                                              _activePresetPort == preset.port,
                                          enabled: canOperate,
                                          onTap: () =>
                                              _applyServicePreset(preset),
                                        ),
                                    ],
                                  ),
                                  const SizedBox(height: 9),
                                  TextField(
                                    key: const Key('pf_name_field'),
                                    controller: _nameController,
                                    focusNode: _nameFocus,
                                    enabled: canOperate,
                                    style: TextStyle(
                                      color: p.textPrimary,
                                      fontSize: 12.5,
                                    ),
                                    decoration: _fieldDecoration(
                                      '规则备注（可选，如：远端 Web 服务）',
                                      p: p,
                                      isDark: isDark,
                                    ),
                                  ),
                                  const SizedBox(height: 7),
                                  Row(
                                    children: [
                                      Expanded(
                                        child: TextField(
                                          key: const Key('pf_local_port_field'),
                                          controller: _localPortController,
                                          focusNode: _localPortFocus,
                                          enabled: canOperate,
                                          keyboardType: TextInputType.number,
                                          style: YqTheme.monoStyle(
                                            color: p.textPrimary,
                                            fontSize: 12.5,
                                          ),
                                          decoration: _fieldDecoration(
                                            '本机端口 (1..65535)',
                                            p: p,
                                            isDark: isDark,
                                          ),
                                        ),
                                      ),
                                      const SizedBox(width: 8),
                                      Expanded(
                                        child: TextField(
                                          key: const Key(
                                            'pf_remote_port_field',
                                          ),
                                          controller: _remotePortController,
                                          focusNode: _remotePortFocus,
                                          enabled: canOperate,
                                          keyboardType: TextInputType.number,
                                          style: YqTheme.monoStyle(
                                            color: p.textPrimary,
                                            fontSize: 12.5,
                                          ),
                                          decoration: _fieldDecoration(
                                            '远端端口 (1..65535)',
                                            p: p,
                                            isDark: isDark,
                                          ),
                                        ),
                                      ),
                                    ],
                                  ),
                                  const SizedBox(height: 7),
                                  Row(
                                    children: [
                                      Expanded(
                                        child: TextField(
                                          key: const Key(
                                            'pf_remote_host_field',
                                          ),
                                          controller: _remoteHostController,
                                          focusNode: _remoteHostFocus,
                                          enabled: canOperate,
                                          style: YqTheme.monoStyle(
                                            color: p.textPrimary,
                                            fontSize: 12.5,
                                          ),
                                          decoration: _fieldDecoration(
                                            '远端目标主机',
                                            p: p,
                                            isDark: isDark,
                                          ),
                                        ),
                                      ),
                                      const SizedBox(width: 8),
                                      FilledButton.icon(
                                        key: const Key('pf_add_btn'),
                                        style: FilledButton.styleFrom(
                                          backgroundColor: const Color(
                                            0xFFEA580C,
                                          ),
                                          foregroundColor: Colors.white,
                                          padding: const EdgeInsets.symmetric(
                                            horizontal: 13,
                                            vertical: 10,
                                          ),
                                          minimumSize: Size.zero,
                                          tapTargetSize:
                                              MaterialTapTargetSize.shrinkWrap,
                                        ),
                                        onPressed: canOperate
                                            ? _submitAddRule
                                            : null,
                                        icon: const Icon(
                                          Icons.add_rounded,
                                          size: 16,
                                        ),
                                        label: const Text('添加'),
                                      ),
                                    ],
                                  ),
                                  if (_validationError.isNotEmpty) ...[
                                    const SizedBox(height: 7),
                                    Text(
                                      _validationError,
                                      key: const Key('pf_validation_error'),
                                      style: TextStyle(
                                        color: p.errorFg,
                                        fontSize: 11.5,
                                        fontWeight: FontWeight.w600,
                                      ),
                                    ),
                                  ],
                                ],
                              ),
                            ),
                            const SizedBox(height: 11),
                            Text(
                              '映射规则列表 (${widget.rules.length})',
                              style: TextStyle(
                                color: p.textSecondary,
                                fontSize: 12.5,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                            const SizedBox(height: 7),
                            if (widget.rules.isEmpty)
                              Container(
                                key: const Key('pf_empty_state'),
                                padding: const EdgeInsets.symmetric(
                                  vertical: 20,
                                ),
                                alignment: Alignment.center,
                                decoration: BoxDecoration(
                                  color: p.cardSubtleBg,
                                  borderRadius: BorderRadius.circular(12),
                                  border: Border.all(color: p.border),
                                ),
                                child: Text(
                                  '暂无端口映射规则',
                                  style: TextStyle(
                                    color: p.textMuted,
                                    fontSize: 12.5,
                                  ),
                                ),
                              )
                            else
                              for (var i = 0; i < widget.rules.length; i++)
                                _buildAnimatedRuleCard(
                                  context: context,
                                  index: i,
                                  rule: widget.rules[i],
                                  canOperate: canOperate,
                                  p: p,
                                  isDark: isDark,
                                ),
                          ],
                        ),
                      ),
                    ),
                  ],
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
      ),
    );

    if (isDesktop) {
      return Align(
        alignment: Alignment.centerRight,
        child: SizedBox(
          width: math.min(452.0, screenSize.width * 0.92),
          height: screenSize.height,
          child: panel,
        ),
      );
    }

    return Align(
      alignment: Alignment.bottomCenter,
      child: SizedBox(
        width: screenSize.width,
        height: math.min(screenSize.height * 0.86, 650.0),
        child: SafeArea(top: false, child: panel),
      ),
    );
  }

  Widget _buildAnimatedRuleCard({
    required BuildContext context,
    required int index,
    required YqPortForwardRule rule,
    required bool canOperate,
    required YqPalette p,
    required bool isDark,
  }) {
    final disableAnimations = MediaQuery.disableAnimationsOf(context);
    final listenPort = rule.boundPort > 0 ? rule.boundPort : rule.localPort;
    final localAddr = '127.0.0.1:$listenPort';
    final isCopied = _copiedRuleId == rule.id;
    final isListening = rule.enabled && rule.boundPort > 0;

    final card = Container(
      key: Key('pf_rule_${rule.id}'),
      margin: const EdgeInsets.only(bottom: 8),
      padding: const EdgeInsets.all(11),
      decoration: BoxDecoration(
        gradient: YqTheme.glassCardGradient(isDark),
        borderRadius: BorderRadius.circular(12),
        border: Border.all(
          color: rule.error.isNotEmpty
              ? p.errorBorder
              : (isListening ? p.navActiveBorder : p.border),
        ),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Expanded(
                child: Text(
                  rule.name.isNotEmpty ? rule.name : '端口映射 :${rule.localPort}',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    color: p.textPrimary,
                    fontSize: 13,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              Switch(
                key: Key('pf_toggle_${rule.id}'),
                value: rule.enabled,
                onChanged: canOperate
                    ? (v) => widget.onToggleRule(rule.id, v)
                    : null,
              ),
              IconButton(
                key: Key('pf_delete_${rule.id}'),
                padding: EdgeInsets.zero,
                constraints: const BoxConstraints.tightFor(
                  width: 28,
                  height: 28,
                ),
                onPressed: () => widget.onRemoveRule(rule.id),
                icon: Icon(
                  Icons.delete_outline_rounded,
                  size: 16,
                  color: p.errorBorder,
                ),
              ),
            ],
          ),
          const SizedBox(height: 4),
          Wrap(
            spacing: 6,
            runSpacing: 5,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Tooltip(
                message: isCopied ? '本地映射地址已复制' : '点击复制 $localAddr',
                child: Material(
                  color: Colors.transparent,
                  borderRadius: BorderRadius.circular(999),
                  child: InkWell(
                    key: Key('pf_copy_addr_${rule.id}'),
                    borderRadius: BorderRadius.circular(999),
                    onTap: () => unawaited(_copyLocalAddress(rule.id, localAddr)),
                    child: AnimatedContainer(
                      duration: const Duration(milliseconds: 160),
                      padding: const EdgeInsets.symmetric(
                        horizontal: 8,
                        vertical: 3.5,
                      ),
                      decoration: BoxDecoration(
                        color: isCopied ? p.okBg : p.navActiveBg,
                        borderRadius: BorderRadius.circular(999),
                        border: Border.all(
                          color: isCopied ? p.okBorder : p.navActiveBorder,
                        ),
                      ),
                      child: AnimatedSwitcher(
                        duration: const Duration(milliseconds: 150),
                        child: isCopied
                            ? Row(
                                key: const ValueKey<String>('copied'),
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  Icon(
                                    Icons.check_rounded,
                                    size: 13,
                                    color: p.okFg,
                                  ),
                                  const SizedBox(width: 4),
                                  Text(
                                    '✓ 已复制',
                                    style: TextStyle(
                                      color: p.okFg,
                                      fontSize: 11.5,
                                      fontWeight: FontWeight.w700,
                                    ),
                                  ),
                                ],
                              )
                            : Row(
                                key: const ValueKey<String>('addr'),
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  Text(
                                    localAddr,
                                    style: YqTheme.monoStyle(
                                      color: p.navActiveFg,
                                      fontSize: 11.8,
                                      fontWeight: FontWeight.w700,
                                    ),
                                  ),
                                  const SizedBox(width: 4),
                                  Icon(
                                    Icons.copy_rounded,
                                    size: 12,
                                    color: p.navActiveFg,
                                  ),
                                ],
                              ),
                      ),
                    ),
                  ),
                ),
              ),
              Text(
                '→ ${rule.remoteHost}:${rule.remotePort}',
                style: YqTheme.monoStyle(
                  color: p.textSecondary,
                  fontSize: 11.8,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ],
          ),
          const SizedBox(height: 7),
          Wrap(
            spacing: 6,
            runSpacing: 5,
            children: [
              _RuleMetricChip(
                text: rule.boundPort > 0
                    ? '状态: 监听中'
                    : (rule.enabled ? '状态: 待连接' : '状态: 已停用'),
                fg: rule.boundPort > 0 ? p.okFg : p.textSecondary,
                bg: rule.boundPort > 0 ? p.okBg : p.cardSubtleBg,
                border: rule.boundPort > 0
                    ? p.okBorder.withAlpha(150)
                    : p.border,
                mono: false,
              ),
              _RuleMetricChip(
                text: '活跃连接: ${rule.activeConns}',
                fg: p.textPrimary,
                bg: p.cardSubtleBg,
                border: p.border,
                mono: true,
              ),
              _RuleMetricChip(
                text:
                    'TX ${_formatBytes(rule.txBytes)} / RX ${_formatBytes(rule.rxBytes)}',
                fg: p.textSecondary,
                bg: p.cardSubtleBg,
                border: p.border,
                mono: true,
              ),
            ],
          ),
          if (rule.error.isNotEmpty) ...[
            const SizedBox(height: 6),
            Text(
              rule.error,
              style: TextStyle(
                color: p.errorFg,
                fontSize: 11,
                fontWeight: FontWeight.w600,
              ),
            ),
          ],
        ],
      ),
    );

    if (disableAnimations) return card;

    final durationMs = 280 + math.min<int>(index * 45, 220);
    return TweenAnimationBuilder<double>(
      key: ValueKey<String>(rule.id),
      tween: Tween<double>(begin: 0.0, end: 1.0),
      duration: Duration(milliseconds: durationMs),
      curve: Curves.easeOutBack,
      builder: (context, t, child) {
        final clampedOpacity = t.clamp(0.0, 1.0);
        return Opacity(
          opacity: clampedOpacity,
          child: Transform.translate(
            offset: Offset(0, (1.0 - t) * 14.0),
            child: Transform.scale(
              scale: 0.965 + 0.035 * t,
              child: child,
            ),
          ),
        );
      },
      child: card,
    );
  }

  InputDecoration _fieldDecoration(
    String hint, {
    required YqPalette p,
    required bool isDark,
  }) {
    final brand = isDark ? const Color(0xFFF97316) : const Color(0xFFEA580C);
    return InputDecoration(
      isDense: true,
      filled: true,
      fillColor: p.cardSubtleBg,
      hintText: hint,
      hintStyle: TextStyle(color: p.textMuted, fontSize: 11.5),
      border: OutlineInputBorder(
        borderSide: BorderSide(color: p.border),
        borderRadius: const BorderRadius.all(Radius.circular(8)),
      ),
      enabledBorder: OutlineInputBorder(
        borderSide: BorderSide(color: p.border),
        borderRadius: const BorderRadius.all(Radius.circular(8)),
      ),
      focusedBorder: OutlineInputBorder(
        borderSide: BorderSide(color: brand, width: 1.4),
        borderRadius: const BorderRadius.all(Radius.circular(8)),
      ),
      contentPadding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
    );
  }

  Widget _infoStrip(
    String text, {
    required YqPalette p,
    bool isWarn = false,
  }) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
      decoration: BoxDecoration(
        color: isWarn ? p.warnBg : p.infoBg,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(
          color: (isWarn ? p.warnBorder : p.infoBorder).withAlpha(170),
        ),
      ),
      child: Text(
        text,
        style: TextStyle(
          color: isWarn ? p.warnFg : p.infoFg,
          fontSize: 11.5,
          height: 1.32,
          fontWeight: FontWeight.w600,
        ),
      ),
    );
  }
}

class _PresetServiceChip extends StatefulWidget {
  const _PresetServiceChip({
    super.key,
    required this.preset,
    required this.selected,
    required this.enabled,
    required this.onTap,
  });

  final _PortServicePreset preset;
  final bool selected;
  final bool enabled;
  final VoidCallback onTap;

  @override
  State<_PresetServiceChip> createState() => _PresetServiceChipState();
}

class _PresetServiceChipState extends State<_PresetServiceChip> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final active = widget.selected;
    final activeBg = isDark
        ? const Color(0xFF2B190E)
        : const Color(0xFFFFF3EB);
    final activeFg = isDark
        ? const Color(0xFFFDBA74)
        : const Color(0xFFC2410C);
    final fg = !widget.enabled
        ? p.textMuted.withAlpha(120)
        : (active ? activeFg : p.textPrimary);

    return MouseRegion(
      cursor: widget.enabled ? SystemMouseCursors.click : MouseCursor.defer,
      onEnter: (_) {
        if (!_hovered) setState(() => _hovered = true);
      },
      onExit: (_) {
        if (_hovered) setState(() => _hovered = false);
      },
      child: Material(
        color: active
            ? activeBg
            : (_hovered && widget.enabled ? p.cardHoverBg : p.cardSubtleBg),
        borderRadius: BorderRadius.circular(999),
        child: InkWell(
          borderRadius: BorderRadius.circular(999),
          onTap: widget.enabled ? widget.onTap : null,
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 140),
            padding: const EdgeInsets.symmetric(horizontal: 8.5, vertical: 4),
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(999),
              border: Border.all(
                color: active
                    ? const Color(0xFFEA580C)
                    : (_hovered && widget.enabled ? p.borderStrong : p.border),
              ),
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(widget.preset.icon, size: 12.5, color: fg),
                const SizedBox(width: 4),
                Text(
                  widget.preset.label,
                  style: YqTheme.monoStyle(
                    color: fg,
                    fontSize: 11,
                    fontWeight: active ? FontWeight.w700 : FontWeight.w600,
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

class _RuleMetricChip extends StatelessWidget {
  const _RuleMetricChip({
    required this.text,
    required this.fg,
    required this.bg,
    required this.border,
    required this.mono,
  });

  final String text;
  final Color fg;
  final Color bg;
  final Color border;
  final bool mono;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
      decoration: BoxDecoration(
        color: bg,
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: border),
      ),
      child: Text(
        text,
        style: mono
            ? YqTheme.monoStyle(
                color: fg,
                fontSize: 10.8,
                fontWeight: FontWeight.w600,
              )
            : TextStyle(
                color: fg,
                fontSize: 10.8,
                fontWeight: FontWeight.w700,
              ),
      ),
    );
  }
}
