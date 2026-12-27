import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';

/// UU-style Cloud Keymap Overlay supporting built-in presets (`FPS 射击`,
/// `MOBA 轮盘`, `办公效率`) and custom presets, with Play Mode & Edit Mode.
///
/// Safety invariant (`[input/key-remap-stuck-modifier]`):
/// Releases all held virtual keys and triggers [onReleaseAllInput] BEFORE
/// switching Play/Edit mode, changing presets, closing, or disconnecting.
class YqKeymapOverlay extends StatefulWidget {
  const YqKeymapOverlay({
    super.key,
    required this.session,
    required this.presets,
    required this.activePresetId,
    required this.onSelectPreset,
    required this.onSavePreset,
    required this.onDeletePreset,
    required this.onKey,
    required this.onMouseButton,
    required this.onReleaseAllInput,
    required this.onTextInputFocusChanged,
    required this.onClose,
  });

  final YqSessionState session;
  final List<YqKeymapPreset> presets;
  final String activePresetId;
  final ValueChanged<String> onSelectPreset;
  final ValueChanged<YqKeymapPreset> onSavePreset;
  final ValueChanged<String> onDeletePreset;
  final void Function(int scancode, bool extended, bool down) onKey;
  final void Function(int button, bool down, double nx, double ny)
  onMouseButton;
  final VoidCallback onReleaseAllInput;
  final ValueChanged<bool> onTextInputFocusChanged;
  final VoidCallback onClose;

  @override
  State<YqKeymapOverlay> createState() => _YqKeymapOverlayState();
}

class _YqKeymapOverlayState extends State<YqKeymapOverlay> {
  static const List<({String label, int scancode, bool extended})> _quickKeys =
      [
        (label: 'Space', scancode: 0x39, extended: false),
        (label: 'Shift', scancode: 0x2A, extended: false),
        (label: 'Ctrl', scancode: 0x1D, extended: false),
        (label: 'E', scancode: 0x12, extended: false),
        (label: 'F', scancode: 0x21, extended: false),
        (label: 'Q', scancode: 0x10, extended: false),
        (label: 'R', scancode: 0x13, extended: false),
        (label: 'Tab', scancode: 0x0F, extended: false),
        (label: 'Esc', scancode: 0x01, extended: false),
      ];

  bool _editMode = false;
  YqKeymapPreset? _draftPreset;
  final Set<String> _heldIds = {};
  final Map<String, ({int scancode, bool extended})> _heldKeyScancodes = {};
  final Map<String, int> _heldMouseButtons = {};

  final TextEditingController _presetNameController = TextEditingController();
  final FocusNode _nameFocusNode = FocusNode(debugLabel: 'KeymapPresetName');

  List<YqKeymapPreset> get _effectivePresets => widget.presets.isNotEmpty
      ? widget.presets
      : YqKeymapPreset.builtinDefaults();

  YqKeymapPreset get _activePreset {
    if (_editMode && _draftPreset != null) {
      return _draftPreset!;
    }
    final list = _effectivePresets;
    return list.where((p) => p.id == widget.activePresetId).firstOrNull ??
        list.first;
  }

  @override
  void initState() {
    super.initState();
    _nameFocusNode.addListener(_handleNameFocus);
  }

  @override
  void didUpdateWidget(covariant YqKeymapOverlay oldWidget) {
    super.didUpdateWidget(oldWidget);
    if ((widget.session.readOnly && !oldWidget.session.readOnly) ||
        (widget.session.phase != YqSessionPhase.connected &&
            oldWidget.session.phase == YqSessionPhase.connected)) {
      _releaseAllHeld();
    }
  }

  @override
  void dispose() {
    _releaseAllHeld(notifyUi: false);
    _nameFocusNode.removeListener(_handleNameFocus);
    _nameFocusNode.dispose();
    _presetNameController.dispose();
    super.dispose();
  }

  void _handleNameFocus() {
    widget.onTextInputFocusChanged(_nameFocusNode.hasFocus || _editMode);
  }

