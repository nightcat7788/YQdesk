import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

const _pending = YqCommandResult(
  ok: true,
  message: '已暂停自动恢复，请确认原显示器已连接后手动重试',
  raw: {
    'supported': true,
    'pending': true,
    'canRetry': true,
    'failedAttempts': 5,
    'paused': true,
  },
);
const _running = YqCommandResult(
  ok: true,
  message: '正在恢复本机显示布局',
  raw: {'supported': true, 'pending': true, 'busy': true, 'canRetry': false},
);

void main() {
  final windows = TargetPlatformVariant.only(TargetPlatform.windows);
  final retry = find.byKey(const Key('display_recovery_retry'));
  final banner = find.byKey(const Key('display_recovery_banner'));
  late YqFfiBridge bridge;
  late YqCommandResult status;
  late YqCommandResult response;

  List<String> commands() => bridge.mockDispatchedCommands
      .map((c) => c['op'] as String)
      .where((op) => op.contains('display_recovery'))
      .toList();

  Future<void> tap(WidgetTester tester, Finder finder) async {
    await tester.ensureVisible(finder);
    await tester.pumpAndSettle();
    await tester.tap(finder);
    await tester.pumpAndSettle();
  }

  Future<void> open(
    WidgetTester tester, [
    YqCommandResult initial = _pending,
  ]) async {
    status = initial;
    response = _running;
    bridge = YqFfiBridge.mock()
      ..mockDisplayRecovery = (op) =>
          op == 'retry_display_recovery' ? response : status;
    addTearDown(bridge.dispose);
    tester.view.physicalSize = const Size(1200, 850);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tester.pumpAndSettle();
    await tap(tester, find.byKey(const Key('nav_item_settings')));
  }

  testWidgets(
    'Windows checks are read-only and offer retry only for a recoverable record',
    (tester) async {
      await open(tester, const YqCommandResult(ok: false, message: '未知命令'));
      expect(commands(), ['display_recovery_status']);
      expect(banner, findsNothing);
      final refresh = find.byKey(const Key('vdd_refresh_btn'));
      status = const YqCommandResult(
        ok: true,
        raw: {'supported': true, 'pending': false},
      );
      await tap(tester, refresh);
      expect(banner, findsNothing);

      status = const YqCommandResult(
        ok: true,
        message: '显示布局记录不可读',
        raw: {'supported': true, 'pending': true, 'canRetry': false},
      );
      await tap(tester, refresh);
      expect(find.text('显示布局记录不可读'), findsOneWidget);
      expect(retry, findsNothing);

      status = _pending;
      await tap(tester, refresh);
      expect(find.textContaining('已失败 5 次'), findsOneWidget);
      expect(find.text(_pending.message), findsOneWidget);
      await tap(tester, retry);
      await tap(tester, find.text('取消'));
      expect(commands(), List.filled(4, 'display_recovery_status'));
    },
    variant: windows,
  );

  testWidgets(
    'accepted recovery waits for readback, stops polling and removes the action',
    (tester) async {
      await open(tester);
      await tap(tester, retry);
      status = _running;
      await tap(tester, find.byKey(const Key('display_recovery_confirm')));
      expect(
        commands().where((op) => op == 'retry_display_recovery'),
        hasLength(1),
      );
      expect(find.text(_running.message), findsOneWidget);
      expect(retry, findsNothing);
      status = const YqCommandResult(
        ok: true,
        message: '已回读确认原始显示布局',
        raw: {'supported': true, 'pending': false, 'restored': true},
      );
      await tester.pump(const Duration(milliseconds: 410));
      await tester.pumpAndSettle();
      expect(find.text(status.message), findsOneWidget);
      expect(banner, findsNothing);
      final count = commands().length;
      await tester.pump(const Duration(seconds: 1));
      expect(commands(), hasLength(count));
    },
    variant: windows,
  );

  testWidgets(
    'rejected recovery shows the reason and rechecks after control ends',
    (tester) async {
      await open(tester);
      await tap(tester, retry);
      response = const YqCommandResult(
        ok: false,
        message: '本机正在被远程控制，请在会话结束后重试',
        raw: {'supported': true, 'pending': true, 'canRetry': false},
      );
      await tap(tester, find.byKey(const Key('display_recovery_confirm')));
      expect(find.text(response.message), findsOneWidget);
      expect(retry, findsNothing);
      bridge.setMockState(bridge.state.copyWith(beingControlled: true));
      await tester.pumpAndSettle();
      expect(retry, findsNothing);
      bridge.setMockState(bridge.state.copyWith(beingControlled: false));
      await tester.pumpAndSettle();
      expect(retry, findsOneWidget);
      expect(
        commands().where((op) => op == 'retry_display_recovery'),
        hasLength(1),
      );
    },
    variant: windows,
  );

  testWidgets(
    'failed readback keeps the record and waits for another explicit attempt',
    (tester) async {
      await open(tester, _running);
      status = const YqCommandResult(
        ok: true,
        message: '显示布局尚未恢复，请检查原显示器',
        raw: {
          'supported': true,
          'pending': true,
          'canRetry': true,
          'paused': true,
          'failedAttempts': 6,
        },
      );
      await tester.pump(const Duration(milliseconds: 410));
      await tester.pumpAndSettle();
      expect(retry, findsOneWidget);
      expect(find.textContaining('已失败 6 次'), findsOneWidget);
      expect(find.text('已暂停自动恢复。${status.message}'), findsOneWidget);
      final count = commands().length;
      await tester.pump(const Duration(seconds: 1));
      expect(commands(), hasLength(count));
      expect(commands(), isNot(contains('retry_display_recovery')));
    },
    variant: windows,
  );

  testWidgets(
    'starting a controlled session invalidates an open confirmation',
    (tester) async {
      await open(tester);
      await tap(tester, retry);
      bridge.setMockState(bridge.state.copyWith(beingControlled: true));
      await tester.pumpAndSettle();
      await tap(tester, find.byKey(const Key('display_recovery_confirm')));
      expect(commands(), isNot(contains('retry_display_recovery')));
      expect(retry, findsNothing);
    },
    variant: windows,
  );

  testWidgets('leaving general settings stops watching a running recovery', (
    tester,
  ) async {
    await open(tester, _running);
    await tap(tester, find.byKey(const Key('settings_tab_machine')));
    final count = commands().length;
    await tester.pump(const Duration(seconds: 1));
    expect(commands(), hasLength(count));
  }, variant: windows);

  testWidgets('Mac never queries or offers Windows recovery', (tester) async {
    await open(tester);
    await tap(tester, find.byKey(const Key('vdd_refresh_btn')));
    expect(commands(), isEmpty);
    expect(banner, findsNothing);
    expect(retry, findsNothing);
  }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));
}
