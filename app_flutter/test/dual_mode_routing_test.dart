import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/theme/yq_theme.dart';

void main() {
  test(
    'LAN desktops use original quality without changing file-only sessions',
    () {
      for (final filesOnly in [false, true]) {
        final bridge = YqFfiBridge.mock(initialState: const YqState());
        addTearDown(bridge.dispose);
        final result = bridge.connect(
          target: 'lan:peer',
          code: '123456',
          permission: 'control',
          headlessFiles: filesOnly,
        );
        expect(result.ok, isTrue);
        final session = bridge.state.session;
        expect(session.hudPathKind, 'lan');
        expect(
          session.qualityTier,
          filesOnly ? YqQualityTier.hd : YqQualityTier.original,
        );
        expect(session.bitrateKbps, filesOnly ? 8000 : 24000);
      }
    },
  );

  test('YqState & YqSessionState parse route mode and 5-kind link labels', () {
    final parsed = YqState.fromJson(const {
      'networkRouteMode': 'gnb_first',
      'session': {
        'phase': 'connected',
        'hudRelay': true,
        'hudPathKind': 'self_relay',
        'hudGnbUpgradeReady': true,
        'hudPeerGnbIp': '10.199.0.2',
        'hudLocalGnbIp': '10.199.0.1',
      },
    });
    expect(parsed.networkRouteMode, 'gnb_first');
    expect(parsed.session.hudPathKind, 'self_relay');
    expect(parsed.session.hudGnbUpgradeReady, isTrue);
    expect(parsed.session.hudPeerGnbIp, '10.199.0.2');
    expect(parsed.session.hudLocalGnbIp, '10.199.0.1');
    expect(parsed.session.resolvedLinkLabel, '自建中继');

    expect(const YqSessionState(hudPathKind: 'lan').resolvedLinkLabel, '局域网直连');
    expect(
      const YqSessionState(hudPathKind: 'gnb').resolvedLinkLabel,
      'GNB 跨网',
    );
    expect(
      const YqSessionState(hudPathKind: 'p2p').resolvedLinkLabel,
      'P2P 直连',
    );
    expect(
      const YqSessionState(
        hudRelay: true,
        hudPathKind: 'public_relay',
      ).resolvedLinkLabel,
      '公共中继',
    );
    // Legacy snapshots can report a relay, but cannot prove direct routing.
    expect(const YqSessionState(hudRelay: true).resolvedLinkLabel, 'Relay 中继');
    expect(const YqSessionState(hudRelay: false).resolvedLinkLabel, '正在确认线路');
    for (final kind in ['unknown', 'future_route']) {
      final unresolved = parsed.session.copyWith(hudPathKind: kind);
      expect(unresolved.resolvedLinkLabel, '正在确认线路');
      expect(unresolved.activeRoute.isDirect, isFalse);
      expect(unresolved.activeRoute.isRelay, isFalse);
      expect(unresolved.canUpgradeToGnb, isFalse);
    }
    expect(parsed.session.canUpgradeToGnb, isTrue);
    expect(
      parsed.session.copyWith(hudPathKind: 'lan').canUpgradeToGnb,
      isFalse,
    );
    expect(
      parsed.session
          .copyWith(phase: YqSessionPhase.reconnecting)
          .canUpgradeToGnb,
      isFalse,
    );
  });

  test('GNB generation survives copy and JSON even when IPs are reused', () {
    const before = YqGnbState(virtualIp: '172.25.4.9');
    final after = before.copyWith(generation: 7);
    expect(YqGnbState.fromJson(before.toJson()).generation, 0);
    expect(after, isNot(before));
    expect(after.copyWith().generation, 7);
    expect(YqGnbState.fromJson(after.toJson()), after);
  });

  testWidgets('Unselected route stays neutral on mobile and cannot switch', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(360, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final bridge = YqFfiBridge.mock(
      initialState: const YqState(
        session: YqSessionState(
          phase: YqSessionPhase.connected,
          peerLabel: 'GNB (10.199.0.2)',
          hudRelay: true,
          hudPathKind: 'unknown',
          hudGnbUpgradeReady: true,
          hudPeerGnbIp: '10.199.0.2',
          targetFps: 144,
          width: 1920,
          height: 1080,
        ),
      ),
    );
    addTearDown(bridge.dispose);
    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tester.pumpAndSettle();
    final dot = tester.widget<Container>(
      find.byKey(const Key('snug_route_indicator')),
    );
    expect(
      (dot.decoration! as BoxDecoration).color,
      YqPalette.dark.textSecondary,
    );
    await tester.tap(find.byKey(const Key('hud_floating_ball')));
    await tester.pumpAndSettle();
    final label = tester.widget<Text>(
      find.descendant(
        of: find.byKey(const Key('hud_top_link_capsule')),
        matching: find.text('正在确认线路'),
      ),
    );
    final hud = tester.element(find.byKey(const Key('hud_top_link_capsule')));
    expect(label.style?.color, YqTheme.paletteOf(hud).textSecondary);
    expect(find.byKey(const Key('hud_gnb_hot_upgrade_btn')), findsNothing);
    expect(find.text('P2P 直连'), findsNothing);
    expect(find.text('GNB 跨网'), findsNothing);
    expect(find.textContaining('--FPS'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('Network settings offer only LAN and opt-in GNB', (tester) async {
    tester.view.physicalSize = const Size(1280, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    final bridge = YqFfiBridge.mock(
      initialState: const YqState(
        deviceId: '310031137',
        deviceName: 'YQ-NB',
        serverUrl: 'https://desktop.homedns.net',
        networkRouteMode: 'auto',
        gnb: YqGnbState(supported: true, binaryFound: true, wintunFound: true),
      ),
    );
    addTearDown(bridge.dispose);

    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const Key('nav_item_settings')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('settings_tab_network')));
    await tester.pumpAndSettle();

    expect(find.byKey(const Key('network_route_mode_card')), findsOneWidget);
    final selector = find.byKey(const Key('network_route_mode_selector'));
    expect(selector, findsOneWidget);
    expect(
      find.descendant(of: selector, matching: find.byType(ChoiceChip)),
      findsNWidgets(2),
    );
    expect(find.byKey(const Key('route_mode_auto_btn')), findsNothing);
    expect(find.text('局域网直连'), findsOneWidget);
    expect(find.text('GNB 跨网'), findsOneWidget);

    bridge.clearMockInputLogs();
    final stdBtn = find.byKey(const Key('route_mode_standard_btn'));
    final gnbBtn = find.byKey(const Key('route_mode_gnb_first_btn'));
    expect(tester.widget<ChoiceChip>(stdBtn).selected, isTrue);
    expect(tester.widget<ChoiceChip>(gnbBtn).selected, isFalse);
    await tester.ensureVisible(stdBtn);
    await tester.tap(stdBtn);
    await tester.pumpAndSettle();
    expect(bridge.state.networkRouteMode, 'standard');
    expect(bridge.mockDispatchedCommands, [
      {'op': 'set_network_route_mode', 'mode': 'standard'},
    ]);

    bridge.clearMockInputLogs();
    await tester.ensureVisible(gnbBtn);
    await tester.tap(gnbBtn);
    await tester.pumpAndSettle();
    expect(bridge.state.networkRouteMode, 'gnb_first');
    expect(bridge.mockDispatchedCommands, [
      {'op': 'set_network_route_mode', 'mode': 'gnb_first'},
    ]);
    expect(tester.widget<ChoiceChip>(gnbBtn).selected, isTrue);
    expect(find.textContaining('跨网连接需两端启用 GNB'), findsOneWidget);
    bridge.clearMockInputLogs();
    await tester.tap(find.byKey(const Key('route_mode_configure_gnb')));
    await tester.pumpAndSettle();
    expect(
      find.byKey(const Key('gnb_enable_switch')).hitTestable(),
      findsOneWidget,
    );
    expect(bridge.state.gnb.enabled, isFalse);
    expect(bridge.state.gnb.running, isFalse);
    expect(bridge.mockDispatchedCommands, isEmpty);
  });

  testWidgets('Legacy auto follows GNB until the user pins LAN', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(1280, 900);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final bridge = YqFfiBridge.mock(
      initialState: const YqState(
        networkRouteMode: 'auto',
        gnb: YqGnbState(
          supported: true,
          enabled: true,
          binaryFound: true,
          wintunFound: true,
        ),
      ),
    );
    addTearDown(bridge.dispose);
    await tester.pumpWidget(YqDeskApp(bridge: bridge));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('nav_item_settings')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('settings_tab_network')));
    await tester.pumpAndSettle();

    final lan = find.byKey(const Key('route_mode_standard_btn'));
    final gnb = find.byKey(const Key('route_mode_gnb_first_btn'));
    expect(tester.widget<ChoiceChip>(gnb).selected, isTrue);
    expect(find.textContaining('GNB 尚未就绪'), findsOneWidget);
    expect(find.text('检查 GNB 配置'), findsOneWidget);
    bridge.setMockState(
      bridge.state.copyWith(
        gnb: bridge.state.gnb.copyWith(enabled: false, running: true),
      ),
    );
    await tester.pumpAndSettle();
    expect(bridge.state.networkRouteMode, 'auto');
    expect(tester.widget<ChoiceChip>(gnb).selected, isTrue);
    expect(find.textContaining('优先局域网直连'), findsOneWidget);
    expect(find.byKey(const Key('route_mode_configure_gnb')), findsNothing);

    bridge.clearMockInputLogs();
    await tester.tap(lan);
    await tester.pumpAndSettle();
    expect(tester.widget<ChoiceChip>(lan).selected, isTrue);
    expect(tester.widget<ChoiceChip>(gnb).selected, isFalse);
    expect(bridge.state.networkRouteMode, 'standard');
    expect(bridge.state.gnb.running, isTrue);
    expect(bridge.mockDispatchedCommands, [
      {'op': 'set_network_route_mode', 'mode': 'standard'},
    ]);
  });

  testWidgets(
    'HUD displays 5-kind link badge and 1-click GNB hot-upgrade button',
    (tester) async {
      tester.view.physicalSize = const Size(1280, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            peerLabel: 'YQ-AMD',
            hudRelay: true,
            hudPathKind: 'self_relay',
            hudGnbUpgradeReady: true,
            hudPeerGnbIp: '10.199.0.2',
            hudLocalGnbIp: '10.199.0.1',
            fps: 60,
            rttMs: 42,
            width: 1920,
            height: 1080,
          ),
        ),
      );
      addTearDown(bridge.dispose);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Expand floating HUD orb to inspect top bar badge and hot-upgrade chip.
      final orb = find.byKey(const Key('hud_floating_ball'));
      expect(orb, findsOneWidget);
      await tester.tap(orb);
      await tester.pumpAndSettle();

      expect(find.text('自建中继'), findsOneWidget);
      expect(find.byKey(const Key('hud_top_gnb_ip_chip')), findsOneWidget);
      expect(find.text('GNB 10.199.0.2'), findsOneWidget);

      await tester.tap(find.byKey(const Key('hud_net_details_toggle')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('hud_net_peer_gnb_ip')), findsOneWidget);
      expect(find.byKey(const Key('hud_net_local_gnb_ip')), findsOneWidget);

      final upgradeBtn = find.byKey(const Key('hud_gnb_hot_upgrade_btn'));
      expect(upgradeBtn, findsOneWidget);

      bridge.clearMockInputLogs();
      await tester.tap(upgradeBtn);
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands, [
        {'op': 'trigger_gnb_hot_upgrade'},
      ]);
      expect(bridge.state.session.hudRelay, isFalse);
      expect(bridge.state.session.hudPathKind, 'gnb');
      expect(
        find.descendant(
          of: find.byKey(const Key('hud_top_link_capsule')),
          matching: find.text('GNB 跨网'),
        ),
        findsOneWidget,
      );
      expect(
        find.descendant(
          of: find.byKey(const Key('hud_top_gnb_ip_chip')),
          matching: find.text('10.199.0.2'),
        ),
        findsOneWidget,
      );
      expect(find.byKey(const Key('hud_gnb_hot_upgrade_btn')), findsNothing);
    },
  );

  testWidgets(
    'Host Hub cards & Assist local card show GNB IP and direct/punching state without overflow',
    (tester) async {
      for (final size in [const Size(1280, 800), const Size(360, 800)]) {
        tester.view.physicalSize = size;
        tester.view.devicePixelRatio = 1.0;

        final bridge = YqFfiBridge.mock(
          initialState: const YqState(
            deviceId: '310031137',
            deviceName: 'YQ-NB',
            account: YqAccountState(
              loggedIn: true,
              username: 'nightcat',
              thisDeviceBound: true,
            ),
            gnb: YqGnbState(
              supported: true,
              binaryFound: true,
              wintunFound: true,
              enabled: true,
              running: true,
              localNodeId: 1001,
              virtualIp: '10.199.0.1',
              directPeerCount: 1,
              peers: [
                YqGnbPeer(
                  nodeId: 1002,
                  label: 'YQ-AMD',
                  virtualIp: '10.199.0.2',
                  direct: true,
                  latencyMs: 8,
                ),
                YqGnbPeer(
                  nodeId: 1003,
                  label: 'Mac-Pro',
                  virtualIp: '10.199.0.3',
                  direct: false,
                  latencyMs: 0,
                ),
              ],
            ),
            devices: [
              YqDeviceItem(
                id: '310031137',
                name: 'YQ-NB',
                platform: 'windows',
                online: true,
                controlled: false,
                isSelf: true,
                accountBound: true,
                gnbIp: '10.199.0.1',
                gnbDirect: true,
              ),
              YqDeviceItem(
                id: '730534867',
                name: 'YQ-AMD',
                platform: 'windows',
                online: true,
                controlled: false,
                accountBound: true,
                gnbIp: '10.199.0.2',
                gnbDirect: true,
              ),
              YqDeviceItem(
                id: '475960368',
                name: 'Mac-Pro',
                platform: 'macos',
                online: true,
                controlled: false,
                accountBound: true,
                gnbIp: '10.199.0.3',
                gnbDirect: false,
              ),
            ],
          ),
        );
        addTearDown(bridge.dispose);

        await tester.pumpWidget(YqDeskApp(key: ValueKey(size), bridge: bridge));
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        if (size.width >= 760) {
          expect(find.byKey(const Key('device_overview')), findsOneWidget);
          await tester.tap(find.byKey(const Key('nav_item_assist')));
          await tester.pumpAndSettle();
        }
        expect(find.byKey(const Key('assist_local_gnb_badge')), findsOneWidget);

        if (size.width < 760) {
          await tester.tap(
            find.descendant(
              of: find.byKey(const Key('mobile_navigation_bar')),
              matching: find.text('我的设备'),
            ),
          );
        } else {
          await tester.tap(find.byKey(const Key('nav_item_devices')));
        }
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);

        expect(
          find.byKey(const Key('device_gnb_self_badge_310031137')),
          findsOneWidget,
        );
        expect(
          find.descendant(
            of: find.byKey(const Key('device_gnb_ip_chip_310031137')),
            matching: find.text('10.199.0.1'),
          ),
          findsOneWidget,
        );

        expect(
          find.byKey(const Key('device_gnb_badge_730534867')),
          findsOneWidget,
        );
        expect(
          find.descendant(
            of: find.byKey(const Key('device_gnb_ip_chip_730534867')),
            matching: find.text('10.199.0.2'),
          ),
          findsOneWidget,
        );
        expect(
          find.descendant(
            of: find.byKey(const Key('device_gnb_ip_chip_730534867')),
            matching: find.text('8ms'),
          ),
          findsOneWidget,
        );

        expect(
          find.byKey(const Key('device_gnb_punching_badge_475960368')),
          findsOneWidget,
        );
        expect(
          find.descendant(
            of: find.byKey(const Key('device_gnb_ip_chip_475960368')),
            matching: find.text('10.199.0.3'),
          ),
          findsOneWidget,
        );
      }
      tester.view.reset();
    },
  );
}
