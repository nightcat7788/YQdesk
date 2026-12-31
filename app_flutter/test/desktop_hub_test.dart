import 'dart:ui' as ui;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

import 'support/desktop_texture.dart';

const _session = YqSessionState(
  phase: YqSessionPhase.connected,
  peerLabel: '渲染主机',
  sessionTime: '04:12',
  frameSeq: 1,
  width: 2560,
  height: 1440,
  signal: YqSignalLevel.good,
  rttMs: 17,
  fps: 56,
  bitrateKbps: 8000,
  targetFps: 120,
  highFpsSupported: true,
  virtualDisplaySupported: true,
  remoteVddReady: true,
  displays: [
    YqDisplayInfo(
      rawId: 37,
      name: '内置屏',
      width: 1920,
      height: 1080,
      primary: true,
      active: false,
    ),
    YqDisplayInfo(
      rawId: 'DP-2',
      name: '外接屏',
      width: 2560,
      height: 1440,
      primary: false,
      active: true,
    ),
  ],
);

Future<YqFfiBridge> _connect(WidgetTester tester) async {
  tester.view.physicalSize = const Size(1280, 800);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final bridge = YqFfiBridge.mock(
    initialState: const YqState(deviceId: '482910635', session: _session),
  );
  addTearDown(bridge.dispose);
  await tester.pumpWidget(YqDeskApp(bridge: bridge));
  await tester.pumpAndSettle();
  return bridge;
}

Finder _key(String key) => find.byKey(Key(key));
String _readout(WidgetTester tester, String field) =>
    tester.widget<Text>(_key('session_size_$field')).data!;
Finder _barText(String text) => find.descendant(
  of: _key('session_bar'),
  matching: find.textContaining(text, findRichText: true),
);

Future<void> _tap(WidgetTester tester, String key) async {
  final button = _key(key);
  await tester.ensureVisible(button);
  await tester.tap(button);
  await tester.pumpAndSettle();
}

