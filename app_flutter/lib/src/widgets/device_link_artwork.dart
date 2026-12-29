import 'package:material_ui/material_ui.dart';

import '../theme/yq_theme.dart';

/// Device pair shared by the welcome and device information screens.
class YqDeviceLinkArtwork extends CustomPainter {
  const YqDeviceLinkArtwork(this.dark);

  final bool dark;

  @override
  void paint(Canvas canvas, Size size) {
    final ink = dark ? const Color(0xFFFBB879) : const Color(0xFFC55212);
    final accent = dark ? const Color(0xFFFF862E) : YqTheme.primary;
    final dot = Paint()..color = ink.withAlpha(44);
    for (var y = 0.0; y < size.height; y += 13) {
      for (var x = 10.0; x < size.width; x += 13) {
        canvas.drawCircle(Offset(x, y), 0.95, dot);
      }
    }
    canvas.translate(0, (size.height - 146) / 2);
    final line = Paint()
      ..color = ink.withAlpha(170)
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.6
      ..strokeCap = StrokeCap.round
      ..strokeJoin = StrokeJoin.round;
    final body = Paint()
      ..color = dark ? const Color(0xFF31251F) : const Color(0xFFFFF6ED);
    void frame(Rect rect, double r) {
      final panel = RRect.fromRectAndRadius(rect, Radius.circular(r));
      canvas.drawRRect(panel, body);
      canvas.drawRRect(panel, line);
    }

    const center = Offset(70, 72);
    for (final r in [61.0, 78.0]) {
      canvas.drawCircle(
        center,
        r,
        Paint()
          ..style = PaintingStyle.stroke
          ..color = ink.withAlpha(47),
      );
    }
    frame(const Rect.fromLTWH(14, 36, 97, 65), 7);
    canvas.drawLine(const Offset(14, 89), const Offset(111, 89), line);
    canvas.drawLine(const Offset(62, 102), const Offset(62, 113), line);
    canvas.drawLine(const Offset(44, 113), const Offset(79, 113), line);
    frame(const Rect.fromLTWH(89, 62, 36, 64), 7);
    canvas.drawLine(const Offset(103, 68), const Offset(111, 68), line);
    canvas.drawLine(const Offset(102, 120), const Offset(112, 120), line);
    line
      ..color = accent
      ..strokeWidth = 2.4;
    canvas.drawPath(
      Path()
        ..moveTo(43, 57)
        ..lineTo(72, 57)
        ..lineTo(65, 50)
        ..moveTo(72, 69)
        ..lineTo(43, 69)
        ..lineTo(50, 76),
      line,
    );
    canvas.drawCircle(const Offset(107, 94), 8, Paint()..color = accent);
    canvas.drawPath(
      Path()
        ..moveTo(103, 94)
        ..lineTo(106, 97)
        ..lineTo(111, 91),
      line
        ..color = Colors.white
        ..strokeWidth = 1.6,
    );
  }

  @override
  bool shouldRepaint(YqDeviceLinkArtwork oldDelegate) =>
      oldDelegate.dark != dark;
}
