import 'package:material_ui/material_ui.dart';

class DeviceDotPattern extends CustomPainter {
  const DeviceDotPattern(this.color);

  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final dot = Paint()..color = color.withAlpha(28);
    for (var y = 7.0; y < size.height; y += 15) {
      for (var x = 7.0; x < size.width; x += 15) {
        canvas.drawCircle(Offset(x, y), 1, dot);
      }
    }
  }

  @override
  bool shouldRepaint(DeviceDotPattern oldDelegate) =>
      oldDelegate.color != color;
}
