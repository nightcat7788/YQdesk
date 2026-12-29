import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/gnb_network.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import '../widgets/device_link_artwork.dart';
import '../widgets/dialogs.dart';
import '../widgets/motion_primitives.dart';
import '../widgets/qr_connect_dialog.dart';
import '../widgets/status_banner.dart';

class AssistScreen extends StatefulWidget {
  const AssistScreen({super.key, required this.bridge});

  final YqFfiBridge bridge;

  @override
  State<AssistScreen> createState() => _AssistScreenState();
}

class _AssistScreenState extends State<AssistScreen> {
  final TextEditingController _partnerIdController = TextEditingController();
  final TextEditingController _partnerCodeController = TextEditingController();

  bool _showLocalCode = false;
  bool _showPartnerCode = false;
  String _permission = 'control';
  String _parseBanner = '';
  String _activeCopiedSlot = '';
  Timer? _copiedResetTimer;
  final _targetFocus = FocusNode();
  final _codeFocus = FocusNode();
  final _localAnchor = GlobalKey();
  String _lastTarget = '';
  int _inputRevision = 0;
  String? _inputError;
  String? _codeError;

  @override
  void dispose() {
    _copiedResetTimer?.cancel();
    _targetFocus.dispose();
    _codeFocus.dispose();
    _partnerIdController.dispose();
    _partnerCodeController.dispose();
    super.dispose();
  }

  void _notify(String message) {
    if (!mounted) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(SnackBar(content: Text(message)));
  }

  Future<void> _copyText(
    String value,
    String label, {
    String slot = '',
    bool showSnackBar = true,
  }) async {
    if (value.isEmpty) return;
    try {
      await Clipboard.setData(ClipboardData(text: value));
    } on PlatformException {
      _notify('无法写入剪贴板，请检查权限后重试');
      return;
    }
    if (!mounted) return;
    if (slot.isNotEmpty) {
      _copiedResetTimer?.cancel();
      setState(() => _activeCopiedSlot = slot);
      _copiedResetTimer = Timer(const Duration(milliseconds: 1500), () {
        if (mounted) setState(() => _activeCopiedSlot = '');
      });
    }
    if (showSnackBar) _notify('已复制$label');
  }

  // Never carry a password from an unrelated device into a new connection.
  void _setTarget(String text, {String? code, String feedback = ''}) {
    _inputRevision++;
    final key = connectionTargetKey(text);
    final changed = _lastTarget != key;
    if (_partnerIdController.text != text) {
      _partnerIdController.value = TextEditingValue(
        text: text,
        selection: TextSelection.collapsed(offset: text.length),
      );
    }
    if (changed || code != null) {
      _partnerCodeController.text = code ?? '';
      _showPartnerCode = false;
    }
    setState(() {
      _lastTarget = key;
      _parseBanner = feedback;
      _inputError = null;
      _codeError = null;
    });
  }

  void _readTarget(String raw, {bool pasted = false}) {
    final text = raw.trim();
    final looksStructured =
        YqShareParseResult.containsCredentials(text) ||
        text.contains('\n') ||
        RegExp(r'[：:]|\bID\b', caseSensitive: false).hasMatch(text);
    if (looksStructured && text.length >= 9) {
      final parsed = widget.bridge.parseShareText(text);
      final id = parsed.id?.trim() ?? '';
      if (parsed.ok && _looksLikeTarget(id)) {
        _setTarget(
          id,
          code: parsed.code ?? '',
          feedback: parsed.isTicket
              ? '已识别直连票据'
              : parsed.code == null
              ? '已识别设备 ID'
              : '已自动拆分分享文案，已填入设备 ID 和验证码',
        );
        return;
      }
    }
    if (pasted && !_looksLikeTarget(text)) {
      _notify('剪贴板中未找到设备 ID 或直连票据');
      return;
    }
    _setTarget(pasted ? text : raw, code: pasted ? '' : null);
  }

  bool _looksLikeTarget(String text) {
    final key = connectionTargetKey(text);
    if (key.startsWith('YQ1.')) {
      return RegExp(r'^YQ1\.[a-zA-Z0-9_-]+=*$').hasMatch(key);
    }
    if (YqShareParseResult.containsCredentials(key)) return false;
    if (RegExp(r'^\d{9}$').hasMatch(key)) return true;
    if (key.contains(RegExp(r'[\s/?#@]'))) return false;
    // The native bridge checks the specific LAN address or key.
    return (key.startsWith('lan:') && key.length > 4) ||
        (key.contains('.') && !key.startsWith('.') && !key.endsWith('.')) ||
        ':'.allMatches(key).length > 1;
  }

  Future<void> _pasteFromClipboard() async {
    final revision = ++_inputRevision;
    try {
      final data = await Clipboard.getData(Clipboard.kTextPlain);
      if (!mounted || revision != _inputRevision) return;
      final text = data?.text?.trim() ?? '';
      if (text.isEmpty) {
        _notify('剪贴板里没有可粘贴的文字');
        return;
      }
      _readTarget(text, pasted: true);
    } on PlatformException {
      if (revision != _inputRevision) return;
      _notify('无法读取剪贴板，请手动输入设备 ID');
    }
  }

  void _connectNow({bool files = false, bool terminal = false}) {
    final target = connectionTargetKey(_partnerIdController.text);
    final state = widget.bridge.state;
    if (state.session.isActive ||
        state.prompt != null ||
        state.session.pinAlert != null) {
      return;
    }
    if ((files || terminal) && _permission != 'control') return;
    final error = target.isEmpty
        ? '请输入对方的设备 ID 或粘贴直连票据'
        : state.isLocalTarget(target)
        ? '这是本机 ID，请输入另一台设备的 ID'
        : !_looksLikeTarget(target)
        ? '请输入 9 位设备 ID、局域网地址或直连票据'
        : null;
    if (error != null) {
      setState(() => _inputError = error);
      _targetFocus.requestFocus();
      return;
    }
    final code = _partnerCodeController.text.trim();
    if (code.isEmpty &&
        state.requiresAccountPassword &&
        state.devices.any(
          (d) =>
              d.accountBound &&
              (connectionTargetKey(d.id) == target ||
                  d.effectiveTarget == target),
        )) {
      setState(() => _codeError = '该设备需要验证码或访问密码');
      _codeFocus.requestFocus();
      return;
    }
    FocusScope.of(context).unfocus();
    final res = widget.bridge.connect(
      target: target,
      code: code,
      permission: _permission,
      headlessFiles: files,
      headlessTerminal: terminal,
    );
    if (!res.ok) {
      _notify(res.message.isEmpty ? '未能连接，请检查设备 ID 和访问权限' : res.message);
    }
  }

