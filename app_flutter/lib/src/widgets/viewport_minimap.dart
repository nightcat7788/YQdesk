import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

/// All coordinates are relative to the video, excluding letterbox padding.
class ViewportRegion {
  const ViewportRegion(this.canvas, this.video);

  final Size canvas;
  final Rect video;

  bool get horizontal => video.width > canvas.width + 1e-6;
  bool get vertical => video.height > canvas.height + 1e-6;
  bool get overflow => !canvas.isEmpty && (horizontal || vertical);

  Rect get visible {
    final area = video.intersect(Offset.zero & canvas).shift(-video.topLeft);
    return Rect.fromLTRB(
      horizontal ? area.left / video.width : 0,
      vertical ? area.top / video.height : 0,
      horizontal ? area.right / video.width : 1,
      vertical ? area.bottom / video.height : 1,
    );
  }

  Offset panTo(Offset center) {
    double axis(double value, double extent, double viewport) {
      if (extent <= viewport) return 0;
      final limit = (extent - viewport) / 2;
      return ((0.5 - value) * extent).clamp(-limit, limit);
    }

    return Offset(
      axis(center.dx, video.width, canvas.width),
      axis(center.dy, video.height, canvas.height),
    );
  }
}

class ViewportMinimap extends StatefulWidget {
  const ViewportMinimap({
    super.key,
    required this.region,
    required this.onPan,
    required this.onStep,
    required this.onClose,
  });

  final ViewportRegion region;
  final ValueChanged<Offset> onPan;
  final ValueChanged<Offset> onStep;
  final VoidCallback onClose;

  @override
  State<ViewportMinimap> createState() => ViewportMinimapState();
}

class ViewportMinimapState extends State<ViewportMinimap> {
  final _focus = FocusNode(debugLabel: 'Local desktop navigation');
  int? _pointer;
  Offset _grab = Offset.zero;

  bool get dragging => _pointer != null;

  @override
  void initState() {
    super.initState();
    // Autofocus alone yields to the already-focused video canvas.
    _focus.requestFocus();
  }

  @override
  void didUpdateWidget(ViewportMinimap oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.region.canvas != widget.region.canvas ||
        oldWidget.region.video.size != widget.region.video.size) {
      _pointer = null;
    }
  }

  @override
  void dispose() {
    _focus.dispose();
    super.dispose();
  }

  KeyEventResult _key(FocusNode node, KeyEvent event) {
    final key = event.logicalKey;
    if (key == LogicalKeyboardKey.escape) {
      if (event is KeyUpEvent) widget.onClose();
      return KeyEventResult.handled;
    }
    final step = switch (key) {
      LogicalKeyboardKey.arrowLeft => const Offset(96, 0),
      LogicalKeyboardKey.arrowRight => const Offset(-96, 0),
      LogicalKeyboardKey.arrowUp => const Offset(0, 96),
      LogicalKeyboardKey.arrowDown => const Offset(0, -96),
      _ => null,
    };
    if (step == null) return KeyEventResult.ignored;
    if (event is! KeyUpEvent) widget.onStep(step);
    return KeyEventResult.handled;
  }

  @override
  Widget build(BuildContext context) {
    final region = widget.region;
    final size = applyBoxFit(
      BoxFit.contain,
      region.video.size,
      Size(
        (region.canvas.width - 44).clamp(1, 210),
        (region.canvas.height - 166).clamp(1, 138),
      ),
    ).destination;
    final visible = region.visible;
    Offset point(PointerEvent e) => Offset(
      e.localPosition.dx / size.width,
      e.localPosition.dy / size.height,
    );
    void move(PointerEvent e) {
      if (_pointer != e.pointer) return;
      widget.onPan(region.panTo(point(e) - _grab));
    }

    void release(PointerEvent e) {
      if (_pointer == e.pointer) _pointer = null;
    }

    return Semantics(
      label: '桌面小地图，点击或拖动定位，方向键平移，Esc 收起',
      child: Focus(
        focusNode: _focus,
        onKeyEvent: _key,
        onFocusChange: (focused) {
          if (!focused) _pointer = null;
        },
        child: MouseRegion(
          cursor: SystemMouseCursors.grab,
          child: Container(
            padding: const EdgeInsets.all(8),
            decoration: BoxDecoration(
              color: const Color(0xF51B2027),
              borderRadius: BorderRadius.circular(12),
              border: Border.all(color: const Color(0xFF475569)),
              boxShadow: const [
                BoxShadow(blurRadius: 12, color: Colors.black38),
              ],
            ),
            child: Listener(
              key: const Key('stream_minimap'),
              behavior: HitTestBehavior.opaque,
              onPointerDown: (e) {
                if (_pointer != null || e.buttons != 1) return;
                _focus.requestFocus();
                _pointer = e.pointer;
                final pos = point(e);
                final inside = visible.contains(pos);
                _grab = inside ? pos - visible.center : Offset.zero;
                if (!inside) move(e);
              },
              onPointerMove: move,
              onPointerUp: release,
              onPointerCancel: release,
              child: CustomPaint(
                size: size,
                painter: _OverviewPainter(visible),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _OverviewPainter extends CustomPainter {
  const _OverviewPainter(this.visible);

  final Rect visible;

  @override
  void paint(Canvas canvas, Size size) {
    final bounds = Offset.zero & size;
    final grid = Paint()..color = const Color(0xFF394655);
    canvas.drawRect(bounds, Paint()..color = const Color(0xFF10151D));
    for (final i in [1, 2]) {
      final x = size.width * i / 3;
      final y = size.height * i / 3;
      canvas.drawLine(Offset(x, 0), Offset(x, size.height), grid);
      canvas.drawLine(Offset(0, y), Offset(size.width, y), grid);
    }
    canvas.drawRect(bounds, grid..style = PaintingStyle.stroke);
    final box = Rect.fromLTWH(
      visible.left * size.width,
      visible.top * size.height,
      visible.width * size.width,
      visible.height * size.height,
    );
    canvas.drawRect(box, Paint()..color = const Color(0x554B9EFF));
    canvas.drawRect(
      box,
      Paint()
        ..color = const Color(0xFF86C5FF)
        ..style = PaintingStyle.stroke
        ..strokeWidth = 2,
    );
  }

  @override
  bool shouldRepaint(_OverviewPainter oldDelegate) =>
      oldDelegate.visible != visible;
}
