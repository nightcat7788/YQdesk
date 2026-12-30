import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

const events = [
  {'stage': 'started', 'elapsedMs': 0},
  {'stage': 'checking', 'elapsedMs': 2},
  {
    'stage': 'unavailable',
    'elapsedMs': 3,
    'route': 'lan',
    'reason': 'no_lan_address',
  },
  {'stage': 'candidate', 'elapsedMs': 5, 'route': 'gnb'},
  {'stage': 'authorizing', 'elapsedMs': 7},
  {'stage': 'authorized', 'elapsedMs': 129},
  {'stage': 'selected', 'elapsedMs': 129, 'route': 'gnb'},
  {'stage': 'first_frame', 'elapsedMs': 201},
  {'stage': 'first_input', 'elapsedMs': 912},
];

Map<String, Object> data(List<Object> items) => {
  'attemptId': 'fefc30a1',
  'events': items,
};

YqConnectionTrace trace(List<Object> items) =>
    YqConnectionTrace.tryParse(data(items))!;

void main() {
  test('only a selected route is evidence, including after a retry', () {
    expect(trace(events.take(6).toList()).selectedRoute, isNull);
    expect(trace(events).selectedRoute, YqSessionRoute.gnb);
    final lost = [
      ...events,
      {'stage': 'disconnected', 'elapsedMs': 1112, 'reason': 'connection_lost'},
    ];
    expect(trace(lost).selectedRoute, isNull);
    final retry = [
      ...lost,
      {'stage': 'retrying', 'elapsedMs': 1201},
      {'stage': 'candidate', 'elapsedMs': 1251, 'route': 'lan'},
      {'stage': 'recovered', 'elapsedMs': 1570},
    ];
    expect(trace(retry).selectedRoute, isNull);
    expect(trace(retry).summary, '线路待确认 · 连接恢复');
    expect(
      trace([
        ...retry,
        {'stage': 'selected', 'elapsedMs': 1571, 'route': 'lan'},
      ]).selectedRoute,
      YqSessionRoute.lan,
    );
    expect(
      trace([
        ...events,
        {'stage': 'selected', 'elapsedMs': 986, 'route': 'relay'},
      ]).summary,
      '线路待确认',
    );
  });

  test('failure summaries distinguish directory, GNB lease, authorization and decode', () {
    for (final entry in {
      'directory_unavailable': '目录服务不可用',
      'no_lan_address': '未找到同网段地址',
      'gnb_not_running': 'GNB 未运行',
      'gnb_lease_invalid': 'GNB 地址租约缺失或已失效',
      'permission_denied': '授权未通过',
      'decode_failed': '画面解码失败',
    }.entries) {
      final failed = trace([
        events.first,
        {'stage': 'failed', 'elapsedMs': 2, 'reason': entry.key},
      ]);
      expect(failed.summary, '连接失败 · ${entry.value}');
      expect(failed.selectedRoute, isNull);
    }
  });

  test(
    'legacy and malformed traces stay unknown, copied state preserves events',
    () {
      expect(YqState.fromJson({}).connectionTrace, isNull);
      for (final raw in [
        'not a trace',
        null,
        data([]),
        {...data(events), 'attemptId': '123456789'},
        {...data(events), 'attemptId': 'fefc30a1\n'},
        data([
          {'elapsedMs': -1},
        ]),
        data([
          {'elapsedMs': '0'},
        ]),
        data(events.reversed.toList()),
        data(List.filled(65, events.first)),
      ]) {
        expect(
          YqState.fromJson({'connectionTrace': raw}).connectionTrace,
          isNull,
        );
      }
      expect(trace(List.filled(64, events.first)).events, hasLength(64));
      final state = YqState.fromJson({'connectionTrace': data(events)});
      final record = state.connectionTrace!;
      expect(record, trace(events));
      expect(record.hashCode, trace(events).hashCode);
      expect(record, isNot(trace(events.take(8).toList())));
      expect(record.events.clear, throwsUnsupportedError);
      expect(
        state
            .copyWith(session: state.session.copyWith(rttMs: 12))
            .connectionTrace,
        same(record),
      );
      expect(
        state.copyWith(clearConnectionTrace: true).connectionTrace,
        isNull,
      );
    },
  );

  test(
    'unknown fields, reason codes and routes never escape into diagnostics',
    () {
      final dirty = YqConnectionTrace.tryParse({
        ...data([
          ...events,
          {
            'stage': '123456789',
            'route': '192.168.31.1',
            'reason': 'password123',
            'elapsedMs': 913,
            'message': 'file.pdf',
          },
        ]),
        'ip': '10.199.0.2',
      })!;
      expect(dirty.events.last.description, '阶段待确认 · 原因待确认');
      expect(dirty.summary, '线路待确认 · 原因待确认');
      expect(
        jsonDecode(dirty.report),
        data([
          ...events,
          {'stage': 'unknown', 'elapsedMs': 913, 'reason': 'unknown'},
        ]),
      );
    },
  );

  for (final (size, mode) in [
    (const Size(320, 800), ThemeMode.dark),
    (const Size(1280, 820), ThemeMode.light),
  ]) {
    testWidgets('local preview and explicit copy at ${size.width}', (
      tester,
    ) async {
      tester.view.physicalSize = size;
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);
      final copied = <String>[];
      final messenger = tester.binding.defaultBinaryMessenger;
      messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
        if (call.method == 'Clipboard.setData') {
          copied.add(call.arguments['text']);
        }
        return null;
      });
      addTearDown(
        () => messenger.setMockMethodCallHandler(SystemChannels.platform, null),
      );

      Future<void> tap(Finder target) async {
        await tester.ensureVisible(target);
        await tester.pumpAndSettle();
        await tester.tap(target);
        await tester.pumpAndSettle();
      }

      await tester.pumpWidget(
        YqDeskApp(bridge: bridge, initialThemeMode: mode),
      );
      await tester.pumpAndSettle();
      await tap(
        size.width < 760
            ? find.descendant(
                of: find.byKey(const Key('mobile_navigation_bar')),
                matching: find.text('设置'),
              )
            : find.byKey(const Key('nav_item_settings')),
      );
      await tap(find.byKey(const Key('settings_tab_network')));
      expect(find.text('最近一次连接 · 待确认'), findsOneWidget);
      final copy = find.byKey(const Key('copy_connection_trace'));
      expect(copy, findsNothing);
      tester.platformDispatcher.textScaleFactorTestValue = 1.35;
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      bridge.setMockState(
        bridge.state.copyWith(connectionTrace: trace(events)),
      );
      await tester.pumpAndSettle();
      expect(find.text('GNB 跨网 · 对端已确认首次输入'), findsOneWidget);
      expect(find.text('201 ms'), findsNothing);
      await tap(find.text('最近一次连接'));
      expect(find.text('线路已确认 · GNB 跨网'), findsOneWidget);
      expect(find.text('线路不可用 · 局域网直连 · 未找到同网段地址'), findsOneWidget);
      expect(find.text('首帧已提交至显示层'), findsOneWidget);
      expect(find.text('201 ms'), findsOneWidget);
      expect(find.text('912 ms'), findsOneWidget);
      expect(copied, isEmpty);
      await tap(copy);
      expect(jsonDecode(copied.single), data(events));
      expect(tester.takeException(), isNull);
    });
  }
}
