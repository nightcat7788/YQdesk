import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';

/// Interactive UU-style virtual Xbox / XInput controller overlay with backend
/// status badge (`ViGEmBus` / `虚拟兼容模式`), dual analog sticks, D-Pad,
/// ABXY face buttons, shoulders, triggers, and Start/Back.
class YqGamepadOverlay extends StatefulWidget {
  const YqGamepadOverlay({
    super.key,
    required this.session,
    required this.onToggleEnabled,
    required this.onSendGamepad,
    required this.onClose,
  });

  final YqSessionState session;
  final ValueChanged<bool> onToggleEnabled;
  final void Function({
    int padIndex,
    int buttons,
    int leftTrigger,
    int rightTrigger,
    int thumbLx,
    int thumbLy,
    int thumbRx,
    int thumbRy,
  })
  onSendGamepad;
  final VoidCallback onClose;

  @override
  State<YqGamepadOverlay> createState() => _YqGamepadOverlayState();
}

class _YqGamepadOverlayState extends State<YqGamepadOverlay> {
  int _buttons = 0;
  int _lt = 0;
  int _rt = 0;
  Offset _leftStick = Offset.zero;
  Offset _rightStick = Offset.zero;

  bool get _canControl =>
      !widget.session.readOnly &&
      widget.session.phase == YqSessionPhase.connected &&
      widget.session.gamepadEnabled;

