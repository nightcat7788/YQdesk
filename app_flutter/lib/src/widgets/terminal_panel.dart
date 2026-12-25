import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import 'status_banner.dart';

/// Unified encrypted Remote Terminal panel reused across BOTH modes:
/// - `fullScreen: true`: standalone headless terminal view (`session.headlessTerminal`)
///   with top bar CTA to upgrade into live remote desktop video.
/// - `fullScreen: false`: responsive slide-over drawer (`480px` right drawer on
///   desktop, bottom sheet on `< 600px` narrow viewports) inside live desktop streaming.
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
  final TextEditingController _inputController = TextEditingController();
  final FocusNode _inputFocusNode = FocusNode(debugLabel: 'TerminalCmdInput');
  final ScrollController _outputScrollController = ScrollController();

  final List<String> _history = [];
  int _historyIndex = -1;
  String _draftCommand = '';
  bool _copiedFeedback = false;
  Timer? _copiedTimer;

  @override
  void initState() {
    super.initState();
    _inputFocusNode.addListener(_handleFocusChange);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      final session = widget.session;
      if (session.terminal.phase == YqTerminalPhase.closed &&
          !session.readOnly &&
          session.terminalSupported) {
        widget.onOpenTerminal();
      }
      _scrollToBottom();
    });
  }

  @override
  void didUpdateWidget(covariant YqTerminalPanel oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.session.terminal.outputSeq !=
        widget.session.terminal.outputSeq) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _scrollToBottom();
      });
    }
  }

  void _handleFocusChange() {
    widget.onTextInputFocusChanged?.call(_inputFocusNode.hasFocus);
  }

  void _scrollToBottom() {
    if (!_outputScrollController.hasClients) return;
    _outputScrollController.jumpTo(
      _outputScrollController.position.maxScrollExtent,
    );
  }

  @override
  void dispose() {
    _copiedTimer?.cancel();
    _inputFocusNode.removeListener(_handleFocusChange);
    _inputFocusNode.dispose();
    _inputController.dispose();
    _outputScrollController.dispose();
    super.dispose();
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
    widget.onSendInput('$cmd\n');
    _inputController.clear();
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
    if (text.isEmpty) return;
    await Clipboard.setData(ClipboardData(text: text));
    if (!mounted) return;
    _copiedTimer?.cancel();
    setState(() => _copiedFeedback = true);
    _copiedTimer = Timer(const Duration(seconds: 2), () {
      if (mounted) setState(() => _copiedFeedback = false);
    });
  }

  @override
  Widget build(BuildContext context) {
    final content = _buildPanelContent(context);
    if (widget.fullScreen) {
      return ColoredBox(
        key: const Key('terminal_panel_fullscreen'),
        color: const Color(0xFF070C18),
        child: SafeArea(child: content),
      );
    }

    final screenSize = MediaQuery.sizeOf(context);
    final isDesktop = screenSize.width >= 600;

    final drawer = Material(
      key: const Key('terminal_panel_drawer'),
      color: const Color(0xF60B1120),
      elevation: 18,
      borderRadius: isDesktop
          ? const BorderRadius.horizontal(left: Radius.circular(18))
          : const BorderRadius.vertical(top: Radius.circular(18)),
      clipBehavior: Clip.antiAlias,
      child: Container(
        decoration: BoxDecoration(
          gradient: const LinearGradient(
            begin: Alignment.topCenter,
            end: Alignment.bottomCenter,
            colors: [Color(0xFF0F172A), Color(0xFF080D1A)],
          ),
          border: Border(
            left: isDesktop
                ? const BorderSide(color: Color(0xFF2D4061), width: 1.1)
                : BorderSide.none,
            top: isDesktop
                ? BorderSide.none
                : const BorderSide(color: Color(0xFF2D4061), width: 1.1),
          ),
        ),
        child: content,
      ),
    );

    if (isDesktop) {
      return Align(
        alignment: Alignment.centerRight,
        child: SizedBox(
          width: math.min(480.0, screenSize.width * 0.9),
          height: double.infinity,
          child: drawer,
        ),
      );
    }

    return Align(
      alignment: Alignment.bottomCenter,
      child: SizedBox(
        width: double.infinity,
        height: math.min(screenSize.height * 0.68, 560.0),
        child: drawer,
      ),
    );
  }

  Widget _buildPanelContent(BuildContext context) {
    final session = widget.session;
    final term = session.terminal;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        _buildTopBar(session, term),
        const Divider(height: 1, thickness: 1, color: Color(0xFF1F2D45)),
        Expanded(child: _buildBodyForPhase(session, term)),
      ],
    );
  }

  Widget _buildTopBar(YqSessionState session, YqTerminalState term) {
    final shellLabel = term.shell.isNotEmpty ? term.shell : 'Remote Shell';
    return Container(
      decoration: const BoxDecoration(
        gradient: LinearGradient(
          begin: Alignment.topLeft,
          end: Alignment.bottomRight,
          colors: [Color(0xFF15213B), Color(0xFF0E1629)],
        ),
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
                  color: const Color(0x2238BDF8),
                  borderRadius: BorderRadius.circular(8),
                  border: Border.all(color: const Color(0x5538BDF8)),
                ),
                child: const Icon(
                  Icons.terminal_rounded,
                  size: 16,
                  color: Color(0xFF7DD3FC),
                ),
              ),
              ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 160),
                child: Text(
                  session.peerLabel.isNotEmpty ? session.peerLabel : '远程终端',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(
                    color: Colors.white,
                    fontSize: 14,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
                decoration: BoxDecoration(
                  color: const Color(0xFF17253E),
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: const Color(0x5538BDF8)),
                ),
                child: Text(
                  shellLabel,
                  style: const TextStyle(
                    color: Color(0xFF7DD3FC),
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
                    color: const Color(0xFF131D30),
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(color: const Color(0xFF263652)),
                  ),
                  child: Text(
                    '${session.rttMs} ms',
                    style: const TextStyle(
                      color: Color(0xFF94A3B8),
                      fontSize: 11,
                      fontWeight: FontWeight.w600,
                      fontFeatures: [FontFeature.tabularFigures()],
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
                    foregroundColor: const Color(0xFF34D399),
                    side: const BorderSide(color: Color(0xFF10B981)),
                    padding: const EdgeInsets.symmetric(
                      horizontal: 10,
                      vertical: 7,
                    ),
                    minimumSize: Size.zero,
                    tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                  ),
                  onPressed: widget.onOpenWolModal,
                  icon: const Icon(Icons.power_settings_new_rounded, size: 15),
                  label: const Text(
                    '远程唤醒',
                    style: TextStyle(fontSize: 12, fontWeight: FontWeight.w700),
                  ),
                ),
              if (widget.fullScreen && widget.onSwitchToDesktop != null)
                FilledButton.icon(
                  key: const Key('terminal_upgrade_desktop_btn'),
                  style: FilledButton.styleFrom(
                    backgroundColor: const Color(0xFF3370FF),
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
                  onPressed: widget.onCloseDrawer,
                  icon: const Icon(
                    Icons.close_rounded,
                    color: Color(0xFF94A3B8),
                    size: 20,
                  ),
                ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildBodyForPhase(YqSessionState session, YqTerminalState term) {
    switch (term.phase) {
      case YqTerminalPhase.opening:
        return Center(
          key: const Key('terminal_state_opening'),
          child: Padding(
            padding: const EdgeInsets.all(24),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: const [
                SizedBox(
                  width: 30,
                  height: 30,
                  child: CircularProgressIndicator(
                    strokeWidth: 2.8,
                    color: Color(0xFF38BDF8),
                  ),
                ),
                SizedBox(height: 14),
                Text(
                  '正在建立加密远程终端会话...',
                  style: TextStyle(
                    color: Colors.white,
                    fontSize: 14.5,
                    fontWeight: FontWeight.w700,
                  ),
                ),
                SizedBox(height: 6),
                Text(
                  '正在与被控端协商 UTF-8 Shell 进程并校验控制权限',
                  textAlign: TextAlign.center,
                  style: TextStyle(color: Color(0xFF94A3B8), fontSize: 12.5),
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
              padding: const EdgeInsets.fromLTRB(12, 10, 12, 6),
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
            Expanded(child: _buildOutputView(term)),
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
                  const Icon(
                    Icons.terminal_rounded,
                    size: 40,
                    color: Color(0xFF475569),
                  ),
                  const SizedBox(height: 12),
                  Text(
                    session.readOnly
                        ? '只读观摩模式不允许打开远程终端'
                        : (!session.terminalSupported
                              ? '远端设备暂不支持远程终端特性'
                              : '远程终端尚未打开'),
                    textAlign: TextAlign.center,
                    style: const TextStyle(
                      color: Color(0xFFE2E8F0),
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
            _buildConsoleToolbar(),
            Expanded(child: _buildOutputView(term)),
            const Divider(height: 1, thickness: 1, color: Color(0xFF1E293B)),
            _buildCommandInputBar(),
          ],
        );
    }
  }

  Widget _buildConsoleToolbar() {
    return Container(
      decoration: const BoxDecoration(
        color: Color(0xFF0C1426),
        border: Border(bottom: BorderSide(color: Color(0xFF1B2942))),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 7),
      child: Wrap(
        spacing: 8,
        runSpacing: 6,
        alignment: WrapAlignment.spaceBetween,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: [
          const Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(
                Icons.lock_outline_rounded,
                size: 12,
                color: Color(0xFF38BDF8),
              ),
              SizedBox(width: 5),
              Text(
                '端到端加密通道 · UTF-8',
                style: TextStyle(
                  color: Color(0xFF94A3B8),
                  fontSize: 11,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ],
          ),
          Wrap(
            spacing: 6,
            runSpacing: 4,
            children: [
              _TerminalActionBtn(
                key: const Key('terminal_ctrl_c_btn'),
                icon: Icons.stop_circle_outlined,
                label: 'Ctrl+C 中断',
                accent: const Color(0xFFF59E0B),
                onTap: () => widget.onSendInput('\x03'),
              ),
              _TerminalActionBtn(
                key: const Key('terminal_clear_btn'),
                icon: Icons.cleaning_services_outlined,
                label: '清屏',
                onTap: widget.onClearTerminal,
              ),
              _TerminalActionBtn(
                key: const Key('terminal_copy_btn'),
                icon: _copiedFeedback
                    ? Icons.check_rounded
                    : Icons.copy_all_rounded,
                label: _copiedFeedback ? '已复制' : '复制输出',
                accent: _copiedFeedback ? const Color(0xFF22C55E) : null,
                onTap: () => unawaited(_copyOutput()),
              ),
              if (!widget.fullScreen && widget.onCloseTerminalProcess != null)
                _TerminalActionBtn(
                  key: const Key('terminal_terminate_btn'),
                  icon: Icons.power_off_rounded,
                  label: '关闭进程',
                  accent: const Color(0xFFF87171),
                  onTap: widget.onCloseTerminalProcess!,
                ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildOutputView(YqTerminalState term) {
    return Container(
      color: const Color(0xFF070C17),
      width: double.infinity,
      padding: const EdgeInsets.all(12),
      child: SingleChildScrollView(
        controller: _outputScrollController,
        child: SelectableText(
          term.output.isNotEmpty ? term.output : '等待远端终端输出...',
          key: const Key('terminal_output_text'),
          style: const TextStyle(
            color: Color(0xFFE2E8F0),
            fontFamily: 'Consolas',
            fontFamilyFallback: ['Menlo', 'Monaco', 'Courier New', 'monospace'],
            fontSize: 12.5,
            height: 1.5,
          ),
        ),
      ),
    );
  }

  Widget _buildCommandInputBar() {
    return Container(
      color: const Color(0xFF0F172A),
      padding: const EdgeInsets.fromLTRB(10, 8, 10, 10),
      child: Row(
        children: [
          const Padding(
            padding: EdgeInsets.only(right: 8),
            child: Text(
              '>',
              style: TextStyle(
                color: Color(0xFF38BDF8),
                fontFamily: 'Consolas',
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
                style: const TextStyle(
                  color: Colors.white,
                  fontFamily: 'Consolas',
                  fontFamilyFallback: ['Menlo', 'monospace'],
                  fontSize: 13,
                ),
                decoration: const InputDecoration(
                  isDense: true,
                  filled: true,
                  fillColor: Color(0xFF0B1120),
                  hintText: '输入命令后回车发送（↑/↓ 切换历史）',
                  hintStyle: TextStyle(color: Color(0xFF64748B), fontSize: 12),
                  border: OutlineInputBorder(
                    borderSide: BorderSide(color: Color(0xFF26354F)),
                    borderRadius: BorderRadius.all(Radius.circular(8)),
                  ),
                  contentPadding: EdgeInsets.symmetric(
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
              backgroundColor: const Color(0xFF3370FF),
              padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
              minimumSize: Size.zero,
            ),
            onPressed: _submitCommand,
            child: const Text('执行'),
          ),
        ],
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
  });

  final IconData icon;
  final String label;
  final VoidCallback onTap;
  final Color? accent;

  @override
  Widget build(BuildContext context) {
    final fg = accent ?? const Color(0xFFCBD5E1);
    return Material(
      color: const Color(0xFF162033),
      borderRadius: BorderRadius.circular(7),
      child: InkWell(
        borderRadius: BorderRadius.circular(7),
        onTap: onTap,
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 5),
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(7),
            border: Border.all(
              color: (accent ?? const Color(0xFF2D3E5B)).withAlpha(160),
            ),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(icon, size: 13, color: fg),
              const SizedBox(width: 4),
              Text(
                label,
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
    );
  }
}
