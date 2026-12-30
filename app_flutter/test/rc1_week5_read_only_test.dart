import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

const _macReason = 'Mac 当前仅允许观看。请在该 Mac 的 YQdesk 权限面板中允许辅助功能后重新连接。';
const _desktop = YqSessionState(
  phase: YqSessionPhase.connected,
  peerLabel: 'Mac Studio',
  width: 1920,
  height: 1080,
  hudPathKind: 'lan',
);

Future<YqFfiBridge> _open(WidgetTester tester, YqState state) async {
  tester.view.physicalSize = const Size(360, 800);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final bridge = YqFfiBridge.mock(initialState: state);
  addTearDown(bridge.dispose);
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pump();
  return bridge;
}

void main() {
  testWidgets(
    'the first connected snapshot explains limited Mac access without obscuring the route',
    (tester) async {
      final bridge = await _open(
        tester,
        YqState(session: _desktop.copyWith(readOnly: true, notice: _macReason)),
      );
      final notice = find.text(_macReason);
      expect(notice, findsOneWidget);
      expect(
        tester.getBottomLeft(notice).dy,
        lessThan(tester.getTopLeft(find.text('已连接 · 局域网直连')).dy),
      );
      await tester.pump(const Duration(seconds: 4));
      bridge.setMockState(
        bridge.state.copyWith(
          session: bridge.state.session.copyWith(frameSeq: 42),
        ),
      );
      await tester.pump();
      await tester.pump();
      expect(notice, findsNothing);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'a negotiated downgrade shows once and disappears on restored control',
    (tester) async {
      final bridge = await _open(tester, const YqState(session: _desktop));
      final banner = find.byKey(const Key('stream_toast_banner'));
      expect(banner, findsNothing);
      bridge.setMockState(
        bridge.state.copyWith(session: _desktop.copyWith(readOnly: true)),
      );
      await tester.pump();
      await tester.pump();
      expect(find.textContaining('仅允许观看'), findsOneWidget);
      bridge.setMockState(bridge.state.copyWith(session: _desktop));
      await tester.pump();
      expect(banner, findsNothing);
    },
  );

  testWidgets(
    'an incoming session alone does not imply keyboard and mouse access',
    (tester) async {
      await _open(tester, const YqState(beingControlled: true));
      expect(find.text('本机有远程协助会话正在进行'), findsOneWidget);
      expect(find.textContaining('协助控制中'), findsNothing);
      expect(tester.takeException(), isNull);
    },
  );
}