  Future<void> _openLanConnectDialog(YqLanDeviceItem item) async {
    final device = item.toDeviceItem();
    final res = await showDialog<YqCommandResult>(
      context: context,
      builder: (_) => YqPasswordConnectDialog(
        device: device,
        lanMode: true,
        onConnect: (code, permission) => widget.bridge.connect(
          target: item.id,
          code: code,
          permission: permission,
        ),
        onDirectConnect:
            item.accountBound && !widget.bridge.state.requiresAccountPassword
            ? () {
                final directRes = widget.bridge.connect(
                  target: item.id,
                  code: '',
                  permission: _permission,
                );
                if (!directRes.ok && directRes.message.isNotEmpty && mounted) {
                  ScaffoldMessenger.of(context)
                    ..hideCurrentSnackBar()
                    ..showSnackBar(SnackBar(content: Text(directRes.message)));
                }
              }
            : null,
      ),
    );
    if (res != null && mounted && res.message.isNotEmpty) {
      ScaffoldMessenger.of(context)
        ..hideCurrentSnackBar()
        ..showSnackBar(SnackBar(content: Text(res.message)));
    }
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
    final p = YqTheme.paletteOf(context);
    final width = MediaQuery.sizeOf(context).width;
    final compact = width < 600;
    final wide =
        width >= 940 && MediaQuery.textScalerOf(context).scale(14) <= 18;
    final local = YqWaterfallItem(
      key: _localAnchor,
      index: wide ? 0 : 1,
      child: _buildLocalDeviceCard(context, state, expandCard: wide),
    );
    final partner = YqWaterfallItem(
      index: wide ? 1 : 0,
      child: _buildPartnerConnectCard(context, state, expandCard: wide),
    );

    return SingleChildScrollView(
      keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
      padding: EdgeInsets.symmetric(
        horizontal: compact ? 14 : 24,
        vertical: compact ? 12 : 22,
      ),
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 1120),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              if (wide)
                IntrinsicHeight(
                  child: Row(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      Expanded(flex: 11, child: local),
                      const SizedBox(width: 18),
                      Expanded(flex: 9, child: partner),
                    ],
                  ),
                )
              else ...[
                Row(
                  children: [
                    Expanded(
                      child: Text(
                        '远程协助',
                        style: TextStyle(
                          color: p.textPrimary,
                          fontSize: 21,
                          fontWeight: FontWeight.w800,
                        ),
                      ),
                    ),
                    TextButton.icon(
                      key: const Key('jump_to_local'),
                      onPressed: () {
                        FocusScope.of(context).unfocus();
                        final anchor = _localAnchor.currentContext;
                        if (anchor != null) {
                          Scrollable.ensureVisible(
                            anchor,
                            duration: MediaQuery.disableAnimationsOf(context)
                                ? Duration.zero
                                : const Duration(milliseconds: 250),
                            curve: Curves.easeOut,
                          );
                        }
                      },
                      icon: const Icon(Icons.ios_share_rounded, size: 17),
                      label: const Text('分享本机'),
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                partner,
                const SizedBox(height: 16),
                local,
              ],
              const SizedBox(height: 18),
              YqWaterfallItem(
                index: 2,
                child: _buildRecentDevicesSection(context, state),
              ),
              const SizedBox(height: 16),
              YqWaterfallItem(
                index: 3,
                child: _buildLanDiscoverySection(
                  context,
                  state,
                  isCompact: compact,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildLocalDeviceCard(
    BuildContext context,
    YqState state, {
    required bool expandCard,
  }) {
    final p = YqTheme.paletteOf(context);
    final allow = state.allowRemote;
    final compactId = state.deviceId.replaceAll(
      RegExp(r'[\s\u2009\u00A0]+'),
      '',
    );
    final hasRegisteredId = RegExp(r'^\d{9}$').hasMatch(compactId);
    final displayCode = state.deviceCode.isEmpty
        ? '------'
        : (allow && _showLocalCode
              ? state.deviceCode
              : '•' * state.deviceCode.length.clamp(6, 10));

    return YqSectionCard(
      key: const Key('assist_local_device_card'),
      padding: EdgeInsets.all(MediaQuery.sizeOf(context).width < 380 ? 14 : 20),
      title: '本机信息',
      subtitle: state.deviceName,
      expandChild: expandCard,
      trailing: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(
            allow ? '允许远控' : '已暂停',
            style: TextStyle(
              color: allow ? p.okFg : p.textMuted,
              fontSize: 12.5,
              fontWeight: FontWeight.w700,
            ),
          ),
          const SizedBox(width: 6),
          Switch(
            key: const Key('allow_remote_switch'),
            value: allow,
            onChanged: (enabled) {
              setState(() => _showLocalCode = false);
              final result = widget.bridge.setAllowRemote(enabled);
              if (!result.ok) {
                _notify(
                  result.message.isEmpty ? '无法保存远控设置，请检查权限后重试' : result.message,
                );
              }
            },
          ),
        ],
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisAlignment: expandCard
            ? MainAxisAlignment.spaceBetween
            : MainAxisAlignment.start,
        children: [
          Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              if (state.service.running ||
                  ((state.gnb.enabled || state.gnb.running) &&
                      state.gnb.virtualIp.trim().isNotEmpty)) ...[
                Wrap(
                  spacing: 8,
                  runSpacing: 8,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    if (state.service.running)
                      Container(
                        key: const Key('assist_service_guard_badge'),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 7,
                        ),
                        decoration: BoxDecoration(
                          color: p.okBg,
                          borderRadius: BorderRadius.circular(999),
                          border: Border.all(color: p.okBorder, width: 1.3),
                        ),
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            Icon(
                              Icons.verified_user_rounded,
                              size: 15,
                              color: p.okBorder,
                            ),
                            const SizedBox(width: 6),
                            Flexible(
                              child: Text(
                                '系统服务守护中（支持 UAC / 锁屏穿透）',
                                style: TextStyle(
                                  color: p.okFg,
                                  fontSize: 12.5,
                                  fontWeight: FontWeight.w700,
                                ),
                              ),
                            ),
                          ],
                        ),
                      ),
                    if ((state.gnb.enabled || state.gnb.running) &&
                        state.gnb.virtualIp.trim().isNotEmpty)
                      Tooltip(
                        message: state.gnb.running
                            ? '本机 OpenGNB 虚拟地址：${state.gnb.virtualIp.trim()}（点击复制）'
                            : '本机 OpenGNB 已分配地址：${state.gnb.virtualIp.trim()}，尚未就绪（点击复制）',
                        child: Material(
                          color: state.gnb.running ? p.okBg : p.warnBg,
                          borderRadius: BorderRadius.circular(999),
                          child: InkWell(
                            key: const Key('assist_local_gnb_badge'),
                            borderRadius: BorderRadius.circular(999),
                            onTap: () => _copyText(
                              state.gnb.virtualIp.trim(),
                              '本机 GNB 地址 (${state.gnb.virtualIp.trim()})',
                            ),
                            child: Container(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 11,
                                vertical: 6.5,
                              ),
                              decoration: BoxDecoration(
                                borderRadius: BorderRadius.circular(999),
                                border: Border.all(
                                  color: state.gnb.running
                                      ? p.okBorder
                                      : p.warnBorder,
                                  width: 1.2,
                                ),
                              ),
                              child: Row(
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  Icon(
                                    Icons.hub_rounded,
                                    size: 14,
                                    color: state.gnb.running
                                        ? p.okBorder
                                        : p.warnBorder,
                                  ),
                                  const SizedBox(width: 5),
                                  Flexible(
                                    child: Text(
                                      state.gnb.running
                                          ? 'GNB ${state.gnb.virtualIp.trim()}${state.gnb.directPeerCount > 0 ? ' · 已打通 ${state.gnb.directPeerCount} 台' : ' · 已就绪'}'
                                          : 'GNB ${state.gnb.virtualIp.trim()} · 未就绪',
                                      maxLines: 1,
                                      overflow: TextOverflow.ellipsis,
                                      style: YqTheme.monoStyle(
                                        color: state.gnb.running
                                            ? p.okFg
                                            : p.warnFg,
                                        fontSize: 12,
                                        fontWeight: FontWeight.w700,
                                      ),
                                    ),
                                  ),
                                  const SizedBox(width: 4),
                                  Icon(
                                    Icons.copy_rounded,
                                    size: 12.5,
                                    color: state.gnb.running
                                        ? p.okFg
                                        : p.warnFg,
                                  ),
                                ],
                              ),
                            ),
                          ),
                        ),
                      ),
                  ],
                ),
                const SizedBox(height: 12),
              ],
              _buildIdentity(
                context,
                state,
                compactId,
                hasRegisteredId,
                displayCode,
              ),
              if (!allow) ...[
                const SizedBox(height: 10),
                const YqStatusBanner(
                  kind: YqNetworkStatusKind.info,
                  message: '已暂停接收远程连接。你仍可以连接其他设备。',
                ),
              ],
            ],
          ),
          Padding(
            padding: const EdgeInsets.only(top: 14),
            child: _buildBottomShareAndTicketBar(context, state),
          ),
        ],
      ),
    );
  }

  Widget _buildIdentity(
    BuildContext context,
    YqState state,
    String compactId,
    bool registered,
    String displayCode,
  ) {
    final p = YqTheme.paletteOf(context);
    final dark = Theme.of(context).brightness == Brightness.dark;
    final allow = state.allowRemote;
    final hasCode = state.deviceCode.isNotEmpty;
    final ticket = state.service.running ? '' : state.ticket;
    final width = MediaQuery.sizeOf(context).width;
    final artwork =
        width >= 1180 || (width >= 520 && width < YqTheme.desktopBreakpoint);
    final label = TextStyle(
      color: p.textSecondary,
      fontSize: 12.5,
      fontWeight: FontWeight.w600,
    );
    final shareText = registered
        ? '设备 ID：${state.formattedDeviceId}${hasCode ? '\n验证码：${state.deviceCode}' : ''}'
        : ticket;
    return Container(
      key: const Key('assist_device_id_well'),
      decoration: BoxDecoration(
        gradient: LinearGradient(
          colors: [
            dark ? const Color(0xFF18191C) : const Color(0xFFFFFAF3),
            dark ? const Color(0xFF2A211C) : const Color(0xFFFFEDD8),
          ],
        ),
        borderRadius: BorderRadius.circular(14),
        border: Border.all(color: p.navActiveBorder.withAlpha(92)),
      ),
      clipBehavior: Clip.antiAlias,
      child: Stack(
        children: [
          if (artwork)
            Positioned(
              right: 0,
              top: 0,
              bottom: 0,
              width: 158,
              child: IgnorePointer(
                child: CustomPaint(painter: YqDeviceLinkArtwork(dark)),
              ),
            ),
          Padding(
            padding: EdgeInsets.fromLTRB(16, 15, artwork ? 158 : 10, 12),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text('设备 ID', style: label),
                Row(
                  children: [
                    Flexible(
                      child: FittedBox(
                        fit: BoxFit.scaleDown,
                        alignment: Alignment.centerLeft,
                        child: SelectableText(
                          state.formattedDeviceId,
                          style: YqTheme.monoStyle(
                            color: p.textPrimary,
                            fontSize: 32,
                            fontWeight: FontWeight.w800,
                            letterSpacing: 1.4,
                          ),
                        ),
                      ),
                    ),
                    const SizedBox(width: 6),
                    _copyAction(
                      'device_id',
                      '设备 ID',
                      allow && registered ? compactId : '',
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                if (state.service.running && !hasCode)
                  Text(
                    '已由系统服务托管，请使用固定访问密码或可信设备连接',
                    key: const Key('service_managed_code_hint'),
                    style: label,
                  )
                else ...[
                  Text('临时验证码', style: label),
                  Row(
                    children: [
                      Flexible(
                        child: FittedBox(
                          fit: BoxFit.scaleDown,
                          child: Text(
                            displayCode,
                            key: const Key('local_device_code_text'),
                            style: YqTheme.monoStyle(
                              color: p.textPrimary,
                              fontSize: 21,
                              letterSpacing: 2.6,
                            ),
                          ),
                        ),
                      ),
                      const SizedBox(width: 4),
                      IconButton(
                        key: const Key('toggle_local_code_visibility'),
                        tooltip: _showLocalCode ? '隐藏验证码' : '显示验证码',
                        onPressed: allow && hasCode
                            ? () => setState(
                                () => _showLocalCode = !_showLocalCode,
                              )
                            : null,
                        icon: Icon(
                          _showLocalCode
                              ? Icons.visibility_off_outlined
                              : Icons.visibility_outlined,
                          size: 19,
                        ),
                      ),
                      _copyAction(
                        'device_code',
                        '验证码',
                        allow ? state.deviceCode : '',
                      ),
                    ],
                  ),
                ],
                const SizedBox(height: 6),
                TextButton(
                  key: const Key('copy_share_text_button'),
                  style: TextButton.styleFrom(
                    foregroundColor: _activeCopiedSlot == 'share_text'
                        ? p.okFg
                        : p.navActiveFg,
                    backgroundColor: _activeCopiedSlot == 'share_text'
                        ? p.okBg
                        : p.navActiveBg,
                    shape: RoundedRectangleBorder(
                      borderRadius: BorderRadius.circular(9),
                    ),
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 9,
                    ),
                  ),
                  onPressed: !allow || shareText.isEmpty
                      ? null
                      : () => _copyText(
                          shareText,
                          '分享信息',
                          slot: 'share_text',
                          showSnackBar: false,
                        ),
                  child: YqInlineCopiedLabel(
                    copied: _activeCopiedSlot == 'share_text',
                    idleIcon: Icons.copy_all_rounded,
                    iconSize: 16,
                    idleLabel: !registered
                        ? '复制直连票据'
                        : (hasCode ? '复制 ID 和验证码' : '复制分享文案'),
                  ),
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }

  Widget _copyAction(String slot, String label, String value) {
    final copied = _activeCopiedSlot == slot;
    final p = YqTheme.paletteOf(context);
    return IconButton(
      key: Key('copy_${slot}_button'),
      tooltip: copied ? '已复制' : '复制$label',
      onPressed: value.isEmpty
          ? null
          : () => _copyText(value, label, slot: slot, showSnackBar: false),
      icon: copied
          ? Text(
              '✓ 已复制',
              style: TextStyle(
                color: p.okFg,
                fontSize: 12,
                fontWeight: FontWeight.w600,
              ),
            )
          : const Icon(Icons.copy_rounded, size: 17),
    );
  }

  Widget _buildBottomShareAndTicketBar(BuildContext context, YqState state) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final width = MediaQuery.sizeOf(context).width;
    final isNarrow = width < 570 || (width >= 760 && width < 1200);
    final allow = state.allowRemote;
    final canUseTicket = allow && !state.service.running;
    final share = state.share;
    final isShareActive = share.active && share.shareUrl.isNotEmpty;

    final ticketRow = Wrap(
      spacing: 8,
      runSpacing: 6,
      alignment: WrapAlignment.spaceBetween,
      crossAxisAlignment: WrapCrossAlignment.center,
      children: [
        Container(
          padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 4),
          decoration: BoxDecoration(
            color: p.infoBg,
            borderRadius: BorderRadius.circular(8),
            border: Border.all(color: p.infoBorder.withAlpha(140)),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(Icons.verified_user_outlined, size: 14, color: p.infoBorder),
              const SizedBox(width: 5),
              Flexible(
                child: Text(
                  state.authSummary.isNotEmpty ? state.authSummary : '验证码或弹窗确认',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    color: p.infoFg,
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
            ],
          ),
        ),
        Wrap(
          spacing: 6,
          runSpacing: 6,
          children: [
            OutlinedButton(
              key: const Key('copy_ticket_button'),
              style: OutlinedButton.styleFrom(
                visualDensity: VisualDensity.compact,
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                backgroundColor: _activeCopiedSlot == 'ticket' ? p.okBg : null,
                foregroundColor: _activeCopiedSlot == 'ticket' ? p.okFg : null,
                side: _activeCopiedSlot == 'ticket'
                    ? BorderSide(color: p.okBorder, width: 1.2)
                    : null,
                padding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 7,
                ),
              ),
              onPressed: canUseTicket && state.ticket.isNotEmpty
                  ? () => _copyText(
                      state.ticket,
                      '直连票据',
                      slot: 'ticket',
                      showSnackBar: false,
                    )
                  : null,
              child: YqInlineCopiedLabel(
                copied: _activeCopiedSlot == 'ticket',
                idleIcon: Icons.link_rounded,
                idleLabel: '复制票据',
                iconSize: 15,
              ),
            ),
            OutlinedButton.icon(
              key: const Key('refresh_ticket_button'),
              style: OutlinedButton.styleFrom(
                visualDensity: VisualDensity.compact,
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                padding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 7,
                ),
              ),
              onPressed: canUseTicket ? () => widget.bridge.newTicket() : null,
              icon: const Icon(Icons.refresh_rounded, size: 15),
              label: const Text('刷新票据'),
            ),
          ],
        ),
        if (state.service.running)
          Text(
            '系统服务接管期间无法使用直连票据，请使用设备 ID 连接。',
            style: TextStyle(color: p.infoFg, fontSize: 12),
          ),
      ],
    );

    if (isShareActive) {
      final remainingMins = share.remainingMinutes();
      return Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          AnimatedOpacity(
            duration: const Duration(milliseconds: 180),
            opacity: allow ? 1.0 : 0.52,
            child: Container(
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
              decoration: BoxDecoration(
                color: p.cardSubtleBg,
                borderRadius: BorderRadius.circular(10),
                border: Border.all(color: p.border),
              ),
              child: ticketRow,
            ),
          ),
          const SizedBox(height: 8),
          Container(
            key: const Key('assist_share_active_card'),
            width: double.infinity,
            padding: const EdgeInsets.symmetric(horizontal: 11, vertical: 9),
            decoration: BoxDecoration(
              gradient: YqTheme.uuHeroGradient(isDark),
              borderRadius: BorderRadius.circular(12),
              border: Border.all(color: p.navActiveBorder, width: 1.35),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Wrap(
                  spacing: 8,
                  runSpacing: 6,
                  alignment: WrapAlignment.spaceBetween,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    Container(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 9,
                        vertical: 4,
                      ),
                      decoration: BoxDecoration(
                        color: p.okBg,
                        borderRadius: BorderRadius.circular(999),
                        border: Border.all(color: p.okBorder.withAlpha(170)),
                      ),
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Icon(
                            Icons.visibility_outlined,
                            size: 13.5,
                            color: p.okBorder,
                          ),
                          const SizedBox(width: 5),
                          Flexible(
                            child: Text(
                              '仅观看 · 剩余 $remainingMins 分钟',
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: TextStyle(
                                color: p.okFg,
                                fontSize: 11.5,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                          ),
                        ],
                      ),
                    ),
                    Wrap(
                      spacing: 6,
                      runSpacing: 6,
                      children: [
                        OutlinedButton(
                          key: const Key('assist_share_copy_btn'),
                          style: OutlinedButton.styleFrom(
                            visualDensity: VisualDensity.compact,
                            tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                            backgroundColor: _activeCopiedSlot == 'share_url'
                                ? p.okBg
                                : p.cardBg,
                            foregroundColor: _activeCopiedSlot == 'share_url'
                                ? p.okFg
                                : p.navActiveFg,
                            side: BorderSide(
                              color: _activeCopiedSlot == 'share_url'
                                  ? p.okBorder
                                  : p.navActiveBorder.withAlpha(170),
                              width: _activeCopiedSlot == 'share_url'
                                  ? 1.2
                                  : 1.0,
                            ),
                            padding: const EdgeInsets.symmetric(
                              horizontal: 10,
                              vertical: 6,
                            ),
                            textStyle: const TextStyle(
                              fontFamily: YqTheme.uiFontFamily,
                              fontFamilyFallback: YqTheme.cjkFontFallback,
                              fontSize: 12,
                              fontWeight: FontWeight.w700,
                            ),
                          ),
                          onPressed: () => _copyText(
                            share.shareUrl,
                            '网页分享链接',
                            slot: 'share_url',
                            showSnackBar: false,
                          ),
                          child: YqInlineCopiedLabel(
                            copied: _activeCopiedSlot == 'share_url',
                            idleIcon: Icons.copy_rounded,
                            idleLabel: '复制链接',
                            iconSize: 14,
                            fontSize: 12,
                          ),
                        ),
                        OutlinedButton.icon(
                          key: const Key('assist_share_revoke_btn'),
                          style: OutlinedButton.styleFrom(
                            visualDensity: VisualDensity.compact,
                            tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                            backgroundColor: p.errorBg,
                            foregroundColor: p.errorFg,
                            side: BorderSide(color: p.errorBorder, width: 1.2),
                            padding: const EdgeInsets.symmetric(
                              horizontal: 10,
                              vertical: 6,
                            ),
                            textStyle: const TextStyle(
                              fontFamily: YqTheme.uiFontFamily,
                              fontFamilyFallback: YqTheme.cjkFontFallback,
                              fontSize: 12,
                              fontWeight: FontWeight.w700,
                            ),
                          ),
                          onPressed: share.busy
                              ? null
                              : () => widget.bridge.shareRevoke(),
                          icon: const Icon(Icons.link_off_rounded, size: 14),
                          label: const Text('撤回'),
                        ),
                      ],
                    ),
                  ],
                ),
                const SizedBox(height: 7),
                Container(
                  width: double.infinity,
                  padding: const EdgeInsets.symmetric(
                    horizontal: 10,
                    vertical: 5,
                  ),
                  decoration: BoxDecoration(
                    color: p.cardBg,
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(color: p.border),
                  ),
                  child: Row(
                    children: [
                      Icon(
                        Icons.public_rounded,
                        size: 14,
                        color: p.navActiveFg,
                      ),
                      const SizedBox(width: 6),
                      Expanded(
                        child: Text(
                          share.shareUrl,
                          key: const Key('assist_share_url_text'),
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: YqTheme.monoStyle(
                            color: p.textPrimary,
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              ],
            ),
          ),
        ],
      );
    }

    final descText = Text(
      '生成 15 分钟只读网页观看链接，对方用浏览器打开即看',
      style: TextStyle(color: p.textSecondary, fontSize: 11, height: 1.25),
    );

    final qrBtn = OutlinedButton.icon(
      key: const Key('assist_qr_btn'),
      style: OutlinedButton.styleFrom(
        visualDensity: VisualDensity.compact,
        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        backgroundColor: p.cardSubtleBg,
        foregroundColor: p.textPrimary,
        side: BorderSide(color: p.border, width: 1.1),
        padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 6),
        textStyle: const TextStyle(
          fontFamily: YqTheme.uiFontFamily,
          fontFamilyFallback: YqTheme.cjkFontFallback,
          fontSize: 12,
          fontWeight: FontWeight.w700,
        ),
      ),
      onPressed:
          (!allow ||
              !RegExp(r'^\d{9}$').hasMatch(connectionTargetKey(state.deviceId)))
          ? null
          : () => showDialog<void>(
              context: context,
              builder: (_) => YqQrConnectDialog(
                deviceName: state.deviceName,
                deviceId: state.deviceId,
                serverUrl: state.serverUrl,
              ),
            ),
      icon: const Icon(Icons.qr_code_2_rounded, size: 14),
      label: const Text('扫码快连'),
    );

    final createBtn = OutlinedButton.icon(
      key: const Key('assist_share_create_btn'),
      style: OutlinedButton.styleFrom(
        visualDensity: VisualDensity.compact,
        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        backgroundColor: allow ? p.navActiveBg : p.cardSubtleBg,
        foregroundColor: p.navActiveFg,
        side: BorderSide(
          color: allow ? p.navActiveBorder.withAlpha(170) : p.border,
          width: 1.2,
        ),
        padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 6),
        textStyle: const TextStyle(
          fontFamily: YqTheme.uiFontFamily,
          fontFamilyFallback: YqTheme.cjkFontFallback,
          fontSize: 12,
          fontWeight: FontWeight.w700,
        ),
      ),
      onPressed: (!allow || share.busy)
          ? null
          : () => widget.bridge.shareCreate(),
      icon: Icon(
        share.busy ? Icons.hourglass_top_rounded : Icons.ios_share_rounded,
        size: 14,
      ),
      label: const Text('分享观看链接'),
    );

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        AnimatedOpacity(
          duration: const Duration(milliseconds: 180),
          opacity: allow ? 1.0 : 0.52,
          child: Container(
            width: double.infinity,
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
            decoration: BoxDecoration(
              color: p.cardSubtleBg,
              borderRadius: BorderRadius.circular(10),
              border: Border.all(color: p.border),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                ticketRow,
                const Divider(height: 12),
                if (isNarrow)
                  Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      Row(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Padding(
                            padding: const EdgeInsets.only(top: 1),
                            child: Icon(
                              Icons.public_rounded,
                              size: 14,
                              color: p.navActiveFg,
                            ),
                          ),
                          const SizedBox(width: 5),
                          Expanded(child: descText),
                        ],
                      ),
                      const SizedBox(height: 6),
                      Wrap(
                        spacing: 6,
                        runSpacing: 6,
                        children: [qrBtn, createBtn],
                      ),
                    ],
                  )
                else
                  Row(
                    children: [
                      Icon(
                        Icons.public_rounded,
                        size: 14,
                        color: p.navActiveFg,
                      ),
                      const SizedBox(width: 5),
                      Expanded(child: descText),
                      const SizedBox(width: 6),
                      qrBtn,
                      const SizedBox(width: 6),
                      createBtn,
                    ],
                  ),
              ],
            ),
          ),
        ),
        if (share.statusMessage.isNotEmpty) ...[
          const SizedBox(height: 6),
          _buildShareStatusLine(context, share),
        ],
      ],
    );
  }

  Widget _buildShareStatusLine(BuildContext context, YqShareLinkState share) {
    final p = YqTheme.paletteOf(context);
    final (
      Color bg,
      Color border,
      Color fg,
      IconData icon,
    ) = switch (share.resolvedStatusKind) {
      YqNetworkStatusKind.error => (
        p.errorBg,
        p.errorBorder,
        p.errorFg,
        Icons.error_outline_rounded,
      ),
      YqNetworkStatusKind.ok => (
        p.okBg,
        p.okBorder,
        p.okFg,
        Icons.check_circle_outline_rounded,
      ),
      YqNetworkStatusKind.info || YqNetworkStatusKind.none => (
        p.infoBg,
        p.infoBorder,
        p.infoFg,
        Icons.info_outline_rounded,
      ),
    };
    return Container(
      key: const Key('assist_share_status_line'),
      width: double.infinity,
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
      decoration: BoxDecoration(
        color: bg,
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: border.withAlpha(150)),
      ),
      child: Row(
        children: [
          Icon(icon, size: 14, color: border),
          const SizedBox(width: 6),
          Expanded(
            child: Text(
              share.statusMessage,
              style: TextStyle(
                color: fg,
                fontSize: 12,
                height: 1.3,
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildPartnerConnectCard(
    BuildContext context,
    YqState state, {
    required bool expandCard,
  }) {
    final p = YqTheme.paletteOf(context);
    final control = _permission == 'control';
    final width = MediaQuery.sizeOf(context).width;
    final narrow = width < 380 || (width >= 940 && width < 1050);
    final isTicket = _lastTarget.startsWith('YQ1.');
    final secondaryStyle = OutlinedButton.styleFrom(
      minimumSize: const Size(0, 42),
      padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 10),
    );
    return YqSectionCard(
      key: const Key('assist_partner_connect_card'),
      padding: EdgeInsets.all(narrow ? 14 : 20),
      title: '连接其他设备',
      subtitle: '输入设备 ID 或粘贴分享信息',
      expandChild: expandCard,
      trailing: TextButton.icon(
        key: const Key('paste_partner_button'),
        style: TextButton.styleFrom(
          foregroundColor: p.navActiveFg,
          padding: const EdgeInsets.symmetric(horizontal: 6),
        ),
        onPressed: _pasteFromClipboard,
        icon: const Icon(Icons.content_paste_rounded, size: 17),
        label: const Text('智能粘贴'),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisAlignment: expandCard
            ? MainAxisAlignment.spaceBetween
            : MainAxisAlignment.start,
        children: [
          Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              TextField(
                key: const Key('partner_id_field'),
                controller: _partnerIdController,
                focusNode: _targetFocus,
                autocorrect: false,
                enableSuggestions: false,
                obscureText: YqShareParseResult.containsCredentials(
                  _lastTarget,
                ),
                onChanged: (text) => _readTarget(text),
                textInputAction: TextInputAction.next,
                onSubmitted: (_) => _codeFocus.requestFocus(),
                style: YqTheme.monoStyle(
                  color: p.textPrimary,
                  fontSize: 16,
                  fontWeight: FontWeight.w700,
                  letterSpacing: 0.7,
                ),
                decoration: InputDecoration(
                  labelText: isTicket ? '直连票据' : '对方设备 ID',
                  hintText: '例如 619 204 831',
                  prefixIcon: const Icon(
                    Icons.desktop_windows_outlined,
                    size: 20,
                  ),
                  suffixIcon: _partnerIdController.text.isEmpty
                      ? null
                      : IconButton(
                          key: const Key('clear_partner_button'),
                          tooltip: '清空设备和验证码',
                          icon: const Icon(Icons.close_rounded, size: 18),
                          onPressed: () {
                            _setTarget('', code: '');
                            _targetFocus.requestFocus();
                          },
                        ),
                  errorText: _inputError,
                  errorMaxLines: 3,
                ),
              ),
              const SizedBox(height: 14),
              TextField(
                key: const Key('partner_code_field'),
                controller: _partnerCodeController,
                focusNode: _codeFocus,
                obscureText: !_showPartnerCode,
                autocorrect: false,
                enableSuggestions: false,
                textInputAction: TextInputAction.done,
                onChanged: (_) {
                  _inputRevision++;
                  if (_codeError != null || _parseBanner.isNotEmpty) {
                    setState(() {
                      _codeError = null;
                      _parseBanner = '';
                    });
                  }
                },
                onSubmitted: (_) => _connectNow(),
                style: YqTheme.monoStyle(
                  color: p.textPrimary,
                  fontSize: 15,
                  letterSpacing: 1,
                ),
                decoration: InputDecoration(
                  labelText: narrow ? '验证码或密码' : '验证码或访问密码',
                  errorText: _codeError,
                  errorMaxLines: 3,
                  hintText: '也可以等待对方确认',
                  prefixIcon: const Icon(Icons.lock_outline_rounded, size: 20),
                  suffixIcon: IconButton(
                    key: const Key('toggle_partner_code'),
                    tooltip: _showPartnerCode ? '隐藏验证码' : '显示验证码',
                    onPressed: () =>
                        setState(() => _showPartnerCode = !_showPartnerCode),
                    icon: Icon(
                      _showPartnerCode
                          ? Icons.visibility_off_outlined
                          : Icons.visibility_outlined,
                      size: 20,
                    ),
                  ),
                ),
              ),
              if (_parseBanner.isNotEmpty) ...[
                const SizedBox(height: 8),
                Semantics(
                  liveRegion: true,
                  child: Text(
                    '✓  $_parseBanner',
                    style: TextStyle(color: p.okFg, fontSize: 12.5),
                  ),
                ),
              ],
              const SizedBox(height: 18),
              Text(
                '连接权限',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 12.5,
                  fontWeight: FontWeight.w600,
                ),
              ),
              const SizedBox(height: 8),
              YqSegmentedPills<String>(
                expand: true,
                value: _permission,
                onChanged: (v) => setState(() => _permission = v),
                options: const [
                  YqPillOption(
                    value: 'control',
                    label: '控制桌面',
                    icon: Icons.mouse_outlined,
                  ),
                  YqPillOption(
                    value: 'view',
                    label: '仅观看',
                    icon: Icons.visibility_outlined,
                  ),
                ],
              ),
              if (state.assistHint.isNotEmpty) ...[
                const SizedBox(height: 10),
                YqStatusBanner(
                  kind: YqNetworkStatusKind.info,
                  message: state.assistHint,
                ),
              ],
            ],
          ),
          Padding(
            padding: const EdgeInsets.only(top: 18),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                YqSpringPressable(
                  child: FilledButton.icon(
                    key: const Key('connect_partner_button'),
                    style: FilledButton.styleFrom(
                      minimumSize: const Size(0, 48),
                    ),
                    onPressed: () => _connectNow(),
                    icon: Icon(
                      control
                          ? Icons.arrow_forward_rounded
                          : Icons.visibility_outlined,
                      size: 19,
                    ),
                    label: Text(control ? '连接远程桌面' : '仅观看屏幕'),
                  ),
                ),
                const SizedBox(height: 10),
                if (control)
                  Row(
                    children: [
                      Expanded(
                        child: OutlinedButton.icon(
                          key: const Key('partner_files_button'),
                          style: secondaryStyle,
                          onPressed: () => _connectNow(files: true),
                          icon: const Icon(
                            Icons.folder_open_outlined,
                            size: 17,
                          ),
                          label: const Text('文件传输'),
                        ),
                      ),
                      const SizedBox(width: 10),
                      Expanded(
                        child: OutlinedButton.icon(
                          key: const Key('partner_terminal_button'),
                          style: secondaryStyle,
                          onPressed: () => _connectNow(terminal: true),
                          icon: const Icon(Icons.terminal_rounded, size: 17),
                          label: const Text('远程终端'),
                        ),
                      ),
                    ],
                  )
                else
                  Padding(
                    padding: const EdgeInsets.symmetric(vertical: 10),
                    child: Text(
                      '仅查看对方的屏幕，不能操作键鼠或传输文件。',
                      style: TextStyle(color: p.textSecondary, fontSize: 12.5),
                      textAlign: TextAlign.center,
                    ),
                  ),
              ],
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildLanDiscoverySection(
    BuildContext context,
    YqState state, {
    required bool isCompact,
  }) {
    final p = YqTheme.paletteOf(context);
    final rescanStyle = OutlinedButton.styleFrom(
      visualDensity: VisualDensity.compact,
      padding: EdgeInsets.symmetric(
        horizontal: isCompact ? 10 : 12,
        vertical: isCompact ? 6 : 8,
      ),
    );

    final subtitle = state.lanDevices.isNotEmpty && state.lanDiscovery
        ? '发现 ${state.lanDevices.length} 台设备，选择设备可通过局域网直连'
        : null;

    Widget body;
    if (!state.lanDiscovery) {
      body = Container(
        width: double.infinity,
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 14),
        decoration: BoxDecoration(
          color: p.cardSubtleBg,
          borderRadius: BorderRadius.circular(12),
          border: Border.all(color: p.border),
        ),
        child: Wrap(
          spacing: 12,
          runSpacing: 10,
          alignment: WrapAlignment.spaceBetween,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: [
            Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(Icons.wifi_off_rounded, color: p.textMuted, size: 20),
                const SizedBox(width: 10),
                Flexible(
                  child: Text(
                    '局域网自动发现已关闭，开启后可自动发现同网段内的受控设备。',
                    style: TextStyle(color: p.textSecondary, fontSize: 13),
                  ),
                ),
              ],
            ),
            FilledButton.icon(
              key: const Key('assist_lan_enable_btn'),
              style: FilledButton.styleFrom(
                visualDensity: VisualDensity.compact,
                padding: const EdgeInsets.symmetric(
                  horizontal: 14,
                  vertical: 9,
                ),
              ),
              onPressed: () {
                widget.bridge.setLanDiscovery(true);
              },
              icon: const Icon(Icons.radar_rounded, size: 16),
              label: const Text('一键开启'),
            ),
          ],
        ),
      );
    } else if (state.lanScanning && state.lanDevices.isEmpty) {
      body = Padding(
        padding: const EdgeInsets.symmetric(vertical: 16),
        child: Row(
          children: [
            const SizedBox(
              width: 18,
              height: 18,
              child: CircularProgressIndicator(strokeWidth: 2.2),
            ),
            const SizedBox(width: 12),
            Expanded(
              child: Text(
                '正在扫描同网段局域网设备，请稍候…',
                style: TextStyle(color: p.textSecondary, fontSize: 13.5),
              ),
            ),
          ],
        ),
      );
    } else if (state.lanDevices.isEmpty) {
      body = Padding(
        padding: const EdgeInsets.symmetric(vertical: 16),
        child: Row(
          children: [
            Icon(Icons.radar_rounded, color: p.textMuted, size: 22),
            const SizedBox(width: 10),
            Expanded(
              child: Text(
                '暂未发现同局域网内的其他 YQdesk 设备。请确认对方已开启远程协助。',
                style: TextStyle(color: p.textSecondary, fontSize: 13.5),
              ),
            ),
          ],
        ),
      );
    } else {
      final overlay = GnbNetwork(state);
      bool direct(int i) =>
          overlay.at(state.lanDevices[i].gnbIp)?.direct == true;
      body = LayoutBuilder(
        builder: (context, c) {
          final cols = c.maxWidth >= 820 ? 3 : (c.maxWidth >= 500 ? 2 : 1);
          const spacing = 12.0;
          final cardW = math.max(
            1.0,
            (c.maxWidth - spacing * (cols - 1)) / cols,
          );
          return Wrap(
            key: const Key('assist_lan_grid'),
            spacing: spacing,
            runSpacing: spacing,
            children: [
              for (var i = 0; i < state.lanDevices.length; i++)
                SizedBox(
                  width: cardW,
                  child: YqWaterfallItem(
                    key: ValueKey<String>(
                      'lan_wf_${state.lanDevices[i].endpointId}',
                    ),
                    index: i,
                    child: YqHoverCard(
                      key: Key(
                        'assist_lan_card_${state.lanDevices[i].endpointId}',
                      ),
                      padding: const EdgeInsets.symmetric(
                        horizontal: 13,
                        vertical: 12,
                      ),
                      onTap: () => _openLanConnectDialog(state.lanDevices[i]),
                      child: Row(
                        children: [
                          Stack(
                            clipBehavior: Clip.none,
                            children: [
                              Container(
                                width: 40,
                                height: 40,
                                decoration: BoxDecoration(
                                  color: p.navActiveBg,
                                  borderRadius: BorderRadius.circular(10),
                                  border: Border.all(
                                    color: p.navActiveBorder.withAlpha(110),
                                  ),
                                ),
                                child: Icon(
                                  _platformIcon(state.lanDevices[i].platform),
                                  color: p.navActiveFg,
                                  size: 20,
                                ),
                              ),
                              Positioned(
                                right: -2,
                                bottom: -2,
                                child: Container(
                                  width: 11,
                                  height: 11,
                                  decoration: BoxDecoration(
                                    shape: BoxShape.circle,
                                    color: YqTheme.emerald,
                                    border: Border.all(
                                      color: p.cardBg,
                                      width: 1.8,
                                    ),
                                    boxShadow: [
                                      BoxShadow(
                                        color: YqTheme.emerald.withAlpha(170),
                                        blurRadius: 6,
                                        spreadRadius: 0.6,
                                      ),
                                    ],
                                  ),
                                ),
                              ),
                            ],
                          ),
                          const SizedBox(width: 11),
                          Expanded(
                            child: Column(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: [
                                Text(
                                  state.lanDevices[i].name.isNotEmpty
                                      ? state.lanDevices[i].name
                                      : state.lanDevices[i].displayIp,
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: TextStyle(
                                    color: p.textPrimary,
                                    fontSize: 13.5,
                                    fontWeight: FontWeight.w700,
                                  ),
                                ),
                                const SizedBox(height: 4),
                                Wrap(
                                  spacing: 5,
                                  runSpacing: 3,
                                  crossAxisAlignment: WrapCrossAlignment.center,
                                  children: [
                                    _buildLanBadge(
                                      label: '局域网',
                                      bg: p.okBg,
                                      border: p.okBorder,
                                      fg: p.okFg,
                                    ),
                                    if (state
                                        .lanDevices[i]
                                        .gnbIp
                                        .isNotEmpty) ...[
                                      Tooltip(
                                        message: direct(i)
                                            ? 'OpenGNB 虚拟专网直连：${state.lanDevices[i].gnbIp}'
                                            : 'OpenGNB 已分配虚拟地址 ${state.lanDevices[i].gnbIp}（尚未确认打通）',
                                        child: _buildLanBadge(
                                          label: direct(i)
                                              ? 'GNB 直连'
                                              : 'GNB 已分配',
                                          bg: direct(i) ? p.okBg : p.warnBg,
                                          border: direct(i)
                                              ? p.okBorder
                                              : p.warnBorder,
                                          fg: direct(i) ? p.okFg : p.warnFg,
                                        ),
                                      ),
                                      Text(
                                        'GNB ${state.lanDevices[i].gnbIp}',
                                        key: Key(
                                          'assist_lan_gnb_ip_${state.lanDevices[i].endpointId}',
                                        ),
                                        style: YqTheme.monoStyle(
                                          color: direct(i) ? p.okFg : p.warnFg,
                                          fontSize: 11.3,
                                          fontWeight: FontWeight.w700,
                                        ),
                                      ),
                                    ],
                                    if (state.lanDevices[i].accountBound)
                                      _buildLanBadge(
                                        label: '同账号',
                                        bg: p.infoBg,
                                        border: p.infoBorder,
                                        fg: p.infoFg,
                                      ),
                                    Text(
                                      state.lanDevices[i].displayIp.isNotEmpty
                                          ? state.lanDevices[i].displayIp
                                          : state.lanDevices[i].lanAddr,
                                      style: YqTheme.monoStyle(
                                        color: p.textSecondary,
                                        fontSize: 11.5,
                                        fontWeight: FontWeight.w600,
                                      ),
                                    ),
                                  ],
                                ),
                              ],
                            ),
                          ),
                          const SizedBox(width: 8),
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 9,
                              vertical: 5,
                            ),
                            decoration: BoxDecoration(
                              color: p.navActiveBg,
                              borderRadius: BorderRadius.circular(8),
                              border: Border.all(
                                color: p.navActiveBorder.withAlpha(140),
                              ),
                            ),
                            child: Row(
                              mainAxisSize: MainAxisSize.min,
                              children: [
                                Text(
                                  '连接',
                                  style: TextStyle(
                                    color: p.navActiveFg,
                                    fontSize: 12,
                                    fontWeight: FontWeight.w700,
                                  ),
                                ),
                                const SizedBox(width: 2),
                                Icon(
                                  Icons.chevron_right_rounded,
                                  size: 15,
                                  color: p.navActiveFg,
                                ),
                              ],
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                ),
            ],
          );
        },
      );
    }

    return YqSectionCard(
      key: const Key('assist_lan_section'),
      padding: EdgeInsets.all(isCompact ? 14 : 20),
      title: '局域网发现',
      subtitle: subtitle,
      trailing: OutlinedButton.icon(
        key: const Key('assist_lan_rescan_btn'),
        style: rescanStyle,
        onPressed: state.lanDiscovery && !state.lanScanning
            ? () => widget.bridge.refreshLan()
            : null,
        icon: state.lanScanning
            ? const SizedBox(
                width: 14,
                height: 14,
                child: CircularProgressIndicator(strokeWidth: 2),
              )
            : const Icon(Icons.refresh_rounded, size: 16),
        label: const Text('重新扫描'),
      ),
      child: body,
    );
  }

  Widget _buildLanBadge({
    required String label,
    required Color bg,
    required Color border,
    required Color fg,
  }) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1.5),
      decoration: BoxDecoration(
        color: bg,
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: border),
      ),
      child: Text(
        label,
        style: TextStyle(
          color: fg,
          fontSize: 10.5,
          fontWeight: FontWeight.w700,
        ),
      ),
    );
  }

  Widget _buildRecentDevicesSection(BuildContext context, YqState state) {
    final p = YqTheme.paletteOf(context);
    return YqSectionCard(
      title: '最近连接',
      padding: const EdgeInsets.all(16),
      child: state.recentDevices.isEmpty
          ? Padding(
              padding: const EdgeInsets.symmetric(vertical: 18),
              child: Row(
                children: [
                  Icon(Icons.history_rounded, color: p.textMuted, size: 22),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Text(
                      '连接过的设备会显示在这里。',
                      style: TextStyle(color: p.textSecondary, fontSize: 13.5),
                    ),
                  ),
                ],
              ),
            )
          : LayoutBuilder(
              builder: (context, c) {
                final cols = c.maxWidth >= 820
                    ? 3
                    : (c.maxWidth >= 500 ? 2 : 1);
                const spacing = 12.0;
                final cardW = math.max(
                  1.0,
                  (c.maxWidth - spacing * (cols - 1)) / cols,
                );
                return Wrap(
                  key: const Key('recent_devices_grid'),
                  spacing: spacing,
                  runSpacing: spacing,
                  children: [
                    for (var i = 0; i < state.recentDevices.length; i++)
                      SizedBox(
                        width: cardW,
                        child: YqWaterfallItem(
                          key: ValueKey<String>(
                            'recent_wf_${state.recentDevices[i].id}',
                          ),
                          index: i,
                          child: YqHoverCard(
                            key: Key(
                              'recent_device_card_${state.recentDevices[i].id}',
                            ),
                            padding: const EdgeInsets.symmetric(
                              horizontal: 13,
                              vertical: 12,
                            ),
                            onTap: () {
                              final item = state.recentDevices[i];
                              _setTarget(item.id);
                              _connectNow();
                            },
                            child: Row(
                              children: [
                                Stack(
                                  clipBehavior: Clip.none,
                                  children: [
                                    Container(
                                      width: 40,
                                      height: 40,
                                      decoration: BoxDecoration(
                                        color: p.navActiveBg,
                                        borderRadius: BorderRadius.circular(10),
                                        border: Border.all(
                                          color: p.navActiveBorder.withAlpha(
                                            110,
                                          ),
                                        ),
                                      ),
                                      child: Icon(
                                        _platformIcon(
                                          state.recentDevices[i].platform,
                                        ),
                                        color: p.navActiveFg,
                                        size: 20,
                                      ),
                                    ),
                                    Positioned(
                                      right: -2,
                                      bottom: -2,
                                      child: Container(
                                        width: 11,
                                        height: 11,
                                        decoration: BoxDecoration(
                                          shape: BoxShape.circle,
                                          color: state.recentDevices[i].online
                                              ? YqTheme.emerald
                                              : p.borderStrong,
                                          border: Border.all(
                                            color: p.cardBg,
                                            width: 1.8,
                                          ),
                                          boxShadow:
                                              state.recentDevices[i].online
                                              ? [
                                                  BoxShadow(
                                                    color: YqTheme.emerald
                                                        .withAlpha(160),
                                                    blurRadius: 6,
                                                    spreadRadius: 0.5,
                                                  ),
                                                ]
                                              : null,
                                        ),
                                      ),
                                    ),
                                  ],
                                ),
                                const SizedBox(width: 11),
                                Expanded(
                                  child: Column(
                                    crossAxisAlignment:
                                        CrossAxisAlignment.start,
                                    children: [
                                      Text(
                                        state.recentDevices[i].name.isNotEmpty
                                            ? state.recentDevices[i].name
                                            : state.recentDevices[i].displayId,
                                        maxLines: 1,
                                        overflow: TextOverflow.ellipsis,
                                        style: TextStyle(
                                          color: p.textPrimary,
                                          fontSize: 13.5,
                                          fontWeight: FontWeight.w700,
                                        ),
                                      ),
                                      const SizedBox(height: 4),
                                      Wrap(
                                        spacing: 6,
                                        runSpacing: 2,
                                        crossAxisAlignment:
                                            WrapCrossAlignment.center,
                                        children: [
                                          Text(
                                            state.recentDevices[i].displayId,
                                            style: YqTheme.monoStyle(
                                              color: p.textSecondary,
                                              fontSize: 12,
                                              fontWeight: FontWeight.w600,
                                            ),
                                          ),
                                          Text(
                                            state
                                                    .recentDevices[i]
                                                    .platform
                                                    .isNotEmpty
                                                ? state
                                                      .recentDevices[i]
                                                      .platform
                                                : '桌面',
                                            style: TextStyle(
                                              color: p.textMuted,
                                              fontSize: 11,
                                              fontWeight: FontWeight.w600,
                                            ),
                                          ),
                                        ],
                                      ),
                                    ],
                                  ),
                                ),
                                IconButton(
                                  key: Key(
                                    'recent_copy_id_${state.recentDevices[i].id}',
                                  ),
                                  tooltip:
                                      _activeCopiedSlot ==
                                          'recent_${state.recentDevices[i].id}'
                                      ? '✓ 已复制'
                                      : '复制设备 ID',
                                  visualDensity: VisualDensity.compact,
                                  style:
                                      _activeCopiedSlot ==
                                          'recent_${state.recentDevices[i].id}'
                                      ? IconButton.styleFrom(
                                          backgroundColor: p.okBg,
                                          foregroundColor: p.okFg,
                                        )
                                      : null,
                                  onPressed: () => _copyText(
                                    state.recentDevices[i].id,
                                    '设备 ID',
                                    slot: 'recent_${state.recentDevices[i].id}',
                                    showSnackBar: true,
                                  ),
                                  icon: Icon(
                                    _activeCopiedSlot ==
                                            'recent_${state.recentDevices[i].id}'
                                        ? Icons.check_rounded
                                        : Icons.copy_rounded,
                                    size: 16,
                                    color:
                                        _activeCopiedSlot ==
                                            'recent_${state.recentDevices[i].id}'
                                        ? p.okFg
                                        : p.textMuted,
                                  ),
                                ),
                              ],
                            ),
                          ),
                        ),
                      ),
                  ],
                );
              },
            ),
    );
  }

  IconData _platformIcon(String platform) {
    final lower = platform.toLowerCase();
    if (lower.contains('mac') || lower.contains('ios')) {
      return Icons.laptop_mac_rounded;
    }
    if (lower.contains('android')) {
      return Icons.phone_android_rounded;
    }
    if (lower.contains('linux')) {
      return Icons.terminal_rounded;
    }
    return Icons.desktop_windows_rounded;
  }
}
