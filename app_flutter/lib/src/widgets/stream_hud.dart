import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';

/// Centered dark translucent floating capsule HUD rendered above the remote
/// desktop video surface.
class YqStreamHud extends StatefulWidget {
  const YqStreamHud({
    super.key,
    required this.session,
    required this.isFullscreen,
    required this.onSelectDisplay,
    required this.onToggleAudio,
    required this.onToggleRemoteMute,
    required this.onToggleClipboard,
    required this.onSendShortcut,
    required this.onSendText,
    required this.onToggleFullscreen,
    required this.onRequestDisconnect,
    required this.onTextInputFocusChanged,
  });

  final YqSessionState session;
  final bool isFullscreen;
  final ValueChanged<Object> onSelectDisplay;
  final ValueChanged<bool> onToggleAudio;
  final ValueChanged<bool> onToggleRemoteMute;
  final ValueChanged<bool> onToggleClipboard;
  final ValueChanged<String> onSendShortcut;
  final ValueChanged<String> onSendText;
  final VoidCallback onToggleFullscreen;
  final VoidCallback onRequestDisconnect;
  final ValueChanged<bool> onTextInputFocusChanged;

  @override
  State<YqStreamHud> createState() => _YqStreamHudState();
}

class _YqStreamHudState extends State<YqStreamHud> {
  bool _collapsed = false;
  bool _showTextBar = false;
  final TextEditingController _textController = TextEditingController();
  final FocusNode _textFocusNode = FocusNode();

  @override
  void initState() {
    super.initState();
    _textFocusNode.addListener(_handleTextFocus);
  }

  void _handleTextFocus() {
    widget.onTextInputFocusChanged(_textFocusNode.hasFocus);
  }

  @override
  void dispose() {
    _textFocusNode.removeListener(_handleTextFocus);
    _textFocusNode.dispose();
    _textController.dispose();
    super.dispose();
  }

  void _submitText() {
    final text = _textController.text;
    if (text.isEmpty) return;
    widget.onSendText(text);
    _textController.clear();
  }

  Color _signalColor(YqSignalLevel signal) {
    switch (signal) {
      case YqSignalLevel.good:
        return const Color(0xFF22C55E);
      case YqSignalLevel.fair:
        return const Color(0xFFF59E0B);
      case YqSignalLevel.poor:
        return const Color(0xFFEF4444);
      case YqSignalLevel.none:
        return const Color(0xFF94A3B8);
    }
  }

