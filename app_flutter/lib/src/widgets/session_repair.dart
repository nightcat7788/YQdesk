import 'package:flutter/foundation.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/device_directory.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import 'connection_trace_panel.dart';

/// Keep network investigation separate from the decision to redial. Only
/// explicit password entry can resend a request, using the original mode.
class SessionRepair extends StatefulWidget {
  const SessionRepair({super.key, required this.bridge, this.onRepair});

  final YqFfiBridge bridge;
  final ValueChanged<YqRepairDestination>? onRepair;

  @override
  State<SessionRepair> createState() => _SessionRepairState();
}

typedef _Fix = (String, YqRepairDestination, String);

_Fix _fixFor(String? reason, YqState state, String target) {
  final g = state.gnb;
  final mac = defaultTargetPlatform == TargetPlatform.macOS;
  const devices = YqRepairDestination.devices;
  const configure = YqRepairDestination.configure;
  const nearby = YqRepairDestination.nearby;
  if (reason == 'gnb_disabled') {
    return (
      '查看连接方式',
      YqRepairDestination.route,
      '当前策略只允许局域网。跨网需要两端加入同一 GNB 专网。',
    );
  }
  if (reason?.startsWith('gnb_') == true) {
    if (!g.supported) {
      return ('查找附近设备', nearby, '本机不支持内置 GNB。请在同一局域网中连接。');
    }
    if (!g.running &&
        (mac || !g.serviceManaged) &&
        (!g.binaryFound || (!mac && !g.wintunFound))) {
      if (mac) return ('检查组件', configure, '请换用包含 OpenGNB 的 Mac 版。');
      final missing = [
        if (!g.binaryFound) 'OpenGNB',
        if (!g.wintunFound) 'Wintun',
      ];
      return ('检查组件', configure, '本机缺少 ${missing.join(' 和 ')}。请使用完整安装包修复。');
    }
    if (!g.running) {
      return ('打开组网设置', configure, '检查两台设备是否已启动 GNB，并加入同一账号或房间。');
    }
    if (reason == 'gnb_lease_invalid' && state.usesGnbRoute && !g.busy) {
      return (
        '刷新并核对节点',
        YqRepairDestination.refresh,
        '刷新后核对设备身份和新地址，再从 GNB 内网重新选择设备。',
      );
    }
    final macPeerWithoutLan =
        reason == 'gnb_not_ready' &&
        state.connectionTrace?.failureOn(YqSessionRoute.lan)?.reason ==
            'no_lan_address' &&
        isMacPlatform(
          DeviceDirectory(state).lookup(target)?.device.platform ?? '',
        );
    return (
      '查看 GNB 节点',
      YqRepairDestination.gnb,
      macPeerWithoutLan
          ? '请在 Mac 端打开「GNB 内网」。若提示需要授权，请进入「配置内网」，点击「保存并应用」并完成系统授权。旧版缺少组件时可改用同一局域网。'
          : '请确认对方在线并已加入同一专网。仅分配地址时还不能确认链路可用。',
    );
  }
  return switch (reason) {
    'identity_changed' => ('重新选择设备', devices, '请先向设备所有者核实身份，不要沿用原地址或密码。'),
    'permission_denied' => ('返回设备列表', devices, '请联系对方确认访问权限。本次请求已停止。'),
    'authorization_timeout' => ('返回设备列表', devices, '请先联系对方，确认对方能够接收并批准新的请求。'),
    'ticket_expired' ||
    'invalid_target' => ('重新填写连接信息', nearby, '请向对方获取新的设备号或连接凭证。'),
    'directory_unavailable' => (
      '查找附近设备',
      nearby,
      '请检查目录服务和网络登录页。仍可选择已发现的局域网设备。',
    ),
    'no_lan_address' => ('查找附近设备', nearby, '确认双方使用同一物理网络，检查局域网发现和防火墙设置。'),
    'lan_failed' => (
      '返回设备列表',
      devices,
      '局域网直连无需 GNB。请确认对方已开启远程协助，并检查两端防火墙是否允许 YQdesk 在当前网络通信。',
    ),
    'peer_offline' || 'busy' => ('查看设备状态', devices, '等对方在线且空闲后，再从设备列表发起连接。'),
    'decode_failed' => ('返回设备列表', devices, '请检查主控端的显卡驱动和解码支持。线路可用时，画面仍可能无法显示。'),
    'input_failed' => ('返回设备列表', devices, '请检查被控端输入权限与会话授权。'),
    'cancelled' => ('返回设备列表', devices, '已停止本次连接，不会自动重试。'),
    _ => ('重新选择设备', devices, '先检查本机网络，再从列表选择要连接的设备。'),
  };
}

class _SessionRepairState extends State<SessionRepair> {
  final _code = TextEditingController();
  final _focus = FocusNode();
  bool _diagnosing = false;
  String? _feedback;
  late final Record? _initialIdentity;
  bool _invalidated = false;