void main() {
  setUp(mockDesktopTexture);
  final windows = TargetPlatformVariant.only(TargetPlatform.windows);

  testWidgets(
    'desktop bar follows the active display and leaves video input aligned',
    (tester) async {
      final bridge = await _connect(tester);
      expect(_key('session_bar'), findsOneWidget);
      expect(_barText(_session.peerLabel), findsOneWidget);
      expect(_barText('00:04:12'), findsOneWidget);
      expect(_barText('外接屏'), findsOneWidget);
      final video = tester.getRect(find.byType(Texture));
      expect(
        video.top,
        greaterThanOrEqualTo(tester.getBottomLeft(_key('session_bar')).dy),
      );
      final point =
          video.topLeft + Offset(video.width * .25, video.height * .75);
      await tester.tapAt(point, kind: ui.PointerDeviceKind.mouse);
      expect(bridge.mockMouseButtons, hasLength(2));
      expect(bridge.mockMouseButtons.first.nx, closeTo(.25, 1e-6));
      expect(bridge.mockMouseButtons.first.ny, closeTo(.75, 1e-6));

      await _tap(tester, 'session_displays');
      expect(_key('session_displays_panel'), findsOneWidget);
      await _tap(tester, 'session_display_37');
      expect(_barText('内置屏'), findsOneWidget);
      await _tap(tester, 'session_display_DP-2');
      expect(_barText('外接屏'), findsOneWidget);
      await _tap(tester, 'session_displays');
      expect(_key('session_displays_panel'), findsNothing);
      expect(
        bridge.mockDispatchedCommands
            .where((c) => c['op'] == 'select_display')
            .map((c) => c['id']),
        [37, 'DP-2'],
      );
      expect(bridge.mockMouseButtons, hasLength(2));
    },
    variant: windows,
  );

  testWidgets(
    'a resolution preset requests the remote mode and restore returns to the original display',
    (tester) async {
      final bridge = await _connect(tester);
      await _tap(tester, 'session_displays');
      await _tap(tester, 'session_resolution_1920x1080');
      final requests = bridge.mockDispatchedCommands.where(
        (c) => c['op'] == 'set_virtual_display',
      );
      expect(requests.single, {
        'op': 'set_virtual_display',
        'mode': 'match',
        'width': 1920,
        'height': 1080,
        'refreshHz': 120,
      });
      await _tap(tester, 'session_resolution_restore');
      expect(requests, hasLength(2));
      expect(requests.last['mode'], 'off');
      expect(bridge.state.session.virtualDisplayMode, YqVirtualDisplayMode.off);
    },
    variant: windows,
  );

  testWidgets(
    'virtual display waits for a new frame and retry can recover the original screen',
    (tester) async {
      final b = await _connect(tester);
      expect(b.canControlDesktop, isTrue);
      expect(b.selectDisplay(99).ok, isFalse);
      expect(b.canControlDesktop, isTrue);
      expect(
        b
            .setVirtualDisplay(
              mode: YqVirtualDisplayMode.match,
              width: 1920,
              height: 1080,
            )
            .ok,
        isTrue,
      );
      expect(b.canControlDesktop, isFalse);
      b.setMockState(
        b.state.copyWith(
          session: b.state.session.copyWith(
            displayReport: const YqDisplayReport(
              seq: 1,
              displayId: 37,
              width: 1920,
              height: 1080,
            ),
          ),
        ),
      );
      await tester.pump(const Duration(seconds: 6));
      b.sendMouseButton(1, true, .2, .6);
      b.sendMouseButton(1, false, .2, .6);
      expect(b.mockMouseButtons, isEmpty);
      expect(b.hasDesktopFrame, isFalse);
      expect(b.selectDisplay(37).ok, isTrue);
      b.setMockState(
        b.state.copyWith(
          session: _session.copyWith(frameSeq: 0, notice: '切屏未确认，请重试画面或重新连接。'),
        ),
      );
      await tester.pumpAndSettle();
      expect(b.canControlDesktop, isFalse);
      await _tap(tester, 'retry_desktop_video');
      expect(b.hasDesktopFrame, isFalse);
      b.setMockState(b.state.copyWith(session: _session));
      expect(b.hasDesktopFrame, isFalse);
      b.setMockState(b.state.copyWith(session: _session.copyWith(frameSeq: 2)));
      await tester.pumpAndSettle();
      expect(b.canControlDesktop, isTrue);
      expect(b.mockMouseButtons, isEmpty);
    },
    variant: windows,
  );

  testWidgets(
    'observed desktop, requested size and active video remain independent',
    (tester) async {
      final b = await _connect(tester);
      await _tap(tester, 'session_displays');
      await _tap(tester, 'session_display_37');
      final requests = b.mockDispatchedCommands.where(
        (c) => c['op'] == 'set_virtual_display',
      );
      await _tap(tester, 'session_resolution_2560x1440');
      await _tap(tester, 'session_resolution_2560x1440');
      expect(requests, hasLength(1));
      expect(_readout(tester, 'requested'), '2560 × 1440');
      expect(_readout(tester, 'desktop'), '1920 × 1080');
      expect(find.textContaining('上次回报'), findsOneWidget);
      expect(find.text('等待远端回报'), findsOneWidget);
      b.setMockState(
        b.state.copyWith(
          session: b.state.session.copyWith(
            displayReport: const YqDisplayReport(
              seq: 1,
              displayId: 37,
              width: 2560,
              height: 1440,
            ),
            frameSeq: 0,
          ),
        ),
      );
      await tester.pumpAndSettle();
      expect(find.text('等待远端回报'), findsNothing);
      expect(_readout(tester, 'video'), '等待画面');
      expect(_readout(tester, 'desktop'), '2560 × 1440');
      expect(_barText('2560 × 1440'), findsOneWidget);
      expect(b.canControlDesktop, isFalse);
      await _tap(tester, 'session_monitor');
      expect(find.textContaining('视频 等待画面'), findsOneWidget);
      b.setMockState(
        b.state.copyWith(
          session: b.state.session.copyWith(
            frameSeq: 2,
            width: 1280,
            height: 720,
          ),
        ),
      );
      await tester.pumpAndSettle();
      await _tap(tester, 'session_controls');
      await _tap(tester, 'hud_menu_displays');
      expect(_readout(tester, 'video'), '1280 × 720');
      expect(_readout(tester, 'desktop'), '2560 × 1440');
      expect(_readout(tester, 'requested'), '2560 × 1440');
      await tester.pump(const Duration(seconds: 6));
      expect(find.textContaining('暂未确认'), findsNothing);
      await _tap(tester, 'session_size_monitor');
      expect(_key('session_monitor_panel'), findsOneWidget);
      expect(find.textContaining('视频 1280 × 720'), findsOneWidget);
      expect(requests, hasLength(1));
    },
    variant: windows,
  );

  testWidgets(
    'same-size screen switch ignores old reports and never replays waiting clicks',
    (tester) async {
      final b = await _connect(tester);
      const next = YqDisplayInfo(
        rawId: 38,
        name: '第二台显示器',
        width: 1920,
        height: 1080,
        primary: false,
        active: false,
      );
      final session = _session.copyWith(
        width: 1920,
        height: 1080,
        displays: [_session.displays.first.copyWith(active: true), next],
      );
      b.setMockState(b.state.copyWith(session: session));
      await tester.pumpAndSettle();
      final area = tester.getRect(find.byType(Texture));
      final point = area.topLeft + Offset(area.width * .25, area.height * .75);
      await _tap(tester, 'session_displays');
      await _tap(tester, 'session_display_38');
      b.setMockState(
        b.state.copyWith(
          session: b.state.session.copyWith(
            frameSeq: session.frameSeq, // Late receipt for the previous screen.
            displayReport: const YqDisplayReport(
              seq: 2,
              displayId: 37,
              width: 1920,
              height: 1080,
              message: '过期的回报',
            ),
          ),
        ),
      );
      await tester.pump();
      expect(_readout(tester, 'video'), '等待画面');
      expect(find.text('过期的回报'), findsNothing);
      await _tap(tester, 'session_displays');
      for (var i = 0; i < 10; i++) {
        await tester.tapAt(point, kind: ui.PointerDeviceKind.mouse);
        await tester.pump(const Duration(milliseconds: 200));
      }
      expect(b.mockMouseButtons, isEmpty);
      b.setMockState(
        b.state.copyWith(session: b.state.session.copyWith(frameSeq: 2)),
      );
      await tester.pumpAndSettle();
      expect(b.mockMouseButtons, isEmpty);
      await tester.tapAt(point, kind: ui.PointerDeviceKind.mouse);
      expect(b.mockMouseButtons, hasLength(2));
      expect(b.mockMouseButtons.first.nx, closeTo(.25, 1e-6));
      expect(b.mockMouseButtons.first.ny, closeTo(.75, 1e-6));
    },
    variant: windows,
  );

  testWidgets(
    'unrelated and late display reports never confirm a newer request',
    (tester) async {
      final b = await _connect(tester);
      await _tap(tester, 'session_displays');
      await _tap(tester, 'session_display_37');
      await _tap(tester, 'session_resolution_1920x1080');
      await _tap(tester, 'session_resolution_2560x1440');
      final requests = b.mockDispatchedCommands.where(
        (c) => c['op'] == 'set_virtual_display',
      );
      b.setMockState(
        b.state.copyWith(
          session: b.state.session.copyWith(
            displayReport: const YqDisplayReport(
              seq: 1,
              displayId: 99,
              width: 2560,
              height: 1440,
              message: '来自另一块屏幕',
            ),
          ),
        ),
      );
      await tester.pump();
      expect(_readout(tester, 'desktop'), '1920 × 1080');
      expect(find.text('来自另一块屏幕'), findsNothing);
      b.setMockState(
        b.state.copyWith(
          session: b.state.session.copyWith(
            displayReport: const YqDisplayReport(
              seq: 2,
              displayId: 37,
              width: 1920,
              height: 1080,
            ),
          ),
        ),
      );
      await tester.pump();
      expect(find.text('等待远端回报'), findsOneWidget);
      await tester.pump(const Duration(seconds: 5));
      expect(find.textContaining('暂未确认远端尺寸'), findsOneWidget);
      expect(requests, hasLength(2));
      b.setMockState(
        b.state.copyWith(
          session: b.state.session.copyWith(
            displayReport: const YqDisplayReport(
              seq: 3,
              displayId: 37,
              width: 2560,
              height: 1440,
            ),
          ),
        ),
      );
      await tester.pump();
      expect(_readout(tester, 'desktop'), '2560 × 1440');
      expect(find.textContaining('暂未确认远端尺寸'), findsOneWidget);
      await _tap(tester, 'session_resolution_2560x1440');
      expect(requests, hasLength(3));
      expect(find.text('等待远端回报'), findsOneWidget);
      await _tap(tester, 'session_display_DP-2');
      expect(_readout(tester, 'requested'), '—');
      await tester.pump(const Duration(seconds: 6));
      expect(find.textContaining('暂未确认远端尺寸'), findsNothing);
    },
    variant: windows,
  );

  testWidgets(
    'one-shot matching survives bar transitions without sending new requests',
    (tester) async {
      final b = await _connect(tester);
      await _tap(tester, 'session_displays');
      await _tap(tester, 'session_resolution_fit');
      for (var i = 0; i < 10; i++) {
        tester.view.physicalSize = Size(i.isEven ? 759 : 760, 440);
        await tester.pump(const Duration(milliseconds: 80));
      }
      await tester.pumpAndSettle();
      await _tap(tester, 'session_displays');
      expect(_readout(tester, 'requested'), '1280 × 752');
      tester.view.physicalSize = const Size(740, 660);
      await tester.pumpAndSettle();
      await _tap(tester, 'hud_floating_ball');
      expect(_readout(tester, 'requested'), '1280 × 752');
      await tester.pump(const Duration(seconds: 5));
      expect(
        b.mockDispatchedCommands.where((c) => c['op'] == 'set_virtual_display'),
        hasLength(1),
      );
      expect(tester.takeException(), isNull);
    },
    variant: windows,
  );

  testWidgets(
    'permissions and same-name new connection invalidate pending sizes',
    (tester) async {
      final b = await _connect(tester);
      YqConnectionTrace? trace(String id) => YqConnectionTrace.tryParse({
        'attemptId': id,
        'events': [
          {'elapsedMs': 0, 'stage': 'connected'},
        ],
      });
      b.setMockState(b.state.copyWith(connectionTrace: trace('01020304')));
      await tester.pumpAndSettle();
      await _tap(tester, 'session_displays');
      await _tap(tester, 'session_resolution_1920x1080');
      expect(_readout(tester, 'requested'), '1920 × 1080');
      b.setMockState(b.state.copyWith(connectionTrace: trace('01020305')));
      await tester.pumpAndSettle();
      expect(_readout(tester, 'requested'), '—');
      await _tap(tester, 'session_resolution_1920x1080');
      b.setMockState(
        b.state.copyWith(session: _session.copyWith(readOnly: true)),
      );
      await tester.pumpAndSettle();
      expect(_readout(tester, 'requested'), '—');
      await tester.pump(const Duration(seconds: 6));
      expect(find.textContaining('暂未确认远端尺寸'), findsNothing);
    },
    variant: windows,
  );

  testWidgets(
    'an open display panel rechecks driver, protocol and control permissions',
    (tester) async {
      final bridge = await _connect(tester);
      await _tap(tester, 'session_displays');
      for (final session in [
        _session.copyWith(remoteVddReady: false),
        _session.copyWith(virtualDisplaySupported: false),
        _session.copyWith(readOnly: true),
      ]) {
        bridge.setMockState(bridge.state.copyWith(session: session));
        await tester.pumpAndSettle();
        await _tap(tester, 'session_resolution_1920x1080');
        expect(
          bridge.mockDispatchedCommands.where(
            (c) => c['op'] == 'set_virtual_display',
          ),
          isEmpty,
        );
      }
    },
    variant: windows,
  );

  testWidgets(
    'reconnecting blocks an open resolution picker and resumes the clock',
    (tester) async {
      final bridge = await _connect(tester);
      await _tap(tester, 'session_displays');
      final preset = _key('session_resolution_1920x1080');
      await tester.ensureVisible(preset);
      final target = tester.getCenter(preset);
      bridge.setMockState(
        bridge.state.copyWith(
          session: _session.copyWith(phase: YqSessionPhase.reconnecting),
        ),
      );
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 300));
      expect(_key('reconnecting_banner'), findsOneWidget);
      await tester.tapAt(target, kind: ui.PointerDeviceKind.mouse);
      expect(
        bridge.mockDispatchedCommands.where(
          (c) => c['op'] == 'set_virtual_display',
        ),
        isEmpty,
      );
      expect(bridge.mockMouseButtons, isEmpty);
      bridge.setMockState(
        bridge.state.copyWith(
          session: _session.copyWith(sessionTime: '01:02:03'),
        ),
      );
      await tester.pumpAndSettle();
      expect(_key('reconnecting_banner'), findsNothing);
      expect(_barText('01:02:03'), findsOneWidget);
    },
    variant: windows,
  );

  testWidgets(
    'monitor and control center toggle independently of the video surface',
    (tester) async {
      final bridge = await _connect(tester);
      final video = tester.getRect(find.byType(Texture));
      await _tap(tester, 'session_monitor');
      expect(_key('session_monitor_panel'), findsOneWidget);
      await _tap(tester, 'session_controls');
      expect(_key('session_monitor_panel'), findsNothing);
      expect(_key('hud_control_center'), findsOneWidget);
      await _tap(tester, 'hud_menu_more');
      await _tap(tester, 'hud_monitor');
      expect(_key('session_monitor_panel'), findsOneWidget);
      expect(_key('hud_control_center'), findsNothing);
      await _tap(tester, 'session_controls');
      expect(_key('hud_control_center'), findsOneWidget);
      await _tap(tester, 'session_controls');
      expect(_key('hud_control_center'), findsNothing);
      expect(tester.getRect(find.byType(Texture)), video);
      expect(bridge.mockMouseButtons, isEmpty);
    },
    variant: windows,
  );

  testWidgets(
    'control center opens a left submenu and Escape dismisses one level at a time',
    (tester) async {
      final bridge = await _connect(tester);
      await _tap(tester, 'session_controls');
      for (final section in [
        'displays',
        'quality',
        'window',
        'audio',
        'security',
        'input',
        'tools',
        'more',
      ]) {
        expect(_key('hud_menu_$section').hitTestable(), findsOneWidget);
      }
      expect(_key('hud_quality_hd'), findsNothing);
      final quality = _key('hud_menu_quality');
      final mouse = await tester.createGesture(
        kind: ui.PointerDeviceKind.mouse,
      );
      await mouse.addPointer(location: tester.getCenter(quality));
      await mouse.moveTo(tester.getCenter(quality));
      await tester.pump(const Duration(milliseconds: 500));
      await tester.pumpAndSettle();
      final hd = _key('hud_quality_hd');
      expect(hd.hitTestable(), findsOneWidget);
      expect(tester.getCenter(hd).dx, lessThan(tester.getCenter(quality).dx));
      await mouse.moveTo(tester.getCenter(hd));
      await tester.pumpAndSettle();
      expect(hd.hitTestable(), findsOneWidget);
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await tester.pumpAndSettle();
      expect(hd, findsNothing);
      expect(_key('hud_control_center'), findsOneWidget);
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await tester.pumpAndSettle();
      await mouse.removePointer();
      expect(_key('hud_control_center'), findsNothing);
      expect(bridge.mockKeys.where((k) => k.down), isEmpty);
      expect(bridge.mockMouseButtons, isEmpty);
      expect(tester.testTextInput.isVisible, isTrue);
    },
    variant: windows,
  );

  testWidgets(
    'next screen cycles through wire IDs and cannot select the sole display',
    (tester) async {
      final b = await _connect(tester);
      final selected = b.mockDispatchedCommands
          .where((c) => c['op'] == 'select_display')
          .map((c) => c['id']);
      for (final name in ['内置屏', '外接屏']) {
        await _tap(tester, 'session_controls');
        await _tap(tester, 'hud_next_display');
        expect(_key('hud_control_center'), findsNothing);
        expect(_barText(name), findsOneWidget);
      }
      expect(selected, [37, 'DP-2']);
      await _tap(tester, 'session_controls');
      b.setMockState(
        b.state.copyWith(
          session: _session.copyWith(displays: [_session.displays.last]),
        ),
      );
      await tester.pumpAndSettle();
      await _tap(tester, 'hud_next_display');
      expect(selected, [37, 'DP-2']);
      expect(_key('hud_control_center'), findsOneWidget);
    },
    variant: const TargetPlatformVariant({
      TargetPlatform.windows,
      TargetPlatform.macOS,
    }),
  );

  testWidgets(
    'menu actions apply quality, audio and clipboard changes to the active session',
    (tester) async {
      final b = await _connect(tester);
      Future<void> change(String section, String key) async {
        if (_key('hud_control_center').evaluate().isEmpty) {
          await _tap(tester, 'session_controls');
        }
        await _tap(tester, 'hud_menu_$section');
        await _tap(tester, key);
      }

      await change('quality', 'hud_quality_original');
      expect(b.state.session.qualityTier, YqQualityTier.original);
      await change('audio', 'hud_action_audio');
      expect(b.state.session.audioOn, isFalse);
      await _tap(tester, 'hud_action_remote_mute');
      expect(b.state.session.remoteMuted, isTrue);
      await change('security', 'hud_action_clipboard');
      expect(b.state.session.clipboardOn, isFalse);
      expect(b.mockMouseButtons, isEmpty);
    },
    variant: windows,
  );

  testWidgets('the speaker in the bar only toggles audio playback locally', (
    tester,
  ) async {
    final b = await _connect(tester);
    final muted = b.state.session.remoteMuted;
    final audio = b.state.session.audioOn;
    await _tap(tester, 'session_audio');
    expect(b.state.session.audioOn, !audio);
    expect(b.state.session.remoteMuted, muted);
    expect(_key('hud_control_center'), findsNothing);
    expect(b.mockMouseButtons, isEmpty);
    await _tap(tester, 'session_audio');
    expect(b.state.session.audioOn, audio);
  }, variant: windows);

  testWidgets('disconnect only ends the active session after confirmation', (
    tester,
  ) async {
    final bridge = await _connect(tester);
    final disconnects = bridge.mockDispatchedCommands.where(
      (c) => c['op'] == 'disconnect_session',
    );
    await _tap(tester, 'session_disconnect');
    await tester.tap(find.text('继续保持连接'));
    await tester.pumpAndSettle();
    expect(disconnects, isEmpty);
    expect(bridge.state.session.phase, YqSessionPhase.connected);
    await _tap(tester, 'session_controls');
    await _tap(tester, 'hud_disconnect_button');
    expect(disconnects, isEmpty);
    await tester.tap(
      find.descendant(
        of: find.byType(AlertDialog),
        matching: find.text('断开连接'),
      ),
    );
    await tester.pumpAndSettle();
    expect(disconnects, hasLength(1));
    expect(bridge.state.session.phase, YqSessionPhase.idle);
    expect(_key('session_bar'), findsNothing);
  }, variant: windows);

  testWidgets(
    'the smallest desktop window keeps both display settings and exit reachable',
    (tester) async {
      tester.platformDispatcher.textScaleFactorTestValue = 1.6;
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      final b = await _connect(tester);
      tester.view.physicalSize = const Size(760, 440);
      b.setMockState(
        b.state.copyWith(
          session: _session.copyWith(
            displays: [
              _session.displays.first,
              const YqDisplayInfo(
                rawId: 'DP-2',
                name: '工程设计部 · Studio Ultra-Wide Monitor 2',
                width: 2560,
                height: 1440,
                primary: false,
                active: true,
              ),
            ],
          ),
        ),
      );
      await tester.pumpAndSettle();
      await _tap(tester, 'session_controls');
      await _tap(tester, 'hud_menu_displays');
      expect(_key('session_display_37').hitTestable(), findsOneWidget);
      final preset = _key('session_resolution_1920x1080');
      await tester.ensureVisible(preset);
      await tester.pumpAndSettle();
      expect(preset.hitTestable(), findsOneWidget);
      await tester.ensureVisible(_key('hud_disconnect_button'));
      await tester.pumpAndSettle();
      expect(_key('hud_disconnect_button').hitTestable(), findsOneWidget);
      expect(tester.takeException(), isNull);
    },
    variant: windows,
  );

  testWidgets('long names and scaled labels leave desktop actions accessible', (
    tester,
  ) async {
    tester.platformDispatcher.textScaleFactorTestValue = 1.6;
    addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
    final bridge = await _connect(tester);
    bridge.setMockState(
      bridge.state.copyWith(
        session: _session.copyWith(
          peerLabel: '工程设计部的超长设备名称 • Studio MacBook Pro',
          readOnly: true,
          sessionTime: '101:30:59',
          rttMs: 1234,
          bitrateKbps: 152400,
          fps: 144,
        ),
      ),
    );
    for (final width in [760.0, 892.0, 960.0, 1040.0, 1210.0]) {
      tester.view.physicalSize = Size(width, 540);
      await tester.pumpAndSettle();
      expect(_key('session_disconnect').hitTestable(), findsOneWidget);
      expect(_key('session_controls').hitTestable(), findsOneWidget);
      expect(tester.takeException(), isNull);
    }
  }, variant: windows);

  testWidgets('small desktops and relative mouse mode keep floating controls', (
    tester,
  ) async {
    final bridge = await _connect(tester);
    for (final size in [const Size(759, 800), const Size(1280, 439)]) {
      tester.view.physicalSize = size;
      await tester.pumpAndSettle();
      expect(_key('session_bar'), findsNothing);
      expect(_key('hud_floating_ball'), findsOneWidget);
    }
    tester.view.physicalSize = const Size(760, 440);
    await tester.pumpAndSettle();
    expect(_key('session_bar'), findsOneWidget);
    bridge.setMockState(
      bridge.state.copyWith(session: _session.copyWith(relativeMouse: true)),
    );
    await tester.pumpAndSettle();
    expect(_key('session_bar'), findsNothing);
    expect(_key('hud_floating_ball'), findsOneWidget);
  }, variant: windows);

  const inputDesktop = TargetPlatformVariant({
    TargetPlatform.windows,
    if (bool.fromEnvironment('YQ_MAC_CONTROL')) TargetPlatform.macOS,
  });
  testWidgets(
    'the hub isolates keyboard input and returns Chinese input to the canvas on Escape',
    (tester) async {
      final b = await _connect(tester);
      expect(tester.testTextInput.isVisible, isTrue);
      await _tap(tester, 'session_monitor');
      expect(tester.testTextInput.isVisible, isFalse);
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await tester.pumpAndSettle();
      expect(_key('session_monitor_panel'), findsNothing);
      expect(b.mockKeys.where((k) => k.down), isEmpty);
      expect(tester.testTextInput.isVisible, isTrue);
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  ni',
          selection: TextSelection.collapsed(offset: 4),
          composing: TextRange(start: 2, end: 4),
        ),
      );
      await tester.pump();
      expect(
        tester.getTopLeft(_key('stream_ime_preedit_pill')).dy,
        greaterThanOrEqualTo(tester.getBottomLeft(_key('session_bar')).dy),
      );
      tester.testTextInput.updateEditingValue(
        const TextEditingValue(
          text: '  你',
          selection: TextSelection.collapsed(offset: 3),
        ),
      );
      await tester.pump();
      expect(b.mockSentTexts, ['你']);
      await _tap(tester, 'session_displays');
      await tester.tapAt(const Offset(650, 300));
      await tester.pumpAndSettle();
      expect(b.mockMouseButtons, isEmpty);
      expect(tester.testTextInput.isVisible, isTrue);
    },
    variant: inputDesktop,
  );

  testWidgets(
    'explicit HUD text and shortcuts wait for the authorized surface',
    (tester) async {
      final b = await _connect(tester);
      await _tap(tester, 'session_controls');
      await _tap(tester, 'hud_menu_tools');
      await _tap(tester, 'hud_action_send_text');
      final field = find.descendant(
        of: _key('hud_control_center'),
        matching: find.byType(TextField),
      );
      await tester.ensureVisible(field);
      await tester.enterText(field, '输入测试');
      await tester.pumpAndSettle();
      expect(b.mockSentTexts, isEmpty);
      final send = find.descendant(
        of: _key('hud_control_center'),
        matching: find.text('发送'),
      );
      await tester.ensureVisible(send);
      await tester.tap(send);
      await tester.pumpAndSettle();
      expect(b.mockSentTexts, ['输入测试']);
      if (_key('hud_control_center').evaluate().isEmpty) {
        await _tap(tester, 'session_controls');
      }
      await _tap(tester, 'hud_menu_input');
      await _tap(tester, 'hud_action_shortcuts');
      final shortcut = find.text('Alt+Tab');
      await tester.ensureVisible(shortcut);
      await tester.tap(shortcut);
      await tester.pumpAndSettle();
      expect(
        b.mockDispatchedCommands
            .where((c) => c['op'] == 'send_shortcut')
            .map((c) => c['combo']),
        ['alt_tab'],
      );
    },
    variant: inputDesktop,
  );

  testWidgets(
    'fit uses the video area and a fixed size preserves extended display mode',
    (tester) async {
      final b = await _connect(tester);
      await _tap(tester, 'session_displays');
      await _tap(tester, 'session_resolution_fit');
      final changes = b.mockDispatchedCommands.where(
        (c) => c['op'] == 'set_virtual_display',
      );
      expect(changes.single['height'], 752);
      expect(changes.single['width'], 1280);
      b.setMockState(
        b.state.copyWith(
          session: _session.copyWith(
            virtualDisplayMode: YqVirtualDisplayMode.extend,
          ),
        ),
      );
      await tester.pumpAndSettle();
      await _tap(tester, 'session_resolution_2560x1440');
      expect(changes.last['mode'], 'extend');
      expect(changes.last['width'], 2560);
    },
    variant: windows,
  );

  testWidgets(
    'fullscreen or resizing a panel to compact mode releases the keyboard',
    (tester) async {
      const channel = MethodChannel('com.yqdesk/video_texture');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        channel,
        (call) async => call.method == 'ensureTexture' ? 77 : call.arguments,
      );
      await _connect(tester);
      await _tap(tester, 'session_controls');
      await _tap(tester, 'hud_fullscreen_button');
      expect(_key('session_bar'), findsNothing);
      expect(_key('hud_floating_ball'), findsOneWidget);
      expect(tester.testTextInput.isVisible, isTrue);
      await _tap(tester, 'hud_floating_ball');
      await _tap(tester, 'hud_fullscreen_button');
      await _tap(tester, 'session_displays');
      tester.view.physicalSize = const Size(740, 650);
      await tester.pumpAndSettle();
      expect(_key('hud_floating_ball'), findsOneWidget);
      expect(tester.testTextInput.isVisible, isTrue);
    },
    variant: windows,
  );
}
