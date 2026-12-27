import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../input/scancode_map.dart';
import '../models/yq_state.dart';

/// Dialog for recording, managing, and replaying Shortcut Macros.
///
/// Safety invariants:
/// - Calls `onTextInputFocusChanged(true)` & `onReleaseAll()` on mount so
///   remote scancodes are never leaked or stuck while recording/naming macros.
/// - Auto-balances any still-held modifiers (`Ctrl`/`Alt`/`Shift`/`Win`) when
///   recording stops so saved macros never end with dangling KeyDown steps.
/// - Restores canvas focus (`onTextInputFocusChanged(false)`) on close.
class YqMacroRecorderDialog extends StatefulWidget {
  const YqMacroRecorderDialog({
    super.key,
    required this.session,
    required this.macros,
    required this.onSaveMacro,
    required this.onDeleteMacro,
    required this.onReplayMacro,
    required this.onReleaseAll,
    required this.onTextInputFocusChanged,
    required this.onClose,
  });

  final YqSessionState session;
  final List<YqShortcutMacro> macros;
  final ValueChanged<YqShortcutMacro> onSaveMacro;
  final ValueChanged<String> onDeleteMacro;
  final ValueChanged<String> onReplayMacro;
  final VoidCallback onReleaseAll;
  final ValueChanged<bool> onTextInputFocusChanged;
  final VoidCallback onClose;

  @override
  State<YqMacroRecorderDialog> createState() => _YqMacroRecorderDialogState();
}

class _YqMacroRecorderDialogState extends State<YqMacroRecorderDialog> {
  final TextEditingController _nameController = TextEditingController();
  final FocusNode _nameFocusNode = FocusNode(debugLabel: 'MacroNameInput');
  final FocusNode _captureFocusNode = FocusNode(debugLabel: 'MacroKeyCapture');

