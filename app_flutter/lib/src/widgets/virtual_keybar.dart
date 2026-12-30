import 'package:material_ui/material_ui.dart';

import '../input/scancode_map.dart';
import '../theme/yq_theme.dart';

enum YqModifierState { idle, latched, locked }

enum YqVirtualModifier {
  ctrl('ctrl', 'Ctrl', 0x000700E0),
  alt('alt', 'Alt', 0x000700E2),
  shift('shift', 'Shift', 0x000700E1),
  meta('meta', 'Win', 0x000700E3);

  const YqVirtualModifier(this.id, this.defaultLabel, this.usbHidUsage);
  final String id;
  final String defaultLabel;
  final int usbHidUsage;

  YqScancode get scancode => YqScancodeMap.fromUsbHidUsage(usbHidUsage)!;
}

/// Controller allowing `StreamScreen` to auto-release one-shot latched
/// modifiers after a physical key press or force-release all modifiers on
/// disconnect/lifecycle changes.
class YqVirtualKeybarController {
  VoidCallback? _consumeLatched;
  VoidCallback? _releaseAll;

  void consumeLatchedModifiers() => _consumeLatched?.call();

  void releaseAllModifiers() => _releaseAll?.call();

  void _attach({
    required VoidCallback consumeLatched,
    required VoidCallback releaseAll,
  }) {
    _consumeLatched = consumeLatched;
    _releaseAll = releaseAll;
  }

  void _detach() {
    _consumeLatched = null;
    _releaseAll = null;
  }
}

/// Collapsible floating bottom virtual keybar with single-tap one-shot latched
/// and double-tap persistent locked modifiers (`Ctrl/Alt/Shift/Win(Cmd)`),
/// function/navigation keys, expandable `F1-F12` row, and Mac key swap toggle.
class YqVirtualKeybar extends StatefulWidget {
  const YqVirtualKeybar({
    super.key,
    required this.macKeySwap,
    required this.enabled,
    required this.onKey,
    required this.onToggleMacKeySwap,
    required this.onClose,
    this.onToggleSoftKeyboard,
    this.softKeyboardOpen = false,
    this.controller,
  });

  final bool macKeySwap;
  final bool enabled;
  final void Function(int scancode, bool extended, bool down) onKey;
  final ValueChanged<bool> onToggleMacKeySwap;
  final VoidCallback onClose;
  final VoidCallback? onToggleSoftKeyboard;
  final bool softKeyboardOpen;
  final YqVirtualKeybarController? controller;

  @override
  State<YqVirtualKeybar> createState() => _YqVirtualKeybarState();
}

class _YqVirtualKeybarState extends State<YqVirtualKeybar> {
  final Map<YqVirtualModifier, YqModifierState> _modStates = {
    for (final m in YqVirtualModifier.values) m: YqModifierState.idle,
  };
  final Map<YqVirtualModifier, DateTime> _lastModTap = {};
  bool _showFnRow = false;

  static const _navKeys = [
    ('esc', 'Esc', 0x00070029),
    ('tab', 'Tab', 0x0007002B),
    ('del', 'Del', 0x0007004C),
    ('up', '↑', 0x00070052),
    ('down', '↓', 0x00070051),
    ('left', '←', 0x00070050),
    ('right', '→', 0x0007004F),
  ];

  static const _fnKeys = [
    ('f1', 'F1', 0x0007003A),
    ('f2', 'F2', 0x0007003B),
    ('f3', 'F3', 0x0007003C),
    ('f4', 'F4', 0x0007003D),
    ('f5', 'F5', 0x0007003E),
    ('f6', 'F6', 0x0007003F),
    ('f7', 'F7', 0x00070040),
    ('f8', 'F8', 0x00070041),
    ('f9', 'F9', 0x00070042),
    ('f10', 'F10', 0x00070043),
    ('f11', 'F11', 0x00070044),
    ('f12', 'F12', 0x00070045),
  ];

  @override
  void initState() {
    super.initState();
    widget.controller?._attach(
      consumeLatched: _consumeLatchedModifiers,
      releaseAll: _releaseAllHeldModifiers,
    );
  }

