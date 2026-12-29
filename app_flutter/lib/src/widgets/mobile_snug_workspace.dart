import 'dart:ui' show ImageFilter;

import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';
import 'stream_hud.dart' show YqRouteStyle;

/// Portrait mobile (`< 600dp`) 40pt top window & stream-mode capsule.
///
/// Supports horizontal swipe to switch between multiple remote displays and
/// 1-tap switching between `满血 (Maxxing)` and `省流 (Data Saver)` stream modes.
class YqMobileSnugTopCapsule extends StatelessWidget {
  const YqMobileSnugTopCapsule({
    super.key,
    required this.session,
    required this.onCycleDisplay,
    required this.onToggleStreamMode,
  });

  final YqSessionState session;
  final ValueChanged<int> onCycleDisplay;
  final VoidCallback onToggleStreamMode;

  @override
  Widget build(BuildContext context) {
    final isDataSaver = session.qualityTier == YqQualityTier.smooth;
    final displays = session.displays;
    final activeIdx = displays.indexWhere((d) => d.active);
    final displayBadge = displays.length > 1
        ? '屏${(activeIdx >= 0 ? activeIdx : 0) + 1}/${displays.length}'
        : (session.peerLabel.isNotEmpty ? session.peerLabel : '远端桌面');
    final rttText = session.rttMs > 0 ? '${session.rttMs}ms' : '--';

    return Positioned(
      top: 56,
      left: 12,
      right: 12,
      child: SafeArea(
        bottom: false,
        child: Center(
          child: GestureDetector(
            onHorizontalDragEnd: (details) {
              if (displays.length <= 1) return;
              final vx = details.primaryVelocity ?? 0.0;
              if (vx.abs() < 120) return;
              onCycleDisplay(vx < 0 ? 1 : -1);
            },
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 336, maxHeight: 40),
              child: DecoratedBox(
                decoration: BoxDecoration(
                  borderRadius: BorderRadius.circular(999),
                  boxShadow: const [
                    BoxShadow(
                      color: Color(0x55000000),
                      blurRadius: 14,
                      offset: Offset(0, 4),
                    ),
                  ],
                ),
                child: ClipRRect(
                  borderRadius: BorderRadius.circular(999),
                  child: BackdropFilter(
                    filter: ImageFilter.blur(sigmaX: 14, sigmaY: 14),
                    child: Material(
                      key: const Key('snug_top_capsule'),
                      color: const Color(0xDC17181B),
                      borderRadius: BorderRadius.circular(999),
                      child: Container(
                        height: 40,
                        padding: const EdgeInsets.symmetric(horizontal: 10),
                        decoration: BoxDecoration(
                          borderRadius: BorderRadius.circular(999),
                          border: Border.all(
                            color: const Color(0xFF2A2C32),
                            width: 1.0,
                          ),
                        ),
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            Semantics(
                              label: session.resolvedLinkLabel,
                              child: Container(
                                key: const Key('snug_route_indicator'),
                                width: 7,
                                height: 7,
                                decoration: BoxDecoration(
                                  color: session.activeRoute.badgeColor,
                                  shape: BoxShape.circle,
                                ),
                              ),
                            ),
                            const SizedBox(width: 7),
                            Flexible(
                              child: Text(
                                displayBadge,
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: const TextStyle(
                                  color: Color(0xFFF4F4F5),
                                  fontSize: 12,
                                  fontWeight: FontWeight.w700,
                                ),
                              ),
                            ),
                            const SizedBox(width: 6),
                            Text(
                              rttText,
                              style: YqTheme.monoStyle(
                                color: const Color(0xFFA1A1AA),
                                fontSize: 11,
                                fontWeight: FontWeight.w600,
                              ),
                            ),
                            const SizedBox(width: 8),
                            InkWell(
                              key: const Key('snug_stream_mode_pill'),
                              borderRadius: BorderRadius.circular(999),
                              onTap: session.qualitySupported
                                  ? onToggleStreamMode
                                  : null,
                              child: Container(
                                padding: const EdgeInsets.symmetric(
                                  horizontal: 8,
                                  vertical: 4,
                                ),
                                decoration: BoxDecoration(
                                  color: isDataSaver
                                      ? const Color(0x2A10B981)
                                      : const Color(0x33EA580C),
                                  borderRadius: BorderRadius.circular(999),
                                  border: Border.all(
                                    color: isDataSaver
                                        ? const Color(0xFF10B981)
                                        : const Color(0xFFEA580C),
                                  ),
                                ),
                                child: Text(
                                  isDataSaver ? '省流' : '满血',
                                  style: TextStyle(
                                    color: isDataSaver
                                        ? const Color(0xFF34D399)
                                        : const Color(0xFFFDBA74),
                                    fontSize: 10.5,
                                    fontWeight: FontWeight.w800,
                                  ),
                                ),
                              ),
                            ),
                          ],
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Portrait mobile (`< 600dp`) 44pt single-thumb bottom action dock.
///
/// Preserves existing narrow-viewport semantic keys (`narrow_touch_controls_pill`,
/// `narrow_touch_mode_btn`, `narrow_ime_btn`, `narrow_keybar_btn`) while adding
/// viewport zoom cycling and 1-tap right-click ergonomics with zero overflow
/// down to `320px` width.
class YqMobileSnugThumbDock extends StatelessWidget {
  const YqMobileSnugThumbDock({
    super.key,
    required this.session,
    required this.viewportScale,
    required this.onToggleTouchMode,
    required this.onCycleZoom,
    this.onToggleSoftKeyboard,
    this.softKeyboardOpen = false,
    required this.onToggleVirtualKeybar,
    required this.onRightClick,
  });

  final YqSessionState session;
  final double viewportScale;
  final VoidCallback onToggleTouchMode;
  final VoidCallback onCycleZoom;
  final VoidCallback? onToggleSoftKeyboard;
  final bool softKeyboardOpen;
  final VoidCallback onToggleVirtualKeybar;
  final VoidCallback onRightClick;

  @override
  Widget build(BuildContext context) {
    final isPointer = session.touchMode == YqTouchMode.pointer;
    final zoomActive = viewportScale > 1.001;
    final zoomLabel = zoomActive ? '${(viewportScale * 100).round()}%' : '缩放';

    return Positioned(
      left: 10,
      right: 10,
      bottom: 10,
      child: SafeArea(
        top: false,
        child: Center(
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 420, maxHeight: 44),
            child: DecoratedBox(
              key: const Key('snug_bottom_thumb_dock'),
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(14),
                boxShadow: const [
                  BoxShadow(
                    color: Color(0x66000000),
                    blurRadius: 16,
                    offset: Offset(0, 6),
                  ),
                ],
              ),
              child: ClipRRect(
                borderRadius: BorderRadius.circular(14),
                child: BackdropFilter(
                  filter: ImageFilter.blur(sigmaX: 14, sigmaY: 14),
                  child: Material(
                    key: const Key('narrow_touch_controls_pill'),
                    color: const Color(0xE017181B),
                    borderRadius: BorderRadius.circular(14),
                    child: Container(
                      height: 44,
                      padding: const EdgeInsets.symmetric(horizontal: 4),
                      decoration: BoxDecoration(
                        borderRadius: BorderRadius.circular(14),
                        border: Border.all(
                          color: const Color(0xFF2A2C32),
                          width: 1.0,
                        ),
                      ),
                      child: Row(
                        children: [
                          Expanded(
                            child: _SnugDockBtn(
                              key: const Key('narrow_touch_mode_btn'),
                              icon: isPointer
                                  ? Icons.mouse_rounded
                                  : Icons.touch_app_rounded,
                              label: isPointer ? '指针' : '直点',
                              accent: const Color(0xFF34D399),
                              onTap: onToggleTouchMode,
                            ),
                          ),
                          Expanded(
                            child: _SnugDockBtn(
                              key: const Key('snug_zoom_btn'),
                              icon: Icons.zoom_in_rounded,
                              label: zoomLabel,
                              accent: zoomActive
                                  ? const Color(0xFFF97316)
                                  : const Color(0xFFE4E4E7),
                              active: zoomActive,
                              onTap: onCycleZoom,
                            ),
                          ),
                          if (!session.readOnly) ...[
                            if (onToggleSoftKeyboard != null)
                              Expanded(
                                child: Semantics(
                                  label: '虚拟键盘',
                                  toggled: softKeyboardOpen,
                                  child: _SnugDockBtn(
                                    key: const Key('narrow_ime_btn'),
                                    icon: softKeyboardOpen
                                        ? Icons.keyboard_hide_rounded
                                        : Icons.keyboard_alt_outlined,
                                    label: softKeyboardOpen ? '收起' : '键盘',
                                    accent: softKeyboardOpen
                                        ? const Color(0xFFFB923C)
                                        : const Color(0xFFFDE68A),
                                    active: softKeyboardOpen,
                                    onTap: onToggleSoftKeyboard!,
                                  ),
                                ),
                              ),
                            Expanded(
                              child: _SnugDockBtn(
                                key: const Key('narrow_keybar_btn'),
                                icon: Icons.keyboard_command_key_rounded,
                                label: '按键',
                                accent: const Color(0xFFFDBA74),
                                onTap: onToggleVirtualKeybar,
                              ),
                            ),
                            Expanded(
                              child: _SnugDockBtn(
                                key: const Key('snug_right_click_btn'),
                                icon: Icons.ads_click_rounded,
                                label: '右键',
                                accent: const Color(0xFFE4E4E7),
                                onTap: onRightClick,
                              ),
                            ),
                          ],
                        ],
                      ),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _SnugDockBtn extends StatelessWidget {
  const _SnugDockBtn({
    super.key,
    required this.icon,
    required this.label,
    required this.accent,
    required this.onTap,
    this.active = false,
  });

  final IconData icon;
  final String label;
  final Color accent;
  final VoidCallback onTap;
  final bool active;

  @override
  Widget build(BuildContext context) {
    return InkWell(
      borderRadius: BorderRadius.circular(10),
      onTap: onTap,
      child: Container(
        margin: const EdgeInsets.symmetric(horizontal: 2, vertical: 4),
        decoration: BoxDecoration(
          color: active ? const Color(0x29EA580C) : Colors.transparent,
          borderRadius: BorderRadius.circular(10),
        ),
        child: Row(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            Icon(icon, size: 14, color: accent),
            const SizedBox(width: 3),
            Flexible(
              child: Text(
                label,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(
                  color: Color(0xFFF4F4F5),
                  fontSize: 11,
                  fontWeight: FontWeight.w700,
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}