  /// Releases every locally held virtual key/mouse button and invokes
  /// [widget.onReleaseAllInput] BEFORE mode transitions or closing.
  void _releaseAllHeld({bool notifyUi = true}) {
    for (final entry in _heldKeyScancodes.entries) {
      widget.onKey(entry.value.scancode, entry.value.extended, false);
    }
    for (final entry in _heldMouseButtons.entries) {
      widget.onMouseButton(entry.value, false, 0.5, 0.5);
    }
    _heldKeyScancodes.clear();
    _heldMouseButtons.clear();
    if (_heldIds.isNotEmpty) {
      _heldIds.clear();
      if (notifyUi && mounted) {
        setState(() {});
      }
    }
    widget.onReleaseAllInput();
  }

  void _toggleEditMode(bool nextEdit) {
    if (_editMode == nextEdit) return;
    _releaseAllHeld();
    if (nextEdit) {
      final base = _activePreset;
      _draftPreset = YqKeymapPreset(
        id: base.builtin
            ? 'custom-${DateTime.now().microsecondsSinceEpoch}'
            : base.id,
        name: base.builtin ? '${base.name} (自定义)' : base.name,
        category: '自定义',
        builtin: false,
        bindings: [...base.bindings],
      );
      _presetNameController.text = _draftPreset!.name;
      widget.onTextInputFocusChanged(true);
    } else {
      _nameFocusNode.unfocus();
      _draftPreset = null;
      widget.onTextInputFocusChanged(false);
    }
    setState(() => _editMode = nextEdit);
  }

  void _saveDraftPreset() {
    final draft = _draftPreset;
    if (draft == null) return;
    final name = _presetNameController.text.trim();
    final toSave = draft.copyWith(
      name: name.isNotEmpty ? name : '自定义方案',
      builtin: false,
    );
    _releaseAllHeld();
    _nameFocusNode.unfocus();
    widget.onSavePreset(toSave);
    widget.onTextInputFocusChanged(false);
    setState(() {
      _editMode = false;
      _draftPreset = null;
    });
  }

  void _addCustomBinding(({String label, int scancode, bool extended}) keyDef) {
    final draft = _draftPreset;
    if (draft == null) return;
    final nextIdx = draft.bindings.length;
    final binding = YqKeymapBinding(
      id: 'bind-${DateTime.now().microsecondsSinceEpoch}-$nextIdx',
      label: keyDef.label,
      kind: 'key',
      scancode: keyDef.scancode,
      extended: keyDef.extended,
      x: (0.25 + (nextIdx % 4) * 0.16).clamp(0.1, 0.9),
      y: (0.35 + (nextIdx ~/ 4) * 0.16).clamp(0.18, 0.85),
    );
    setState(() {
      _draftPreset = draft.copyWith(bindings: [...draft.bindings, binding]);
    });
  }

  void _removeBinding(String id) {
    final draft = _draftPreset;
    if (draft == null) return;
    setState(() {
      _draftPreset = draft.copyWith(
        bindings: draft.bindings.where((b) => b.id != id).toList(growable: false),
      );
    });
  }

  void _moveBinding(String id, Offset delta, Size area) {
    final draft = _draftPreset;
    if (draft == null || area.isEmpty) return;
    final dx = delta.dx / area.width;
    final dy = delta.dy / area.height;
    setState(() {
      _draftPreset = draft.copyWith(
        bindings: draft.bindings
            .map(
              (b) => b.id == id
                  ? b.copyWith(
                      x: (b.x + dx).clamp(0.08, 0.92),
                      y: (b.y + dy).clamp(0.18, 0.88),
                    )
                  : b,
            )
            .toList(growable: false),
      );
    });
  }

