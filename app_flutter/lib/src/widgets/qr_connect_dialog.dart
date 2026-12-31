import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

/// Builds the official Web Portal quick-connect URL for QR scanning.
///
/// Deliberately omits the verification code / password from the QR URL so
/// shoulder-surfing the QR image cannot hijack access without the passcode.
String buildQrConnectUrl({
  required String serverUrl,
  required String deviceId,
}) {
  final rawBase = serverUrl.trim().isNotEmpty
      ? serverUrl.trim()
      : kYqBuiltinServerUrl;
  final base = rawBase.endsWith('/')
      ? rawBase.substring(0, rawBase.length - 1)
      : rawBase;
  final digits = deviceId.replaceAll(RegExp(r'\D'), '');
  if (digits.isEmpty) return base;
  return '$base/?id=$digits';
}

/// Self-contained, clean-room ISO/IEC 18004 QR Code (Level L, Byte Mode,
/// Versions 2–5, up to 106 UTF-8 bytes) matrix generator with zero external
/// dependencies.
class YqQrMatrix {
  const YqQrMatrix({
    required this.version,
    required this.size,
    required this.modules,
  });

  final int version;
  final int size;
  final List<bool> modules;

  static const int maxUtf8Bytes = 106;

  bool isDark(int x, int y) => modules[y * size + x];

  /// Returns `null` when [text] exceeds the Version 5 Level-L UTF-8 limit
  /// ([maxUtf8Bytes] bytes) instead of silently truncating the payload.
  static YqQrMatrix? tryEncode(String text) {
    final bytes = utf8.encode(text);
    if (bytes.length > maxUtf8Bytes) return null;
    return encode(text);
  }