  @override
  void didUpdateWidget(covariant YqGamepadOverlay oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.session.gamepadEnabled && !widget.session.gamepadEnabled) {
      _resetNeutral(sendPacket: true);
    }
  }

  @override
  void dispose() {
    if (_buttons != 0 ||
        _lt != 0 ||
        _rt != 0 ||
        _leftStick != Offset.zero ||
        _rightStick != Offset.zero) {
      widget.onSendGamepad();
    }
    super.dispose();
  }

  void _emitCurrent() {
    if (!_canControl) return;
    widget.onSendGamepad(
      padIndex: 0,
      buttons: _buttons,
      leftTrigger: _lt,
      rightTrigger: _rt,
      thumbLx: (_leftStick.dx * 32767).round().clamp(-32768, 32767),
      thumbLy: (-_leftStick.dy * 32767).round().clamp(-32768, 32767),
      thumbRx: (_rightStick.dx * 32767).round().clamp(-32768, 32767),
      thumbRy: (-_rightStick.dy * 32767).round().clamp(-32768, 32767),
    );
  }

  void _resetNeutral({bool sendPacket = true}) {
    _buttons = 0;
    _lt = 0;
    _rt = 0;
    _leftStick = Offset.zero;
    _rightStick = Offset.zero;
    if (sendPacket) {
      widget.onSendGamepad();
    }
    if (mounted) setState(() {});
  }

  void _setButton(int mask, bool down) {
    if (!_canControl) return;
    setState(() {
      if (down) {
        _buttons |= mask;
      } else {
        _buttons &= ~mask;
      }
    });
    _emitCurrent();
  }

  void _setTrigger({required bool left, required bool down}) {
    if (!_canControl) return;
    setState(() {
      if (left) {
        _lt = down ? 255 : 0;
      } else {
        _rt = down ? 255 : 0;
      }
    });
    _emitCurrent();
  }

  String _backendLabel(YqSessionState session) {
    final backend = session.gamepadBackend.toLowerCase().trim();
    if (backend == 'vigem' || backend == 'vigembus') {
      return 'ViGEmBus';
    }
    return '虚拟兼容模式';
  }

  @override
  Widget build(BuildContext context) {
    final session = widget.session;
    final isVigem =
        session.gamepadBackend.toLowerCase().trim() == 'vigem' ||
        session.gamepadBackend.toLowerCase().trim() == 'vigembus';

    return SafeArea(
      top: false,
      child: Align(
        alignment: Alignment.bottomCenter,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(10, 0, 10, 10),
          child: LayoutBuilder(
            builder: (context, constraints) {
              final maxW = math.min(620.0, constraints.maxWidth);
              final compact = maxW < 420.0;
              return Material(
                key: const Key('gamepad_overlay'),
                color: const Color(0xEE17181B),
                borderRadius: BorderRadius.circular(18),
                elevation: 16,
                child: Container(
                  width: maxW,
                  padding: const EdgeInsets.all(12),
                  decoration: BoxDecoration(
                    borderRadius: BorderRadius.circular(18),
                    border: Border.all(
                      color: session.gamepadEnabled
                          ? const Color(0xFFEA580C)
                          : const Color(0xFF2A2C32),
                      width: 1.3,
                    ),
                  ),
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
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
                                Icons.sports_esports_rounded,
                                size: 17,
                                color: Color(0xFFF97316),
                              ),
                              const SizedBox(width: 6),
                              const Text(
                                'XInput 手柄',
                                style: TextStyle(
                                  color: Colors.white,
                                  fontSize: 13,
                                  fontWeight: FontWeight.w700,
                                ),
                              ),
                              const SizedBox(width: 8),
                              Container(
                                key: const Key('gamepad_backend_badge'),
                                padding: const EdgeInsets.symmetric(
                                  horizontal: 8,
                                  vertical: 2,
                                ),
                                decoration: BoxDecoration(
                                  color: isVigem
                                      ? const Color(0x2822C55E)
                                      : const Color(0x28F59E0B),
                                  borderRadius: BorderRadius.circular(999),
                                  border: Border.all(
                                    color: isVigem
                                        ? const Color(0xFF22C55E)
                                        : const Color(0xFFF59E0B),
                                  ),
                                ),
                                child: Text(
                                  _backendLabel(session),
                                  style: TextStyle(
                                    color: isVigem
                                        ? const Color(0xFF4ADE80)
                                        : const Color(0xFFFBBF24),
                                    fontSize: 10.5,
                                    fontWeight: FontWeight.w700,
                                  ),
                                ),
                              ),
                            ],
                          ),
                          Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              Text(
                                session.gamepadEnabled ? '已开启' : '未启用',
                                style: TextStyle(
                                  color: session.gamepadEnabled
                                      ? const Color(0xFF4ADE80)
                                      : const Color(0xFFA1A1AA),
                                  fontSize: 11.5,
                                  fontWeight: FontWeight.w600,
                                ),
                              ),
                              const SizedBox(width: 4),
                              Switch(
                                key: const Key('gamepad_enable_switch'),
                                value: session.gamepadEnabled,
                                onChanged:
                                    session.readOnly || !session.gamepadSupported
                                    ? null
                                    : widget.onToggleEnabled,
                              ),
                              IconButton(
                                key: const Key('gamepad_close_btn'),
                                tooltip: '收起手柄浮层',
                                padding: EdgeInsets.zero,
                                constraints: const BoxConstraints.tightFor(
                                  width: 28,
                                  height: 28,
                                ),
                                onPressed: () {
                                  _resetNeutral(sendPacket: true);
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
                      const SizedBox(height: 10),
                      // Shoulders + Triggers row
                      Wrap(
                        spacing: 6,
                        runSpacing: 6,
                        alignment: WrapAlignment.spaceBetween,
                        children: [
                          Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              _PadButton(
                                key: const Key('gamepad_btn_lt'),
                                label: 'LT',
                                active: _lt > 0,
                                enabled: _canControl,
                                onChanged: (d) =>
                                    _setTrigger(left: true, down: d),
                              ),
                              const SizedBox(width: 6),
                              _PadButton(
                                key: const Key('gamepad_btn_lb'),
                                label: 'LB',
                                active:
                                    (_buttons & YqXInputButtons.leftShoulder) !=
                                    0,
                                enabled: _canControl,
                                onChanged: (d) => _setButton(
                                  YqXInputButtons.leftShoulder,
                                  d,
                                ),
                              ),
                            ],
                          ),
                          Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              _PadButton(
                                key: const Key('gamepad_btn_back'),
                                label: 'Back',
                                active:
                                    (_buttons & YqXInputButtons.back) != 0,
                                enabled: _canControl,
                                onChanged: (d) =>
                                    _setButton(YqXInputButtons.back, d),
                              ),
                              const SizedBox(width: 6),
                              _PadButton(
                                key: const Key('gamepad_btn_start'),
                                label: 'Start',
                                active:
                                    (_buttons & YqXInputButtons.start) != 0,
                                enabled: _canControl,
                                onChanged: (d) =>
                                    _setButton(YqXInputButtons.start, d),
                              ),
                            ],
                          ),
                          Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              _PadButton(
                                key: const Key('gamepad_btn_rb'),
                                label: 'RB',
                                active:
                                    (_buttons &
                                        YqXInputButtons.rightShoulder) !=
                                    0,
                                enabled: _canControl,
                                onChanged: (d) => _setButton(
                                  YqXInputButtons.rightShoulder,
                                  d,
                                ),
                              ),
                              const SizedBox(width: 6),
                              _PadButton(
                                key: const Key('gamepad_btn_rt'),
                                label: 'RT',
                                active: _rt > 0,
                                enabled: _canControl,
                                onChanged: (d) =>
                                    _setTrigger(left: false, down: d),
                              ),
                            ],
                          ),
                        ],
                      ),
                      const SizedBox(height: 10),
                      // Main sticks + D-Pad + ABXY layout
                      Wrap(
                        spacing: compact ? 8 : 16,
                        runSpacing: 10,
                        alignment: WrapAlignment.spaceEvenly,
                        crossAxisAlignment: WrapCrossAlignment.center,
                        children: [
                          _AnalogStickPad(
                            key: const Key('gamepad_left_stick'),
                            label: 'LS',
                            size: compact ? 74 : 88,
                            value: _leftStick,
                            enabled: _canControl,
                            onChanged: (v) {
                              setState(() => _leftStick = v);
                              _emitCurrent();
                            },
                          ),
                          _DpadCluster(
                            buttons: _buttons,
                            enabled: _canControl,
                            onButtonChanged: _setButton,
                          ),
                          _AnalogStickPad(
                            key: const Key('gamepad_right_stick'),
                            label: 'RS',
                            size: compact ? 74 : 88,
                            value: _rightStick,
                            enabled: _canControl,
                            onChanged: (v) {
                              setState(() => _rightStick = v);
                              _emitCurrent();
                            },
                          ),
                          _AbxyCluster(
                            buttons: _buttons,
                            enabled: _canControl,
                            onButtonChanged: _setButton,
                          ),
                        ],
                      ),
                    ],
                  ),
                ),
              );
            },
          ),
        ),
      ),
    );
  }
}