  // Keep identity fields only. A stale password dialog must never silently
  // target a device from another account or a reused virtual address.
  Record _selection() {
    final state = widget.bridge.state;
    final target = widget.bridge.lastConnectTarget;
    final peer = DeviceDirectory(state).lookup(target);
    final g = state.gnb;
    return (
      target,
      widget.bridge.lastConnectModeLabel,
      state.deviceId,
      state.serverUrl,
      state.account.username,
      state.account.loggedIn,
      state.account.thisDeviceBound,
      state.requiresAccountPassword,
      state.networkRouteMode,
      g.mode,
      g.roomId,
      g.customConfDir,
      g.generation,
      g.localNodeId,
      g.virtualIp,
      peer?.target,
      peer?.device.id,
      peer?.device.platform,
      peer?.device.accountBound,
      peer?.gnbIp,
      peer?.node?.peer?.nodeId,
      peer?.unavailable,
    );
  }

  @override
  void initState() {
    super.initState();
    _initialIdentity = _requestCode(widget.bridge.state) ? _selection() : null;
  }

  @override
  void didUpdateWidget(SessionRepair oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!_invalidated &&
        _initialIdentity != null &&
        _selection() != _initialIdentity) {
      _invalidated = true;
      _code.clear();
    }
  }

  @override
  void dispose() {
    _code.dispose();
    _focus.dispose();
    super.dispose();
  }

  bool _requestCode(YqState state) {
    if (_invalidated || widget.bridge.lastConnectTarget.trim().isEmpty) {
      return false;
    }
    final last = state.connectionTrace?.events.last;
    if (last != null) {
      return last.stage == 'failed' &&
          (last.reason == 'password_required' ||
              last.reason == 'password_rejected');
    }
    final message = state.session.error;
    return !RegExp('拒绝|取消|身份|已更改|已改变').hasMatch(message) &&
        (message.contains('验证码') || message.contains('密码'));
  }

  void _submit() {
    final state = widget.bridge.state;
    if (state.session.phase != YqSessionPhase.error ||
        state.session.pinAlert != null ||
        state.prompt != null ||
        !_requestCode(state) ||
        _selection() != _initialIdentity) {
      return;
    }
    final code = _code.text.trim();
    if (code.isEmpty) {
      _focus.requestFocus();
      return;
    }
    _code.clear();
    final result = widget.bridge.retryLastConnectWithCode(code);
    if (mounted && !result.ok) {
      setState(() => _feedback = '无法重新连接，请返回设备列表核对目标。');
    }
  }

  void _diagnose() {
    if (widget.bridge.state.doctor.running) return;
    final result = widget.bridge.runNetworkDoctor();
    if (!mounted) return;
    setState(() {
      _diagnosing = result.ok;
      _feedback = result.ok ? null : '无法开始诊断，请稍后再试。';
    });
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final s = widget.bridge.state;
    final trace = s.connectionTrace;
    final last = trace?.events.last;
    final reason = last?.stage == 'cancelled'
        ? 'cancelled'
        : last?.stage == 'failed'
        ? last?.reason
        : null;
    final auth = _requestCode(s);
    final peer = auth
        ? DeviceDirectory(s).lookup(widget.bridge.lastConnectTarget)
        : null;
    final name = peer?.device.connectionName ?? '';
    final lanFailure = trace?.lanDialFailureLabel;
    final (action, destination, advice) = _fixFor(
      lanFailure == null ? reason : 'lan_failed',
      s,
      widget.bridge.lastConnectTarget,
    );
    final lan = trace?.failureOn(YqSessionRoute.lan);
    final gnb = trace?.failureOn(YqSessionRoute.gnb);
    final title =
        lanFailure ??
        switch (reason) {
          'cancelled' => '连接已取消',
          'gnb_disabled' when lan != null => '局域网暂不可用',
          'gnb_not_running' ||
          'gnb_not_ready' ||
          'gnb_lease_invalid' ||
          'gnb_failed' when lan != null && gnb != null => '两条线路均不可用',
          null => '远程连接已中断',
          _ => last?.reasonLabel ?? '连接失败',
        };
    final doctor = s.doctor;
    final compact = MediaQuery.sizeOf(context).width < 480;
    return Scaffold(
      backgroundColor: p.canvasBg,
      body: SafeArea(
        child: Center(
          child: SingleChildScrollView(
            padding: EdgeInsets.all(compact ? 12 : 24),
            child: Container(
              constraints: const BoxConstraints(maxWidth: 508),
              padding: EdgeInsets.all(compact ? 16 : 24),
              decoration: BoxDecoration(
                color: p.cardBg,
                borderRadius: BorderRadius.circular(20),
                border: Border.all(color: p.border),
              ),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Row(
                    children: [
                      Icon(
                        auth
                            ? Icons.lock_outline_rounded
                            : Icons.info_outline_rounded,
                        color: p.navActiveFg,
                      ),
                      const SizedBox(width: 10),
                      Expanded(
                        child: Text(
                          title,
                          style: TextStyle(
                            color: p.textPrimary,
                            fontSize: 18,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                      ),
                    ],
                  ),
                  if (auth) ...[
                    const SizedBox(height: 12),
                    Row(
                      children: [
                        if (name.isNotEmpty && peer?.isSelf == false) ...[
                          Flexible(
                            child: Text(
                              name,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                color: p.textPrimary,
                                fontWeight: FontWeight.w600,
                              ),
                            ),
                          ),
                          const SizedBox(width: 12),
                        ],
                        Text(
                          widget.bridge.lastConnectModeLabel,
                          style: TextStyle(color: p.navActiveFg),
                        ),
                      ],
                    ),
                  ],
                  const SizedBox(height: 10),
                  Text(
                    _invalidated
                        ? '设备或网络状态已变化，请重新选择设备。'
                        : trace == null && s.session.error.isNotEmpty
                        ? s.session.error
                        : auth
                        ? '请输入对方提供的临时验证码或固定访问密码。'
                        : advice,
                    style: TextStyle(color: p.textSecondary, height: 1.5),
                  ),
                  if (lan != null || gnb != null) ...[
                    const SizedBox(height: 16),
                    DecoratedBox(
                      decoration: BoxDecoration(
                        color: p.cardSubtleBg,
                        borderRadius: BorderRadius.circular(12),
                      ),
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 14,
                          vertical: 8,
                        ),
                        child: Column(
                          children: [
                            if (lan != null)
                              _line(
                                '局域网直连',
                                lan.reason == 'lan_failed'
                                    ? '已找到地址，未建立连接'
                                    : lan.reasonLabel ?? '线路不可用',
                                p,
                              ),
                            if (gnb != null)
                              _line('GNB 跨网', gnb.reasonLabel ?? '线路不可用', p),
                          ],
                        ),
                      ),
                    ),
                  ],
                  if (auth) ...[
                    const SizedBox(height: 16),
                    TextField(
                      key: const Key('stream_error_retry_code_input'),
                      controller: _code,
                      focusNode: _focus,
                      autofocus: true,
                      obscureText: true,
                      autocorrect: false,
                      enableSuggestions: false,
                      textInputAction: TextInputAction.done,
                      onSubmitted: (_) => _submit(),
                      decoration: const InputDecoration(
                        hintText: '临时验证码或访问密码',
                        prefixIcon: Icon(Icons.key_rounded),
                        border: OutlineInputBorder(),
                      ),
                    ),
                  ],
                  if (_feedback != null)
                    Text(_feedback!, style: TextStyle(color: p.warnFg)),
                  const SizedBox(height: 16),
                  Wrap(
                    spacing: 8,
                    runSpacing: 8,
                    children: [
                      if (auth)
                        FilledButton(
                          key: const Key('stream_error_retry_connect_btn'),
                          onPressed: _submit,
                          child: const Text('验证并重连'),
                        )
                      else if (widget.onRepair != null && reason != 'cancelled')
                        FilledButton(
                          key: const Key('session_repair_action'),
                          onPressed: () => widget.onRepair!(
                            _invalidated
                                ? YqRepairDestination.devices
                                : destination,
                          ),
                          child: Text(_invalidated ? '重新选择设备' : action),
                        ),
                      OutlinedButton(
                        key: const Key('stream_error_back_home_btn'),
                        onPressed: widget.bridge.disconnectSession,
                        child: const Text('返回主界面'),
                      ),
                    ],
                  ),
                  if (trace != null) ...[
                    const SizedBox(height: 18),
                    ConnectionTracePanel(trace: trace),
                  ],
                  const SizedBox(height: 8),
                  Align(
                    alignment: Alignment.centerLeft,
                    child: TextButton.icon(
                      key: const Key('session_run_doctor'),
                      icon: const Icon(Icons.network_check_rounded, size: 18),
                      onPressed: doctor.running ? null : _diagnose,
                      label: Text(
                        doctor.running
                            ? '正在诊断…'
                            : _diagnosing
                            ? '重新诊断'
                            : '运行网络诊断',
                      ),
                    ),
                  ),
                  if (_diagnosing && doctor.hasResult && !doctor.running) ...[
                    Text(
                      doctor.summary,
                      style: TextStyle(
                        color: p.textPrimary,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    if (doctor.advice.isNotEmpty)
                      Text(
                        doctor.advice,
                        style: TextStyle(color: p.textSecondary),
                      ),
                    for (final item in doctor.items)
                      _line(
                        item.label,
                        item.status == 'ok' ? '正常' : item.detail,
                        p,
                      ),
                  ],
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _line(String label, String detail, YqPalette p) => Padding(
    padding: const EdgeInsets.symmetric(vertical: 5),
    child: Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Expanded(
          flex: 2,
          child: Text(
            label,
            style: TextStyle(
              color: p.textPrimary,
              fontWeight: FontWeight.w600,
              fontSize: 13,
            ),
          ),
        ),
        const SizedBox(width: 8),
        Expanded(
          flex: 3,
          child: Text(
            detail,
            style: TextStyle(color: p.textSecondary, fontSize: 13, height: 1.4),
          ),
        ),
      ],
    ),
  );
}
