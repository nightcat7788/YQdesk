import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/widgets/qr_connect_dialog.dart';

void main() {
  test('YqQrMatrix encodes URLs cleanly with valid ISO finder patterns', () {
    final url = buildQrConnectUrl(
      serverUrl: 'https://desktop.homedns.net/',
      deviceId: '482 910 635',
    );
    expect(url, 'https://desktop.homedns.net/?id=482910635');

    final matrix = YqQrMatrix.encode(url);
    expect(matrix.version, inInclusiveRange(2, 5));
    expect(matrix.size, 17 + 4 * matrix.version);
    expect(matrix.modules.length, matrix.size * matrix.size);

    // Top-left 7x7 finder outer border and 3x3 center core must be dark.
    expect(matrix.isDark(0, 0), isTrue);
    expect(matrix.isDark(6, 0), isTrue);
    expect(matrix.isDark(0, 6), isTrue);
    expect(matrix.isDark(3, 3), isTrue);
    // White ring inside finder pattern.
    expect(matrix.isDark(1, 1), isFalse);
    expect(matrix.isDark(5, 5), isFalse);
    // Fixed dark module at (8, size - 8).
    expect(matrix.isDark(8, matrix.size - 8), isTrue);
  });

  test('YqQrMatrix rejects >106 UTF-8 byte payloads instead of truncating', () {
    final tooLong = 'https://desktop.homedns.net/${'a' * 100}';
    expect(YqQrMatrix.tryEncode(tooLong), isNull);
    expect(() => YqQrMatrix.encode(tooLong), throwsArgumentError);

    // Multi-byte UTF-8 counts UTF-8 bytes, not UTF-16 code units.
    final cjkTooLong = 'https://desktop.homedns.net/${'中' * 30}';
    expect(YqQrMatrix.tryEncode(cjkTooLong), isNull);
  });

  testWidgets(
    'AssistScreen QR quick-connect modal renders scannable canvas and fits 360x800 and 1280x800',
    (tester) async {
      for (final viewport in const [Size(360, 800), Size(1280, 800)]) {
        tester.view.physicalSize = viewport;
        tester.view.devicePixelRatio = 1.0;

        final bridge = YqFfiBridge.mock();
        await tester.pumpWidget(YqDeskApp(bridge: bridge));
        await tester.pumpAndSettle();

        expect(find.byKey(const Key('assist_share_create_btn')), findsNothing);
        expect(find.text('扫码快连'), findsNothing);
        expect(find.byKey(const Key('assist_qr_btn')), findsOneWidget);
        await tester.ensureVisible(find.byKey(const Key('assist_qr_btn')));
        await tester.tap(find.byKey(const Key('assist_qr_btn')));
        await tester.pumpAndSettle();

        expect(find.byKey(const Key('assist_qr_dialog')), findsOneWidget);
        expect(find.byKey(const Key('assist_qr_canvas')), findsOneWidget);
        expect(find.textContaining('?id=482910635'), findsOneWidget);

        await tester.tap(find.byKey(const Key('assist_qr_copy_url_btn')));
        await tester.pumpAndSettle();
        expect(find.text('已复制设备号链接'), findsOneWidget);

        await tester.tap(find.byKey(const Key('assist_qr_close_btn')));
        await tester.pumpAndSettle();
        expect(find.byKey(const Key('assist_qr_dialog')), findsNothing);
        expect(tester.takeException(), isNull);

        bridge.dispose();
        await tester.pumpWidget(const SizedBox.shrink());
        await tester.pumpAndSettle();
      }
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    },
  );
}