  @override
  Widget build(BuildContext context) {
    final session = widget.session;

    if (_collapsed) {
      return SafeArea(
        child: Align(
          alignment: Alignment.topCenter,
          child: Padding(
            padding: const EdgeInsets.only(top: 6),
            child: Material(
              color: const Color(0xD90F172A),
              borderRadius: BorderRadius.circular(999),
              elevation: 8,
              child: InkWell(
                borderRadius: BorderRadius.circular(999),
                onTap: () => setState(() => _collapsed = false),
                child: Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 14,
                    vertical: 6,
                  ),
                  decoration: BoxDecoration(
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(
                      color: const Color(0x4D94A3B8),
                      width: 1,
                    ),
                  ),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      _SignalDot(color: _signalColor(session.signal)),
                      const SizedBox(width: 8),
                      Text(
                        session.sessionTime,
                        style: const TextStyle(
                          color: Colors.white,
                          fontSize: 12,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      const SizedBox(width: 6),
                      const Icon(
                        Icons.keyboard_arrow_down_rounded,
                        size: 16,
                        color: Color(0xFFCBD5E1),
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

    return SafeArea(
      child: Align(
        alignment: Alignment.topCenter,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(12, 10, 12, 0),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              Material(
                color: const Color(0xE00F172A),
                borderRadius: BorderRadius.circular(999),
                elevation: 10,
                child: Container(
                  constraints: const BoxConstraints(maxWidth: 980),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 12,
                    vertical: 6,
                  ),
                  decoration: BoxDecoration(
                    borderRadius: BorderRadius.circular(999),
                    border: Border.all(
                      color: const Color(0x4D94A3B8),
                      width: 1,
                    ),
                  ),
                  child: SingleChildScrollView(
                    scrollDirection: Axis.horizontal,
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        _SignalDot(color: _signalColor(session.signal)),
                        const SizedBox(width: 8),
                        Text(
                          session.peerLabel.isNotEmpty
                              ? session.peerLabel
                              : '远程桌面',
                          style: const TextStyle(
                            color: Colors.white,
                            fontSize: 12.5,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                        const SizedBox(width: 8),
                        Text(
                          session.sessionTime,
                          style: const TextStyle(
                            color: Color(0xFFCBD5E1),
                            fontSize: 12,
                            fontFeatures: [FontFeature.tabularFigures()],
                          ),
                        ),
                        if (session.hudTelemetry.isNotEmpty) ...[
                          const _HudDivider(),
                          Text(
                            session.hudTelemetry,
                            style: const TextStyle(
                              color: Color(0xFF93C5FD),
                              fontSize: 11.5,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                        ],
                        if (session.hudRelay) ...[
                          const SizedBox(width: 6),
                          _HudBadge(
                            label: '中继',
                            color: const Color(0xFFF59E0B),
                          ),
                        ],
                        if (session.readOnly) ...[
                          const SizedBox(width: 6),
                          _HudBadge(
                            label: '仅观看',
                            color: const Color(0xFF38BDF8),
                          ),
                        ],
                        const _HudDivider(),
                        if (session.displays.isNotEmpty)
                          PopupMenuButton<Object>(
                            tooltip: '切换显示器',
                            onSelected: widget.onSelectDisplay,
                            itemBuilder: (_) => session.displays
                                .map(
                                  (d) => PopupMenuItem<Object>(
                                    value: d.rawId,
                                    child: Row(
                                      children: [
                                        Icon(
                                          d.active
                                              ? Icons.check_circle_rounded
                                              : Icons.desktop_windows_outlined,
                                          size: 18,
                                          color: d.active
                                              ? const Color(0xFF3370FF)
                                              : null,
                                        ),
                                        const SizedBox(width: 8),
                                        Text(
                                          '${d.name} (${d.width}×${d.height})',
                                        ),
                                      ],
                                    ),
                                  ),
                                )
                                .toList(growable: false),
                            child: _HudIconChip(
                              icon: Icons.monitor_rounded,
                              tooltip: '切换显示器',
                              active: session.displays.length > 1,
                            ),
                          ),
                        _HudIconButton(
                          icon: session.audioOn
                              ? Icons.volume_up_rounded
                              : Icons.volume_off_rounded,
                          tooltip: session.audioOn ? '关闭声音' : '开启声音',
                          active: session.audioOn,
                          onPressed: () =>
                              widget.onToggleAudio(!session.audioOn),
                        ),
                        _HudIconButton(
                          icon: session.remoteMuted
                              ? Icons.music_off_rounded
                              : Icons.surround_sound_rounded,
                          tooltip: session.remoteMuted
                              ? '取消被控端静音'
                              : '静音被控端扬声器',
                          active: session.remoteMuted,
                          onPressed: () =>
                              widget.onToggleRemoteMute(!session.remoteMuted),
                        ),
                        _HudIconButton(
                          icon: Icons.content_paste_rounded,
                          tooltip: session.clipboardOn ? '剪贴板同步：开' : '剪贴板同步：关',
                          active: session.clipboardOn,
                          onPressed: () =>
                              widget.onToggleClipboard(!session.clipboardOn),
                        ),
                        PopupMenuButton<String>(
                          tooltip: '发送系统快捷键',
                          enabled: !session.readOnly,
                          onSelected: widget.onSendShortcut,
                          itemBuilder: (_) => const [
                            PopupMenuItem(
                              value: 'ctrl_alt_del',
                              child: Text('Ctrl + Alt + Del'),
                            ),
                            PopupMenuItem(
                              value: 'task_mgr',
                              child: Text('任务管理器 (Ctrl + Shift + Esc)'),
                            ),
                            PopupMenuItem(
                              value: 'win_d',
                              child: Text('显示桌面 (Win + D)'),
                            ),
                            PopupMenuItem(
                              value: 'win_l',
                              child: Text('锁定屏幕 (Win + L)'),
                            ),
                            PopupMenuItem(
                              value: 'alt_tab',
                              child: Text('切换窗口 (Alt + Tab)'),
                            ),
                            PopupMenuItem(
                              value: 'alt_f4',
                              child: Text('关闭当前窗口 (Alt + F4)'),
                            ),
                          ],
                          child: _HudIconChip(
                            icon: Icons.keyboard_command_key_rounded,
                            tooltip: '系统快捷键',
                            active: false,
                          ),
                        ),
                        _HudIconButton(
                          icon: Icons.text_fields_rounded,
                          tooltip: '发送文本到远端',
                          active: _showTextBar,
                          onPressed: session.readOnly
                              ? null
                              : () => setState(() {
                                  _showTextBar = !_showTextBar;
                                  if (!_showTextBar) {
                                    _textFocusNode.unfocus();
                                  }
                                }),
                        ),
                        _HudIconButton(
                          icon: widget.isFullscreen
                              ? Icons.fullscreen_exit_rounded
                              : Icons.fullscreen_rounded,
                          tooltip: widget.isFullscreen ? '退出全屏' : '全屏模式',
                          active: widget.isFullscreen,
                          onPressed: widget.onToggleFullscreen,
                        ),
                        _HudIconButton(
                          icon: Icons.keyboard_arrow_up_rounded,
                          tooltip: '收起工具栏',
                          active: false,
                          onPressed: () => setState(() {
                            _collapsed = true;
                            _showTextBar = false;
                            _textFocusNode.unfocus();
                          }),
                        ),
                        const SizedBox(width: 4),
                        Material(
                          color: const Color(0xFFDC2626),
                          borderRadius: BorderRadius.circular(999),
                          child: InkWell(
                            borderRadius: BorderRadius.circular(999),
                            onTap: widget.onRequestDisconnect,
                            child: const Padding(
                              padding: EdgeInsets.symmetric(
                                horizontal: 11,
                                vertical: 5,
                              ),
                              child: Row(
                                mainAxisSize: MainAxisSize.min,
                                children: [
                                  Icon(
                                    Icons.call_end_rounded,
                                    size: 15,
                                    color: Colors.white,
                                  ),
                                  SizedBox(width: 4),
                                  Text(
                                    '断开',
                                    style: TextStyle(
                                      color: Colors.white,
                                      fontSize: 12,
                                      fontWeight: FontWeight.w700,
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              ),
              if (_showTextBar && !session.readOnly) ...[
                const SizedBox(height: 8),
                Material(
                  color: const Color(0xE80F172A),
                  borderRadius: BorderRadius.circular(14),
                  elevation: 8,
                  child: Container(
                    width: 420,
                    padding: const EdgeInsets.symmetric(
                      horizontal: 10,
                      vertical: 8,
                    ),
                    decoration: BoxDecoration(
                      borderRadius: BorderRadius.circular(14),
                      border: Border.all(color: const Color(0x4D94A3B8)),
                    ),
                    child: Row(
                      children: [
                        Expanded(
                          child: TextField(
                            controller: _textController,
                            focusNode: _textFocusNode,
                            style: const TextStyle(
                              color: Colors.white,
                              fontSize: 13,
                            ),
                            decoration: const InputDecoration(
                              isDense: true,
                              filled: true,
                              fillColor: Color(0xFF1E293B),
                              hintText: '输入要发送到远端的文本（支持中文/密码）',
                              hintStyle: TextStyle(
                                color: Color(0xFF94A3B8),
                                fontSize: 12.5,
                              ),
                              border: OutlineInputBorder(
                                borderSide: BorderSide.none,
                                borderRadius: BorderRadius.all(
                                  Radius.circular(8),
                                ),
                              ),
                              contentPadding: EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 9,
                              ),
                            ),
                            onSubmitted: (_) => _submitText(),
                          ),
                        ),
                        const SizedBox(width: 8),
                        FilledButton(
                          style: FilledButton.styleFrom(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 14,
                              vertical: 10,
                            ),
                          ),
                          onPressed: _submitText,
                          child: const Text('发送'),
                        ),
                      ],
                    ),
                  ),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _SignalDot extends StatelessWidget {
  const _SignalDot({required this.color});

  final Color color;

  @override
  Widget build(BuildContext context) {
    return Container(
      width: 9,
      height: 9,
      decoration: BoxDecoration(
        color: color,
        shape: BoxShape.circle,
        boxShadow: [BoxShadow(color: color.withAlpha(140), blurRadius: 6)],
      ),
    );
  }
}

class _HudDivider extends StatelessWidget {
  const _HudDivider();

  @override
  Widget build(BuildContext context) {
    return Container(
      width: 1,
      height: 16,
      margin: const EdgeInsets.symmetric(horizontal: 8),
      color: const Color(0x4794A3B8),
    );
  }
}

class _HudBadge extends StatelessWidget {
  const _HudBadge({required this.label, required this.color});

  final String label;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
      decoration: BoxDecoration(
        color: color.withAlpha(45),
        borderRadius: BorderRadius.circular(999),
        border: Border.all(color: color.withAlpha(160)),
      ),
      child: Text(
        label,
        style: TextStyle(
          color: color,
          fontSize: 11,
          fontWeight: FontWeight.w700,
        ),
      ),
    );
  }
}

class _HudIconButton extends StatelessWidget {
  const _HudIconButton({
    required this.icon,
    required this.tooltip,
    required this.active,
    required this.onPressed,
  });

  final IconData icon;
  final String tooltip;
  final bool active;
  final VoidCallback? onPressed;

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: tooltip,
      child: InkWell(
        borderRadius: BorderRadius.circular(999),
        onTap: onPressed,
        child: _HudIconChip(icon: icon, tooltip: tooltip, active: active),
      ),
    );
  }
}

class _HudIconChip extends StatelessWidget {
  const _HudIconChip({
    required this.icon,
    required this.tooltip,
    required this.active,
  });

  final IconData icon;
  final String tooltip;
  final bool active;

  @override
  Widget build(BuildContext context) {
    return Container(
      margin: const EdgeInsets.symmetric(horizontal: 2),
      padding: const EdgeInsets.all(6),
      decoration: BoxDecoration(
        color: active ? const Color(0x553370FF) : Colors.transparent,
        borderRadius: BorderRadius.circular(999),
      ),
      child: Icon(
        icon,
        size: 17,
        color: active ? const Color(0xFF93C5FD) : const Color(0xFFE2E8F0),
      ),
    );
  }
}
