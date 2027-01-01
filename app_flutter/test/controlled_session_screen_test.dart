import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

Finder key(String name) => find.byKey(Key(name));

YqState incoming({bool view = false, int offset = 0}) => YqState.fromJson({
  'beingControlled': true,
  'controlledSession': {
    'peerLabel': '工作笔记本',
    'startedAtMs': DateTime.now().millisecondsSinceEpoch - 94000 + offset,
    'sameAccount': !view,
    'readOnly': view,
  },
});

Future<YqFfiBridge> open(WidgetTester tester, Size size) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final bridge = YqFfiBridge.mock(initialState: const YqState());
  addTearDown(bridge.dispose);
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pumpAndSettle();
  return bridge;
}

void main() {
  testWidgets(
    'an incoming controller expands once and preserves the page underneath',
    (tester) async {
      final bridge = await open(tester, const Size(920, 680));
      await tester.tap(key('nav_item_settings'));
      await tester.pumpAndSettle();
      final live = incoming();
      bridge.setMockState(live);
      await tester.pumpAndSettle();
      expect(find.text('本机被控中'), findsOneWidget);
      expect(find.text('本账号设备'), findsOneWidget);
      expect(find.text('工作笔记本'), findsOneWidget);
      expect(find.text('远程控制'), findsOneWidget);
      final clock = tester.widget<Text>(key('controlled_elapsed')).data!;
      expect(clock, matches(r'^00:01:\d\d$'));
      await tester.tap(key('controlled_collapse'));
      await tester.pumpAndSettle();
      bridge.setMockState(live.copyWith(footerStatus: '在线'));
      await tester.pump();
      expect(key('controlled_expand'), findsOneWidget);
      expect(key('settings_tab_machine'), findsOneWidget);
      await tester.tap(key('controlled_expand'));
      await tester.pumpAndSettle();
      await tester.tap(key('controlled_disconnect'));
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.last['op'], 'disconnect_controlled');
      expect(bridge.state.beingControlled, isFalse);
      expect(bridge.state.controlledSession, isNull);
      expect(key('settings_tab_machine'), findsOneWidget);
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'a different viewer reopens details, old buttons cannot affect it',
    (tester) async {
      final bridge = await open(tester, const Size(920, 680));
      bridge.setMockState(incoming());
      await tester.pumpAndSettle();
      final stale = tester
          .widget<OutlinedButton>(key('controlled_disconnect'))
          .onPressed!;
      await tester.tap(key('controlled_collapse'));
      await tester.pumpAndSettle();
      bridge.setMockState(incoming(view: true, offset: 30000));
      await tester.pumpAndSettle();
      stale();
      expect(bridge.state.beingControlled, isTrue);
      expect(find.text('仅观看'), findsOneWidget);
      expect(find.text('本账号设备'), findsNothing);
      expect(find.text('本机被控中'), findsNothing);
      await tester.tap(key('controlled_disconnect_all'));
      await tester.pumpAndSettle();
      expect(
        bridge.mockDispatchedCommands.where((c) => c['op'] == 'disconnect_all'),
        isEmpty,
      );
      expect(key('controlled_session_screen'), findsNothing);
    },
  );

  testWidgets(
    'narrow screens show real incoming progress and clear it at disconnect',
    (tester) async {
      final bridge = await open(tester, const Size(360, 640));
      final state = incoming();
      bridge.setMockState(state);
      await tester.pumpAndSettle();
      await tester.tap(key('controlled_collapse'));
      await tester.pumpAndSettle();
      await tester.tap(key('controlled_expand'));
      await tester.pumpAndSettle();
      bridge.setMockState(
        state.copyWith(
          controlledTransfers: const [
            YqTransferItem(
              id: 'copy1',
              name: '需求文档.pdf',
              size: 20000,
              doneBytes: 5000,
              progress: 0.25,
              state: YqTransferState.transferring,
            ),
          ],
        ),
      );
      await tester.pump();
      expect(key('transfer_progress_window'), findsOneWidget);
      expect(find.textContaining('需求文档.pdf'), findsWidgets);
      bridge.setMockState(state.copyWith(beingControlled: false));
      await tester.pumpAndSettle();
      expect(key('transfer_progress_window'), findsNothing);
      expect(key('controlled_session_screen'), findsNothing);
      expect(tester.takeException(), isNull);
    },
  );

  test('incoming file names belong only to the current control grant', () {
    final state = incoming().copyWith(
      controlledTransfers: const [
        YqTransferItem(id: 'previous', name: 'a.pdf'),
      ],
    );
    expect(state.controlledTransfers, hasLength(1));
    for (final next in [incoming(view: true), incoming(offset: 30000)]) {
      expect(
        state
            .copyWith(controlledSession: next.controlledSession)
            .controlledTransfers,
        isEmpty,
      );
    }
    expect(
      YqState.fromJson({
        'beingControlled': true,
        'controlledSession': {'readOnly': true},
        'controlledTransfers': [
          {'id': 'previous'},
        ],
      }).controlledTransfers,
      isEmpty,
    );
  });

  test('stale service details never mark an idle client as controlled', () {
    final state = YqState.fromJson({
      'beingControlled': false,
      'controlledSession': {'peerLabel': '已断开', 'startedAtMs': 100},
      'controlledTransfers': [
        {'id': 'previous'},
      ],
    });
    expect(state.controlledSession, isNull);
    expect(state.controlledTransfers, isEmpty);
  });
}