  @override
  void didUpdateWidget(covariant YqVirtualKeybar oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.controller != widget.controller) {
      oldWidget.controller?._detach();
      widget.controller?._attach(
        consumeLatched: _consumeLatchedModifiers,
        releaseAll: _releaseAllHeldModifiers,
      );
    }
    if (oldWidget.enabled && !widget.enabled) {
      _releaseAllHeldModifiers();
    }
    if (oldWidget.macKeySwap != widget.macKeySwap) {
      _releaseAllHeldModifiers();
    }
  }

  @override
  void dispose() {
    widget.controller?._detach();
    _releaseAllHeldModifiers(notifyUi: false);
    super.dispose();
  }

  void _releaseAllHeldModifiers({bool notifyUi = true}) {
    var changed = false;
    for (final mod in YqVirtualModifier.values) {
      if (_modStates[mod] != YqModifierState.idle) {
        final sc = mod.scancode;
        widget.onKey(sc.code, sc.extended, false);
        _modStates[mod] = YqModifierState.idle;
        changed = true;
      }
    }
    if (changed && notifyUi && mounted) {
      setState(() {});
    }
  }

  void _consumeLatchedModifiers() {
    var changed = false;
    for (final mod in YqVirtualModifier.values) {
      if (_modStates[mod] == YqModifierState.latched) {
        final sc = mod.scancode;
        widget.onKey(sc.code, sc.extended, false);
        _modStates[mod] = YqModifierState.idle;
        changed = true;
      }
    }
    if (changed && mounted) {
      setState(() {});
    }
  }

  void _tapModifier(YqVirtualModifier mod) {
    if (!widget.enabled) return;
    final now = DateTime.now();
    final current = _modStates[mod] ?? YqModifierState.idle;
    final prevTap = _lastModTap[mod];
    final isDoubleTap =
        prevTap != null && now.difference(prevTap).inMilliseconds <= 380;
    _lastModTap[mod] = now;

    final sc = mod.scancode;
    setState(() {
      switch (current) {
        case YqModifierState.idle:
          _modStates[mod] = YqModifierState.latched;
          widget.onKey(sc.code, sc.extended, true);
        case YqModifierState.latched:
          if (isDoubleTap) {
            // Double tap promotes one-shot latch to persistent lock (stays held).
            _modStates[mod] = YqModifierState.locked;
          } else {
            _modStates[mod] = YqModifierState.idle;
            widget.onKey(sc.code, sc.extended, false);
          }
        case YqModifierState.locked:
          _modStates[mod] = YqModifierState.idle;
          widget.onKey(sc.code, sc.extended, false);
      }
    });
  }

  void _tapKey(int usbHidUsage) {
    if (!widget.enabled) return;
    final sc = YqScancodeMap.fromUsbHidUsage(usbHidUsage);
    if (sc == null) return;
    widget.onKey(sc.code, sc.extended, true);
    widget.onKey(sc.code, sc.extended, false);
    _consumeLatchedModifiers();
  }

  void _tapQuickCtrlCombo(int usbHidUsage) {
    if (!widget.enabled) return;
    final ctrlSc = YqVirtualModifier.ctrl.scancode;
    final keySc = YqScancodeMap.fromUsbHidUsage(usbHidUsage);
    if (keySc == null) return;

    final ctrlAlreadyHeld =
        _modStates[YqVirtualModifier.ctrl] != YqModifierState.idle;
    if (!ctrlAlreadyHeld) {
      widget.onKey(ctrlSc.code, ctrlSc.extended, true);
    }
    widget.onKey(keySc.code, keySc.extended, true);
    widget.onKey(keySc.code, keySc.extended, false);
    if (!ctrlAlreadyHeld) {
      widget.onKey(ctrlSc.code, ctrlSc.extended, false);
    }
    _consumeLatchedModifiers();
  }

  String _labelForModifier(YqVirtualModifier mod) {
    if (mod == YqVirtualModifier.meta) {
      return widget.macKeySwap ? 'Cmd' : 'Win';
    }
    return mod.defaultLabel;
  }

  @override
  Widget build(BuildContext context) {
    return SafeArea(
      top: false,
      child: Align(
        alignment: Alignment.bottomCenter,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(8, 0, 8, 8),
          child: Material(
            key: const Key('virtual_keybar'),
            color: const Color(0xF21B2027),
            borderRadius: BorderRadius.circular(14),
            elevation: 14,
            child: Container(
              constraints: const BoxConstraints(maxWidth: 820),
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(14),
                border: Border.all(color: YqPalette.dark.border, width: 1.2),
              ),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  // Row 1: Sticky modifiers + quick Copy/Paste + Mac swap + Fn + Close.
                  SingleChildScrollView(
                    scrollDirection: Axis.horizontal,
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        for (final mod in YqVirtualModifier.values) ...[
                          _ModifierKeyChip(
                            key: Key('keybar_mod_${mod.id}'),
                            label: _labelForModifier(mod),
                            state: _modStates[mod] ?? YqModifierState.idle,
                            enabled: widget.enabled,
                            onTap: () => _tapModifier(mod),
                          ),
                          const SizedBox(width: 6),
                        ],
                        const SizedBox(
                          height: 22,
                          child: VerticalDivider(
                            width: 8,
                            color: Color(0xFF303944),
                          ),
                        ),
                        const SizedBox(width: 4),
                        _ActionKeyChip(
                          key: const Key('keybar_combo_copy'),
                          label: widget.macKeySwap ? 'Cmd+C' : 'Ctrl+C',
                          enabled: widget.enabled,
                          onTap: () => _tapQuickCtrlCombo(0x00070006),
                        ),
                        const SizedBox(width: 6),
                        _ActionKeyChip(
                          key: const Key('keybar_combo_paste'),
                          label: widget.macKeySwap ? 'Cmd+V' : 'Ctrl+V',
                          enabled: widget.enabled,
                          onTap: () => _tapQuickCtrlCombo(0x00070019),
                        ),
                        const SizedBox(width: 6),
                        _TogglePillChip(
                          key: const Key('keybar_fn_toggle'),
                          label: 'F1-F12',
                          active: _showFnRow,
                          onTap: () => setState(() => _showFnRow = !_showFnRow),
                        ),
                        const SizedBox(width: 6),
                        _TogglePillChip(
                          key: const Key('keybar_mac_swap_toggle'),
                          label: 'Mac 键位',
                          active: widget.macKeySwap,
                          accent: YqTheme.primary,
                          tooltip: '互换 Ctrl 与 Win/Cmd 键位映射',
                          onTap: () {
                            // Release any held modifiers BEFORE flipping swap so
                            // paired KeyUp matches the exact scancode sent on KeyDown.
                            _releaseAllHeldModifiers();
                            widget.onToggleMacKeySwap(!widget.macKeySwap);
                          },
                        ),
                        const SizedBox(width: 6),
                        Tooltip(
                          message: '收起虚拟按键条并释放锁定修饰键',
                          child: InkWell(
                            key: const Key('keybar_close_btn'),
                            borderRadius: BorderRadius.circular(8),
                            onTap: () {
                              _releaseAllHeldModifiers();
                              widget.onClose();
                            },
                            child: Container(
                              padding: const EdgeInsets.all(6),
                              decoration: BoxDecoration(
                                color: YqPalette.dark.cardBg,
                                borderRadius: BorderRadius.circular(8),
                                border: Border.all(
                                  color: YqPalette.dark.border,
                                ),
                              ),
                              child: const Icon(
                                Icons.keyboard_hide_rounded,
                                size: 15,
                                color: Color(0xFFCDD6E2),
                              ),
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                  const SizedBox(height: 6),
                  // Row 2: Function & navigation keys.
                  SingleChildScrollView(
                    scrollDirection: Axis.horizontal,
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        if (widget.enabled &&
                            widget.onToggleSoftKeyboard != null) ...[
                          Semantics(
                            label: '虚拟键盘',
                            toggled: widget.softKeyboardOpen,
                            child: _TogglePillChip(
                              key: const Key('keybar_ime_btn'),
                              label: widget.softKeyboardOpen ? '收起键盘' : '虚拟键盘',
                              active: widget.softKeyboardOpen,
                              onTap: widget.onToggleSoftKeyboard!,
                            ),
                          ),
                          const SizedBox(width: 6),
                        ],
                        for (final entry in _navKeys) ...[
                          _ActionKeyChip(
                            key: Key('keybar_key_${entry.$1}'),
                            label: entry.$2,
                            enabled: widget.enabled,
                            onTap: () => _tapKey(entry.$3),
                          ),
                          const SizedBox(width: 6),
                        ],
                      ],
                    ),
                  ),
                  if (_showFnRow) ...[
                    const SizedBox(height: 6),
                    SingleChildScrollView(
                      key: const Key('keybar_fn_row'),
                      scrollDirection: Axis.horizontal,
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          for (final entry in _fnKeys) ...[
                            _ActionKeyChip(
                              key: Key('keybar_key_${entry.$1}'),
                              label: entry.$2,
                              enabled: widget.enabled,
                              onTap: () => _tapKey(entry.$3),
                            ),
                            const SizedBox(width: 5),
                          ],
                        ],
                      ),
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
}

class _ModifierKeyChip extends StatelessWidget {
  const _ModifierKeyChip({
    super.key,
    required this.label,
    required this.state,
    required this.enabled,
    required this.onTap,
  });

  final String label;
  final YqModifierState state;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final Color bg;
    final Color border;
    final Color fg;
    final String suffix;
    switch (state) {
      case YqModifierState.idle:
        bg = YqPalette.dark.cardBg;
        border = YqPalette.dark.border;
        fg = YqPalette.dark.textPrimary;
        suffix = '';
      case YqModifierState.latched:
        bg = YqTheme.actionFill;
        border = YqPalette.dark.navActiveFg;
        fg = Colors.white;
        suffix = '·单次';
      case YqModifierState.locked:
        bg = const Color(0xFF805F37);
        border = YqPalette.dark.warnFg;
        fg = Colors.white;
        suffix = '·锁定';
    }

    return Tooltip(
      message: '单击单次锁定，双击常驻锁定，再次点击释放',
      child: Material(
        color: enabled ? bg : YqPalette.dark.cardSubtleBg,
        borderRadius: BorderRadius.circular(8),
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: enabled ? onTap : null,
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(8),
              border: Border.all(
                color: enabled ? border : YqPalette.dark.cardHoverBg,
                width: state == YqModifierState.idle ? 1.0 : 1.4,
              ),
            ),
            child: Text(
              '$label$suffix',
              style: TextStyle(
                color: enabled ? fg : const Color(0xFF737E8F),
                fontSize: 12,
                fontWeight: FontWeight.w700,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _ActionKeyChip extends StatelessWidget {
  const _ActionKeyChip({
    super.key,
    required this.label,
    required this.enabled,
    required this.onTap,
  });

  final String label;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return Material(
      color: enabled ? YqPalette.dark.cardBg : YqPalette.dark.cardSubtleBg,
      borderRadius: BorderRadius.circular(8),
      child: InkWell(
        borderRadius: BorderRadius.circular(8),
        onTap: enabled ? onTap : null,
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(8),
            border: Border.all(color: YqPalette.dark.border),
          ),
          child: Text(
            label,
            style: TextStyle(
              color: enabled
                  ? YqPalette.dark.textPrimary
                  : const Color(0xFF737E8F),
              fontSize: 12,
              fontWeight: FontWeight.w600,
            ),
          ),
        ),
      ),
    );
  }
}

class _TogglePillChip extends StatelessWidget {
  const _TogglePillChip({
    super.key,
    required this.label,
    required this.active,
    required this.onTap,
    this.accent = YqTheme.primary,
    this.tooltip,
  });

  final String label;
  final bool active;
  final VoidCallback onTap;
  final Color accent;
  final String? tooltip;

  @override
  Widget build(BuildContext context) {
    final child = Material(
      color: active ? accent.withAlpha(64) : YqPalette.dark.cardBg,
      borderRadius: BorderRadius.circular(8),
      child: InkWell(
        borderRadius: BorderRadius.circular(8),
        onTap: onTap,
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 6),
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(8),
            border: Border.all(
              color: active ? accent : YqPalette.dark.border,
              width: active ? 1.3 : 1.0,
            ),
          ),
          child: Text(
            label,
            style: TextStyle(
              color: active ? Colors.white : const Color(0xFFCDD6E2),
              fontSize: 11.5,
              fontWeight: FontWeight.w700,
            ),
          ),
        ),
      ),
    );
    if (tooltip != null) {
      return Tooltip(message: tooltip!, child: child);
    }
    return child;
  }
}
