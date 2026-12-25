import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';

/// Responsive slide-over TCP-over-QUIC Port Mapping Drawer (`>= 600px` right
/// drawer, `< 600px` bottom sheet) with `1..=65535` port validation, rule
/// toggle/delete, live connection & byte counters, and strict FocusNode isolation.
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
    if (bytes < 1024) return '${bytes}B';
    if (bytes < 1024 * 1024) return '${(bytes / 1024).toStringAsFixed(1)}KB';
    if (bytes < 1024 * 1024 * 1024) {
      return '${(bytes / (1024 * 1024)).toStringAsFixed(1)}MB';
    }
    return '${(bytes / (1024 * 1024 * 1024)).toStringAsFixed(2)}GB';
  }

  @override
  Widget build(BuildContext context) {
    final screenSize = MediaQuery.sizeOf(context);
    final isDesktop = screenSize.width >= 600;
    final canOperate =
        !widget.session.readOnly && widget.session.portForwardSupported;

    final panel = Material(
      key: const Key('port_forward_drawer'),
      color: const Color(0xF60B1120),
      elevation: 18,
      borderRadius: isDesktop
          ? const BorderRadius.horizontal(left: Radius.circular(16))
          : const BorderRadius.vertical(top: Radius.circular(18)),
      clipBehavior: Clip.antiAlias,
      child: Container(
        decoration: BoxDecoration(
          border: Border(
            left: isDesktop
                ? const BorderSide(color: Color(0xFF283752), width: 1)
                : BorderSide.none,
            top: isDesktop
                ? BorderSide.none
                : const BorderSide(color: Color(0xFF283752), width: 1),
          ),
        ),
        child: Column(
          children: [
            // Header
            Container(
              padding: const EdgeInsets.fromLTRB(16, 12, 10, 12),
              decoration: const BoxDecoration(
                color: Color(0xFF10192D),
                border: Border(bottom: BorderSide(color: Color(0xFF1F2F4D))),
              ),
              child: Row(
                children: [
                  const Icon(
                    Icons.lan_rounded,
                    size: 18,
                    color: Color(0xFF60A5FA),
                  ),
                  const SizedBox(width: 8),
                  const Expanded(
                    child: Text(
                      'QUIC 端口映射 (TCP 隧道)',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        color: Colors.white,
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
                    icon: const Icon(
                      Icons.close_rounded,
                      size: 18,
                      color: Color(0xFF94A3B8),
                    ),
                  ),
                ],
              ),
            ),

            // Body
            Expanded(
              child: SingleChildScrollView(
                padding: const EdgeInsets.all(14),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    if (widget.session.readOnly)
                      _infoStrip('仅观看模式禁止新建或启用 TCP 端口映射隧道', isWarn: true)
                    else if (!widget.session.portForwardSupported)
                      _infoStrip('远端节点暂不支持端口映射协议', isWarn: true)
                    else
                      _infoStrip('通过 QUIC 多路复用加密隧道将远端端口安全映射到本机 127.0.0.1'),
                    const SizedBox(height: 12),

                    // Add-rule card
                    Container(
                      padding: const EdgeInsets.all(12),
                      decoration: BoxDecoration(
                        color: const Color(0xFF121C30),
                        borderRadius: BorderRadius.circular(12),
                        border: Border.all(color: const Color(0xFF253552)),
                      ),
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          const Text(
                            '新建映射规则',
                            style: TextStyle(
                              color: Colors.white,
                              fontSize: 12.5,
                              fontWeight: FontWeight.w700,
                            ),
                          ),
                          const SizedBox(height: 10),
                          TextField(
                            key: const Key('pf_name_field'),
                            controller: _nameController,
                            focusNode: _nameFocus,
                            enabled: canOperate,
                            style: const TextStyle(
                              color: Colors.white,
                              fontSize: 12.5,
                            ),
                            decoration: _fieldDecoration(
                              '规则备注（可选，如：远端 Web 服务）',
                            ),
                          ),
                          const SizedBox(height: 8),
                          Row(
                            children: [
                              Expanded(
                                child: TextField(
                                  key: const Key('pf_local_port_field'),
                                  controller: _localPortController,
                                  focusNode: _localPortFocus,
                                  enabled: canOperate,
                                  keyboardType: TextInputType.number,
                                  style: const TextStyle(
                                    color: Colors.white,
                                    fontSize: 12.5,
                                  ),
                                  decoration: _fieldDecoration('本机端口 (1..65535)'),
                                ),
                              ),
                              const SizedBox(width: 8),
                              Expanded(
                                child: TextField(
                                  key: const Key('pf_remote_port_field'),
                                  controller: _remotePortController,
                                  focusNode: _remotePortFocus,
                                  enabled: canOperate,
                                  keyboardType: TextInputType.number,
                                  style: const TextStyle(
                                    color: Colors.white,
                                    fontSize: 12.5,
                                  ),
                                  decoration: _fieldDecoration('远端端口 (1..65535)'),
                                ),
                              ),
                            ],
                          ),
                          const SizedBox(height: 8),
                          Row(
                            children: [
                              Expanded(
                                child: TextField(
                                  key: const Key('pf_remote_host_field'),
                                  controller: _remoteHostController,
                                  focusNode: _remoteHostFocus,
                                  enabled: canOperate,
                                  style: const TextStyle(
                                    color: Colors.white,
                                    fontSize: 12.5,
                                  ),
                                  decoration: _fieldDecoration('远端目标主机'),
                                ),
                              ),
                              const SizedBox(width: 8),
                              FilledButton.icon(
                                key: const Key('pf_add_btn'),
                                onPressed: canOperate ? _submitAddRule : null,
                                icon: const Icon(Icons.add_rounded, size: 16),
                                label: const Text('添加'),
                              ),
                            ],
                          ),
                          if (_validationError.isNotEmpty) ...[
                            const SizedBox(height: 8),
                            Text(
                              _validationError,
                              key: const Key('pf_validation_error'),
                              style: const TextStyle(
                                color: Color(0xFFFCA5A5),
                                fontSize: 11.5,
                                fontWeight: FontWeight.w600,
                              ),
                            ),
                          ],
                        ],
                      ),
                    ),
                    const SizedBox(height: 14),
                    Text(
                      '映射规则列表 (${widget.rules.length})',
                      style: const TextStyle(
                        color: Color(0xFFCBD5E1),
                        fontSize: 12.5,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    const SizedBox(height: 8),
                    if (widget.rules.isEmpty)
                      Container(
                        key: const Key('pf_empty_state'),
                        padding: const EdgeInsets.symmetric(vertical: 22),
                        alignment: Alignment.center,
                        decoration: BoxDecoration(
                          color: const Color(0xFF0E1628),
                          borderRadius: BorderRadius.circular(12),
                          border: Border.all(color: const Color(0xFF1F2F4D)),
                        ),
                        child: const Text(
                          '暂无端口映射规则',
                          style: TextStyle(
                            color: Color(0xFF64748B),
                            fontSize: 12.5,
                          ),
                        ),
                      )
                    else
                      for (final rule in widget.rules)
                        Container(
                          key: Key('pf_rule_${rule.id}'),
                          margin: const EdgeInsets.only(bottom: 8),
                          padding: const EdgeInsets.all(12),
                          decoration: BoxDecoration(
                            color: const Color(0xFF121C30),
                            borderRadius: BorderRadius.circular(12),
                            border: Border.all(
                              color: rule.error.isNotEmpty
                                  ? const Color(0xFFDC2626)
                                  : (rule.enabled && rule.boundPort > 0
                                        ? const Color(0xFF2563EB)
                                        : const Color(0xFF253552)),
                            ),
                          ),
                          child: Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              Row(
                                children: [
                                  Expanded(
                                    child: Text(
                                      rule.name.isNotEmpty
                                          ? rule.name
                                          : '端口映射 :${rule.localPort}',
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: const TextStyle(
                                        color: Colors.white,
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
                                    onPressed: () =>
                                        widget.onRemoveRule(rule.id),
                                    icon: const Icon(
                                      Icons.delete_outline_rounded,
                                      size: 16,
                                      color: Color(0xFFF87171),
                                    ),
                                  ),
                                ],
                              ),
                              Text(
                                '127.0.0.1:${rule.boundPort > 0 ? rule.boundPort : rule.localPort}  →  ${rule.remoteHost}:${rule.remotePort}',
                                style: const TextStyle(
                                  color: Color(0xFF93C5FD),
                                  fontSize: 12,
                                  fontWeight: FontWeight.w600,
                                  fontFeatures: [FontFeature.tabularFigures()],
                                ),
                              ),
                              const SizedBox(height: 6),
                              Wrap(
                                spacing: 10,
                                runSpacing: 4,
                                children: [
                                  Text(
                                    rule.boundPort > 0
                                        ? '状态: 监听中'
                                        : (rule.enabled ? '状态: 待连接' : '状态: 已停用'),
                                    style: TextStyle(
                                      color: rule.boundPort > 0
                                          ? const Color(0xFF4ADE80)
                                          : const Color(0xFF94A3B8),
                                      fontSize: 11,
                                      fontWeight: FontWeight.w600,
                                    ),
                                  ),
                                  Text(
                                    '活跃连接: ${rule.activeConns}',
                                    style: const TextStyle(
                                      color: Color(0xFFCBD5E1),
                                      fontSize: 11,
                                    ),
                                  ),
                                  Text(
                                    'TX ${_formatBytes(rule.txBytes)} / RX ${_formatBytes(rule.rxBytes)}',
                                    style: const TextStyle(
                                      color: Color(0xFF94A3B8),
                                      fontSize: 11,
                                      fontFeatures: [
                                        FontFeature.tabularFigures(),
                                      ],
                                    ),
                                  ),
                                ],
                              ),
                              if (rule.error.isNotEmpty) ...[
                                const SizedBox(height: 6),
                                Text(
                                  rule.error,
                                  style: const TextStyle(
                                    color: Color(0xFFFCA5A5),
                                    fontSize: 11,
                                  ),
                                ),
                              ],
                            ],
                          ),
                        ),
                  ],
                ),
              ),
            ),
          ],
        ),
      ),
    );

    if (isDesktop) {
      return Align(
        alignment: Alignment.centerRight,
        child: SizedBox(
          width: math.min(440.0, screenSize.width * 0.92),
          height: screenSize.height,
          child: panel,
        ),
      );
    }

    return Align(
      alignment: Alignment.bottomCenter,
      child: SizedBox(
        width: screenSize.width,
        height: math.min(screenSize.height * 0.82, 560.0),
        child: SafeArea(top: false, child: panel),
      ),
    );
  }

  InputDecoration _fieldDecoration(String hint) {
    return InputDecoration(
      isDense: true,
      filled: true,
      fillColor: const Color(0xFF0A101E),
      hintText: hint,
      hintStyle: const TextStyle(color: Color(0xFF64748B), fontSize: 11.5),
      border: const OutlineInputBorder(
        borderSide: BorderSide(color: Color(0xFF2B394F)),
        borderRadius: BorderRadius.all(Radius.circular(8)),
      ),
      enabledBorder: const OutlineInputBorder(
        borderSide: BorderSide(color: Color(0xFF2B394F)),
        borderRadius: BorderRadius.all(Radius.circular(8)),
      ),
      focusedBorder: const OutlineInputBorder(
        borderSide: BorderSide(color: Color(0xFF5B93FF)),
        borderRadius: BorderRadius.all(Radius.circular(8)),
      ),
      contentPadding: const EdgeInsets.symmetric(horizontal: 10, vertical: 9),
    );
  }

  Widget _infoStrip(String text, {bool isWarn = false}) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
      decoration: BoxDecoration(
        color: isWarn ? const Color(0x33F59E0B) : const Color(0x283370FF),
        borderRadius: BorderRadius.circular(10),
        border: Border.all(
          color: isWarn ? const Color(0xFFF59E0B) : const Color(0xFF3370FF),
        ),
      ),
      child: Text(
        text,
        style: TextStyle(
          color: isWarn ? const Color(0xFFFDE68A) : const Color(0xFFBFDBFE),
          fontSize: 11.5,
          height: 1.35,
        ),
      ),
    );
  }
}