  bool _recording = false;
  DateTime? _lastEventAt;
  final List<YqMacroStep> _recordedSteps = [];
  final Map<int, ({int scancode, bool extended, String label})> _heldKeys = {};

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      widget.onReleaseAll();
      widget.onTextInputFocusChanged(true);
    });
  }

  @override
  void dispose() {
    _nameFocusNode.dispose();
    _captureFocusNode.dispose();
    _nameController.dispose();
    super.dispose();
  }

  void _startRecording() {
    widget.onReleaseAll();
    _nameFocusNode.unfocus();
    setState(() {
      _recording = true;
      _recordedSteps.clear();
      _heldKeys.clear();
      _lastEventAt = DateTime.now();
    });
    _captureFocusNode.requestFocus();
  }

  void _stopRecording() {
    if (!_recording) return;
    // Auto-balance any keys/modifiers still held at stop time so the recorded
    // macro never leaves stuck modifiers on the remote desktop.
    if (_heldKeys.isNotEmpty) {
      final entries = _heldKeys.entries.toList().reversed;
      for (final entry in entries) {
        _recordedSteps.add(
          YqMacroStep(
            scancode: entry.value.scancode,
            extended: entry.value.extended,
            down: false,
            delayMs: 12,
            label: '${entry.value.label}↑',
          ),
        );
      }
      _heldKeys.clear();
    }
    setState(() => _recording = false);
  }

  KeyEventResult _handleCaptureKey(FocusNode node, KeyEvent event) {
    if (!_recording) return KeyEventResult.ignored;
    final usage = event.physicalKey.usbHidUsage;
    final sc = YqScancodeMap.fromUsbHidUsage(usage);
    if (sc == null) {
      return KeyEventResult.handled;
    }

    final now = DateTime.now();
    final delayMs = _lastEventAt == null
        ? 0
        : now.difference(_lastEventAt!).inMilliseconds.clamp(5, 800);
    _lastEventAt = now;

    final keyLabel = event.logicalKey.keyLabel.isNotEmpty
        ? event.logicalKey.keyLabel
        : '0x${sc.code.toRadixString(16)}';

    if (event is KeyDownEvent) {
      if (!_heldKeys.containsKey(usage)) {
        _heldKeys[usage] = (
          scancode: sc.code,
          extended: sc.extended,
          label: keyLabel,
        );
        setState(() {
          _recordedSteps.add(
            YqMacroStep(
              scancode: sc.code,
              extended: sc.extended,
              down: true,
              delayMs: delayMs,
              label: '$keyLabel↓',
            ),
          );
        });
      }
      return KeyEventResult.handled;
    }

    if (event is KeyUpEvent) {
      _heldKeys.remove(usage);
      setState(() {
        _recordedSteps.add(
          YqMacroStep(
            scancode: sc.code,
            extended: sc.extended,
            down: false,
            delayMs: delayMs,
            label: '$keyLabel↑',
          ),
        );
      });
      return KeyEventResult.handled;
    }
    return KeyEventResult.handled;
  }

  void _saveRecordedMacro() {
    if (_recording) {
      _stopRecording();
    }
    if (_recordedSteps.isEmpty) return;
    final rawName = _nameController.text.trim();
    final name = rawName.isNotEmpty
        ? rawName
        : _recordedSteps.take(4).map((s) => s.label).join(' ');
    final macro = YqShortcutMacro(
      id: 'macro-${DateTime.now().microsecondsSinceEpoch}',
      name: name,
      steps: List<YqMacroStep>.unmodifiable(_recordedSteps),
    );
    widget.onSaveMacro(macro);
    setState(() {
      _nameController.clear();
      _recordedSteps.clear();
    });
  }

  @override
  Widget build(BuildContext context) {
    final readOnly = widget.session.readOnly;
    final canReplay =
        !readOnly && widget.session.phase == YqSessionPhase.connected;

    return SafeArea(
      child: Center(
        child: SingleChildScrollView(
          padding: const EdgeInsets.all(14),
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 480),
            child: Material(
              key: const Key('macro_recorder_dialog'),
              color: const Color(0xF717181B),
              borderRadius: BorderRadius.circular(18),
              elevation: 20,
              child: Container(
                padding: const EdgeInsets.all(18),
                decoration: BoxDecoration(
                  borderRadius: BorderRadius.circular(18),
                  border: Border.all(
                    color: _recording
                        ? const Color(0xFFEF4444)
                        : const Color(0xFF2A2C32),
                    width: 1.3,
                  ),
                ),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    Row(
                      children: [
                        const Icon(
                          Icons.fiber_smart_record_rounded,
                          size: 19,
                          color: Color(0xFFF97316),
                        ),
                        const SizedBox(width: 8),
                        const Expanded(
                          child: Text(
                            '快捷键宏录制与回放',
                            style: TextStyle(
                              color: Colors.white,
                              fontSize: 15,
                              fontWeight: FontWeight.w800,
                            ),
                          ),
                        ),
                        IconButton(
                          key: const Key('macro_close_btn'),
                          onPressed: () {
                            if (_recording) _stopRecording();
                            widget.onTextInputFocusChanged(false);
                            widget.onClose();
                          },
                          icon: const Icon(
                            Icons.close_rounded,
                            size: 18,
                            color: Color(0xFFA1A1AA),
                          ),
                        ),
                      ],
                    ),
                    const SizedBox(height: 6),
                    const Text(
                      '录制期间本地拦截物理按键（不透传远端），停止时自动补全未松开的修饰键。',
                      style: TextStyle(
                        color: Color(0xFFA1A1AA),
                        fontSize: 12,
                        height: 1.4,
                      ),
                    ),
                    const SizedBox(height: 12),
                    Focus(
                      focusNode: _captureFocusNode,
                      onKeyEvent: _handleCaptureKey,
                      child: Container(
                        padding: const EdgeInsets.all(12),
                        decoration: BoxDecoration(
                          color: const Color(0xFF141518),
                          borderRadius: BorderRadius.circular(12),
                          border: Border.all(
                            color: _recording
                                ? const Color(0xFFEF4444)
                                : const Color(0xFF2A2C32),
                          ),
                        ),
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            Wrap(
                              spacing: 8,
                              runSpacing: 8,
                              alignment: WrapAlignment.spaceBetween,
                              crossAxisAlignment: WrapCrossAlignment.center,
                              children: [
                                Text(
                                  _recording
                                      ? '正在录制... 请直接敲击键盘组合键'
                                      : (_recordedSteps.isEmpty
                                            ? '点击「开始录制」捕获组合键序列'
                                            : '已捕获 ${_recordedSteps.length} 个按键事件'),
                                  style: TextStyle(
                                    color: _recording
                                        ? const Color(0xFFFCA5A5)
                                        : const Color(0xFFF4F4F5),
                                    fontSize: 12.5,
                                    fontWeight: FontWeight.w600,
                                  ),
                                ),
                                if (!_recording)
                                  FilledButton.icon(
                                    key: const Key('macro_record_start_btn'),
                                    style: FilledButton.styleFrom(
                                      backgroundColor: const Color(0xFFEA580C),
                                      foregroundColor: Colors.white,
                                      padding: const EdgeInsets.symmetric(
                                        horizontal: 12,
                                        vertical: 8,
                                      ),
                                    ),
                                    onPressed: _startRecording,
                                    icon: const Icon(
                                      Icons.radio_button_checked_rounded,
                                      size: 15,
                                    ),
                                    label: const Text(
                                      '开始录制',
                                      style: TextStyle(fontSize: 12),
                                    ),
                                  )
                                else
                                  FilledButton.icon(
                                    key: const Key('macro_record_stop_btn'),
                                    style: FilledButton.styleFrom(
                                      backgroundColor: const Color(0xFFDC2626),
                                      foregroundColor: Colors.white,
                                      padding: const EdgeInsets.symmetric(
                                        horizontal: 12,
                                        vertical: 8,
                                      ),
                                    ),
                                    onPressed: _stopRecording,
                                    icon: const Icon(
                                      Icons.stop_rounded,
                                      size: 15,
                                    ),
                                    label: const Text(
                                      '停止录制',
                                      style: TextStyle(fontSize: 12),
                                    ),
                                  ),
                              ],
                            ),
                            if (_recordedSteps.isNotEmpty) ...[
                              const SizedBox(height: 10),
                              Wrap(
                                spacing: 5,
                                runSpacing: 5,
                                children: _recordedSteps
                                    .map(
                                      (s) => Container(
                                        padding: const EdgeInsets.symmetric(
                                          horizontal: 7,
                                          vertical: 3,
                                        ),
                                        decoration: BoxDecoration(
                                          color: s.down
                                              ? const Color(0xFF2B190E)
                                              : const Color(0xFF1B1C20),
                                          borderRadius: BorderRadius.circular(
                                            6,
                                          ),
                                          border: Border.all(
                                            color: s.down
                                                ? const Color(0xFFEA580C)
                                                : const Color(0xFF2A2C32),
                                          ),
                                        ),
                                        child: Text(
                                          s.label.isNotEmpty
                                              ? s.label
                                              : '0x${s.scancode.toRadixString(16)}${s.down ? "↓" : "↑"}',
                                          style: const TextStyle(
                                            color: Colors.white,
                                            fontSize: 11,
                                            fontWeight: FontWeight.w600,
                                          ),
                                        ),
                                      ),
                                    )
                                    .toList(growable: false),
                              ),
                            ],
                          ],
                        ),
                      ),
                    ),
                    const SizedBox(height: 10),
                    Row(
                      children: [
                        Expanded(
                          child: TextField(
                            key: const Key('macro_name_field'),
                            controller: _nameController,
                            focusNode: _nameFocusNode,
                            style: const TextStyle(
                              color: Colors.white,
                              fontSize: 12.5,
                            ),
                            decoration: const InputDecoration(
                              isDense: true,
                              filled: true,
                              fillColor: Color(0xFF141518),
                              hintText: '宏名称（如：一键任务管理器）',
                              hintStyle: TextStyle(
                                color: Color(0xFF71717A),
                                fontSize: 12,
                              ),
                              contentPadding: EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 9,
                              ),
                            ),
                          ),
                        ),
                        const SizedBox(width: 8),
                        FilledButton(
                          key: const Key('macro_save_btn'),
                          style: FilledButton.styleFrom(
                            backgroundColor: const Color(0xFFEA580C),
                            foregroundColor: Colors.white,
                          ),
                          onPressed: _recordedSteps.isEmpty
                              ? null
                              : _saveRecordedMacro,
                          child: const Text('保存宏'),
                        ),
                      ],
                    ),
                    const SizedBox(height: 14),
                    const Text(
                      '已保存的快捷键宏',
                      style: TextStyle(
                        color: Color(0xFFD4D4D8),
                        fontSize: 12.5,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    const SizedBox(height: 8),
                    if (widget.macros.isEmpty)
                      Container(
                        padding: const EdgeInsets.symmetric(vertical: 16),
                        alignment: Alignment.center,
                        decoration: BoxDecoration(
                          color: const Color(0xFF141518),
                          borderRadius: BorderRadius.circular(10),
                          border: Border.all(color: const Color(0xFF2A2C32)),
                        ),
                        child: const Text(
                          '暂无已保存的快捷键宏',
                          style: TextStyle(
                            color: Color(0xFF71717A),
                            fontSize: 12,
                          ),
                        ),
                      )
                    else
                      ConstrainedBox(
                        constraints: const BoxConstraints(maxHeight: 200),
                        child: ListView.separated(
                          shrinkWrap: true,
                          itemCount: widget.macros.length,
                          separatorBuilder: (_, _) => const SizedBox(height: 6),
                          itemBuilder: (context, index) {
                            final macro = widget.macros[index];
                            return Container(
                              key: Key('macro_item_${macro.id}'),
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 8,
                              ),
                              decoration: BoxDecoration(
                                color: const Color(0xFF1B1C20),
                                borderRadius: BorderRadius.circular(10),
                                border: Border.all(
                                  color: const Color(0xFF2A2C32),
                                ),
                              ),
                              child: Row(
                                children: [
                                  Expanded(
                                    child: Column(
                                      crossAxisAlignment:
                                          CrossAxisAlignment.start,
                                      children: [
                                        Text(
                                          macro.name,
                                          maxLines: 1,
                                          overflow: TextOverflow.ellipsis,
                                          style: const TextStyle(
                                            color: Colors.white,
                                            fontSize: 13,
                                            fontWeight: FontWeight.w700,
                                          ),
                                        ),
                                        Text(
                                          '${macro.steps.length} 步序列',
                                          style: const TextStyle(
                                            color: Color(0xFFA1A1AA),
                                            fontSize: 11,
                                          ),
                                        ),
                                      ],
                                    ),
                                  ),
                                  FilledButton.icon(
                                    key: Key('macro_replay_${macro.id}'),
                                    style: FilledButton.styleFrom(
                                      backgroundColor: const Color(0xFFEA580C),
                                      foregroundColor: Colors.white,
                                      padding: const EdgeInsets.symmetric(
                                        horizontal: 10,
                                        vertical: 6,
                                      ),
                                      minimumSize: Size.zero,
                                    ),
                                    onPressed: canReplay
                                        ? () => widget.onReplayMacro(macro.id)
                                        : null,
                                    icon: const Icon(
                                      Icons.play_arrow_rounded,
                                      size: 15,
                                    ),
                                    label: const Text(
                                      '执行',
                                      style: TextStyle(fontSize: 11.5),
                                    ),
                                  ),
                                  const SizedBox(width: 4),
                                  IconButton(
                                    key: Key('macro_delete_${macro.id}'),
                                    tooltip: '删除宏',
                                    padding: EdgeInsets.zero,
                                    constraints: const BoxConstraints.tightFor(
                                      width: 28,
                                      height: 28,
                                    ),
                                    onPressed: () =>
                                        widget.onDeleteMacro(macro.id),
                                    icon: const Icon(
                                      Icons.delete_outline_rounded,
                                      size: 16,
                                      color: Color(0xFFF87171),
                                    ),
                                  ),
                                ],
                              ),
                            );
                          },
                        ),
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
}
