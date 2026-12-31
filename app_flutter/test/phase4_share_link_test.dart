import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

void main() {
  test('YqShareLinkState serializes cleanly with safe defaults, copyWith, ==, hashCode, and remainingMinutes', () {
    const defaultState = YqState();
    expect(defaultState.share, const YqShareLinkState());
    expect(defaultState.share.active, isFalse);
    expect(defaultState.share.busy, isFalse);
    expect(defaultState.share.shareId, isEmpty);
    expect(defaultState.share.shareUrl, isEmpty);
    expect(defaultState.share.expiresUnixMs, 0);
    expect(defaultState.share.statusMessage, isEmpty);
    expect(defaultState.share.statusKind, 'none');

    // Missing or malformed share payload safely falls back to inactive defaults.
    final legacy = YqState.fromJson(const {'deviceId': '482910635'});
    expect(legacy.share, const YqShareLinkState());

    final malformed = YqState.fromJson(const {
      'deviceId': '482910635',
      'share': 'invalid_payload',
    });
    expect(malformed.share, const YqShareLinkState());

    final clamped = YqShareLinkState.fromJson(const {
      'active': false,
      'expiresUnixMs': -500,
      'statusMessage': '未配置服务器',
      'statusKind': 'ERROR',
    });
    expect(clamped.expiresUnixMs, 0);
    expect(clamped.statusKind, 'error');
    expect(clamped.resolvedStatusKind, YqNetworkStatusKind.error);

    // Full JSON round-trip and value equality.
    final parsed = YqState.fromJson(const {
      'share': {
        'active': true,
        'busy': false,
        'shareId': 'sh_987654321',
        'shareUrl': 'https://portal.yqdesk.example:8710/s/sh_987654321',
        'expiresUnixMs': 1800000900000,
        'statusMessage': '限时只读网页分享链接已生效',
        'statusKind': 'ok',
      },
    });

    expect(parsed.share.active, isTrue);
    expect(parsed.share.busy, isFalse);
    expect(parsed.share.shareId, 'sh_987654321');
    expect(
      parsed.share.shareUrl,
      'https://portal.yqdesk.example:8710/s/sh_987654321',
    );
    expect(parsed.share.expiresUnixMs, 1800000900000);
    expect(parsed.share.statusMessage, '限时只读网页分享链接已生效');
    expect(parsed.share.statusKind, 'ok');
    expect(parsed.share.resolvedStatusKind, YqNetworkStatusKind.ok);

    final roundTripped = YqShareLinkState.fromJson(parsed.share.toJson());
    expect(roundTripped, equals(parsed.share));
    expect(roundTripped.hashCode, equals(parsed.share.hashCode));

    const explicitNoneWithMsg = YqShareLinkState(
      statusMessage: '静默备注',
      statusKind: 'none',
    );
    expect(
      YqShareLinkState.fromJson(explicitNoneWithMsg.toJson()),
      equals(explicitNoneWithMsg),
    );
    expect(parsed.share.copyWith(), equals(parsed.share));
    expect(parsed.share.copyWith(busy: true), isNot(equals(parsed.share)));
    expect(
      parsed.share.copyWith(shareUrl: 'https://other/s/1'),
      isNot(equals(parsed.share)),
    );

    // Countdown minute ceiling math.
    expect(parsed.share.remainingMinutes(nowUnixMs: 1800000000000), 15);
    expect(parsed.share.remainingMinutes(nowUnixMs: 1800000000100), 15);
    expect(parsed.share.remainingMinutes(nowUnixMs: 1800000870000), 1);
    expect(parsed.share.remainingMinutes(nowUnixMs: 1800000900000), 0);
  });

  testWidgets(
    'AssistScreen creates 15-min read-only share link, displays countdown, copies URL to clipboard, and revokes immediately',
    (WidgetTester tester) async {
      String? copiedClipboardText;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(SystemChannels.platform, (call) async {
            if (call.method == 'Clipboard.setData') {
              final args = call.arguments as Map<dynamic, dynamic>?;
              copiedClipboardText = args?['text']?.toString();
              return null;
            }
            if (call.method == 'Clipboard.getData') {
              return <String, dynamic>{'text': copiedClipboardText};
            }
            return null;
          });
      addTearDown(() {
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(SystemChannels.platform, null);
      });

      final bridge = YqFfiBridge.mock();
      bridge.setMockState(
        bridge.state.copyWith(serverUrl: 'http://127.0.0.1:8710'),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // 1. Initial inactive state shows helper micro-copy and create button.
      expect(find.text('只读预览仅限本机浏览器，15 分钟后失效。'), findsOneWidget);
      expect(find.byKey(const Key('assist_share_create_btn')), findsOneWidget);
      expect(find.text('本机只读预览'), findsOneWidget);
      expect(find.byKey(const Key('assist_share_active_card')), findsNothing);

      // 2. Tap create -> dispatches share_create(ttlSecs: 900) and shows active capsule card.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('assist_share_create_btn')));
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands, [
        {'op': 'share_create', 'ttlSecs': 900},
      ]);
      expect(bridge.state.share.active, isTrue);
      expect(
        bridge.state.share.shareUrl,
        'http://127.0.0.1:8710/s/yq_demo_share_15m',
      );
      expect(find.byKey(const Key('assist_share_create_btn')), findsNothing);
      expect(find.byKey(const Key('assist_share_active_card')), findsOneWidget);
      expect(find.text('仅观看 · 剩余 15 分钟'), findsOneWidget);
      expect(find.text(bridge.state.share.shareUrl), findsOneWidget);
      expect(find.byKey(const Key('assist_share_copy_btn')), findsOneWidget);
      expect(find.byKey(const Key('assist_share_revoke_btn')), findsOneWidget);

      // Countdown updates when remaining time shrinks to 6 minutes.
      bridge.setMockState(
        bridge.state.copyWith(
          share: bridge.state.share.copyWith(
            expiresUnixMs:
                DateTime.now().millisecondsSinceEpoch + 6 * 60 * 1000 - 1000,
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('仅观看 · 剩余 6 分钟'), findsOneWidget);

      // 3. Tap copy -> writes shareUrl to system clipboard and pops SnackBar.
      await tester.tap(find.byKey(const Key('assist_share_copy_btn')));
      await tester.pumpAndSettle();

      expect(copiedClipboardText, 'http://127.0.0.1:8710/s/yq_demo_share_15m');
      expect(find.textContaining('已复制'), findsOneWidget);

      // 4. Tap revoke -> dispatches share_revoke, hides active card, shows concise status line.
      bridge.clearMockInputLogs();
      await tester.tap(find.byKey(const Key('assist_share_revoke_btn')));
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands, [
        {'op': 'share_revoke'},
      ]);
      expect(bridge.state.share.active, isFalse);
      expect(bridge.state.share.shareUrl, isEmpty);
      expect(find.byKey(const Key('assist_share_active_card')), findsNothing);
      expect(find.byKey(const Key('assist_share_create_btn')), findsOneWidget);
      expect(bridge.state.share.statusMessage, isNotEmpty);
      expect(find.text(bridge.state.share.statusMessage), findsOneWidget);
    },
  );

  testWidgets(
    'AssistScreen disables share creation when allowRemote is false or share.busy is true, and surfaces server error status',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      bridge.setMockState(
        bridge.state.copyWith(serverUrl: 'http://127.0.0.1:8710'),
      );
      addTearDown(bridge.dispose);
      bridge.setMockState(bridge.state.copyWith(allowRemote: false));

      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // 1. Disabled when allowRemote == false.
      final createBtnFinder = find.byKey(const Key('assist_share_create_btn'));
      expect(createBtnFinder, findsOneWidget);
      expect(
        tester.widget<ButtonStyleButton>(createBtnFinder).onPressed,
        isNull,
      );

      bridge.clearMockInputLogs();
      await tester.tap(createBtnFinder, warnIfMissed: false);
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands, isEmpty);
      expect(find.byKey(const Key('assist_share_active_card')), findsNothing);

      // 2. Disabled when allowRemote == true but share.busy == true.
      bridge.setMockState(
        bridge.state.copyWith(
          allowRemote: true,
          share: const YqShareLinkState(busy: true),
        ),
      );
      await tester.pumpAndSettle();
      expect(
        tester.widget<ButtonStyleButton>(createBtnFinder).onPressed,
        isNull,
      );

      // 3. Explicit empty serverUrl surfaces concise error status message when share_create fails.
      bridge.setMockState(
        bridge.state.copyWith(share: const YqShareLinkState()),
      );
      bridge.saveNetwork(serverUrl: '', registrationCode: '');
      await tester.pumpAndSettle();

      expect(createBtnFinder, findsNothing);
      // Even clients that bypass the hidden control must get an error.
      bridge.shareCreate();
      await tester.pumpAndSettle();

      expect(bridge.state.share.active, isFalse);
      expect(bridge.state.share.statusKind, 'error');
      expect(bridge.state.share.statusMessage, isNotEmpty);
      expect(find.byKey(const Key('assist_share_active_card')), findsNothing);
      expect(find.text(bridge.state.share.statusMessage), findsOneWidget);
    },
  );

  for (final themeMode in [ThemeMode.light, ThemeMode.dark]) {
    testWidgets(
      'AssistScreen share link UI has zero overflow at 360x800 and 1280x800 in ${themeMode.name} theme',
      (WidgetTester tester) async {
        final bridge = YqFfiBridge.mock();
        bridge.setMockState(
          bridge.state.copyWith(serverUrl: 'http://127.0.0.1:8710'),
        );
        addTearDown(bridge.dispose);

        // 1. 360x800 narrow viewport across inactive -> active (long URL) -> revoked status.
        tester.view.physicalSize = const Size(360, 800);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.reset);

        await tester.pumpWidget(
          YqDeskApp(bridge: bridge, initialThemeMode: themeMode),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        bridge.setMockState(
          bridge.state.copyWith(
            share: YqShareLinkState(
              active: true,
              shareId: 'yq_very_long_share_token_identifier_2026',
              shareUrl: 'https://portal-edge-gateway.yqdesk.example.org:8710/s/yq_very_long_share_token_identifier_2026',
              expiresUnixMs:
                  DateTime.now().millisecondsSinceEpoch + 15 * 60 * 1000,
              statusMessage: '限时只读网页分享链接已生效',
              statusKind: 'ok',
            ),
          ),
        );
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(
          find.byKey(const Key('assist_share_active_card')),
          findsOneWidget,
        );

        expect(
          tester
              .widget<ButtonStyleButton>(
                find.byKey(const Key('assist_share_copy_btn')),
              )
              .onPressed,
          isNull,
        );
        await tester.ensureVisible(
          find.byKey(const Key('assist_share_revoke_btn')),
        );
        await tester.tap(find.byKey(const Key('assist_share_revoke_btn')));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        // 2. 1280x800 wide viewport verifies dual hero cards equalize height in both active & inactive share states.
        tester.view.physicalSize = const Size(1280, 800);
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        Rect localRect = tester.getRect(
          find.byKey(const Key('assist_local_device_card')),
        );
        Rect partnerRect = tester.getRect(
          find.byKey(const Key('assist_partner_connect_card')),
        );
        expect(localRect.height, closeTo(partnerRect.height, 0.5));
        expect(localRect.bottom, closeTo(partnerRect.bottom, 0.5));

        await tester.tap(find.byKey(const Key('assist_share_create_btn')));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        localRect = tester.getRect(
          find.byKey(const Key('assist_local_device_card')),
        );
        partnerRect = tester.getRect(
          find.byKey(const Key('assist_partner_connect_card')),
        );
        expect(localRect.height, closeTo(partnerRect.height, 0.5));
        expect(localRect.bottom, closeTo(partnerRect.bottom, 0.5));
      },
    );
  }
}
