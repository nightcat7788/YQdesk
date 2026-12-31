import 'dart:ui' show ImageFilter;

import 'package:material_ui/material_ui.dart';

import '../theme/yq_theme.dart';

/// Supported viewport zoom presets for local stream inspection.
const List<double> kYqViewportZoomPresets = <double>[1.0, 1.5, 2.0, 3.0];

/// Destination mode when local files are dragged and dropped onto the remote
/// stream canvas.
enum YqDropTarget {
  clipboard('clipboard', '剪贴板', '远端剪贴板 (Ctrl+V)'),
  downloads('downloads', '下载目录', '远端下载目录 (Downloads/YQdesk)'),
  queue('queue', '文件队列', '传输队列并展开文件抽屉');

  const YqDropTarget(this.wireValue, this.shortLabel, this.description);

  final String wireValue;
  final String shortLabel;
  final String description;
}

/// Clamps [pan] (in logical canvas pixels) so a zoomed video rectangle stays
/// anchored within the fitted [baseRect] bounds.
Offset clampViewportPan(Offset pan, Rect baseRect, double scale) {
  if (scale <= 1.001 || baseRect.isEmpty) {
    return Offset.zero;
  }
  final maxDx = ((baseRect.width * (scale - 1.0)) / 2.0).clamp(0.0, 1e6);
  final maxDy = ((baseRect.height * (scale - 1.0)) / 2.0).clamp(0.0, 1e6);
  return Offset(
    pan.dx.clamp(-maxDx, maxDx).toDouble(),
    pan.dy.clamp(-maxDy, maxDy).toDouble(),
  );
}

/// Computes the exact zoomed video destination rect in canvas coordinates.
///
/// Passing the resulting [Rect] to both the rendered texture and
/// `YqTouchTrackpadLayer.videoRect` guarantees exact 1:1 inverse pointer
/// coordinate mapping at any zoom level (`100%`–`300%`).
Rect computeZoomedVideoRect(Rect baseRect, double scale, Offset pan) {
  if (scale <= 1.001 || baseRect.isEmpty) {
    return baseRect;
  }
  final clampedPan = clampViewportPan(pan, baseRect, scale);
  final w = baseRect.width * scale;
  final h = baseRect.height * scale;
  final center = baseRect.center + clampedPan;
  return Rect.fromCenter(center: center, width: w, height: h);
}

/// The destination is shared by the texture and every pointer mapping.
/// A 1:1 surface has one *physical* screen pixel per decoded pixel, even
/// when Windows scales the UI. A fitted image must never be cropped.
({Rect rect, FilterQuality filter}) streamVideoLayout({
  required Size canvas,
  required Size source,
  required double devicePixelRatio,
  required double scale,
  required Offset pan,
  required bool sharpText,
  required bool nativePixels,
}) {
  if (canvas.isEmpty || source.isEmpty) {
    return (rect: Rect.zero, filter: FilterQuality.medium);
  }
  final fit = Alignment.center.inscribe(
    applyBoxFit(BoxFit.contain, source, canvas).destination,
    Offset.zero & canvas,
  );
  // Don't pan a letterboxed axis, or expose empty space at a zoomed edge.
  final zoomed = computeZoomedVideoRect(
    fit,
    scale,
    Offset(
      _clampAxis(pan.dx, fit.width * scale, canvas.width),
      _clampAxis(pan.dy, fit.height * scale, canvas.height),
    ),
  );
  final dpr = devicePixelRatio;
  final exact =
      (zoomed.width * dpr - source.width).abs() < 1e-6 &&
      (zoomed.height * dpr - source.height).abs() < 1e-6;
  if (!sharpText || (!nativePixels && !exact)) {
    return (rect: zoomed, filter: FilterQuality.medium);
  }

  // Snap the origin too. Centring a 1920px image in a 1921px window
  // otherwise leaves every glyph halfway between physical pixels.
  double origin(
    double logicalExtent,
    double pixels,
    double delta,
    double fitted,
  ) {
    if (!nativePixels && scale > 1.001) return (fitted * dpr).round() / dpr;
    final spare = (logicalExtent * dpr).round() - pixels;
    if (spare >= 0) return (spare / 2).round() / dpr;
    return (spare / 2 + delta * dpr).round().clamp(spare, 0) / dpr;
  }

  return (
    rect: Rect.fromLTWH(
      origin(canvas.width, source.width, pan.dx, zoomed.left),
      origin(canvas.height, source.height, pan.dy, zoomed.top),
      source.width / dpr,
      source.height / dpr,
    ),
    filter: FilterQuality.none,
  );
}

