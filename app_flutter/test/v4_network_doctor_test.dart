import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/status_banner.dart';

void main() {
  test(
    'YqDoctorItem and YqNetworkDoctorState serialize cleanly with safe empty defaults, clamping, copyWith, ==, and hashCode',
    () {
      const defaultState = YqState();
      expect(defaultState.doctor, const YqNetworkDoctorState());
      expect(defaultState.doctor.running, isFalse);
      expect(defaultState.doctor.grade, isEmpty);
      expect(defaultState.doctor.summary, isEmpty);
      expect(defaultState.doctor.advice, isEmpty);
      expect(defaultState.doctor.checkedUnixMs, 0);
      expect(defaultState.doctor.items, isEmpty);
      expect(defaultState.doctor.hasResult, isFalse);

      // Missing or malformed doctor field in JSON safely falls back to empty default state.
      final legacy = YqState.fromJson(const {'deviceId': '482910635'});
      expect(legacy.doctor, const YqNetworkDoctorState());
      expect(legacy.doctor.hasResult, isFalse);

      final malformed = YqState.fromJson(const {
        'deviceId': '482910635',
        'doctor': 'invalid_doctor_payload',
      });
      expect(malformed.doctor, const YqNetworkDoctorState());

      // Negative latencyMs / checkedUnixMs are clamped to 0 and status/grade normalized.
      final normalized = YqNetworkDoctorState.fromJson(const {
        'running': false,
        'grade': ' FAIR ',
        'summary': 'UDP 快速通道受限',
        'advice': '请检查本地防火墙 UDP 出站规则',
        'checkedUnixMs': -99,
        'items': [
          {
            'id': 'relay_udp',
            'label': '自建中继 UDP 快速通道',
            'status': 'WARN',
            'latencyMs': -12,
            'detail': '1380B 探针超时，已回退 TCP 中继',
          },
          {
            'id': 'directory',
            'label': '目录服务器 HTTPS',
            'status': 'ERROR',
            'latencyMs': 240,
            'detail': '连接超时',
          },
        ],
      });
      expect(normalized.grade, 'fair');
      expect(normalized.checkedUnixMs, 0);
      expect(normalized.hasResult, isTrue);
      expect(normalized.items, hasLength(2));
      expect(normalized.items[0].status, 'warn');
      expect(normalized.items[0].latencyMs, 0);
      expect(normalized.items[1].status, 'error');
      expect(normalized.items[1].latencyMs, 240);

      // Full 5-item Rust <-> Dart camelCase snapshot round-trip.
      final parsed = YqState.fromJson(const {
        'doctor': {
          'running': false,
          'grade': 'good',
          'summary': '5 项链路探测全部通过',
          'advice': '直连与自建中继 UDP 1380B 快速通道均处于最佳状态',
          'checkedUnixMs': 1766700000123,
          'items': [
            {
              'id': 'dual_stack',
              'label': '双栈网卡',
              'status': 'ok',
              'latencyMs': 0,
              'detail': 'IPv4 + 全局 IPv6 可用',
            },
            {
              'id': 'directory',
              'label': '目录服务器',
              'status': 'ok',
              'latencyMs': 19,
              'detail': 'HTTPS /health 200 OK',
            },
            {
              'id': 'relay_tcp',
              'label': '自建中继 TCP',
              'status': 'ok',
              'latencyMs': 15,
              'detail': 'TCP 8711 握手成功',
            },
            {
              'id': 'relay_udp',
              'label': '自建中继 UDP',
              'status': 'ok',
              'latencyMs': 11,
              'detail': 'YQUDP01 1380B 满载回显通过',
            },
            {
              'id': 'lan_beacon',
              'label': '局域网发现',
              'status': 'ok',
              'latencyMs': 0,
              'detail': 'UDP 48710 正常',
            },
          ],
        },
      });

      expect(parsed.doctor.running, isFalse);
      expect(parsed.doctor.grade, 'good');
      expect(parsed.doctor.checkedUnixMs, 1766700000123);
      expect(parsed.doctor.items, hasLength(5));

      final roundTripped = YqNetworkDoctorState.fromJson(
        parsed.doctor.toJson(),
      );
      expect(roundTripped, equals(parsed.doctor));
      expect(roundTripped.hashCode, equals(parsed.doctor.hashCode));
      expect(parsed.doctor.copyWith(), equals(parsed.doctor));
      expect(
        parsed.doctor.copyWith(running: true),
        isNot(equals(parsed.doctor)),
      );
      expect(
        parsed.doctor.items.first.copyWith(latencyMs: 3),
        isNot(equals(parsed.doctor.items.first)),
      );
    },
  );

  testWidgets(
    'SettingsScreen > 网络 renders 4 doctor states, 6 LAN/GNB checks and legacy latency badges',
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

      // State 1: Idle empty state before diagnosis has run.
      expect(find.byKey(const Key('network_doctor_card')), findsOneWidget);
      expect(find.text('网络诊断'), findsOneWidget);
      expect(
        find.byKey(const Key('network_doctor_empty_state')),
        findsOneWidget,
      );
      for (final chip in [
        '物理网卡 IPv4',
        '局域网发现',
        '目录服务',
        'GNB 运行状态',
        'GNB 节点',
        '代理 / TUN',
      ]) {
        expect(
          find.descendant(
            of: find.byKey(const Key('network_doctor_empty_state')),
            matching: find.text(chip),
          ),
          findsOneWidget,
        );
      }
      expect(find.textContaining('1380B'), findsNothing);
      expect(
        find.byKey(const Key('network_doctor_summary_banner')),
        findsNothing,
      );
      final runBtnFinder = find.byKey(const Key('network_doctor_run_btn'));
      expect(runBtnFinder, findsOneWidget);
      expect(find.text('开始网络诊断'), findsOneWidget);

      // State 2: Running loading state disables button and shows spinner + "正在探测链路…".
      bridge.setMockState(
        bridge.state.copyWith(
          doctor: const YqNetworkDoctorState(running: true),
        ),
      );
      await tester.pump();

      expect(
        find.byKey(const Key('network_doctor_loading_state')),
        findsOneWidget,
      );
      expect(find.text('正在探测链路…'), findsOneWidget);
      expect(find.byType(CircularProgressIndicator), findsWidgets);
      expect(tester.widget<FilledButton>(runBtnFinder).onPressed, isNull);

      bridge.clearMockInputLogs();
      await tester.tap(runBtnFinder, warnIfMissed: false);
      await tester.pump();
      expect(bridge.mockDispatchedCommands, isEmpty);

      // Return to idle, then tap "开始网络诊断" -> dispatches {'op': 'network_doctor_run'}
      // and transitions to State 3 (good summary banner) + State 4 (6 items).
      bridge.setMockState(
        bridge.state.copyWith(doctor: const YqNetworkDoctorState()),
      );
      await tester.pumpAndSettle();

      bridge.clearMockInputLogs();
      await tester.ensureVisible(runBtnFinder);
      await tester.tap(runBtnFinder);
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands, [
        {'op': 'network_doctor_run'},
      ]);
      final YqActionResult directRes = bridge.runNetworkDoctor();
      expect(directRes.ok, isTrue);
      await tester.pumpAndSettle();

      // Button switches to "重新诊断" after diagnosis completes.
      expect(find.text('重新诊断'), findsOneWidget);
      expect(tester.widget<FilledButton>(runBtnFinder).onPressed, isNotNull);

      // State 3 (good -> green YqNetworkStatusKind.ok banner with summary & advice).
      final goodBanner = tester.widget<YqStatusBanner>(
        find.byKey(const Key('network_doctor_summary_banner')),
      );
      expect(goodBanner.kind, YqNetworkStatusKind.ok);
      expect(find.text(bridge.state.doctor.summary), findsOneWidget);
      expect(find.text(bridge.state.doctor.advice), findsOneWidget);

      // State 4: Only the new LAN / GNB checks. No probe times for local state.
      expect(bridge.state.doctor.items.map((e) => e.id), [
        'lan_interface',
        'lan_beacon',
        'directory',
        'gnb_runtime',
        'gnb_peer',
        'proxy_tun',
      ]);
      for (final item in bridge.state.doctor.items) {
        final id = item.id;
        expect(find.byKey(Key('network_doctor_item_$id')), findsOneWidget);
        expect(
          find.byKey(Key('network_doctor_latency_$id')),
          id == 'directory' ? findsOneWidget : findsNothing,
        );
      }
      expect(find.text('18 ms'), findsOneWidget);
      expect(find.textContaining('中继'), findsNothing);

      // Older libraries may still return the original five checks. Preserve
      // the same latency and rendering expectations for those snapshots.
      bridge.setMockState(
        bridge.state.copyWith(
          doctor: bridge.state.doctor.copyWith(
            items: const [
              YqDoctorItem(id: 'dual_stack', label: '双栈网卡'),
              YqDoctorItem(id: 'directory', latencyMs: 18),
              YqDoctorItem(id: 'relay_tcp', label: '自建中继 TCP', latencyMs: 15),
              YqDoctorItem(id: 'relay_udp', label: '自建中继 UDP', latencyMs: 12),
              YqDoctorItem(id: 'lan_beacon'),
            ],
          ),
        ),
      );
      await tester.pumpAndSettle();
      for (final id in [
        'dual_stack',
        'directory',
        'relay_tcp',
        'relay_udp',
        'lan_beacon',
      ]) {
        expect(find.byKey(Key('network_doctor_item_$id')), findsOneWidget);
      }
      expect(
        find.byKey(const Key('network_doctor_latency_dual_stack')),
        findsNothing,
      );
      expect(
        find.byKey(const Key('network_doctor_latency_lan_beacon')),
        findsNothing,
      );
      expect(
        find.byKey(const Key('network_doctor_latency_directory')),
        findsOneWidget,
      );
      expect(find.text('18 ms'), findsOneWidget);
      expect(
        find.byKey(const Key('network_doctor_latency_relay_tcp')),
        findsOneWidget,
      );
      expect(find.text('15 ms'), findsOneWidget);
      expect(
        find.byKey(const Key('network_doctor_latency_relay_udp')),
        findsOneWidget,
      );
      expect(find.text('12 ms'), findsOneWidget);

      // State 3 (fair -> info banner + amber badge, warn item).
      bridge.setMockState(
        bridge.state.copyWith(
          doctor: bridge.state.doctor.copyWith(
            grade: 'fair',
            summary: '网络链路一般：自建中继 UDP 被运营商限速，已回退 TCP 中继',
            advice: '建议放行服务器 UDP 8711 端口以启用快速通道。',
            items: [
              ...bridge.state.doctor.items.take(3),
              const YqDoctorItem(
                id: 'relay_udp',
                label: '自建中继 UDP 快速通道',
                status: 'warn',
                latencyMs: 0,
                detail: '1380B 探针丢包，将自动回退 QUIC/TCP 保底通道',
              ),
              bridge.state.doctor.items.last,
            ],
          ),
        ),
      );
      await tester.pumpAndSettle();

      final fairBanner = tester.widget<YqStatusBanner>(
        find.byKey(const Key('network_doctor_summary_banner')),
      );
      expect(fairBanner.kind, YqNetworkStatusKind.info);
      expect(
        find.text('网络链路一般：自建中继 UDP 被运营商限速，已回退 TCP 中继'),
        findsOneWidget,
      );
      expect(find.text('建议放行服务器 UDP 8711 端口以启用快速通道。'), findsOneWidget);
      expect(
        find.byKey(const Key('network_doctor_latency_relay_udp')),
        findsNothing,
      );

      // State 3 (poor -> error banner, error items).
      bridge.setMockState(
        bridge.state.copyWith(
          doctor: const YqNetworkDoctorState(
            running: false,
            grade: 'poor',
            summary: '网络链路异常：目录服务器与中继节点均不可达',
            advice: '请检查本机网络连接或确认自建服务器地址是否正确。',
            checkedUnixMs: 1766700099000,
            items: [
              YqDoctorItem(
                id: 'directory',
                label: '目录服务器 HTTPS',
                status: 'error',
                latencyMs: 0,
                detail: 'HTTPS 握手超时 (2500 ms)',
              ),
            ],
          ),
        ),
      );
      await tester.pumpAndSettle();

      final poorBanner = tester.widget<YqStatusBanner>(
        find.byKey(const Key('network_doctor_summary_banner')),
      );
      expect(poorBanner.kind, YqNetworkStatusKind.error);
      expect(find.text('网络链路异常：目录服务器与中继节点均不可达'), findsOneWidget);
      expect(find.text('请检查本机网络连接或确认自建服务器地址是否正确。'), findsOneWidget);
    },
  );

  for (final themeMode in [ThemeMode.light, ThemeMode.dark]) {
    testWidgets(
      'Network Doctor card has zero layout overflow at 360x800 and 1280x800 across all 4 states in ${themeMode.name} theme',
      (WidgetTester tester) async {
        final bridge = YqFfiBridge.mock();
        addTearDown(bridge.dispose);

        for (final size in [const Size(360, 800), const Size(1280, 800)]) {
          tester.view.physicalSize = size;
          tester.view.devicePixelRatio = 1.0;

          bridge.setMockState(
            bridge.state.copyWith(doctor: const YqNetworkDoctorState()),
          );

          await tester.pumpWidget(
            YqDeskApp(bridge: bridge, initialThemeMode: themeMode),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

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

          await tester.ensureVisible(
            find.byKey(const Key('settings_tab_network')),
          );
          await tester.tap(find.byKey(const Key('settings_tab_network')));
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          // 1. Idle state overflow check.
          await tester.ensureVisible(
            find.byKey(const Key('network_doctor_card')),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);

          // 2. Running state overflow check.
          bridge.setMockState(
            bridge.state.copyWith(
              doctor: const YqNetworkDoctorState(running: true),
            ),
          );
          await tester.pump();
          expect(tester.takeException(), isNull);

          // 3. Completed state with long labels/details and latency badges overflow check.
          bridge.setMockState(
            bridge.state.copyWith(
              doctor: const YqNetworkDoctorState(
                running: false,
                grade: 'fair',
                summary:
                    '综合评估一般：双栈 IPv4/IPv6 与目录 HTTPS 正常，但 UDP 1380B 满载包存在分片',
                advice:
                    '建议检查企业网关或隧道 VPN 的 MTU 配置，YQdesk 已自动将 QUIC 上限收敛至 1380 字节保障稳定传输。',
                checkedUnixMs: 1766700123456,
                items: [
                  YqDoctorItem(
                    id: 'dual_stack',
                    label: '双栈网卡连通性检测 (IPv4 / Global IPv6)',
                    status: 'ok',
                    latencyMs: 0,
                    detail: '192.168.31.42 + 240e:3b0:1234:5678::8888 双栈就绪',
                  ),
                  YqDoctorItem(
                    id: 'directory',
                    label: '自建目录服务器 HTTPS 握手探测',
                    status: 'ok',
                    latencyMs: 128,
                    detail: 'https://portal-edge-gateway.yqdesk.example.org:8443/health 连通',
                  ),
                  YqDoctorItem(
                    id: 'relay_tcp',
                    label: '自建中继节点 TCP 保底转发通道',
                    status: 'ok',
                    latencyMs: 96,
                    detail: 'relay://edge-cn-shanghai-01.yqdesk.example.org:8711 握手正常',
                  ),
                  YqDoctorItem(
                    id: 'relay_udp',
                    label: '自建中继同端口 UDP 1380B 快速通道探针',
                    status: 'warn',
                    latencyMs: 145,
                    detail: '短包可达但 1380B 载荷回显仅收到 1200B，可能存在隧道分片截断',
                  ),
                  YqDoctorItem(
                    id: 'lan_beacon',
                    label: '局域网 UDP 48710 自动发现与信标校验',
                    status: 'error',
                    latencyMs: 0,
                    detail: 'UDP 48710 端口被受控安全策略拦截，同网段直连将回退目录寻址',
                  ),
                ],
              ),
            ),
          );
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
        }
        addTearDown(tester.view.reset);
      },
    );
  }

  testWidgets(
    'Settings Network supports directPhysicalNic switch and Doctor 2.0 proxy/AI copy buttons',
    (WidgetTester tester) async {
      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      final bridge = YqFfiBridge.mock(
        initialState: const YqState(
          deviceId: '310031137',
          deviceName: 'YQ-NB',
          serverUrl: 'https://desktop.homedns.net',
          directPhysicalNic: false,
        ),
      );
      addTearDown(bridge.dispose);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_settings')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('settings_tab_network')));
      await tester.pumpAndSettle();

      final nicSwitch = find.byKey(
        const Key('settings_direct_physical_nic_switch'),
      );
      expect(nicSwitch, findsOneWidget);
      bridge.clearMockInputLogs();
      await tester.ensureVisible(nicSwitch);
      await tester.tap(nicSwitch);
      await tester.pumpAndSettle();

      expect(bridge.mockDispatchedCommands, [
        {'op': 'set_direct_physical_nic', 'enabled': true},
      ]);
      expect(bridge.state.directPhysicalNic, isTrue);

      final runBtn = find.byKey(const Key('network_doctor_run_btn'));
      await tester.ensureVisible(runBtn);
      await tester.tap(runBtn);
      await tester.pumpAndSettle();

      expect(
        find.byKey(const Key('network_doctor_item_proxy_tun')),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('network_doctor_copy_proxy_rules_btn')),
        findsOneWidget,
      );
      expect(
        find.byKey(const Key('network_doctor_copy_ai_prompt_btn')),
        findsOneWidget,
      );
      expect(tester.takeException(), isNull);
    },
  );
}
