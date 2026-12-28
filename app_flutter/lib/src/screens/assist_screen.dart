import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../bridge/yq_ffi_bridge.dart';
import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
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
  bool _suppressAutoParse = false;
  String _activeCopiedSlot = '';
  Timer? _copiedResetTimer;

  @override
  void dispose() {
    _copiedResetTimer?.cancel();
    _partnerIdController.dispose();
    _partnerCodeController.dispose();
    super.dispose();
  }

  void _copyText(
    String value,
    String label, {
    String slot = '',
    bool showSnackBar = true,
  }) {
    if (value.isEmpty) return;
    Clipboard.setData(ClipboardData(text: value));
    if (!mounted) return;
    if (slot.isNotEmpty) {
      _copiedResetTimer?.cancel();
      setState(() => _activeCopiedSlot = slot);
      _copiedResetTimer = Timer(const Duration(milliseconds: 1500), () {
        if (!mounted) return;
        setState(() {
          if (_activeCopiedSlot == slot) {
            _activeCopiedSlot = '';
          }
        });
      });
    }
    if (showSnackBar) {
      ScaffoldMessenger.of(context)
        ..hideCurrentSnackBar()
        ..showSnackBar(
          SnackBar(
            content: Text('已复制$label'),
            duration: const Duration(seconds: 2),
          ),
        );
    }
  }

  void _trySmartSplit(String rawText) {
    if (_suppressAutoParse) return;
    final trimmed = rawText.trim();
    if (trimmed.length < 10) return;
    final looksStructured =
        trimmed.startsWith('YQ1.') ||
        trimmed.startsWith('yq1://') ||
        trimmed.contains('\n') ||
        trimmed.contains('验证码') ||
        trimmed.contains('密码') ||
        trimmed.contains('code=') ||
        trimmed.contains('：') ||
        trimmed.contains(':');
    if (!looksStructured) return;

    final parsed = widget.bridge.parseShareText(trimmed);
    if (!parsed.ok) return;

    _suppressAutoParse = true;
    try {
      if (parsed.id != null && parsed.id!.isNotEmpty) {
        _partnerIdController.text = parsed.id!;
        _partnerIdController.selection = TextSelection.collapsed(
          offset: _partnerIdController.text.length,
        );
      }
      if (parsed.code != null && parsed.code!.isNotEmpty) {
        _partnerCodeController.text = parsed.code!;
      }
      setState(() {
        _parseBanner = parsed.isTicket
            ? '已自动识别连接票据并填充设备 ID 与验证码'
            : '已自动拆分分享文案并填充伙伴 ID 与验证码';
      });
    } finally {
      _suppressAutoParse = false;
    }
  }

  Future<void> _pasteFromClipboard() async {
    final data = await Clipboard.getData(Clipboard.kTextPlain);
    final text = data?.text?.trim() ?? '';
    if (text.isEmpty || !mounted) return;
    final parsed = widget.bridge.parseShareText(text);
    if (parsed.ok) {
      _suppressAutoParse = true;
      if (parsed.id != null && parsed.id!.isNotEmpty) {
        _partnerIdController.text = parsed.id!;
      }
      if (parsed.code != null && parsed.code!.isNotEmpty) {
        _partnerCodeController.text = parsed.code!;
      }
      _suppressAutoParse = false;
      setState(() {
        _parseBanner = '已从剪贴板智能识别伙伴 ID 与验证码';
      });
    } else {
      _partnerIdController.text = text;
      setState(() => _parseBanner = '');
    }
  }

  void _connectNow() {
    final target = _partnerIdController.text.trim();
    final code = _partnerCodeController.text.trim();
    if (target.isEmpty) {
      setState(() => _parseBanner = '');
      ScaffoldMessenger.of(context)
          .showSnackBar(const SnackBar(content: Text('请先输入伙伴设备 ID 或粘贴分享票据')));
      return;
    }
    widget.bridge.connect(target: target, code: code, permission: _permission);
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
        onDirectConnect: item.accountBound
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
    final isDesktop =
        MediaQuery.sizeOf(context).width >= YqTheme.desktopBreakpoint;
    final isWide = MediaQuery.sizeOf(context).width >= 940;
    final isCompact = MediaQuery.sizeOf(context).width < 600;
    final isDark = Theme.of(context).brightness == Brightness.dark;

    final capabilityPill = Container(
      padding: const EdgeInsets.symmetric(horizontal: 11, vertical: 5.5),
      decoration: BoxDecoration(
        gradient: YqTheme.uuHeroGradient(isDark),
        borderRadius: BorderRadius.circular(999),
        border: Border.all(
          color: p.navActiveBorder.withAlpha(isDark ? 140 : 110),
          width: 1.0,
        ),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Icon(Icons.bolt_rounded, size: 14.5, color: p.navActiveFg),
          const SizedBox(width: 5),
          Flexible(
            child: Text(
              'QUIC · 4:4:4 真彩 · 144Hz 就绪',
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: YqTheme.monoStyle(
                color: p.navActiveFg,
                fontSize: 11.2,
                fontWeight: FontWeight.w700,
              ),
            ),
          ),
        ],
      ),
    );

    return SingleChildScrollView(
      padding: isCompact
          ? const EdgeInsets.all(14)
          : (isDesktop
                ? const EdgeInsets.fromLTRB(24, 14, 24, 20)
                : const EdgeInsets.all(20)),
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 1080),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              if (!isDesktop) ...[
                Wrap(
                  spacing: 12,
                  runSpacing: 8,
                  alignment: WrapAlignment.spaceBetween,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          '远程协助',
                          style: TextStyle(
                            color: p.textPrimary,
                            fontSize: isCompact ? 20 : 22,
                            fontWeight: FontWeight.w800,
                          ),
                        ),
                        const SizedBox(height: 6),
                        Text(
                          '分享本机设备 ID 与临时验证码以接受协助，或输入伙伴 ID 建立零拷贝低延迟远控。',
                          style: TextStyle(
                            color: p.textSecondary,
                            fontSize: 13.5,
                          ),
                        ),
                      ],
                    ),
                    capabilityPill,
                  ],
                ),
                const SizedBox(height: 16),
              ] else ...[
                Row(
                  children: [
                    Expanded(
                      child: Text(
                        '分享本机识别码以接受协助，或输入伙伴 ID / 票据建立低延迟远控。',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          color: p.textSecondary,
                          fontSize: 12.8,
                        ),
                      ),
                    ),
                    const SizedBox(width: 12),
                    capabilityPill,
                  ],
                ),
                const SizedBox(height: 14),
              ],
              if (isWide)
                IntrinsicHeight(
                  child: Row(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      Expanded(
                        flex: 11,
                        child: YqWaterfallItem(
                          index: 0,
                          child: _buildLocalDeviceCard(
                            context,
                            state,
                            expandCard: true,
                          ),
                        ),
                      ),
                      const SizedBox(width: 20),
                      Expanded(
                        flex: 9,
                        child: YqWaterfallItem(
                          index: 1,
                          child: _buildPartnerConnectCard(
                            context,
                            state,
                            expandCard: true,
                          ),
                        ),
                      ),
                    ],
                  ),
                )
              else ...[
                YqWaterfallItem(
                  index: 0,
                  child: _buildLocalDeviceCard(
                    context,
                    state,
                    expandCard: false,
                  ),
                ),
                const SizedBox(height: 16),
                YqWaterfallItem(
                  index: 1,
                  child: _buildPartnerConnectCard(
                    context,
                    state,
                    expandCard: false,
                  ),
                ),
              ],
              SizedBox(height: isDesktop ? 14 : 20),
              YqWaterfallItem(
                index: 2,
                child: _buildLanDiscoverySection(
                  context,
                  state,
                  isCompact: isCompact,
                ),
              ),
              SizedBox(height: isDesktop ? 14 : 20),
              YqWaterfallItem(
                index: 3,
                child: _buildRecentDevicesSection(context, state),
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
        : (_showLocalCode
              ? state.deviceCode
              : '•' * state.deviceCode.length.clamp(6, 10));

    return YqSectionCard(
      key: const Key('assist_local_device_card'),
      title: '本设备识别码',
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
            onChanged: (_) => widget.bridge.toggleAllowRemote(),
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
              if (state.service.running) ...[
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
                const SizedBox(height: 12),
              ],
              AnimatedOpacity(
                duration: const Duration(milliseconds: 180),
                opacity: allow ? 1.0 : 0.52,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Container(
                      width: double.infinity,
                      decoration: BoxDecoration(
                        gradient: YqTheme.uuHeroGradient(
                          Theme.of(context).brightness == Brightness.dark,
                        ),
                        borderRadius: BorderRadius.circular(14),
                        border: Border.all(
                          color: allow
                              ? p.navActiveBorder.withAlpha(130)
                              : p.border,
                          width: 1.0,
                        ),
                        boxShadow: [
                          BoxShadow(
                            color: p.cardShadow.withAlpha(
                              Theme.of(context).brightness == Brightness.dark
                                  ? 70
                                  : 18,
                            ),
                            blurRadius: 14,
                            offset: const Offset(0, 4),
                          ),
                        ],
                      ),
                      child: ClipRRect(
                        borderRadius: BorderRadius.circular(14),
                        child: Stack(
                          children: [
                            Padding(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 16,
                                vertical: 14,
                              ),
                              child: Column(
                                crossAxisAlignment: CrossAxisAlignment.start,
                                children: [
                                  Row(
                                    children: [
                                      Container(
                                        width: 6,
                                        height: 6,
                                        decoration: BoxDecoration(
                                          shape: BoxShape.circle,
                                          color: allow
                                              ? YqTheme.emerald
                                              : p.borderStrong,
                                          boxShadow: allow
                                              ? [
                                                  BoxShadow(
                                                    color: YqTheme.emerald
                                                        .withAlpha(160),
                                                    blurRadius: 6,
                                                  ),
                                                ]
                                              : null,
                                        ),
                                      ),
                                      const SizedBox(width: 7),
                                      Text(
                                        '设备 ID',
                                        style: TextStyle(
                                          color: p.textSecondary,
                                          fontSize: 12.5,
                                          fontWeight: FontWeight.w700,
                                          letterSpacing: 0.3,
                                        ),
                                      ),
                                      const Spacer(),
                                      TextButton(
                                        key: const Key(
                                          'copy_share_text_button',
                                        ),
                                        style: _activeCopiedSlot == 'share_text'
                                            ? TextButton.styleFrom(
                                                backgroundColor: p.okBg,
                                                foregroundColor: p.okFg,
                                                side: BorderSide(
                                                  color: p.okBorder,
                                                ),
                                                shape: RoundedRectangleBorder(
                                                  borderRadius:
                                                      BorderRadius.circular(
                                                        999,
                                                      ),
                                                ),
                                              )
                                            : null,
                                        onPressed: !allow
                                            ? null
                                            : hasRegisteredId
                                            ? () => _copyText(
                                                state.deviceCode.isNotEmpty
                                                    ? '设备 ID：${state.formattedDeviceId}\n验证码：${state.deviceCode}'
                                                    : '设备 ID：${state.formattedDeviceId}',
                                                state.deviceCode.isNotEmpty
                                                    ? '分享文案（ID + 验证码）'
                                                    : '设备 ID',
                                                slot: 'share_text',
                                                showSnackBar: false,
                                              )
                                            : state.ticket.isNotEmpty
                                            ? () => _copyText(
                                                state.ticket,
                                                '直连票据',
                                                slot: 'share_text',
                                                showSnackBar: false,
                                              )
                                            : null,
                                        child: YqInlineCopiedLabel(
                                          copied:
                                              _activeCopiedSlot == 'share_text',
                                          idleIcon: Icons.copy_all_rounded,
                                          idleLabel: hasRegisteredId
                                              ? '复制分享文案'
                                              : '复制直连票据',
                                          iconSize: 16,
                                        ),
                                      ),
                                    ],
                                  ),
                                  const SizedBox(height: 6),
                                  Container(
                                    key: const Key('assist_device_id_well'),
                                    padding: const EdgeInsets.fromLTRB(
                                      12,
                                      6,
                                      6,
                                      6,
                                    ),
                                    decoration: BoxDecoration(
                                      color: p.cardSubtleBg,
                                      borderRadius: BorderRadius.circular(11),
                                      border: Border.all(
                                        color: p.borderStrong.withAlpha(
                                          Theme.of(context).brightness ==
                                                  Brightness.dark
                                              ? 170
                                              : 130,
                                        ),
                                        width: 1.0,
                                      ),
                                    ),
                                    child: Row(
                                      children: [
                                        Expanded(
                                          child: SelectableText(
                                            state.formattedDeviceId,
                                            style: YqTheme.monoStyle(
                                              color: p.textPrimary,
                                              fontSize: 30,
                                              fontWeight: FontWeight.w800,
                                              letterSpacing: 1.8,
                                            ),
                                          ),
                                        ),
                                        IconButton(
                                          key: const Key(
                                            'copy_device_id_button',
                                          ),
                                          style:
                                              _activeCopiedSlot == 'device_id'
                                              ? IconButton.styleFrom(
                                                  backgroundColor: p.okBg,
                                                  foregroundColor: p.okFg,
                                                  side: BorderSide(
                                                    color: p.okBorder,
                                                  ),
                                                  padding:
                                                      const EdgeInsets.symmetric(
                                                        horizontal: 8,
                                                        vertical: 6,
                                                      ),
                                                )
                                              : IconButton.styleFrom(
                                                  backgroundColor: p.cardBg,
                                                  foregroundColor:
                                                      p.textSecondary,
                                                  side: BorderSide(
                                                    color: p.border,
                                                  ),
                                                  shape: RoundedRectangleBorder(
                                                    borderRadius:
                                                        BorderRadius.circular(
                                                          9,
                                                        ),
                                                  ),
                                                ),
                                          tooltip: hasRegisteredId
                                              ? (_activeCopiedSlot ==
                                                        'device_id'
                                                    ? '✓ 已复制'
                                                    : '复制设备 ID')
                                              : '尚未注册设备 ID',
                                          onPressed: allow && hasRegisteredId
                                              ? () => _copyText(
                                                  compactId,
                                                  '设备 ID',
                                                  slot: 'device_id',
                                                  showSnackBar: false,
                                                )
                                              : null,
                                          icon: AnimatedSwitcher(
                                            duration: const Duration(
                                              milliseconds: 180,
                                            ),
                                            switchInCurve: Curves.easeOutBack,
                                            child:
                                                _activeCopiedSlot == 'device_id'
                                                ? Text(
                                                    '✓ 已复制',
                                                    key:
                                                        const ValueKey<String>(
                                                          'id_copied',
                                                        ),
                                                    style: TextStyle(
                                                      color: p.okFg,
                                                      fontSize: 11.5,
                                                      fontWeight:
                                                          FontWeight.w700,
                                                    ),
                                                  )
                                                : const Icon(
                                                    Icons.copy_rounded,
                                                    key: ValueKey<String>(
                                                      'id_idle',
                                                    ),
                                                    size: 18,
                                                  ),
                                          ),
                                        ),
                                      ],
                                    ),
                                  ),
                                  Divider(
                                    height: 18,
                                    color: p.border.withAlpha(190),
                                  ),
                                  if (state.service.running &&
                                      state.deviceCode.isEmpty)
                                    Container(
                                      key: const Key(
                                        'service_managed_code_hint',
                                      ),
                                      width: double.infinity,
                                      padding: const EdgeInsets.symmetric(
                                        horizontal: 12,
                                        vertical: 10,
                                      ),
                                      decoration: BoxDecoration(
                                        color: p.infoBg,
                                        borderRadius: BorderRadius.circular(9),
                                        border: Border.all(
                                          color: p.infoBorder.withAlpha(140),
                                        ),
                                      ),
                                      child: Row(
                                        crossAxisAlignment:
                                            CrossAxisAlignment.start,
                                        children: [
                                          Icon(
                                            Icons.lock_person_rounded,
                                            size: 17,
                                            color: p.infoBorder,
                                          ),
                                          const SizedBox(width: 8),
                                          Expanded(
                                            child: Text(
                                              '已由系统服务托管，请使用固定访问密码或可信设备连接',
                                              style: TextStyle(
                                                color: p.infoFg,
                                                fontSize: 12.5,
                                                height: 1.4,
                                                fontWeight: FontWeight.w600,
                                              ),
                                            ),
                                          ),
                                        ],
                                      ),
                                    )
                                  else
                                    Row(
                                      children: [
                                        Expanded(
                                          child: Column(
                                            crossAxisAlignment:
                                                CrossAxisAlignment.start,
                                            children: [
                                              Text(
                                                '临时验证码',
                                                style: TextStyle(
                                                  color: p.textSecondary,
                                                  fontSize: 12,
                                                  fontWeight: FontWeight.w600,
                                                ),
                                              ),
                                              const SizedBox(height: 5),
                                              Container(
                                                padding:
                                                    const EdgeInsets.symmetric(
                                                      horizontal: 12,
                                                      vertical: 5,
                                                    ),
                                                decoration: BoxDecoration(
                                                  color: p.cardBg,
                                                  borderRadius:
                                                      BorderRadius.circular(
                                                        999,
                                                      ),
                                                  border: Border.all(
                                                    color: p.border,
                                                    width: 1.0,
                                                  ),
                                                ),
                                                child: Text(
                                                  displayCode,
                                                  key: const Key(
                                                    'local_device_code_text',
                                                  ),
                                                  style: YqTheme.monoStyle(
                                                    color: p.textPrimary,
                                                    fontSize: 18.5,
                                                    fontWeight: FontWeight.w700,
                                                    letterSpacing: 2.4,
                                                  ),
                                                ),
                                              ),
                                            ],
                                          ),
                                        ),
                                        IconButton(
                                          key: const Key(
                                            'toggle_local_code_visibility',
                                          ),
                                          tooltip: _showLocalCode
                                              ? '隐藏验证码'
                                              : '显示验证码',
                                          onPressed: () => setState(
                                            () => _showLocalCode =
                                                !_showLocalCode,
                                          ),
                                          icon: Icon(
                                            _showLocalCode
                                                ? Icons.visibility_off_rounded
                                                : Icons.visibility_rounded,
                                          ),
                                        ),
                                        IconButton(
                                          key: const Key(
                                            'copy_device_code_button',
                                          ),
                                          style:
                                              _activeCopiedSlot == 'device_code'
                                              ? IconButton.styleFrom(
                                                  backgroundColor: p.okBg,
                                                  foregroundColor: p.okFg,
                                                  side: BorderSide(
                                                    color: p.okBorder,
                                                  ),
                                                  padding:
                                                      const EdgeInsets.symmetric(
                                                        horizontal: 8,
                                                        vertical: 6,
                                                      ),
                                                )
                                              : null,
                                          tooltip:
                                              _activeCopiedSlot == 'device_code'
                                              ? '✓ 已复制'
                                              : '复制验证码',
                                          onPressed:
                                              allow &&
                                                  state.deviceCode.isNotEmpty
                                              ? () => _copyText(
                                                  state.deviceCode,
                                                  '验证码',
                                                  slot: 'device_code',
                                                  showSnackBar: false,
                                                )
                                              : null,
                                          icon: AnimatedSwitcher(
                                            duration: const Duration(
                                              milliseconds: 180,
                                            ),
                                            switchInCurve: Curves.easeOutBack,
                                            child:
                                                _activeCopiedSlot ==
                                                    'device_code'
                                                ? Text(
                                                    '✓ 已复制',
                                                    key: const ValueKey<String>(
                                                      'code_copied',
                                                    ),
                                                    style: TextStyle(
                                                      color: p.okFg,
                                                      fontSize: 11.5,
                                                      fontWeight:
                                                          FontWeight.w700,
                                                    ),
                                                  )
                                                : const Icon(
                                                    Icons.copy_rounded,
                                                    key: ValueKey<String>(
                                                      'code_idle',
                                                    ),
                                                    size: 19,
                                                  ),
                                          ),
                                        ),
                                      ],
                                    ),
                                ],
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
                    if (!allow) ...[
                      const SizedBox(height: 12),
                      const YqStatusBanner(
                        kind: YqNetworkStatusKind.info,
                        message: '当前已关闭「允许远控」，外部设备无法发起协助连接。',
                      ),
                    ],
                  ],
                ),
              ),
            ],
          ),
          Padding(
            padding: const EdgeInsets.only(top: 10),
            child: _buildBottomShareAndTicketBar(context, state),
          ),
        ],
      ),
    );
  }

  Widget _buildBottomShareAndTicketBar(BuildContext context, YqState state) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final isNarrow = MediaQuery.sizeOf(context).width < 480;
    final allow = state.allowRemote;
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
              Icon(
                Icons.verified_user_outlined,
                size: 14,
                color: p.infoBorder,
              ),
              const SizedBox(width: 5),
              Flexible(
                child: Text(
                  state.authSummary.isNotEmpty
                      ? state.authSummary
                      : '验证码或弹窗确认',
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
              onPressed: allow && state.ticket.isNotEmpty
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
              style: OutlinedButton.styleFrom(
                visualDensity: VisualDensity.compact,
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                padding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 7,
                ),
              ),
              onPressed: allow ? () => widget.bridge.newTicket() : null,
              icon: const Icon(Icons.refresh_rounded, size: 15),
              label: const Text('刷新票据'),
            ),
          ],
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
      style: TextStyle(
        color: p.textSecondary,
        fontSize: 11,
        height: 1.25,
      ),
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
          fontSize: 12,
          fontWeight: FontWeight.w700,
        ),
      ),
      onPressed: (!allow || state.deviceId.trim().isEmpty)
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
    final (Color bg, Color border, Color fg, IconData icon) =
        switch (share.resolvedStatusKind) {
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
    final isDark = Theme.of(context).brightness == Brightness.dark;
    return YqSectionCard(
      key: const Key('assist_partner_connect_card'),
      title: '远程控制伙伴',
      subtitle: '支持直接粘贴包含设备 ID 与验证码的分享文案或 yq1:// 票据',
      expandChild: expandCard,
      trailing: TextButton.icon(
        onPressed: _pasteFromClipboard,
        icon: const Icon(Icons.content_paste_go_rounded, size: 17),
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
              Container(
                padding: const EdgeInsets.all(12),
                decoration: BoxDecoration(
                  gradient: YqTheme.uuHeroGradient(isDark),
                  borderRadius: BorderRadius.circular(13),
                  border: Border.all(color: p.border, width: 1.0),
                ),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    TextField(
                      key: const Key('partner_id_field'),
                      controller: _partnerIdController,
                      onChanged: _trySmartSplit,
                      style: YqTheme.monoStyle(
                        color: p.textPrimary,
                        fontSize: 15,
                        fontWeight: FontWeight.w700,
                        letterSpacing: 0.6,
                      ),
                      decoration: InputDecoration(
                        fillColor: p.cardBg,
                        labelText: '伙伴设备 ID / 分享文案 / 票据',
                        hintText: '例如 619 204 831 或粘贴完整分享文本',
                        prefixIcon: Icon(
                          Icons.search_rounded,
                          size: 20,
                          color: p.navActiveFg,
                        ),
                      ),
                    ),
                    const SizedBox(height: 10),
                    TextField(
                      key: const Key('partner_code_field'),
                      controller: _partnerCodeController,
                      obscureText: !_showPartnerCode,
                      onSubmitted: (_) => _connectNow(),
                      style: YqTheme.monoStyle(
                        color: p.textPrimary,
                        fontSize: 14.5,
                        fontWeight: FontWeight.w600,
                        letterSpacing: 1.0,
                      ),
                      decoration: InputDecoration(
                        fillColor: p.cardBg,
                        labelText: '访问验证码（可选）',
                        hintText: '留空则由对方弹窗手动确认',
                        prefixIcon: const Icon(
                          Icons.lock_outline_rounded,
                          size: 20,
                        ),
                        suffixIcon: IconButton(
                          tooltip: _showPartnerCode ? '隐藏验证码' : '显示验证码',
                          onPressed: () => setState(
                            () => _showPartnerCode = !_showPartnerCode,
                          ),
                          icon: Icon(
                            _showPartnerCode
                                ? Icons.visibility_off_rounded
                                : Icons.visibility_rounded,
                          ),
                        ),
                      ),
                    ),
                  ],
                ),
              ),
              const SizedBox(height: 14),
              Row(
                children: [
                  Text(
                    '连接权限',
                    style: TextStyle(
                      color: p.textSecondary,
                      fontSize: 13,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  const SizedBox(width: 12),
                  Expanded(
                    child: YqSegmentedPills<String>(
                      expand: true,
                      value: _permission,
                      onChanged: (v) => setState(() => _permission = v),
                      options: const [
                        YqPillOption(
                          value: 'control',
                          label: '控制桌面',
                          icon: Icons.mouse_rounded,
                        ),
                        YqPillOption(
                          value: 'view',
                          label: '仅观看',
                          icon: Icons.visibility_outlined,
                        ),
                      ],
                    ),
                  ),
                ],
              ),
              if (_parseBanner.isNotEmpty) ...[
                const SizedBox(height: 12),
                YqStatusBanner(
                  kind: YqNetworkStatusKind.ok,
                  message: _parseBanner,
                ),
              ],
              if (state.assistHint.isNotEmpty) ...[
                const SizedBox(height: 12),
                YqStatusBanner(
                  kind: YqNetworkStatusKind.info,
                  message: state.assistHint,
                ),
              ],
            ],
          ),
          Padding(
            padding: const EdgeInsets.only(top: 16),
            child: YqSpringPressable(
              child: DecoratedBox(
                decoration: BoxDecoration(
                  borderRadius: BorderRadius.circular(11),
                  boxShadow: [
                    BoxShadow(
                      color: p.cardShadow.withAlpha(isDark ? 110 : 38),
                      blurRadius: 12,
                      offset: const Offset(0, 4),
                    ),
                  ],
                ),
                child: FilledButton.icon(
                  key: const Key('connect_partner_button'),
                  style: FilledButton.styleFrom(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 20,
                      vertical: 14,
                    ),
                    shape: RoundedRectangleBorder(
                      borderRadius: BorderRadius.circular(11),
                      side: BorderSide(
                        color: isDark
                            ? const Color(0x55FDBA74)
                            : const Color(0x33FFFFFF),
                        width: 1.0,
                      ),
                    ),
                  ),
                  onPressed: _connectNow,
                  icon: const Icon(Icons.rocket_launch_rounded, size: 18),
                  label: const Text('连接伙伴设备'),
                ),
              ),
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

    final subtitle = !state.lanDiscovery
        ? '开启后可自动发现同局域网内在线的 YQdesk 设备，无需目录服务器即可直连'
        : state.lanDevices.isNotEmpty
        ? '已发现 ${state.lanDevices.length} 台同网段设备，点击卡片输入验证码即可内网直连'
        : '自动扫描同网段在线的 YQdesk 设备，点击即可输入验证码建立内网超低延迟直连';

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
                '暂未发现同局域网内的其他 YQdesk 设备，请确认对方已开启 YQdesk 并允许远程协助，或点击右上角「重新扫描」。',
                style: TextStyle(color: p.textSecondary, fontSize: 13.5),
              ),
            ),
          ],
        ),
      );
    } else {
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
                                    if (state.lanDevices[i].gnbIp.isNotEmpty)
                                      Tooltip(
                                        message:
                                            'OpenGNB 虚拟专网直连：${state.lanDevices[i].gnbIp}',
                                        child: _buildLanBadge(
                                          label: 'GNB 直连',
                                          bg: p.okBg,
                                          border: p.okBorder,
                                          fg: p.okFg,
                                        ),
                                      ),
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
      subtitle: '点击设备卡片即可快速回填并一键连接，右侧可快捷复制设备 ID',
      child: state.recentDevices.isEmpty
          ? Padding(
              padding: const EdgeInsets.symmetric(vertical: 18),
              child: Row(
                children: [
                  Icon(Icons.history_rounded, color: p.textMuted, size: 22),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Text(
                      '暂无最近连接记录，成功发起一次远程协助后会自动展示在这里。',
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
                              _partnerIdController.text = item.id;
                              widget.bridge.connect(
                                target: item.id,
                                code: _partnerCodeController.text.trim(),
                                permission: _permission,
                              );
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