  /// Encodes [text] into a scannable QR Code matrix (ECC Level L, mask 0).
  ///
  /// Throws [ArgumentError] if UTF-8 encoded [text] exceeds [maxUtf8Bytes].
  static YqQrMatrix encode(String text) {
    final dataBytes = Uint8List.fromList(utf8.encode(text));
    if (dataBytes.length > maxUtf8Bytes) {
      throw ArgumentError.value(
        dataBytes.length,
        'text',
        'QR payload exceeds max $maxUtf8Bytes UTF-8 bytes',
      );
    }
    // Capacity table for ECC Level L (single-block versions 2..5):
    // v2 (25x25): 34 data codewords, 10 ECC codewords, max 32 payload bytes
    // v3 (29x29): 55 data codewords, 15 ECC codewords, max 53 payload bytes
    // v4 (33x33): 80 data codewords, 20 ECC codewords, max 78 payload bytes
    // v5 (37x37): 108 data codewords, 26 ECC codewords, max 106 payload bytes
    final spec = _selectSpec(dataBytes.length);
    final version = spec.version;
    final size = 17 + 4 * version;
    final totalDataCw = spec.dataCodewords;
    final eccCw = spec.eccCodewords;

    // 1. Build bit stream: Mode 0100 (Byte), 8-bit length, payload, terminator, pad.
    final bits = <int>[];
    void pushBits(int value, int count) {
      for (var i = count - 1; i >= 0; i--) {
        bits.add((value >> i) & 1);
      }
    }

    pushBits(0x04, 4); // Byte mode
    final usableLen = dataBytes.length;
    pushBits(usableLen, 8);
    for (var i = 0; i < usableLen; i++) {
      pushBits(dataBytes[i], 8);
    }
    final maxDataBits = totalDataCw * 8;
    final termLen = (maxDataBits - bits.length).clamp(0, 4);
    pushBits(0, termLen);
    while (bits.length % 8 != 0) {
      bits.add(0);
    }
    final dataCw = Uint8List(totalDataCw);
    for (var i = 0; i < bits.length ~/ 8; i++) {
      var b = 0;
      for (var j = 0; j < 8; j++) {
        b = (b << 1) | bits[i * 8 + j];
      }
      dataCw[i] = b;
    }
    var padIdx = 0;
    const padBytes = [0xEC, 0x11];
    for (var i = bits.length ~/ 8; i < totalDataCw; i++) {
      dataCw[i] = padBytes[padIdx++ & 1];
    }

    // 2. Compute Reed-Solomon ECC codewords over GF(256), poly 0x11D.
    final ecc = _rsCompute(dataCw, eccCw);
    final allCw = Uint8List(totalDataCw + eccCw)
      ..setRange(0, totalDataCw, dataCw)
      ..setRange(totalDataCw, totalDataCw + eccCw, ecc);

    // 3. Place function patterns (finders, separators, timing, alignment, dark module).
    final modules = List<bool>.filled(size * size, false);
    final isFunc = List<bool>.filled(size * size, false);

    void setFunc(int x, int y, bool dark) {
      if (x < 0 || y < 0 || x >= size || y >= size) return;
      modules[y * size + x] = dark;
      isFunc[y * size + x] = true;
    }

    void drawFinder(int ox, int oy) {
      for (var dy = -1; dy <= 7; dy++) {
        for (var dx = -1; dx <= 7; dx++) {
          final x = ox + dx;
          final y = oy + dy;
          if (x < 0 || y < 0 || x >= size || y >= size) continue;
          final inOuter = dx >= 0 && dx <= 6 && dy >= 0 && dy <= 6;
          final onBorder = dx == 0 || dx == 6 || dy == 0 || dy == 6;
          final inCore = dx >= 2 && dx <= 4 && dy >= 2 && dy <= 4;
          setFunc(x, y, inOuter && (onBorder || inCore));
        }
      }
    }

    drawFinder(0, 0);
    drawFinder(size - 7, 0);
    drawFinder(0, size - 7);

    // Timing patterns
    for (var i = 8; i < size - 8; i++) {
      setFunc(i, 6, i.isEven);
      setFunc(6, i, i.isEven);
    }

    // Alignment pattern (versions 2..5 each have one alignment center at size-7, size-7)
    final alignCenter = size - 7;
    for (var dy = -2; dy <= 2; dy++) {
      for (var dx = -2; dx <= 2; dx++) {
        final dist = dx.abs() > dy.abs() ? dx.abs() : dy.abs();
        setFunc(alignCenter + dx, alignCenter + dy, dist != 1);
      }
    }

    // Reserve format info strips + fixed dark module
    for (var i = 0; i <= 8; i++) {
      if (i != 6) {
        setFunc(8, i, false);
        setFunc(i, 8, false);
      }
    }
    for (var i = 0; i < 8; i++) {
      setFunc(size - 1 - i, 8, false);
      setFunc(8, size - 1 - i, false);
    }
    setFunc(8, size - 8, true); // Dark module

    // 4. Zigzag data placement with Mask 0: (x + y) % 2 == 0.
    var bitCursor = 0;
    final totalBits = allCw.length * 8;
    var upward = true;
    for (var right = size - 1; right >= 1; right -= 2) {
      if (right == 6) right = 5; // Skip vertical timing column
      for (var step = 0; step < size; step++) {
        final y = upward ? (size - 1 - step) : step;
        for (var col = 0; col < 2; col++) {
          final x = right - col;
          if (isFunc[y * size + x]) continue;
          var bit = false;
          if (bitCursor < totalBits) {
            final byteVal = allCw[bitCursor >> 3];
            bit = ((byteVal >> (7 - (bitCursor & 7))) & 1) != 0;
            bitCursor++;
          }
          // Mask 0: invert when (x + y) is even
          if (((x + y) & 1) == 0) {
            bit = !bit;
          }
          modules[y * size + x] = bit;
        }
      }
      upward = !upward;
    }

    // 5. Write Format Info for ECC Level L (01) + Mask 0 (000) -> 0b01000.
    // Pre-computed BCH(15,5) + XOR 0x5412 = 0x77C4 (MSB first).
    const formatBits = 0x77C4;
    for (var i = 0; i <= 5; i++) {
      setFunc(8, i, ((formatBits >> i) & 1) != 0);
    }
    setFunc(8, 7, ((formatBits >> 6) & 1) != 0);
    setFunc(8, 8, ((formatBits >> 7) & 1) != 0);
    setFunc(7, 8, ((formatBits >> 8) & 1) != 0);
    for (var i = 9; i < 15; i++) {
      setFunc(14 - i, 8, ((formatBits >> i) & 1) != 0);
    }
    for (var i = 0; i < 8; i++) {
      setFunc(size - 1 - i, 8, ((formatBits >> i) & 1) != 0);
    }
    for (var i = 8; i < 15; i++) {
      setFunc(8, size - 15 + i, ((formatBits >> i) & 1) != 0);
    }

    return YqQrMatrix(version: version, size: size, modules: modules);
  }

