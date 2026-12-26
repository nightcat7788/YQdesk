import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' show ImageFilter;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import 'status_banner.dart';

/// Unified encrypted Remote Terminal panel reused across BOTH modes:
/// - `fullScreen: true`: standalone headless terminal view (`session.headlessTerminal`)
///   with top bar CTA to upgrade into live remote desktop video.
/// - `fullScreen: false`: responsive liquid-glass slide-over drawer (`480px` right
///   drawer on desktop, bottom sheet on `< 600px` narrow viewports) inside live
///   desktop streaming.
class YqTerminalPanel extends StatefulWidget {
  const YqTerminalPanel({
    super.key,
    required this.fullScreen,
    required this.session,
    required this.onOpenTerminal,
    required this.onSendInput,
    required this.onClearTerminal,
    required this.onCloseDrawer,
    this.onCloseTerminalProcess,
    this.onSwitchToDesktop,
    this.onOpenWolModal,
    this.onRequestDisconnect,
    this.onTextInputFocusChanged,
  });

  final bool fullScreen;
  final YqSessionState session;
  final VoidCallback onOpenTerminal;
  final ValueChanged<String> onSendInput;
  final VoidCallback onClearTerminal;
  final VoidCallback onCloseDrawer;
  final VoidCallback? onCloseTerminalProcess;
  final VoidCallback? onSwitchToDesktop;
  final VoidCallback? onOpenWolModal;
  final VoidCallback? onRequestDisconnect;
  final ValueChanged<bool>? onTextInputFocusChanged;

  @override
  State<YqTerminalPanel> createState() => _YqTerminalPanelState();
}

class _YqTerminalPanelState extends State<YqTerminalPanel> {
  static const Color _viewportObsidianBg = Color(0xFF080C14);
  static const Color _viewportObsidianBorder = Color(0xFF223047);

  final TextEditingController _inputController = TextEditingController();
  final FocusNode _inputFocusNode = FocusNode(debugLabel: 'TerminalCmdInput');
  final ScrollController _outputScrollController = ScrollController();

  final List<String> _history = [];
  int _historyIndex = -1;
  String _draftCommand = '';
  bool _copiedFeedback = false;
  bool _isScrolledAwayFromBottom = false;
  Timer? _copiedTimer;

  bool get _canInteractTerminal =>
      !widget.session.readOnly &&
      widget.session.terminal.phase == YqTerminalPhase.open;