  void _setVirtualBindingState(YqKeymapBinding b, bool down) {
    if (_editMode ||
        widget.session.readOnly ||
        widget.session.phase != YqSessionPhase.connected) {
      return;
    }
    if (down) {
      if (_heldIds.contains(b.id)) return;
      setState(() => _heldIds.add(b.id));
      if (b.kind == 'mouse') {
        final btn = b.mouseButton > 0 ? b.mouseButton : 1;
        _heldMouseButtons[b.id] = btn;
        widget.onMouseButton(btn, true, 0.5, 0.5);
      } else if (b.scancode > 0) {
        _heldKeyScancodes[b.id] = (scancode: b.scancode, extended: b.extended);
        widget.onKey(b.scancode, b.extended, true);
      }
    } else {
      if (!_heldIds.contains(b.id)) return;
      setState(() => _heldIds.remove(b.id));
      if (b.kind == 'mouse') {
        final btn = _heldMouseButtons.remove(b.id) ?? 1;
        widget.onMouseButton(btn, false, 0.5, 0.5);
      } else if (b.scancode > 0) {
        final sc = _heldKeyScancodes.remove(b.id);
        if (sc != null) {
          widget.onKey(sc.scancode, sc.extended, false);
        }
      }
    }
  }

  void _setDpadKey(String subId, int scancode, bool down) {
    if (_editMode ||
        widget.session.readOnly ||
        widget.session.phase != YqSessionPhase.connected) {
      return;
    }
    if (down) {
      if (_heldIds.contains(subId)) return;
      setState(() => _heldIds.add(subId));
      _heldKeyScancodes[subId] = (scancode: scancode, extended: false);
      widget.onKey(scancode, false, true);
    } else {
      if (!_heldIds.contains(subId)) return;
      setState(() => _heldIds.remove(subId));
      final sc = _heldKeyScancodes.remove(subId);
      if (sc != null) {
        widget.onKey(sc.scancode, sc.extended, false);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final presets = _effectivePresets;
    final active = _activePreset;

    return SafeArea(
      child: LayoutBuilder(
        builder: (context, constraints) {
          final area = Size(constraints.maxWidth, constraints.maxHeight);
          return Stack(
            key: const Key('keymap_overlay'),
            fit: StackFit.expand,
            children: [
              // Virtual bindings layer
              for (final b in active.bindings)
                Positioned(
                  left: (b.x * area.width - b.size / 2).clamp(
                    8.0,
                    math.max(8.0, area.width - b.size - 8.0),
                  ),
                  top: (b.y * area.height - b.size / 2).clamp(
                    68.0,
                    math.max(68.0, area.height - b.size - 8.0),
                  ),
                  child: _buildBindingNode(b, area),
                ),

              // Top compact control bar (clears top-center floating capsule)
              Align(
                alignment: Alignment.topCenter,
                child: Padding(
                  padding: const EdgeInsets.fromLTRB(10, 56, 10, 0),
                  child: ConstrainedBox(
                    constraints: BoxConstraints(
                      maxWidth: math.min(680.0, area.width - 20),
                    ),
                    child: Material(
                      color: const Color(0xEE17181B),
                      borderRadius: BorderRadius.circular(14),
                      elevation: 12,
                      child: Container(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 8,
                        ),
                        decoration: BoxDecoration(
                          borderRadius: BorderRadius.circular(14),
                          border: Border.all(
                            color: _editMode
                                ? const Color(0xFFF59E0B)
                                : const Color(0xFF2A2C32),
                          ),
                        ),
                        child: Column(
                          mainAxisSize: MainAxisSize.min,
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            Wrap(
                              spacing: 8,
                              runSpacing: 6,
                              alignment: WrapAlignment.spaceBetween,
                              crossAxisAlignment: WrapCrossAlignment.center,
                              children: [
                                Row(
                                  mainAxisSize: MainAxisSize.min,
                                  children: [
                                    const Icon(
                                      Icons.gamepad_outlined,
                                      size: 16,
                                      color: Color(0xFFF97316),
                                    ),
                                    const SizedBox(width: 6),
                                    const Text(
                                      '云键位映射',
                                      style: TextStyle(
                                        color: Colors.white,
                                        fontSize: 12.5,
                                        fontWeight: FontWeight.w700,
                                      ),
                                    ),
                                    const SizedBox(width: 8),
                                    Container(
                                      padding: const EdgeInsets.symmetric(
                                        horizontal: 7,
                                        vertical: 2,
                                      ),
                                      decoration: BoxDecoration(
                                        color: _editMode
                                            ? const Color(0x33F59E0B)
                                            : const Color(0xFF2B190E),
                                        borderRadius: BorderRadius.circular(999),
                                      ),
                                      child: Text(
                                        _editMode ? '编辑模式' : '游玩模式',
                                        style: TextStyle(
                                          color: _editMode
                                              ? const Color(0xFFFBBF24)
                                              : const Color(0xFFFDBA74),
                                          fontSize: 10.5,
                                          fontWeight: FontWeight.w700,
                                        ),
                                      ),
                                    ),
                                  ],
                                ),
                                Wrap(
                                  spacing: 6,
                                  runSpacing: 4,
                                  crossAxisAlignment: WrapCrossAlignment.center,
                                  children: [
                                    if (!_editMode)
                                      OutlinedButton.icon(
                                        key: const Key('keymap_edit_mode_btn'),
                                        style: OutlinedButton.styleFrom(
                                          foregroundColor: Colors.white,
                                          side: const BorderSide(
                                            color: Color(0xFF3F424B),
                                          ),
                                          padding: const EdgeInsets.symmetric(
                                            horizontal: 10,
                                            vertical: 6,
                                          ),
                                          minimumSize: Size.zero,
                                        ),
                                        onPressed: () => _toggleEditMode(true),
                                        icon: const Icon(
                                          Icons.edit_rounded,
                                          size: 14,
                                        ),
                                        label: const Text(
                                          '编辑布局',
                                          style: TextStyle(fontSize: 11.5),
                                        ),
                                      )
                                    else ...[
                                      FilledButton.icon(
                                        key: const Key('keymap_save_btn'),
                                        style: FilledButton.styleFrom(
                                          backgroundColor: const Color(
                                            0xFF10B981,
                                          ),
                                          foregroundColor: Colors.white,
                                          padding: const EdgeInsets.symmetric(
                                            horizontal: 10,
                                            vertical: 6,
                                          ),
                                          minimumSize: Size.zero,
                                        ),
                                        onPressed: _saveDraftPreset,
                                        icon: const Icon(
                                          Icons.check_rounded,
                                          size: 14,
                                        ),
                                        label: const Text(
                                          '保存方案',
                                          style: TextStyle(fontSize: 11.5),
                                        ),
                                      ),
                                      OutlinedButton(
                                        key: const Key('keymap_cancel_edit_btn'),
                                        style: OutlinedButton.styleFrom(
                                          foregroundColor: Colors.white,
                                          side: const BorderSide(
                                            color: Color(0xFF3F424B),
                                          ),
                                          padding: const EdgeInsets.symmetric(
                                            horizontal: 10,
                                            vertical: 6,
                                          ),
                                          minimumSize: Size.zero,
                                        ),
                                        onPressed: () => _toggleEditMode(false),
                                        child: const Text(
                                          '取消',
                                          style: TextStyle(fontSize: 11.5),
                                        ),
                                      ),
                                    ],
                                    IconButton(
                                      key: const Key('keymap_close_btn'),
                                      tooltip: '关闭云键位并释放按键',
                                      padding: EdgeInsets.zero,
                                      constraints: const BoxConstraints.tightFor(
                                        width: 28,
                                        height: 28,
                                      ),
                                      onPressed: () {
                                        _releaseAllHeld();
                                        widget.onTextInputFocusChanged(false);
                                        widget.onClose();
                                      },
                                      icon: const Icon(
                                        Icons.close_rounded,
                                        size: 16,
                                        color: Color(0xFFA1A1AA),
                                      ),
                                    ),
                                  ],
                                ),
                              ],
                            ),
                            const SizedBox(height: 8),
                            if (!_editMode)
                              SingleChildScrollView(
                                scrollDirection: Axis.horizontal,
                                child: Row(
                                  children: [
                                    for (final preset in presets) ...[
                                      Padding(
                                        padding: const EdgeInsets.only(
                                          right: 6,
                                        ),
                                        child: ChoiceChip(
                                          key: Key(
                                            'keymap_preset_${preset.id}',
                                          ),
                                          label: Text(
                                            preset.name,
                                            style: TextStyle(
                                              color: active.id == preset.id
                                                  ? Colors.white
                                                  : const Color(0xFFD4D4D8),
                                              fontSize: 11.5,
                                              fontWeight: FontWeight.w600,
                                            ),
                                          ),
                                          selected: active.id == preset.id,
                                          selectedColor: const Color(
                                            0xFFEA580C,
                                          ),
                                          backgroundColor: const Color(
                                            0xFF1B1C20,
                                          ),
                                          side: BorderSide(
                                            color: active.id == preset.id
                                                ? const Color(0xFFFDBA74)
                                                : const Color(0xFF2A2C32),
                                          ),
                                          onSelected: (_) {
                                            _releaseAllHeld();
                                            widget.onSelectPreset(preset.id);
                                          },
                                        ),
                                      ),
                                    ],
                                    if (!active.builtin)
                                      IconButton(
                                        key: const Key('keymap_delete_btn'),
                                        tooltip: '删除当前自定义方案',
                                        onPressed: () {
                                          _releaseAllHeld();
                                          widget.onDeletePreset(active.id);
                                        },
                                        icon: const Icon(
                                          Icons.delete_outline_rounded,
                                          size: 17,
                                          color: Color(0xFFF87171),
                                        ),
                                      ),
                                  ],
                                ),
                              )
                            else
                              Column(
                                crossAxisAlignment: CrossAxisAlignment.stretch,
                                children: [
                                  Row(
                                    children: [
                                      Expanded(
                                        child: TextField(
                                          key: const Key(
                                            'keymap_preset_name_field',
                                          ),
                                          controller: _presetNameController,
                                          focusNode: _nameFocusNode,
                                          style: const TextStyle(
                                            color: Colors.white,
                                            fontSize: 12.5,
                                          ),
                                          decoration: const InputDecoration(
                                            isDense: true,
                                            filled: true,
                                            fillColor: Color(0xFF141518),
                                            hintText: '输入方案名称',
                                            hintStyle: TextStyle(
                                              color: Color(0xFF71717A),
                                              fontSize: 12,
                                            ),
                                            contentPadding:
                                                EdgeInsets.symmetric(
                                                  horizontal: 10,
                                                  vertical: 8,
                                                ),
                                          ),
                                        ),
                                      ),
                                    ],
                                  ),
                                  const SizedBox(height: 6),
                                  SingleChildScrollView(
                                    scrollDirection: Axis.horizontal,
                                    child: Row(
                                      children: [
                                        const Text(
                                          '添加按键：',
                                          style: TextStyle(
                                            color: Color(0xFFA1A1AA),
                                            fontSize: 11,
                                          ),
                                        ),
                                        for (final qk in _quickKeys)
                                          Padding(
                                            padding: const EdgeInsets.only(
                                              right: 5,
                                            ),
                                            child: ActionChip(
                                              key: Key(
                                                'keymap_add_${qk.label}',
                                              ),
                                              backgroundColor: const Color(
                                                0xFF1B1C20,
                                              ),
                                              side: const BorderSide(
                                                color: Color(0xFF2A2C32),
                                              ),
                                              labelStyle: const TextStyle(
                                                color: Colors.white,
                                                fontSize: 11,
                                              ),
                                              label: Text('+ ${qk.label}'),
                                              onPressed: () =>
                                                  _addCustomBinding(qk),
                                            ),
                                          ),
                                      ],
                                    ),
                                  ),
                                ],
                              ),
                          ],
                        ),
                      ),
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

  Widget _buildBindingNode(YqKeymapBinding b, Size area) {
    if (b.kind == 'dpad') {
      final widgetBody = _WasdWheelPad(
        size: b.size,
        heldIds: _heldIds,
        prefixId: b.id,
        editMode: _editMode,
        onKeyChanged: _setDpadKey,
      );
      if (!_editMode) return widgetBody;
      return GestureDetector(
        onPanUpdate: (d) => _moveBinding(b.id, d.delta, area),
        child: widgetBody,
      );
    }

    final isHeld = _heldIds.contains(b.id);
    final chip = GestureDetector(
      key: Key('keymap_key_${b.id}'),
      onPanUpdate: _editMode ? (d) => _moveBinding(b.id, d.delta, area) : null,
      onTapDown: _editMode ? null : (_) => _setVirtualBindingState(b, true),
      onTapUp: _editMode ? null : (_) => _setVirtualBindingState(b, false),
      onTapCancel: _editMode ? null : () => _setVirtualBindingState(b, false),
      child: Stack(
        clipBehavior: Clip.none,
        children: [
          Container(
            width: b.size,
            height: b.size,
            alignment: Alignment.center,
            padding: const EdgeInsets.all(4),
            decoration: BoxDecoration(
              shape: BoxShape.circle,
              color: isHeld
                  ? const Color(0xCCEA580C)
                  : const Color(0xCC17181B),
              border: Border.all(
                color: _editMode
                    ? const Color(0xFFF59E0B)
                    : (isHeld
                          ? const Color(0xFFFDBA74)
                          : const Color(0x99F97316)),
                width: isHeld ? 2.0 : 1.3,
              ),
            ),
            child: Text(
              b.label,
              textAlign: TextAlign.center,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(
                color: Colors.white,
                fontSize: 10.5,
                fontWeight: FontWeight.w700,
              ),
            ),
          ),
          if (_editMode)
            Positioned(
              right: -4,
              top: -4,
              child: GestureDetector(
                onTap: () => _removeBinding(b.id),
                child: Container(
                  width: 18,
                  height: 18,
                  decoration: const BoxDecoration(
                    shape: BoxShape.circle,
                    color: Color(0xFFDC2626),
                  ),
                  child: const Icon(
                    Icons.close_rounded,
                    size: 12,
                    color: Colors.white,
                  ),
                ),
              ),
            ),
        ],
      ),
    );
    return chip;
  }
}

class _WasdWheelPad extends StatelessWidget {
  const _WasdWheelPad({
    required this.size,
    required this.heldIds,
    required this.prefixId,
    required this.editMode,
    required this.onKeyChanged,
  });

  final double size;
  final Set<String> heldIds;
  final String prefixId;
  final bool editMode;
  final void Function(String subId, int scancode, bool down) onKeyChanged;

  @override
  Widget build(BuildContext context) {
    Widget dirKey(String suffix, String label, int scancode) {
      final subId = '$prefixId-$suffix';
      final active = heldIds.contains(subId);
      return GestureDetector(
        key: Key('keymap_wasd_$suffix'),
        onTapDown: editMode ? null : (_) => onKeyChanged(subId, scancode, true),
        onTapUp: editMode ? null : (_) => onKeyChanged(subId, scancode, false),
        onTapCancel: editMode
            ? null
            : () => onKeyChanged(subId, scancode, false),
        child: Container(
          width: 28,
          height: 28,
          alignment: Alignment.center,
          decoration: BoxDecoration(
            shape: BoxShape.circle,
            color: active ? const Color(0xFFEA580C) : const Color(0xCC1B1C20),
            border: Border.all(
              color: editMode
                  ? const Color(0xFFF59E0B)
                  : (active
                        ? const Color(0xFFFDBA74)
                        : const Color(0xFF3F424B)),
            ),
          ),
          child: Text(
            label,
            style: const TextStyle(
              color: Colors.white,
              fontSize: 11,
              fontWeight: FontWeight.w800,
            ),
          ),
        ),
      );
    }

    return Container(
      width: size,
      height: size,
      decoration: BoxDecoration(
        shape: BoxShape.circle,
        color: const Color(0x99141518),
        border: Border.all(
          color: editMode ? const Color(0xFFF59E0B) : const Color(0x66F97316),
          width: 1.4,
        ),
      ),
      child: Column(
        mainAxisAlignment: MainAxisAlignment.center,
        children: [
          dirKey('w', 'W', 0x11),
          const SizedBox(height: 3),
          Row(
            mainAxisAlignment: MainAxisAlignment.center,
            children: [
              dirKey('a', 'A', 0x1E),
              const SizedBox(width: 22),
              dirKey('d', 'D', 0x20),
            ],
          ),
          const SizedBox(height: 3),
          dirKey('s', 'S', 0x1F),
        ],
      ),
    );
  }
}