  static ({int version, int dataCodewords, int eccCodewords}) _selectSpec(
    int byteLen,
  ) {
    if (byteLen <= 32) {
      return (version: 2, dataCodewords: 34, eccCodewords: 10);
    }
    if (byteLen <= 53) {
      return (version: 3, dataCodewords: 55, eccCodewords: 15);
    }
    if (byteLen <= 78) {
      return (version: 4, dataCodewords: 80, eccCodewords: 20);
    }
    return (version: 5, dataCodewords: 108, eccCodewords: 26);
  }

  static int _gfMul(int x, int y) {
    var z = 0;
    var a = x;
    var b = y;
    for (var i = 0; i < 8; i++) {
      if ((b & 1) != 0) z ^= a;
      final carry = (a & 0x80) != 0;
      a = (a << 1) & 0xFF;
      if (carry) a ^= 0x1D;
      b >>= 1;
    }
    return z;
  }

  static Uint8List _rsCompute(Uint8List data, int degree) {
    final gen = Uint8List(degree);
    gen[degree - 1] = 1;
    var root = 1;
    for (var i = 0; i < degree; i++) {
      for (var j = 0; j < degree; j++) {
        gen[j] = _gfMul(gen[j], root);
        if (j + 1 < degree) {
          gen[j] ^= gen[j + 1];
        }
      }
      root = _gfMul(root, 0x02);
    }
    final rem = Uint8List(degree);
    for (final b in data) {
      final factor = b ^ rem[0];
      for (var j = 0; j < degree - 1; j++) {
        rem[j] = rem[j + 1] ^ _gfMul(gen[j], factor);
      }
      rem[degree - 1] = _gfMul(gen[degree - 1], factor);
    }
    return rem;
  }
}

class _YqQrPainter extends CustomPainter {
  const _YqQrPainter({required this.matrix});

  final YqQrMatrix matrix;

  @override
  void paint(Canvas canvas, Size size) {
    final bg = Paint()..color = Colors.white;
    canvas.drawRect(Offset.zero & size, bg);

    const quietModules = 2;
    final totalModules = matrix.size + quietModules * 2;
    final cell = size.width / totalModules;
    final fg = Paint()..color = const Color(0xFF111214);

    for (var y = 0; y < matrix.size; y++) {
      for (var x = 0; x < matrix.size; x++) {
        if (matrix.isDark(x, y)) {
          canvas.drawRect(
            Rect.fromLTWH(
              (x + quietModules) * cell,
              (y + quietModules) * cell,
              cell + 0.35,
              cell + 0.35,
            ),
            fg,
          );
        }
      }
    }
  }

  @override
  bool shouldRepaint(covariant _YqQrPainter oldDelegate) =>
      oldDelegate.matrix != matrix;
}

/// Modal dialog presenting a scannable QR code that opens the official YQdesk
/// Web Portal pre-filled with this device's 9-digit ID.
class YqQrConnectDialog extends StatefulWidget {
  const YqQrConnectDialog({
    super.key,
    required this.deviceName,
    required this.deviceId,
    required this.serverUrl,
  });

  final String deviceName;
  final String deviceId;
  final String serverUrl;

  @override
  State<YqQrConnectDialog> createState() => _YqQrConnectDialogState();
}