class _PadButton extends StatelessWidget {
  const _PadButton({
    super.key,
    required this.label,
    required this.active,
    required this.enabled,
    required this.onChanged,
  });

  final String label;
  final bool active;
  final bool enabled;
  final ValueChanged<bool> onChanged;

  @override
  Widget build(BuildContext context) {
    return GestureDetector(
      onTapDown: enabled ? (_) => onChanged(true) : null,
      onTapUp: enabled ? (_) => onChanged(false) : null,
      onTapCancel: enabled ? () => onChanged(false) : null,
      child: AnimatedContainer(
        duration: const Duration(milliseconds: 80),
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
        decoration: BoxDecoration(
          color: !enabled
              ? const Color(0xFF141518)
              : (active ? const Color(0xFFEA580C) : const Color(0xFF1B1C20)),
          borderRadius: BorderRadius.circular(8),
          border: Border.all(
            color: !enabled
                ? const Color(0xFF23252B)
                : (active ? const Color(0xFFFDBA74) : const Color(0xFF2A2C32)),
          ),
        ),
        child: Text(
          label,
          style: TextStyle(
            color: enabled ? Colors.white : const Color(0xFF52525B),
            fontSize: 11,
            fontWeight: FontWeight.w700,
          ),
        ),
      ),
    );
  }
}

class _DpadCluster extends StatelessWidget {
  const _DpadCluster({
    required this.buttons,
    required this.enabled,
    required this.onButtonChanged,
  });