double _clampAxis(double pan, double extent, double canvas) {
  if (extent <= canvas) return 0;
  final limit = (extent - canvas) / 2;
  return pan.clamp(-limit, limit);
}

/// Floating zoom controls and steps for inspecting a larger desktop.
class YqViewportZoomBar extends StatelessWidget {
  const YqViewportZoomBar({
    super.key,
    required this.scale,
    required this.onZoomOut,
    required this.onZoomReset,
    required this.onZoomIn,
    required this.onPanStep,
    this.nativePixels = false,
    this.panHorizontal = true,
    this.panVertical = true,
    this.toggleMinimap,
    this.minimapOpen = false,
  });

  final double scale;
  final VoidCallback onZoomOut;
  final VoidCallback onZoomReset;
  final VoidCallback onZoomIn;
  final ValueChanged<Offset> onPanStep;
  final bool nativePixels;
  final bool panHorizontal;
  final bool panVertical;
  final VoidCallback? toggleMinimap;
  final bool minimapOpen;

  @override
  Widget build(BuildContext context) {
    final pct = '${(scale * 100).round()}%';
    return SafeArea(
      top: false,
      child: Align(
        alignment: Alignment.bottomRight,
        child: Padding(
          padding: const EdgeInsets.only(right: 14, bottom: 64),
          child: DecoratedBox(
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(999),
              boxShadow: const [
                BoxShadow(
                  color: Color(0x66000000),
                  blurRadius: 16,
                  offset: Offset(0, 6),
                ),
              ],
            ),
            child: ClipRRect(
              borderRadius: BorderRadius.circular(999),
              child: BackdropFilter(
                filter: ImageFilter.blur(sigmaX: 14, sigmaY: 14),
                child: Material(
                  key: const Key('stream_zoom_pill'),
                  color: const Color(0xDF1B2027),
                  borderRadius: BorderRadius.circular(999),
                  child: Container(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 6,
                      vertical: 4,
                    ),
                    decoration: BoxDecoration(
                      borderRadius: BorderRadius.circular(999),
                      border: Border.all(
                        color: const Color(0x88476997),
                        width: 1.0,
                      ),
                    ),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        if (!nativePixels)
                          _ZoomIconButton(
                            key: const Key('stream_zoom_out_btn'),
                            icon: Icons.remove_rounded,
                            tooltip: '缩小画面',
                            onTap: onZoomOut,
                          ),
                        InkWell(
                          key: const Key('stream_zoom_reset_btn'),
                          borderRadius: BorderRadius.circular(999),
                          onTap: onZoomReset,
                          child: Padding(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 7,
                              vertical: 3,
                            ),
                            child: Text(
                              nativePixels ? '适应窗口' : pct,
                              style: YqTheme.monoStyle(
                                color: YqTheme.primaryHover,
                                fontSize: 11.5,
                                fontWeight: FontWeight.w800,
                              ),
                            ),
                          ),
                        ),
                        if (!nativePixels)
                          _ZoomIconButton(
                            key: const Key('stream_zoom_in_btn'),
                            icon: Icons.add_rounded,
                            tooltip: '放大画面',
                            onTap: onZoomIn,
                          ),
                        if (panHorizontal || panVertical)
                          Container(
                            width: 1,
                            height: 14,
                            margin: const EdgeInsets.symmetric(horizontal: 4),
                            color: YqPalette.dark.border,
                          ),
                        if (toggleMinimap != null)
                          _ZoomIconButton(
                            key: const Key('stream_minimap_toggle'),
                            icon: minimapOpen
                                ? Icons.expand_more_rounded
                                : Icons.map_outlined,
                            tooltip: minimapOpen ? '收起小地图' : '桌面小地图',
                            onTap: toggleMinimap!,
                          ),
                        if (panHorizontal)
                          _ZoomIconButton(
                            key: const Key('stream_pan_left_btn'),
                            icon: Icons.chevron_left_rounded,
                            tooltip: '向左平移视口',
                            onTap: () => onPanStep(const Offset(96, 0)),
                          ),
                        if (panVertical)
                          _ZoomIconButton(
                            key: const Key('stream_pan_up_btn'),
                            icon: Icons.keyboard_arrow_up_rounded,
                            tooltip: '向上平移视口',
                            onTap: () => onPanStep(const Offset(0, 96)),
                          ),
                        if (panVertical)
                          _ZoomIconButton(
                            key: const Key('stream_pan_down_btn'),
                            icon: Icons.keyboard_arrow_down_rounded,
                            tooltip: '向下平移视口',
                            onTap: () => onPanStep(const Offset(0, -96)),
                          ),
                        if (panHorizontal)
                          _ZoomIconButton(
                            key: const Key('stream_pan_right_btn'),
                            icon: Icons.chevron_right_rounded,
                            tooltip: '向右平移视口',
                            onTap: () => onPanStep(const Offset(-96, 0)),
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
    );
  }
}

class _ZoomIconButton extends StatelessWidget {
  const _ZoomIconButton({
    super.key,
    required this.icon,
    required this.tooltip,
    required this.onTap,
  });

  final IconData icon;
  final String tooltip;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: tooltip,
      child: InkWell(
        borderRadius: BorderRadius.circular(999),
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.all(4),
          child: Icon(icon, size: 15, color: const Color(0xFFDFE6EF)),
        ),
      ),
    );
  }
}

/// 3-target selector for OS file drag-and-drop destination inside the stream
/// HUD.
class YqDropTargetSelector extends StatelessWidget {
  const YqDropTargetSelector({
    super.key,
    required this.selected,
    required this.enabled,
    required this.onSelected,
  });

  final YqDropTarget selected;
  final bool enabled;
  final ValueChanged<YqDropTarget> onSelected;

  @override
  Widget build(BuildContext context) {
    return Container(
      key: const Key('stream_drop_target_bar'),
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
      decoration: BoxDecoration(
        color: YqPalette.dark.cardSubtleBg,
        borderRadius: BorderRadius.circular(10),
        border: Border.all(color: YqPalette.dark.border),
      ),
      child: Wrap(
        spacing: 8,
        runSpacing: 6,
        crossAxisAlignment: WrapCrossAlignment.center,
        alignment: WrapAlignment.spaceBetween,
        children: [
          const Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(
                Icons.file_upload_outlined,
                size: 14,
                color: Color(0xFFB1BDCC),
              ),
              SizedBox(width: 5),
              Text(
                '拖入落点',
                style: TextStyle(
                  color: Color(0xFFCDD6E2),
                  fontSize: 11.5,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ],
          ),
          Wrap(
            spacing: 4,
            runSpacing: 4,
            children: YqDropTarget.values
                .map((target) {
                  final active = target == selected;
                  return Tooltip(
                    message: target.description,
                    child: InkWell(
                      key: Key('drop_target_${target.wireValue}_chip'),
                      borderRadius: BorderRadius.circular(999),
                      onTap: enabled ? () => onSelected(target) : null,
                      child: AnimatedContainer(
                        duration: const Duration(milliseconds: 140),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 9,
                          vertical: 4,
                        ),
                        decoration: BoxDecoration(
                          color: active
                              ? const Color(0x33476997)
                              : YqPalette.dark.cardBg,
                          borderRadius: BorderRadius.circular(999),
                          border: Border.all(
                            color: active
                                ? YqTheme.primary
                                : YqPalette.dark.border,
                          ),
                        ),
                        child: Text(
                          target.shortLabel,
                          style: TextStyle(
                            color: !enabled
                                ? const Color(0xFF737E8F)
                                : (active
                                      ? YqPalette.dark.navActiveFg
                                      : YqPalette.dark.textSecondary),
                            fontSize: 11,
                            fontWeight: active
                                ? FontWeight.w700
                                : FontWeight.w500,
                          ),
                        ),
                      ),
                    ),
                  );
                })
                .toList(growable: false),
          ),
        ],
      ),
    );
  }
}
