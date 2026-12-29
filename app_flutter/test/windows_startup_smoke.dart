// Run explicitly after building the Windows Rust client. This checks the
// shipping library instead of a stub, in a new, isolated user profile.
import 'dart:ffi';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';

void main() {
  testWidgets(
    'the release DLL boots into setup and stays there after restart',
    (tester) async {
      final systemRoot = Platform.environment['YQDESK_PROGRAM_DATA'];
      if (systemRoot == null ||
          systemRoot.isEmpty ||
          FileSystemEntity.typeSync(systemRoot) !=
              FileSystemEntityType.notFound) {
        fail(
          'Set YQDESK_PROGRAM_DATA to a fresh temporary path for this test.',
        );
      }
      final profile = Directory.systemTemp.createTempSync('yqdesk-startup-');
      addTearDown(() => profile.deleteSync(recursive: true));
      final dll = DynamicLibrary.open(
        File('../target/release/yq_ffi.dll').absolute.path,
      );
      for (var launch = 0; launch < 2; launch++) {
        final bridge = YqFfiBridge.fromNativeLibrary(
          dll,
          dataDir: profile.path,
        );
        try {
          expect(bridge.isNative, isTrue);
          expect(bridge.state.needsAccessSetup, isTrue);
          expect(bridge.state.allowRemote, isFalse);
          expect(bridge.state.ticket, isEmpty);
          await tester.pumpWidget(YqDeskApp(bridge: bridge));
          await tester.pumpAndSettle();
          expect(find.byKey(const Key('access_setup')), findsOneWidget);
          expect(find.byKey(const Key('partner_id_field')), findsNothing);
        } finally {
          await tester.pumpWidget(const SizedBox.shrink());
          bridge.dispose();
        }
      }
    },
  );
}
