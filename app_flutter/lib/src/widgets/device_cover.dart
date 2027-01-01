import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:material_ui/material_ui.dart';

/// Local artwork for a device without an authorized video frame.
class DeviceCover extends StatelessWidget {
  const DeviceCover({
    super.key,
    required this.platform,
    required this.deviceId,
  });

  final String platform;
  final String deviceId;

  @override
  Widget build(BuildContext context) {
    final seed = deviceId.codeUnits.fold(0, (n, c) => (n * 31 + c) % 997);
    return RepaintBoundary(
      child: CustomPaint(
        size: Size.infinite,
        painter: _CoverPainter(platform.toLowerCase(), seed / 997),
      ),
    );
  }
}

class _CoverPainter extends CustomPainter {
  const _CoverPainter(this.platform, this.variation);

  final String platform;
  final double variation;

  @override
  void paint(Canvas canvas, Size size) {
    if (size.isEmpty) return;
    canvas.save();
    canvas.clipRect(Offset.zero & size);
    canvas.scale(size.width / 1000, size.height / 500);
    if (platform.contains('mac') || platform == 'darwin') {
      _dawn(canvas, size.aspectRatio);
    } else {
      _silk(canvas, platform.startsWith('win'));
    }
    canvas.restore();
  }

  void _silk(Canvas canvas, bool blue) {
    final glint = blue ? const Color(0xFF8FC9F2) : const Color(0xFFAAC1F4);
    final accent = blue ? const Color(0xFF2469AB) : const Color(0xFF52679E);
    final shadow = blue ? const Color(0xFF103D6C) : const Color(0xFF2A406B);
    const ink = Color(0xFF0A203E);
    final peak = 640 + variation * 120;
    final paint = Paint()
      ..shader = ui.Gradient.radial(
        Offset(peak, 185),
        690,
        [accent, shadow, ink, const Color(0xFF030817)],
        const [0, .33, .67, 1],
      );
    canvas.drawPaint(paint);

    // Stagger the crests and the specular highlights across the folds.
    for (int i = 0; i < 6; i++) {
      final t = i / 5;
      final x = peak - 470 * t + 32 * math.sin(i * 1.3);
      final y = 32 + 225 * t;
      final fold = Path()
        ..moveTo(-20, 366 + 108 * t)
        ..cubicTo(x * .55, 410 - 65 * t, x * .7, y - x * .09, x, y)
        ..cubicTo(x + 164, y + 50, x + 82, 432, 1020, 248 + 160 * t)
        ..lineTo(1020, 520)
        ..lineTo(-20, 520)
        ..close();
      paint.shader = ui.Gradient.linear(
        Offset(x - 280, y + 95),
        Offset(x + 228, y + 360),
        [shadow, accent, glint, accent, shadow, ink, shadow, accent, ink],
        const [0, .16, .26, .29, .37, .51, .64, .8, 1],
      );
      canvas.drawPath(fold, paint);
      canvas.drawPath(
        fold,
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1.2
          ..shader = ui.Gradient.linear(
            Offset(x - 330, y),
            Offset(x + 160, y),
            [Colors.transparent, glint, Colors.transparent],
            const [0, .5, 1],
          ),
      );
    }
  }

  void _dawn(Canvas canvas, double aspect) {
    final sun = Offset(560 + variation * 185, 159);
    final paint = Paint()
      ..shader = ui.Gradient.linear(
        Offset.zero,
        const Offset(0, 280),
        const [Color(0xFF32677B), Color(0xFFACCBC1), Color(0xFFFFDFAB)],
        const [0, .5, 1],
      );
    canvas.drawPaint(paint);
    paint.shader = ui.Gradient.radial(
      sun,
      400,
      const [Color(0xFFFFF5CA), Color(0xD9FFCF84), Color(0x00FFD8A0)],
      const [0, .18, 1],
    );
    canvas.drawPaint(paint);
    canvas.drawOval(
      Rect.fromCenter(center: sun, width: 76 / aspect, height: 38),
      Paint()..color = const Color(0xFFFFF9DF),
    );

    // Each ridge has a broad silhouette, fine crags and mist at its base.
    for (int layer = 0; layer < 7; layer++) {
      final phase = 2.3 * layer + variation * math.pi;
      final base = 220 + layer * 42.0;
      final ridge = Path()..moveTo(0, 510);
      for (int x = 0; x <= 1000; x += 4) {
        final valley = (x - sun.dx).abs() / 600;
        final y =
            base -
            valley * (95 + 45 * math.sin(phase)) +
            32 * math.sin(x * .009 + phase) +
            10 * math.sin(x * .034 + phase * 2) +
            4 * math.sin(x * .091 - phase) +
            2 * math.sin(x * .43 + phase);
        ridge.lineTo(x.toDouble(), y);
      }
      ridge.lineTo(1000, 510);
      paint.shader = ui.Gradient.linear(
        Offset(sun.dx, base - 50),
        Offset(sun.dx, base + 106),
        [
          Color.lerp(
            const Color(0xFFA4B0A0),
            const Color(0xFF032534),
            layer / 6,
          )!,
          Color.lerp(
            const Color(0xFFF6DDB1),
            const Color(0xFF081E28),
            layer / 6,
          )!,
        ],
      );
      canvas.drawPath(ridge, paint);
    }
  }

  @override
  bool shouldRepaint(_CoverPainter oldDelegate) =>
      platform != oldDelegate.platform || variation != oldDelegate.variation;
}
