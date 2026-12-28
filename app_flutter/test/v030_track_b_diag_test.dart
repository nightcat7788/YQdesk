import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';

void main() {
  testWidgets(
    'Settings > About exports redacted diagnostic bundle and offers Open Location with zero overflow at 360x800',
    (tester) async {
      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Navigate to Settings -> About tab.
      await tester.tap(find.text('设置').first);
      await tester.pumpAndSettle();
      await tester.ensureVisible(find.text('关于').first);
      await tester.tap(find.text('关于').first);
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('settings_export_diag_btn')), findsOneWidget);
      await tester.ensureVisible(
        find.byKey(const Key('settings_export_diag_btn')),
      );
      await tester.tap(find.byKey(const Key('settings_export_diag_btn')));
      await tester.pumpAndSettle();

      expect(
        bridge.mockDispatchedCommands.any(
          (cmd) => cmd['op'] == 'export_diagnostic_bundle',
        ),
        isTrue,
      );
      expect(
        find.byKey(const Key('settings_diag_result_banner')),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('settings_open_diag_loc_btn')),
        findsOneWidget,
      );
      expect(tester.takeException(), isNull);
    },
  );
}