  final int buttons;
  final bool enabled;
  final void Function(int mask, bool down) onButtonChanged;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      width: 96,
      height: 88,
      child: Column(
        mainAxisAlignment: MainAxisAlignment.center,
        children: [
          _DpadBtn(
            key: const Key('gamepad_btn_dpad_up'),
            icon: Icons.arrow_drop_up_rounded,
            active: (buttons & YqXInputButtons.dpadUp) != 0,
            enabled: enabled,
            onChanged: (d) => onButtonChanged(YqXInputButtons.dpadUp, d),
          ),
          const SizedBox(height: 2),
          Row(
            mainAxisAlignment: MainAxisAlignment.center,
            children: [
              _DpadBtn(
                key: const Key('gamepad_btn_dpad_left'),
                icon: Icons.arrow_left_rounded,
                active: (buttons & YqXInputButtons.dpadLeft) != 0,
                enabled: enabled,
                onChanged: (d) => onButtonChanged(YqXInputButtons.dpadLeft, d),
              ),
              const SizedBox(width: 24),
              _DpadBtn(
                key: const Key('gamepad_btn_dpad_right'),
                icon: Icons.arrow_right_rounded,
                active: (buttons & YqXInputButtons.dpadRight) != 0,
                enabled: enabled,
                onChanged: (d) => onButtonChanged(YqXInputButtons.dpadRight, d),
              ),
            ],
          ),
          const SizedBox(height: 2),
          _DpadBtn(
            key: const Key('gamepad_btn_dpad_down'),
            icon: Icons.arrow_drop_down_rounded,
            active: (buttons & YqXInputButtons.dpadDown) != 0,
            enabled: enabled,
            onChanged: (d) => onButtonChanged(YqXInputButtons.dpadDown, d),
          ),
        ],
      ),
    );
  }
}

class _DpadBtn extends StatelessWidget {
  const _DpadBtn({
    super.key,
    required this.icon,
    required this.active,
    required this.enabled,
    required this.onChanged,
  });

  final IconData icon;
  final bool active;
  final bool enabled;
  final ValueChanged<bool> onChanged;

  @override
  Widget build(BuildContext context) {
    return GestureDetector(
      onTapDown: enabled ? (_) => onChanged(true) : null,
      onTapUp: enabled ? (_) => onChanged(false) : null,
      onTapCancel: enabled ? () => onChanged(false) : null,
      child: Container(
        width: 26,
        height: 26,
        decoration: BoxDecoration(
          color: active ? const Color(0xFFEA580C) : const Color(0xFF1B1C20),
          borderRadius: BorderRadius.circular(6),
          border: Border.all(
            color: active ? const Color(0xFFFDBA74) : const Color(0xFF2A2C32),
          ),
        ),
        child: Icon(
          icon,
          size: 18,
          color: enabled ? Colors.white : const Color(0xFF52525B),
        ),
      ),
    );
  }
}

class _AbxyCluster extends StatelessWidget {
  const _AbxyCluster({
    required this.buttons,
    required this.enabled,
    required this.onButtonChanged,
  });

  final int buttons;
  final bool enabled;
  final void Function(int mask, bool down) onButtonChanged;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      width: 96,
      height: 88,
      child: Column(
        mainAxisAlignment: MainAxisAlignment.center,
        children: [
          _FaceButton(
            key: const Key('gamepad_btn_y'),
            label: 'Y',
            accent: const Color(0xFFFBBF24),
            active: (buttons & YqXInputButtons.y) != 0,
            enabled: enabled,
            onChanged: (d) => onButtonChanged(YqXInputButtons.y, d),
          ),
          Row(
            mainAxisAlignment: MainAxisAlignment.center,
            children: [
              _FaceButton(
                key: const Key('gamepad_btn_x'),
                label: 'X',
                accent: const Color(0xFFF97316),
                active: (buttons & YqXInputButtons.x) != 0,
                enabled: enabled,
                onChanged: (d) => onButtonChanged(YqXInputButtons.x, d),
              ),
              const SizedBox(width: 22),
              _FaceButton(
                key: const Key('gamepad_btn_b'),
                label: 'B',
                accent: const Color(0xFFF87171),
                active: (buttons & YqXInputButtons.b) != 0,
                enabled: enabled,
                onChanged: (d) => onButtonChanged(YqXInputButtons.b, d),
              ),
            ],
          ),
          _FaceButton(
            key: const Key('gamepad_btn_a'),
            label: 'A',
            accent: const Color(0xFF4ADE80),
            active: (buttons & YqXInputButtons.a) != 0,
            enabled: enabled,
            onChanged: (d) => onButtonChanged(YqXInputButtons.a, d),
          ),
        ],
      ),
    );
  }
}