  @override
  void initState() {
    super.initState();
    _inputFocusNode.addListener(_handleFocusChange);
    _outputScrollController.addListener(_handleOutputScroll);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      final session = widget.session;
      if (session.terminal.phase == YqTerminalPhase.closed &&
          !session.readOnly &&
          session.terminalSupported) {
        widget.onOpenTerminal();
      }
      _scrollToBottom(animate: false);
    });
  }

  @override
  void didUpdateWidget(covariant YqTerminalPanel oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.session.terminal.outputSeq !=
        widget.session.terminal.outputSeq) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && !_isScrolledAwayFromBottom) {
          _scrollToBottom(animate: false);
        }
      });
    }
  }

  void _handleFocusChange() {
    widget.onTextInputFocusChanged?.call(_inputFocusNode.hasFocus);
  }

  void _handleOutputScroll() {
    if (!_outputScrollController.hasClients) return;
    final pos = _outputScrollController.position;
    final away = (pos.maxScrollExtent - pos.pixels) > 36.0;
    if (away != _isScrolledAwayFromBottom) {
      setState(() => _isScrolledAwayFromBottom = away);
    }
  }

  void _scrollToBottom({bool animate = true}) {
    if (!_outputScrollController.hasClients) return;
    final target = _outputScrollController.position.maxScrollExtent;
    if (_isScrolledAwayFromBottom) {
      setState(() => _isScrolledAwayFromBottom = false);
    }
    if (animate && !MediaQuery.disableAnimationsOf(context)) {
      unawaited(
        _outputScrollController.animateTo(
          target,
          duration: const Duration(milliseconds: 180),
          curve: Curves.easeOutCubic,
        ),
      );
    } else {
      _outputScrollController.jumpTo(target);
    }
  }

  @override
  void dispose() {
    _copiedTimer?.cancel();
    _outputScrollController.removeListener(_handleOutputScroll);
    _inputFocusNode.removeListener(_handleFocusChange);
    _inputFocusNode.dispose();
    _inputController.dispose();
    _outputScrollController.dispose();
    super.dispose();
  }

  void _handleCloseDrawer() {
    FocusScope.of(context).unfocus();
    widget.onTextInputFocusChanged?.call(false);
    widget.onCloseDrawer();
  }

  void _submitCommand() {
    final cmd = _inputController.text;
    if (cmd.trim().isNotEmpty) {
      if (_history.isEmpty || _history.last != cmd) {
        _history.add(cmd);
        if (_history.length > 100) {
          _history.removeAt(0);
        }
      }
    }
    _historyIndex = -1;
    _draftCommand = '';
    _isScrolledAwayFromBottom = false;
    widget.onSendInput('$cmd\n');
    _inputController.clear();
  }

  void _sendQuickNetworkSnapshot() {
    if (!_canInteractTerminal) return;
    final shellLower = widget.session.terminal.shell.toLowerCase();
    final isPosixShell =
        shellLower.contains('bash') ||
        shellLower.contains('zsh') ||
        shellLower.contains('fish');
    _isScrolledAwayFromBottom = false;
    widget.onSendInput(isPosixShell ? 'whoami\n' : 'ipconfig\n');
  }

  KeyEventResult _handleHistoryKey(FocusNode node, KeyEvent event) {
    if (event is! KeyDownEvent && event is! KeyRepeatEvent) {
      return KeyEventResult.ignored;
    }
    if (event.logicalKey == LogicalKeyboardKey.arrowUp) {
      if (_history.isEmpty) return KeyEventResult.handled;
      if (_historyIndex == -1) {
        _draftCommand = _inputController.text;
        _historyIndex = _history.length - 1;
      } else if (_historyIndex > 0) {
        _historyIndex--;
      }
      _setCommandText(_history[_historyIndex]);
      return KeyEventResult.handled;
    }
    if (event.logicalKey == LogicalKeyboardKey.arrowDown) {
      if (_historyIndex == -1) return KeyEventResult.ignored;
      if (_historyIndex < _history.length - 1) {
        _historyIndex++;
        _setCommandText(_history[_historyIndex]);
      } else {
        _historyIndex = -1;
        _setCommandText(_draftCommand);
      }
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  void _setCommandText(String text) {
    _inputController.value = TextEditingValue(
      text: text,
      selection: TextSelection.collapsed(offset: text.length),
    );
  }

  Future<void> _copyOutput() async {
    final text = widget.session.terminal.output;
    await Clipboard.setData(ClipboardData(text: text));
    if (!mounted) return;
    _copiedTimer?.cancel();
    setState(() => _copiedFeedback = true);
    _copiedTimer = Timer(const Duration(milliseconds: 1500), () {
      if (mounted) setState(() => _copiedFeedback = false);
    });
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final content = _buildPanelContent(context, p, isDark);

    if (widget.fullScreen) {
      return ColoredBox(
        key: const Key('terminal_panel_fullscreen'),
        color: p.canvasBg,
        child: SafeArea(child: content),
      );
    }

    final screenSize = MediaQuery.sizeOf(context);
    final isDesktop = screenSize.width >= 600;
    final radius = isDesktop
        ? const BorderRadius.horizontal(left: Radius.circular(18))
        : const BorderRadius.vertical(top: Radius.circular(18));
    final specular = YqTheme.glassSpecularHighlight(isDark);
    final surfaceFill = isDark
        ? const Color(0xEB0C1322)
        : const Color(0xF2FFFFFF);

    final drawer = ClipRRect(
      borderRadius: radius,
      child: BackdropFilter(
        filter: ImageFilter.blur(sigmaX: 18, sigmaY: 18),
        child: Material(
          key: const Key('terminal_panel_drawer'),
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
                content,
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
          width: math.min(488.0, screenSize.width * 0.9),
          height: double.infinity,
          child: drawer,
        ),
      );
    }

    return Align(
      alignment: Alignment.bottomCenter,
      child: SizedBox(
        width: double.infinity,
        height: math.min(screenSize.height * 0.72, 580.0),
        child: drawer,
      ),
    );
  }

  Widget _buildPanelContent(
    BuildContext context,
    YqPalette p,
    bool isDark,
  ) {
    final session = widget.session;
    final term = session.terminal;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        _buildTopBar(session, term, p, isDark),
        Divider(height: 1, thickness: 1, color: p.border),
        Expanded(child: _buildBodyForPhase(session, term, p, isDark)),
      ],
    );
  }

  Widget _buildTopBar(
    YqSessionState session,
    YqTerminalState term,
    YqPalette p,
    bool isDark,
  ) {
    final shellLabel = term.shell.isNotEmpty ? term.shell : 'Remote Shell';
    final skyFg = isDark ? const Color(0xFF38BDF8) : const Color(0xFF0284C7);

    return ClipRect(
      child: BackdropFilter(
        filter: ImageFilter.blur(sigmaX: 14, sigmaY: 14),
        child: Container(
          decoration: BoxDecoration(
            gradient: YqTheme.uuHeroGradient(isDark),
          ),
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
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
                  Container(
                    width: 28,
                    height: 28,
                    decoration: BoxDecoration(
                      color: skyFg.withAlpha(isDark ? 34 : 24),
                      borderRadius: BorderRadius.circular(8),
                      border: Border.all(color: skyFg.withAlpha(110)),
                    ),
                    child: Icon(
                      Icons.terminal_rounded,
                      size: 16,
                      color: skyFg,
                    ),
                  ),
                  ConstrainedBox(
                    constraints: const BoxConstraints(maxWidth: 160),
                    child: Text(
                      session.peerLabel.isNotEmpty ? session.peerLabel : '远程终端',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        color: p.textPrimary,
                        fontSize: 14,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                  Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 8,
                      vertical: 2,
                    ),
                    decoration: BoxDecoration(
                      color: p.navActiveBg,
                      borderRadius: BorderRadius.circular(999),
                      border: Border.all(
                        color: p.navActiveBorder.withAlpha(150),
                      ),
                    ),
                    child: Text(
                      shellLabel,
                      style: YqTheme.monoStyle(
                        color: p.navActiveFg,
                        fontSize: 11,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                  if (session.rttMs > 0)
                    Container(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 7,
                        vertical: 2,
                      ),
                      decoration: BoxDecoration(
                        color: p.cardSubtleBg,
                        borderRadius: BorderRadius.circular(999),
                        border: Border.all(color: p.border),
                      ),
                      child: Text(
                        '${session.rttMs} ms',
                        style: YqTheme.monoStyle(
                          color: p.textSecondary,
                          fontSize: 11,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ),
                ],
              ),
              Wrap(
                spacing: 8,
                runSpacing: 6,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  if (widget.fullScreen &&
                      !session.readOnly &&
                      widget.onOpenWolModal != null)
                    OutlinedButton.icon(
                      key: const Key('terminal_wol_btn'),
                      style: OutlinedButton.styleFrom(
                        foregroundColor: p.okFg,
                        backgroundColor: p.okBg,
                        side: BorderSide(color: p.okBorder),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 10,
                          vertical: 7,
                        ),
                        minimumSize: Size.zero,
                        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                      ),
                      onPressed: widget.onOpenWolModal,
                      icon: const Icon(
                        Icons.power_settings_new_rounded,
                        size: 15,
                      ),
                      label: const Text(
                        '远程唤醒',
                        style: TextStyle(
                          fontSize: 12,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                  if (widget.fullScreen && widget.onSwitchToDesktop != null)
                    FilledButton.icon(
                      key: const Key('terminal_upgrade_desktop_btn'),
                      style: FilledButton.styleFrom(
                        backgroundColor: isDark
                            ? const Color(0xFF2F6FED)
                            : YqTheme.primary,
                        foregroundColor: Colors.white,
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 8,
                        ),
                        minimumSize: Size.zero,
                        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                      ),
                      onPressed: widget.onSwitchToDesktop,
                      icon: const Icon(Icons.desktop_windows_rounded, size: 15),
                      label: const Text(
                        '开启远程桌面',
                        style: TextStyle(
                          fontSize: 12.5,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                  if (widget.fullScreen && widget.onRequestDisconnect != null)
                    FilledButton.icon(
                      key: const Key('terminal_disconnect_btn'),
                      style: FilledButton.styleFrom(
                        backgroundColor: const Color(0xFFDC2626),
                        foregroundColor: Colors.white,
                        padding: const EdgeInsets.symmetric(
                          horizontal: 11,
                          vertical: 8,
                        ),
                        minimumSize: Size.zero,
                        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                      ),
                      onPressed: widget.onRequestDisconnect,
                      icon: const Icon(Icons.call_end_rounded, size: 14),
                      label: const Text(
                        '断开',
                        style: TextStyle(
                          fontSize: 12.5,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                  if (!widget.fullScreen)
                    IconButton(
                      key: const Key('terminal_close_drawer_btn'),
                      tooltip: '关闭终端抽屉',
                      onPressed: _handleCloseDrawer,
                      icon: Icon(
                        Icons.close_rounded,
                        color: p.textSecondary,
                        size: 20,
                      ),
                    ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildBodyForPhase(
    YqSessionState session,
    YqTerminalState term,
    YqPalette p,
    bool isDark,
  ) {
    switch (term.phase) {
      case YqTerminalPhase.opening:
        return Center(
          key: const Key('terminal_state_opening'),
          child: Padding(
            padding: const EdgeInsets.all(24),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                SizedBox(
                  width: 30,
                  height: 30,
                  child: CircularProgressIndicator(
                    strokeWidth: 2.8,
                    color: isDark ? YqTheme.primaryDark : YqTheme.primary,
                  ),
                ),
                const SizedBox(height: 14),
                Text(
                  '正在建立加密远程终端会话...',
                  style: TextStyle(
                    color: p.textPrimary,
                    fontSize: 14.5,
                    fontWeight: FontWeight.w700,
                  ),
                ),
                const SizedBox(height: 6),
                Text(
                  '正在与被控端协商 UTF-8 Shell 进程并校验控制权限',
                  textAlign: TextAlign.center,
                  style: TextStyle(color: p.textSecondary, fontSize: 12.5),
                ),
              ],
            ),
          ),
        );

      case YqTerminalPhase.error:
        return Center(
          key: const Key('terminal_state_error'),
          child: SingleChildScrollView(
            padding: const EdgeInsets.all(20),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 440),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  YqStatusBanner(
                    kind: YqNetworkStatusKind.error,
                    title: '无法打开远程终端',
                    message: term.error.isNotEmpty
                        ? term.error
                        : '远端拒绝了终端会话请求或终端进程启动失败',
                  ),
                  const SizedBox(height: 16),
                  FilledButton.icon(
                    key: const Key('terminal_retry_btn'),
                    onPressed: session.readOnly ? null : widget.onOpenTerminal,
                    icon: const Icon(Icons.refresh_rounded, size: 16),
                    label: const Text('重试连接'),
                  ),
                ],
              ),
            ),
          ),
        );

      case YqTerminalPhase.exited:
        return Column(
          key: const Key('terminal_state_exited'),
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Padding(
              padding: const EdgeInsets.fromLTRB(12, 10, 12, 4),
              child: YqStatusBanner(
                kind: YqNetworkStatusKind.info,
                title: '终端进程已退出',
                message: '远端 Shell 已结束运行（退出码：${term.exitCode}）',
                trailing: FilledButton.icon(
                  key: const Key('terminal_reopen_btn'),
                  onPressed: session.readOnly ? null : widget.onOpenTerminal,
                  icon: const Icon(Icons.restart_alt_rounded, size: 15),
                  label: const Text('重新打开'),
                ),
              ),
            ),
            Expanded(child: _buildOutputView(term, p, isDark)),
          ],
        );

      case YqTerminalPhase.closed:
        return Center(
          key: const Key('terminal_state_closed'),
          child: Padding(
            padding: const EdgeInsets.all(20),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 420),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Icon(
                    Icons.terminal_rounded,
                    size: 40,
                    color: p.textMuted,
                  ),
                  const SizedBox(height: 12),
                  Text(
                    session.readOnly
                        ? '只读观摩模式不允许打开远程终端'
                        : (!session.terminalSupported
                              ? '远端设备暂不支持远程终端特性'
                              : '远程终端尚未打开'),
                    textAlign: TextAlign.center,
                    style: TextStyle(
                      color: p.textPrimary,
                      fontSize: 14,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  if (!session.readOnly && session.terminalSupported) ...[
                    const SizedBox(height: 14),
                    FilledButton.icon(
                      key: const Key('terminal_open_btn'),
                      onPressed: widget.onOpenTerminal,
                      icon: const Icon(Icons.play_arrow_rounded, size: 17),
                      label: const Text('打开远程终端'),
                    ),
                  ],
                ],
              ),
            ),
          ),
        );

      case YqTerminalPhase.open:
        return Column(
          key: const Key('terminal_state_open'),
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            _buildConsoleToolbar(p, isDark),
            _buildQuickCommandCapsuleBar(p, isDark),
            Expanded(child: _buildOutputView(term, p, isDark)),
            Divider(height: 1, thickness: 1, color: p.border),
            _buildCommandInputBar(p, isDark),
          ],
        );
    }
  }

  Widget _buildConsoleToolbar(YqPalette p, bool isDark) {
    final skyFg = isDark ? const Color(0xFF38BDF8) : const Color(0xFF0284C7);
    final warnAccent = isDark
        ? const Color(0xFFF59E0B)
        : const Color(0xFFD97706);

    return Container(
      decoration: BoxDecoration(
        color: p.sidebarBg,
        border: Border(bottom: BorderSide(color: p.border)),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
      child: Wrap(
        spacing: 8,
        runSpacing: 6,
        alignment: WrapAlignment.spaceBetween,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: [
          Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(Icons.lock_outline_rounded, size: 12.5, color: skyFg),
              const SizedBox(width: 5),
              Text(
                '端到端加密通道 · UTF-8',
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 11,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ],
          ),
          Wrap(
            spacing: 6,
            runSpacing: 4,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              _TerminalIconPill(
                key: const Key('terminal_ctrl_c_btn'),
                icon: Icons.stop_circle_outlined,
                tooltip: '发送中断信号 (Ctrl+C)',
                accent: warnAccent,
                onTap: _canInteractTerminal
                    ? () => widget.onSendInput('\x03')
                    : null,
              ),
              _TerminalIconPill(
                key: const Key('terminal_clear_btn'),
                icon: Icons.cleaning_services_outlined,
                tooltip: '清空当前屏幕输出',
                onTap: _canInteractTerminal ? widget.onClearTerminal : null,
              ),
              _TerminalActionBtn(
                key: const Key('terminal_copy_btn'),
                icon: _copiedFeedback
                    ? Icons.check_rounded
                    : Icons.copy_all_rounded,
                label: _copiedFeedback ? '✓ 已复制' : '复制输出',
                isSuccess: _copiedFeedback,
                onTap: () => unawaited(_copyOutput()),
              ),
              if (!widget.fullScreen && widget.onCloseTerminalProcess != null)
                _TerminalActionBtn(
                  key: const Key('terminal_terminate_btn'),
                  icon: Icons.power_off_rounded,
                  label: '关闭进程',
                  accent: isDark
                      ? const Color(0xFFF87171)
                      : const Color(0xFFDC2626),
                  onTap: widget.onCloseTerminalProcess,
                ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildQuickCommandCapsuleBar(YqPalette p, bool isDark) {
    final enabled = _canInteractTerminal;
    final amberFg = isDark
        ? const Color(0xFFFBBF24)
        : const Color(0xFFB45309);
    final skyFg = isDark ? const Color(0xFF38BDF8) : const Color(0xFF0284C7);

    return Container(
      key: const Key('terminal_quick_bar'),
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
      decoration: BoxDecoration(
        color: p.cardSubtleBg,
        border: Border(bottom: BorderSide(color: p.border)),
      ),
      child: SingleChildScrollView(
        scrollDirection: Axis.horizontal,
        child: Row(
          children: [
            Icon(
              Icons.bolt_rounded,
              size: 14,
              color: p.navActiveFg,
            ),
            const SizedBox(width: 4),
            Text(
              '快捷指令',
              style: TextStyle(
                color: p.textMuted,
                fontSize: 11,
                fontWeight: FontWeight.w700,
              ),
            ),
            const SizedBox(width: 8),
            _QuickCommandCapsule(
              key: const Key('terminal_quick_ctrl_c'),
              icon: Icons.stop_circle_outlined,
              label: 'Ctrl+C 中断',
              accent: amberFg,
              onTap: enabled ? () => widget.onSendInput('\x03') : null,
            ),
            const SizedBox(width: 6),
            _QuickCommandCapsule(
              key: const Key('terminal_quick_clear'),
              icon: Icons.cleaning_services_outlined,
              label: '清屏',
              onTap: enabled ? widget.onClearTerminal : null,
            ),
            const SizedBox(width: 6),
            _QuickCommandCapsule(
              key: const Key('terminal_quick_net'),
              icon: Icons.hub_outlined,
              label: '网络状态',
              accent: skyFg,
              onTap: enabled ? _sendQuickNetworkSnapshot : null,
            ),
            const SizedBox(width: 6),
            _QuickCommandCapsule(
              key: const Key('terminal_quick_whoami'),
              icon: Icons.person_outline_rounded,
              label: '当前身份',
              onTap: enabled
                  ? () {
                      _isScrolledAwayFromBottom = false;
                      widget.onSendInput('whoami\n');
                    }
                  : null,
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildOutputView(
    YqTerminalState term,
    YqPalette p,
    bool isDark,
  ) {
    return ColoredBox(
      color: p.canvasBg,
      child: Padding(
        padding: const EdgeInsets.all(8),
        child: DecoratedBox(
          decoration: BoxDecoration(
            color: _viewportObsidianBg,
            borderRadius: BorderRadius.circular(11),
            border: Border.all(color: _viewportObsidianBorder, width: 1.0),
          ),
          child: ClipRRect(
            borderRadius: BorderRadius.circular(10),
            child: Stack(
              fit: StackFit.expand,
              children: [
                SingleChildScrollView(
                  controller: _outputScrollController,
                  padding: const EdgeInsets.all(12),
                  child: SelectableText(
                    term.output.isNotEmpty ? term.output : '等待远端终端输出...',
                    key: const Key('terminal_output_text'),
                    style: YqTheme.monoStyle(
                      color: const Color(0xFFE2E8F0),
                      fontSize: 12.5,
                      fontWeight: FontWeight.w500,
                      height: 1.5,
                    ),
                  ),
                ),
                Positioned(
                  right: 12,
                  bottom: 10,
                  child: AnimatedSwitcher(
                    duration: const Duration(milliseconds: 160),
                    child: _isScrolledAwayFromBottom
                        ? Material(
                            key: const Key('terminal_scroll_bottom_btn'),
                            color: const Color(0xE615284B),
                            borderRadius: BorderRadius.circular(999),
                            elevation: 6,
                            child: InkWell(
                              borderRadius: BorderRadius.circular(999),
                              onTap: () => _scrollToBottom(animate: true),
                              child: Container(
                                padding: const EdgeInsets.symmetric(
                                  horizontal: 10,
                                  vertical: 5,
                                ),
                                decoration: BoxDecoration(
                                  borderRadius: BorderRadius.circular(999),
                                  border: Border.all(
                                    color: const Color(0xFF4F8BFF),
                                  ),
                                ),
                                child: const Text(
                                  '↓ 最新输出',
                                  style: TextStyle(
                                    color: Color(0xFFDBEAFE),
                                    fontSize: 11,
                                    fontWeight: FontWeight.w700,
                                  ),
                                ),
                              ),
                            ),
                          )
                        : const SizedBox.shrink(),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildCommandInputBar(YqPalette p, bool isDark) {
    final brand = isDark ? YqTheme.primaryDark : YqTheme.primary;
    return Container(
      color: p.sidebarBg,
      padding: const EdgeInsets.fromLTRB(10, 8, 10, 10),
      child: Row(
        children: [
          Padding(
            padding: const EdgeInsets.only(right: 8),
            child: Text(
              '>',
              style: YqTheme.monoStyle(
                color: brand,
                fontSize: 15,
                fontWeight: FontWeight.w800,
              ),
            ),
          ),
          Expanded(
            child: Focus(
              onKeyEvent: _handleHistoryKey,
              child: TextField(
                key: const Key('terminal_input_field'),
                controller: _inputController,
                focusNode: _inputFocusNode,
                enabled: !widget.session.readOnly,
                style: YqTheme.monoStyle(
                  color: p.textPrimary,
                  fontSize: 13,
                  fontWeight: FontWeight.w500,
                ),
                decoration: InputDecoration(
                  isDense: true,
                  filled: true,
                  fillColor: p.cardSubtleBg,
                  hintText: '输入命令后回车发送（↑/↓ 切换历史）',
                  hintStyle: TextStyle(color: p.textMuted, fontSize: 12),
                  enabledBorder: OutlineInputBorder(
                    borderSide: BorderSide(color: p.border),
                    borderRadius: const BorderRadius.all(Radius.circular(8)),
                  ),
                  focusedBorder: OutlineInputBorder(
                    borderSide: BorderSide(color: brand, width: 1.4),
                    borderRadius: const BorderRadius.all(Radius.circular(8)),
                  ),
                  contentPadding: const EdgeInsets.symmetric(
                    horizontal: 10,
                    vertical: 9,
                  ),
                ),
                onSubmitted: (_) => _submitCommand(),
              ),
            ),
          ),
          const SizedBox(width: 8),
          FilledButton(
            key: const Key('terminal_send_btn'),
            style: FilledButton.styleFrom(
              backgroundColor: isDark
                  ? const Color(0xFF2F6FED)
                  : YqTheme.primary,
              foregroundColor: Colors.white,
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
              minimumSize: Size.zero,
              tapTargetSize: MaterialTapTargetSize.shrinkWrap,
            ),
            onPressed: widget.session.readOnly ? null : _submitCommand,
            child: const Text('执行'),
          ),
        ],
      ),
    );
  }
}

class _TerminalIconPill extends StatelessWidget {
  const _TerminalIconPill({
    super.key,
    required this.icon,
    required this.tooltip,
    required this.onTap,
    this.accent,
  });

  final IconData icon;
  final String tooltip;
  final VoidCallback? onTap;
  final Color? accent;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final enabled = onTap != null;
    final fg = !enabled
        ? p.textMuted.withAlpha(120)
        : (accent ?? p.textSecondary);

    return Tooltip(
      message: tooltip,
      child: Material(
        color: p.cardSubtleBg,
        borderRadius: BorderRadius.circular(7),
        child: InkWell(
          borderRadius: BorderRadius.circular(7),
          onTap: onTap,
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 5),
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(7),
              border: Border.all(
                color: enabled && accent != null
                    ? accent!.withAlpha(130)
                    : p.border,
              ),
            ),
            child: Icon(icon, size: 13.5, color: fg),
          ),
        ),
      ),
    );
  }
}

class _TerminalActionBtn extends StatelessWidget {
  const _TerminalActionBtn({
    super.key,
    required this.icon,
    required this.label,
    required this.onTap,
    this.accent,
    this.isSuccess = false,
  });

  final IconData icon;
  final String label;
  final VoidCallback? onTap;
  final Color? accent;
  final bool isSuccess;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final enabled = onTap != null;
    final bg = isSuccess ? p.okBg : p.cardSubtleBg;
    final border = isSuccess
        ? p.okBorder
        : ((enabled && accent != null) ? accent!.withAlpha(140) : p.border);
    final fg = !enabled
        ? p.textMuted.withAlpha(120)
        : (isSuccess ? p.okFg : (accent ?? p.textPrimary));

    return Material(
      color: Colors.transparent,
      borderRadius: BorderRadius.circular(7),
      child: InkWell(
        borderRadius: BorderRadius.circular(7),
        onTap: onTap,
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 160),
          padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 5),
          decoration: BoxDecoration(
            color: bg,
            borderRadius: BorderRadius.circular(7),
            border: Border.all(color: border),
          ),
          child: AnimatedSwitcher(
            duration: const Duration(milliseconds: 150),
            child: Row(
              key: ValueKey<String>(label),
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(icon, size: 13, color: fg),
                const SizedBox(width: 4),
                Text(
                  label,
                  style: TextStyle(
                    color: fg,
                    fontSize: 11.5,
                    fontWeight: FontWeight.w700,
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

class _QuickCommandCapsule extends StatefulWidget {
  const _QuickCommandCapsule({
    super.key,
    required this.icon,
    required this.label,
    required this.onTap,
    this.accent,
  });

  final IconData icon;
  final String label;
  final VoidCallback? onTap;
  final Color? accent;

  @override
  State<_QuickCommandCapsule> createState() => _QuickCommandCapsuleState();
}

class _QuickCommandCapsuleState extends State<_QuickCommandCapsule> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final enabled = widget.onTap != null;
    final fg = !enabled
        ? p.textMuted.withAlpha(120)
        : (widget.accent ?? (_hovered ? p.navActiveFg : p.textPrimary));
    final borderColor = !enabled
        ? p.border
        : (_hovered
              ? (widget.accent ?? p.navActiveBorder)
              : (widget.accent != null
                    ? widget.accent!.withAlpha(110)
                    : p.border));

    return MouseRegion(
      cursor: enabled ? SystemMouseCursors.click : MouseCursor.defer,
      onEnter: (_) {
        if (!_hovered) setState(() => _hovered = true);
      },
      onExit: (_) {
        if (_hovered) setState(() => _hovered = false);
      },
      child: Material(
        color: _hovered && enabled ? p.cardHoverBg : p.cardBg,
        borderRadius: BorderRadius.circular(999),
        child: InkWell(
          borderRadius: BorderRadius.circular(999),
          onTap: widget.onTap,
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 140),
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4.5),
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(999),
              border: Border.all(color: borderColor),
            ),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(widget.icon, size: 13, color: fg),
                const SizedBox(width: 4),
                Text(
                  widget.label,
                  style: TextStyle(
                    color: fg,
                    fontSize: 11.5,
                    fontWeight: FontWeight.w600,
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