class _YqQrConnectDialogState extends State<YqQrConnectDialog> {
  bool _copied = false;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final url = buildQrConnectUrl(
      serverUrl: widget.serverUrl,
      deviceId: widget.deviceId,
    );
    final matrix = YqQrMatrix.tryEncode(url);

    return Dialog(
      key: const Key('assist_qr_dialog'),
      backgroundColor: p.cardBg,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(18),
        side: BorderSide(color: p.border, width: 1.0),
      ),
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 360),
        child: SingleChildScrollView(
          padding: const EdgeInsets.all(20),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              Row(
                children: [
                  Icon(Icons.qr_code_2_rounded, size: 20, color: p.navActiveFg),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      '扫码获取设备号',
                      style: TextStyle(
                        color: p.textPrimary,
                        fontSize: 16,
                        fontWeight: FontWeight.w800,
                      ),
                    ),
                  ),
                  IconButton(
                    key: const Key('assist_qr_close_btn'),
                    onPressed: () => Navigator.of(context).pop(),
                    icon: Icon(Icons.close_rounded, color: p.textSecondary),
                    visualDensity: VisualDensity.compact,
                  ),
                ],
              ),
              const SizedBox(height: 10),
              if (matrix != null)
                Container(
                  padding: const EdgeInsets.all(12),
                  decoration: BoxDecoration(
                    color: Colors.white,
                    borderRadius: BorderRadius.circular(14),
                    border: Border.all(color: p.border),
                  ),
                  child: SizedBox(
                    width: 196,
                    height: 196,
                    child: CustomPaint(
                      key: const Key('assist_qr_canvas'),
                      painter: _YqQrPainter(matrix: matrix),
                    ),
                  ),
                )
              else
                Container(
                  key: const Key('assist_qr_too_long_fallback'),
                  width: double.infinity,
                  padding: const EdgeInsets.all(14),
                  decoration: BoxDecoration(
                    color: p.cardSubtleBg,
                    borderRadius: BorderRadius.circular(12),
                    border: Border.all(color: p.border),
                  ),
                  child: Text(
                    '当前服务器链接超过二维码最大容量（${YqQrMatrix.maxUtf8Bytes} 字节），请直接复制下方设备号链接。',
                    textAlign: TextAlign.center,
                    style: TextStyle(
                      color: p.textSecondary,
                      fontSize: 12,
                      height: 1.45,
                    ),
                  ),
                ),
              const SizedBox(height: 12),
              Text(
                widget.deviceName.isNotEmpty
                    ? '${widget.deviceName} · ID ${widget.deviceId}'
                    : '设备 ID ${widget.deviceId}',
                style: YqTheme.monoStyle(
                  color: p.textPrimary,
                  fontSize: 13,
                  fontWeight: FontWeight.w700,
                ),
              ),
              const SizedBox(height: 6),
              Text(
                '扫码后复制设备号，在 YQdesk 客户端连接。二维码不含验证码。',
                textAlign: TextAlign.center,
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 12,
                  height: 1.45,
                ),
              ),
              const SizedBox(height: 10),
              Container(
                width: double.infinity,
                padding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 7,
                ),
                decoration: BoxDecoration(
                  color: p.cardSubtleBg,
                  borderRadius: BorderRadius.circular(8),
                  border: Border.all(color: p.border),
                ),
                child: Text(
                  url,
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                  style: YqTheme.monoStyle(
                    color: p.textSecondary,
                    fontSize: 11.5,
                  ),
                ),
              ),
              const SizedBox(height: 14),
              SizedBox(
                width: double.infinity,
                child: FilledButton.icon(
                  key: const Key('assist_qr_copy_url_btn'),
                  onPressed: () {
                    Clipboard.setData(ClipboardData(text: url));
                    setState(() => _copied = true);
                  },
                  icon: Icon(
                    _copied ? Icons.check_rounded : Icons.copy_rounded,
                    size: 16,
                  ),
                  label: Text(_copied ? '已复制设备号链接' : '复制设备号链接'),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