class _FaceButton extends StatelessWidget {
  const _FaceButton({
    super.key,
    required this.label,
    required this.accent,
    required this.active,
    required this.enabled,
    required this.onChanged,
  });

  final String label;
  final Color accent;
  final bool active;
  final bool enabled;
  final ValueChanged<bool> onChanged;

  @override
  Widget build(BuildContext context) {
    return GestureDetector(
      onTapDown: enabled ? (_) => onChanged(true) : null,
      onTapUp: enabled ? (_) => onChanged(false) : null,
      onTapCancel: enabled ? () => onChanged(false) : null,
      child: Container(
        width: 28,
        height: 28,
        alignment: Alignment.center,
        decoration: BoxDecoration(
          shape: BoxShape.circle,
          color: active ? accent : const Color(0xFF1B1C20),
          border: Border.all(
            color: enabled ? accent.withAlpha(180) : const Color(0xFF2A2C32),
          ),
        ),
        child: Text(
          label,
          style: TextStyle(
            color: active
                ? const Color(0xFF111214)
                : (enabled ? accent : const Color(0xFF52525B)),
            fontSize: 12,
            fontWeight: FontWeight.w800,
          ),
        ),
      ),
    );
  }
}

class _AnalogStickPad extends StatelessWidget {
  const _AnalogStickPad({
    super.key,
    required this.label,
    required this.size,
    required this.value,
    required this.enabled,
    required this.onChanged,
  });

  final String label;
  final double size;
  final Offset value;
  final bool enabled;
  final ValueChanged<Offset> onChanged;

  void _updateFromLocal(Offset localPos) {
    if (!enabled) return;
    final radius = size / 2.0;
    final delta = localPos - Offset(radius, radius);
    final maxR = radius * 0.72;
    final dist = delta.distance;
    final clamped = dist > maxR && dist > 0 ? delta * (maxR / dist) : delta;
    onChanged(Offset(clamped.dx / maxR, clamped.dy / maxR));
  }

  @override
  Widget build(BuildContext context) {
    final radius = size / 2.0;
    final knobOffset = Offset(
      value.dx * (radius * 0.55),
      value.dy * (radius * 0.55),
    );
    return GestureDetector(
      onPanStart: enabled ? (d) => _updateFromLocal(d.localPosition) : null,
      onPanUpdate: enabled ? (d) => _updateFromLocal(d.localPosition) : null,
      onPanEnd: enabled ? (_) => onChanged(Offset.zero) : null,
      onPanCancel: enabled ? () => onChanged(Offset.zero) : null,
      child: Container(
        width: size,
        height: size,
        decoration: BoxDecoration(
          shape: BoxShape.circle,
          color: const Color(0xFF141518),
          border: Border.all(
            color: enabled ? const Color(0xFF3F424B) : const Color(0xFF23252B),
            width: 1.5,
          ),
        ),
        child: Center(
          child: Transform.translate(
            offset: knobOffset,
            child: Container(
              width: size * 0.44,
              height: size * 0.44,
              alignment: Alignment.center,
              decoration: BoxDecoration(
                shape: BoxShape.circle,
                color: enabled
                    ? const Color(0xFFEA580C)
                    : const Color(0xFF23252B),
                border: Border.all(
                  color: enabled
                      ? const Color(0xFFFDBA74)
                      : const Color(0xFF2A2C32),
                ),
              ),
              child: Text(
                label,
                style: const TextStyle(
                  color: Colors.white,
                  fontSize: 10.5,
                  fontWeight: FontWeight.w800,
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
