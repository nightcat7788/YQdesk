import 'dart:async';
import 'dart:ffi' as ffi;
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/screens/home_shell.dart';
import 'package:yqdesk_flutter/src/screens/startup_error_screen.dart';

class _VideoChannel extends YqVideoTextureChannel {
  int disposals = 0;

  @override
  void dispose() {
    disposals++;
    super.dispose();
  }
}

void main() {
  final retry = find.byKey(const Key('startup_retry_button'));
  final copy = find.byKey(const Key('startup_copy_button'));

  testWidgets('Android requires an app directory before native startup', (
    tester,
  ) async {
    const channel = MethodChannel('com.yqdesk/video_texture');
    final messenger = tester.binding.defaultBinaryMessenger;
    String? directory;
    messenger.setMockMethodCallHandler(channel, (call) async {
      expect(call.method, 'getDataDirectory');
      return directory;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
    for (final invalid in [null, '', '/', 'relative']) {
      directory = invalid;
      await expectLater(
        YqVideoTextureChannel.androidDataDirectory(),
        throwsA(YqStartupFailure.initializationFailed),
      );
    }
    directory = '/data/user/0/test.app/no_backup/YQdesk';
    expect(await YqVideoTextureChannel.androidDataDirectory(), directory);
  });

  testWidgets('startup waits for the real bridge and releases a late result', (
    tester,
  ) async {
    final pending = Completer<YqFfiBridge>();
    final channel = _VideoChannel();
    await tester.pumpWidget(YqDeskApp(createBridge: () => pending.future));
    expect(find.byKey(const Key('startup_pending')), findsOneWidget);
    expect(find.byType(MaterialApp), findsNothing);
    expect(find.byType(Navigator), findsNothing);
    expect(find.byType(HomeShell), findsNothing);
    expect(find.byKey(const Key('partner_id_field')), findsNothing);
    await tester.pumpWidget(const SizedBox.shrink());
    pending.complete(YqFfiBridge.mock(videoTextureChannel: channel));
    await tester.pumpAndSettle();
    expect(channel.disposals, 1);
    expect(tester.takeException(), isNull);
  });

  testWidgets('async loading failure and retry never overlap', (tester) async {
    var starts = 0;
    final first = Completer<YqFfiBridge>();
    final second = Completer<YqFfiBridge>();
    await tester.pumpWidget(
      YqDeskApp(
        createBridge: () {
          starts++;
          return starts == 1 ? first.future : second.future;
        },
      ),
    );
    first.completeError(YqStartupFailure.libraryUnavailable);
    await tester.pumpAndSettle();
    expect(find.text('YQ-101'), findsOneWidget);
    final onRetry = tester.widget<FilledButton>(retry).onPressed!;
    onRetry();
    onRetry();
    await tester.pump();
    expect(starts, 2);
    expect(find.byType(HomeShell), findsNothing);
    second.complete(YqFfiBridge.mock());
    await tester.pumpAndSettle();
    expect(find.byType(HomeShell), findsOneWidget);
    expect(find.byType(YqStartupErrorScreen), findsNothing);
    expect(starts, 2);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  test('missing and incompatible modules never create an offline bridge', () {
    expect(
      () => YqFfiBridge.fromNativeLibrary(null),
      throwsA(YqStartupFailure.libraryUnavailable),
    );
    // flutter_tester does not export the YQdesk ABI. No real DLL is loaded.
    expect(
      () => YqFfiBridge.fromNativeLibrary(ffi.DynamicLibrary.executable()),
      throwsA(YqStartupFailure.incompatibleLibrary),
    );
  });

  test(
    'snapshot requires a session and access flags, but ID may be pending',
    () {
      for (final raw in [
        '{',
        '{}',
        'null',
        '{"deviceId": "123456789", "allowRemote": true, "beingControlled": false}',
        '{"deviceId": "", "session": {"phase":"idle"}}',
        '{"deviceId": "", "session": {}, "allowRemote": false, "beingControlled": false}',
        '{"deviceId": "", "session": {"phase":"idle"}, "allowRemote": false, "beingControlled": false}',
      ]) {
        expect(
          () => YqFfiBridge.decodeNativeSnapshot(raw),
          throwsA(YqStartupFailure.invalidState),
        );
      }
      final pending = YqFfiBridge.decodeNativeSnapshot(
        '{"deviceId": "", "session": {"phase":"idle"}, "allowRemote": false, "needsAccessSetup": true, "beingControlled": false}',
      );
      expect(pending.deviceId, isEmpty);
      expect(pending.allowRemote, isFalse);
      expect(pending.needsAccessSetup, isTrue);
      expect(pending.session.isActive, isFalse);
    },
  );

  testWidgets('no sample device or secrets appear in recovery or clipboard', (
    tester,
  ) async {
    String? copied;
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') {
        copied = (call.arguments as Map)['text'] as String;
      }
      return null;
    });
    addTearDown(
      () => messenger.setMockMethodCallHandler(SystemChannels.platform, null),
    );
    await tester.pumpWidget(
      YqDeskApp(
        createBridge: () => throw StateError('/private/dir?code=private-code'),
      ),
    );
    await tester.pumpAndSettle();
    expect(find.byType(HomeShell), findsNothing);
    expect(find.textContaining('private'), findsNothing);
    expect(find.text('YQ-103'), findsOneWidget);
    await tester.tap(copy);
    await tester.pumpAndSettle();
    expect(
      copied,
      'YQdesk · ${Platform.operatingSystem} · YQ-103 · 远程连接组件启动失败',
    );
    expect(find.text('已复制错误信息'), findsOneWidget);
  });

  testWidgets(
    'retry is single flight and disposes its successful bridge once',
    (tester) async {
      var starts = 0;
      final channel = _VideoChannel();
      await tester.pumpWidget(
        YqDeskApp(
          createBridge: () {
            starts++;
            if (starts == 1) throw YqStartupFailure.libraryUnavailable;
            if (starts == 2) throw YqStartupFailure.invalidState;
            return YqFfiBridge.mock(videoTextureChannel: channel);
          },
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('YQ-101'), findsOneWidget);
      final onRetry = tester.widget<FilledButton>(retry).onPressed!;
      onRetry();
      onRetry();
      await tester.pumpAndSettle();
      expect(starts, 2);
      expect(find.text('YQ-104'), findsOneWidget);
      await tester.tap(retry);
      await tester.pumpAndSettle();
      expect(starts, 3);
      expect(find.byType(YqStartupErrorScreen), findsNothing);
      expect(find.byType(HomeShell), findsOneWidget);
      expect(channel.disposals, 0);
      await tester.pumpWidget(const SizedBox());
      expect(channel.disposals, 1);
    },
  );

  testWidgets('unmount during pending retry never starts another runtime', (
    tester,
  ) async {
    var attempts = 0;
    await tester.pumpWidget(
      YqDeskApp(
        createBridge: () {
          attempts++;
          throw YqStartupFailure.libraryUnavailable;
        },
      ),
    );
    await tester.pumpAndSettle();
    tester.widget<FilledButton>(retry).onPressed!();
    await tester.pumpWidget(const SizedBox());
    await tester.pumpAndSettle();
    expect(attempts, 1);
    expect(tester.takeException(), isNull);
  });

  testWidgets('narrow recovery view scrolls at large text sizes', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(320, 410);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    tester.platformDispatcher.textScaleFactorTestValue = 1.5;
    addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
    for (final failure in YqStartupFailure.values) {
      await tester.pumpWidget(
        YqDeskApp(
          key: ValueKey(failure),
          initialThemeMode: failure.index.isEven
              ? ThemeMode.light
              : ThemeMode.dark,
          createBridge: () => throw failure,
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text(failure.reference), findsOneWidget);
      await tester.ensureVisible(retry);
      await tester.pumpAndSettle();
      expect(retry.hitTestable(), findsOneWidget);
      expect(tester.takeException(), isNull);
    }
  });
}
