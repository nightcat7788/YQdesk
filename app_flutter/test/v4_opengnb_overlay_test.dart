import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/status_banner.dart';

void main() {
  test(
    'YqGnbState, YqGnbPeer, YqDevice.gnbIp, and YqLanDevice.gnbIp serialize cleanly with safe defaults, copyWith, ==, and hashCode',
    () {
      const defaultState = YqState();
      expect(defaultState.gnb, const YqGnbState());
      expect(defaultState.gnb.supported, isFalse);
      expect(defaultState.gnb.binaryFound, isFalse);
      expect(defaultState.gnb.wintunFound, isFalse);
      expect(defaultState.gnb.enabled, isFalse);
      expect(defaultState.gnb.running, isFalse);
      expect(defaultState.gnb.busy, isFalse);
      expect(defaultState.gnb.serviceManaged, isFalse);
      expect(defaultState.gnb.mode, 'account');
      expect(defaultState.gnb.roomId, isEmpty);
      expect(defaultState.gnb.passcodeSet, isFalse);
      expect(defaultState.gnb.customConfDir, isEmpty);
      expect(defaultState.gnb.indexAddr, '107.172.127.175/9001');
      expect(defaultState.gnb.localNodeId, 0);
      expect(defaultState.gnb.virtualIp, isEmpty);
      expect(defaultState.gnb.directPeerCount, 0);
      expect(defaultState.gnb.statusMessage, isEmpty);
      expect(defaultState.gnb.statusKind, 'none');
      expect(defaultState.gnb.peers, isEmpty);
      expect(defaultState.gnb.resolvedStatusKind, YqNetworkStatusKind.none);

      // Missing or malformed gnb payloads fall back safely to defaults.
      final legacy = YqState.fromJson(const {'deviceId': '482910635'});
      expect(legacy.gnb, const YqGnbState());

      final malformed = YqState.fromJson(const {
        'deviceId': '482910635',
        'gnb': 'invalid_gnb_payload',
      });
      expect(malformed.gnb, const YqGnbState());

      // Full 18-field YqGnbState + 7-field YqGnbPeer camelCase snapshot round-trip.
      final parsedState = YqState.fromJson(const {
        'gnb': {
          'supported': true,
          'binaryFound': true,
          'wintunFound': true,
          'enabled': true,
          'running': true,
          'busy': false,
          'serviceManaged': true,
          'mode': ' ROOM ',
          'roomId': '  render-cluster-01  ',
          'passcodeSet': true,
          'customConfDir': r'C:\YQdesk\gnb\conf\1001',
          'indexAddr': '107.172.127.175/9001',
          'localNodeId': 1001,
          'virtualIp': '10.199.1.1',
          'directPeerCount': 1,
          'statusMessage': 'OpenGNB 房间组网已启动',
          'statusKind': ' OK ',
          'peers': [
            {
              'nodeId': 1002,
              'label': 'YQ-AMD',
              'virtualIp': '10.199.1.2',
              'direct': true,
              'latencyMs': 8,
              'rxBytes': 184320,
              'txBytes': 96256,
            },
            {
              'nodeId': 1003,
              'label': 'YQ-LAPTOP',
              'virtualIp': '10.199.1.3',
              'direct': false,
              'latencyMs': -5,
              'rxBytes': -1,
              'txBytes': 2048,
            },
          ],
        },
        'devices': [
          {
            'id': '619204831',
            'name': '设计部渲染主机',
            'platform': 'Windows',
            'online': true,
            'controlled': false,
            'gnbIp': ' 10.199.1.2 ',
          },
        ],
        'lanDevices': [
          {
            'id': 'lan:ZGVzaWduLXJlbmRlci1ob3N0',
            'endpointId': '1122334455667788',
            'shortId': '619204831',
            'name': '设计部渲染主机',
            'platform': 'Windows',
            'lanAddr': '192.168.31.93:65057',
            'ip': '192.168.31.93',
            'accountBound': true,
            'lastSeenUnixMs': 1766680001000,
            'gnbIp': '10.199.1.2',
          },
        ],
      });

      final gnb = parsedState.gnb;
      expect(gnb.supported, isTrue);
      expect(gnb.binaryFound, isTrue);
      expect(gnb.wintunFound, isTrue);
      expect(gnb.enabled, isTrue);
      expect(gnb.running, isTrue);
      expect(gnb.serviceManaged, isTrue);
      expect(gnb.mode, 'room');
      expect(gnb.roomId, 'render-cluster-01');
      expect(gnb.passcodeSet, isTrue);
      expect(gnb.localNodeId, 1001);
      expect(gnb.virtualIp, '10.199.1.1');
      expect(gnb.directPeerCount, 1);
      expect(gnb.statusKind, 'ok');
      expect(gnb.resolvedStatusKind, YqNetworkStatusKind.ok);
      expect(gnb.peers, hasLength(2));
      expect(gnb.peers[0].nodeId, 1002);
      expect(gnb.peers[0].label, 'YQ-AMD');
      expect(gnb.peers[0].virtualIp, '10.199.1.2');
      expect(gnb.peers[0].direct, isTrue);
      expect(gnb.peers[0].latencyMs, 8);
      expect(gnb.peers[1].direct, isFalse);
      expect(gnb.peers[1].latencyMs, 0);
      expect(gnb.peers[1].rxBytes, 0);

      final roundTrippedGnb = YqGnbState.fromJson(gnb.toJson());
      expect(roundTrippedGnb, equals(gnb));
      expect(roundTrippedGnb.hashCode, equals(gnb.hashCode));
      expect(gnb.copyWith(), equals(gnb));
      expect(gnb.copyWith(directPeerCount: 2), isNot(equals(gnb)));
      expect(
        gnb.peers.first.copyWith(latencyMs: 12),
        isNot(equals(gnb.peers.first)),
      );

      // YqDevice & YqLanDevice gnbIp round-trip, defaults, copyWith, ==, hashCode.
      final dev = parsedState.devices.single;
      expect(dev, isA<YqDevice>());
      expect(dev.gnbIp, '10.199.1.2');
      final roundTrippedDev = YqDevice.fromJson(dev.toJson());
      expect(roundTrippedDev, equals(dev));
      expect(roundTrippedDev.hashCode, equals(dev.hashCode));
      expect(dev.copyWith(gnbIp: ''), isNot(equals(dev)));

      final lan = parsedState.lanDevices.single;
      expect(lan, isA<YqLanDevice>());
      expect(lan.gnbIp, '10.199.1.2');
      final roundTrippedLan = YqLanDevice.fromJson(lan.toJson());
      expect(roundTrippedLan, equals(lan));
      expect(roundTrippedLan.hashCode, equals(lan.hashCode));
      expect(lan.toDeviceItem().gnbIp, '10.199.1.2');
    },
  );

  testWidgets(
    'SettingsScreen > 网络 OpenGNB card covers 3 modes, room validation, busy guard, P2P peer list, and DevicesScreen GNB 可用 badge linkage',
    (WidgetTester tester) async {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 960);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      // Navigate to 设置 -> 网络.
      await tester.tap(find.byKey(const Key('nav_item_settings')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('settings_tab_network')));
      await tester.pumpAndSettle();

      final cardFinder = find.byKey(const Key('network_gnb_card'));
      await tester.ensureVisible(cardFinder);
      await tester.pumpAndSettle();

      // Card sits below 局域网发现 and above 网络诊断.
      final lanCardTop = tester.getTopLeft(find.text('启用局域网自动发现')).dy;
      final gnbCardTop = tester.getTopLeft(cardFinder).dy;
      final doctorCardTop = tester
          .getTopLeft(find.byKey(const Key('network_doctor_card')))
          .dy;
      expect(gnbCardTop, greaterThan(lanCardTop));
      expect(doctorCardTop, greaterThan(gnbCardTop));

      // 1. Default idle state: WinTun ready, account mode zero-config box, default indexAddr.
      expect(find.text('GNB 组网'), findsOneWidget);
      expect(find.text('WinTun 签名驱动就绪'), findsOneWidget);
      expect(
        tester
            .widget<Switch>(find.byKey(const Key('gnb_enable_switch')))
            .value,
        isFalse,
      );
      expect(find.byKey(const Key('gnb_mode_selector')), findsOneWidget);
      expect(find.byKey(const Key('gnb_account_mode_info')), findsOneWidget);
      expect(find.textContaining('10.199.0.x'), findsOneWidget);
      expect(find.byKey(const Key('gnb_room_id_field')), findsNothing);
      expect(find.byKey(const Key('gnb_conf_dir_field')), findsNothing);
      expect(
        tester
            .widget<TextField>(find.byKey(const Key('gnb_index_addr_field')))
            .controller!
            .text,
        '107.172.127.175/9001',
      );
      expect(find.byKey(const Key('gnb_status_banner')), findsNothing);

      // 2. Switch to 房间号组网 ('room') -> empty roomId validation error.
      await tester.tap(find.text('房间号组网'));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('gnb_room_id_field')), findsOneWidget);
      expect(find.byKey(const Key('gnb_passcode_field')), findsOneWidget);
      expect(find.byKey(const Key('gnb_account_mode_info')), findsNothing);

      bridge.clearMockInputLogs();
      final applyBtn = find.byKey(const Key('gnb_apply_btn'));
      await tester.ensureVisible(applyBtn);
      await tester.tap(applyBtn);
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands.last['op'], 'gnb_save_and_toggle');
      expect(bridge.mockDispatchedCommands.last['mode'], 'room');
      expect(bridge.state.gnb.running, isFalse);
      expect(
        tester
            .widget<YqStatusBanner>(find.byKey(const Key('gnb_status_banner')))
            .kind,
        YqNetworkStatusKind.error,
      );
      expect(find.textContaining('房间号不能为空'), findsOneWidget);

      // 3. Switch to 自定义 conf 目录 ('custom_conf') -> empty confDir validation error.
      await tester.tap(find.text('自定义 conf 目录'));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('gnb_conf_dir_field')), findsOneWidget);
      expect(find.byKey(const Key('gnb_room_id_field')), findsNothing);

      await tester.ensureVisible(applyBtn);
      await tester.tap(applyBtn);
      await tester.pumpAndSettle();
      expect(bridge.mockDispatchedCommands.last['mode'], 'custom_conf');
      expect(bridge.state.gnb.running, isFalse);
      expect(
        tester
            .widget<YqStatusBanner>(find.byKey(const Key('gnb_status_banner')))
            .kind,
        YqNetworkStatusKind.error,
      );

      // 4. Switch back to 房间号组网, fill roomId & passcode, apply -> running Node 1001 + peer 1002.
      await tester.tap(find.text('房间号组网'));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.byKey(const Key('gnb_room_id_field')),
        'studio-mesh-01',
      );
      await tester.enterText(
        find.byKey(const Key('gnb_passcode_field')),
        's3cr3t-pass',
      );
      bridge.clearMockInputLogs();
      await tester.ensureVisible(applyBtn);
      await tester.tap(applyBtn);
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands.last, {
        'op': 'gnb_save_and_toggle',
        'enabled': true,
        'mode': 'room',
        'roomId': 'studio-mesh-01',
        'passcode': 's3cr3t-pass',
        'customConfDir': '',
        'indexAddr': '107.172.127.175/9001',
      });
      expect(bridge.state.gnb.running, isTrue);
      expect(bridge.state.gnb.passcodeSet, isTrue);
      expect(
        find.text('已启用 · 本机 10.199.0.1 (Node 1001) · 直连 1 台'),
        findsOneWidget,
      );
      // Passcode input clears plaintext and displays passcodeSet hint.
      expect(
        tester
            .widget<TextField>(find.byKey(const Key('gnb_passcode_field')))
            .controller!
            .text,
        isEmpty,
      );
      expect(find.textContaining('已设置口令，留空保持原口令'), findsWidgets);

      // Peer row renders Node 1002 / YQ-AMD / 10.199.0.2 / P2P 直连 / 8 ms.
      final peerRow = find.byKey(const Key('gnb_peer_row_1002'));
      await tester.ensureVisible(peerRow);
      expect(peerRow, findsOneWidget);
      expect(find.text('YQ-AMD'), findsOneWidget);
      expect(find.text('Node 1002'), findsOneWidget);
      expect(find.text('10.199.0.2'), findsOneWidget);
      expect(find.text('P2P 直连'), findsOneWidget);
      expect(find.text('8 ms'), findsOneWidget);

      // 5. Service-managed badge + punching peer badge + busy spinner guard + refresh button.
      bridge.setMockState(
        bridge.state.copyWith(
          gnb: bridge.state.gnb.copyWith(
            serviceManaged: true,
            busy: true,
            peers: const [
              YqGnbPeer(
                nodeId: 1002,
                label: 'YQ-AMD',
                virtualIp: '10.199.0.2',
                direct: true,
                latencyMs: 8,
                rxBytes: 184320,
                txBytes: 96256,
              ),
              YqGnbPeer(
                nodeId: 1003,
                label: 'YQ-OFFICE',
                virtualIp: '10.199.0.3',
                direct: false,
                latencyMs: 0,
                rxBytes: 1024,
                txBytes: 2048,
              ),
            ],
          ),
        ),
      );
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 100));

      expect(find.text('服务免 UAC 托管'), findsOneWidget);
      expect(find.text('打洞寻址中'), findsOneWidget);
      final refreshBtn = find.byKey(const Key('gnb_refresh_btn'));
      expect(tester.widget<ButtonStyleButton>(applyBtn).onPressed, isNull);
      expect(tester.widget<ButtonStyleButton>(refreshBtn).onPressed, isNull);
      expect(
        find.descendant(
          of: applyBtn,
          matching: find.byType(CircularProgressIndicator),
        ),
        findsOneWidget,
      );

      bridge.setMockState(
        bridge.state.copyWith(gnb: bridge.state.gnb.copyWith(busy: false)),
      );
      await tester.pumpAndSettle();

      bridge.clearMockInputLogs();
      await tester.ensureVisible(refreshBtn);
      await tester.tap(refreshBtn);
      await tester.pumpAndSettle();
      expect(
        bridge.mockDispatchedCommands.last,
        equals(const {'op': 'gnb_refresh'}),
      );

      // 6. Navigate to 我的设备 -> online peer renders emerald GNB 可用 badge with a separate presence label.
      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();

      expect(
        find.byKey(const Key('device_gnb_badge_619204831')),
        findsOneWidget,
      );
      expect(find.text('GNB 可用'), findsOneWidget);
      expect(find.text('在线'), findsOneWidget);
      expect(find.text('QUIC · 低延迟就绪'), findsNothing);
      expect(
        find.byKey(const Key('device_gnb_badge_738491205')),
        findsNothing,
      );

      // Also verify lanDevice.gnbIp fallback when device.gnbIp is empty.
      bridge.setMockState(
        bridge.state.copyWith(
          devices: bridge.state.devices
              .map((d) => d.copyWith(gnbIp: ''))
              .toList(growable: false),
          lanDevices: const [
            YqLanDevice(
              id: 'lan:ZGVzaWduLXJlbmRlci1ob3N0',
              endpointId: '1122334455667788',
              shortId: '619204831',
              name: '设计部渲染主机',
              platform: 'Windows',
              lanAddr: '192.168.31.93:65057',
              ip: '192.168.31.93',
              accountBound: true,
              gnbIp: '10.199.0.2',
            ),
          ],
        ),
      );
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('device_gnb_badge_619204831')),
        findsOneWidget,
      );

      // Turning off OpenGNB clears gnbIp and removes GNB 可用 badge.
      bridge.saveAndToggleGnb(enabled: false, mode: 'room');
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('device_gnb_badge_619204831')),
        findsNothing,
      );
      expect(find.text('GNB 可用'), findsNothing);
      expect(find.text('在线'), findsOneWidget);
      expect(find.text('QUIC · 低延迟就绪'), findsNothing);
    },
  );

  for (final themeMode in [ThemeMode.light, ThemeMode.dark]) {
    testWidgets(
      'OpenGNB settings card and DevicesScreen GNB 可用 badge have zero layout overflow at 360x800 and 1280x800 in ${themeMode.name} theme',
      (WidgetTester tester) async {
        final bridge = YqFfiBridge.mock();
        addTearDown(bridge.dispose);

        for (final size in [const Size(360, 800), const Size(1280, 800)]) {
          tester.view.physicalSize = size;
          tester.view.devicePixelRatio = 1.0;

          bridge.setMockState(YqFfiBridge.mock().state);

          await tester.pumpWidget(
            YqDeskApp(bridge: bridge, initialThemeMode: themeMode),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          // Navigate to 设置 -> 网络.
          if (size.width < 760) {
            await tester.tap(
              find.descendant(
                of: find.byKey(const Key('mobile_navigation_bar')),
                matching: find.text('设置'),
              ),
            );
          } else {
            await tester.tap(find.byKey(const Key('nav_item_settings')));
          }
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          await tester.ensureVisible(
            find.byKey(const Key('settings_tab_network')),
          );
          await tester.tap(find.byKey(const Key('settings_tab_network')));
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          // 1. Idle account mode overflow check.
          await tester.ensureVisible(
            find.byKey(const Key('network_gnb_card')),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          // 2. Missing component warning state overflow check.
          bridge.setMockState(
            bridge.state.copyWith(
              gnb: const YqGnbState(
                supported: true,
                binaryFound: false,
                wintunFound: false,
                statusMessage: '未检测到同目录 gnb.exe 与微软 WHQL 签名 wintun.dll 组件',
                statusKind: 'error',
              ),
            ),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          // 3. Room mode with passcodeSet & busy spinner overflow check.
          bridge.setMockState(
            bridge.state.copyWith(
              gnb: const YqGnbState(
                supported: true,
                binaryFound: true,
                wintunFound: true,
                mode: 'room',
                roomId: 'enterprise-cross-nat-room-2026',
                passcodeSet: true,
                busy: true,
                statusMessage: '正在向目录服务器申请零冲突虚拟网段并拉起 WinTun 网卡…',
                statusKind: 'info',
              ),
            ),
          );
          await tester.pump();
          await tester.pump(const Duration(milliseconds: 100));
          expect(tester.takeException(), isNull);

          // 4. Running + serviceManaged + P2P direct & punching peers overflow check.
          bridge.setMockState(
            bridge.state.copyWith(
              devices: bridge.state.devices
                  .map(
                    (d) => d.online
                        ? d.copyWith(
                            isLan: true,
                            lanAddr: '192.168.31.93:65057',
                            gnbIp: '10.199.0.2',
                          )
                        : d,
                  )
                  .toList(growable: false),
              gnb: const YqGnbState(
                supported: true,
                binaryFound: true,
                wintunFound: true,
                enabled: true,
                running: true,
                serviceManaged: true,
                mode: 'custom_conf',
                customConfDir:
                    r'C:\ProgramData\YQdesk\gnb\custom_enterprise_conf\1001',
                indexAddr: '107.172.127.175/9001',
                localNodeId: 1001,
                virtualIp: '10.199.0.1',
                directPeerCount: 1,
                statusMessage:
                    'OpenGNB 虚拟专网运行正常：本机 10.199.0.1 (Node 1001) 已直连 1 台设备',
                statusKind: 'ok',
                peers: [
                  YqGnbPeer(
                    nodeId: 1002,
                    label: 'YQ-AMD 渲染工作站 Pro',
                    virtualIp: '10.199.0.2',
                    direct: true,
                    latencyMs: 8,
                    rxBytes: 52428800,
                    txBytes: 18874368,
                  ),
                  YqGnbPeer(
                    nodeId: 1003,
                    label: '跨运营商移动笔记本节点',
                    virtualIp: '10.199.0.3',
                    direct: false,
                    latencyMs: 0,
                    rxBytes: 4096,
                    txBytes: 8192,
                  ),
                ],
              ),
            ),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          // 5. Switch to 我的设备 and verify GNB 可用 badge overflow-free in Grid & List views.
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
          expect(find.text('GNB 可用'), findsOneWidget);

          await tester.tap(find.byKey(const Key('devices_view_list_btn')));
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
          expect(find.text('GNB 可用'), findsOneWidget);
        }
        addTearDown(tester.view.reset);
      },
    );
  }
}
