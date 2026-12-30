import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

void main() {
  test(
    'YqDeviceItem and YqState support tags, healthSummary, and deviceHealth in fromJson, copyWith, ==, and hashCode',
    () {
      const defaultDevice = YqDeviceItem(
        id: '619204831',
        name: 'Host A',
        platform: 'Windows',
        online: true,
        controlled: false,
      );
      expect(defaultDevice.tags, isEmpty);
      expect(defaultDevice.healthSummary, isEmpty);

      const defaultState = YqState();
      expect(defaultState.deviceHealth, isEmpty);

      final parsedState = YqState.fromJson(const {
        'deviceId': '482910635',
        'deviceHealth': '16核 · 内存 12/32 GB · 磁盘余 240 GB · 运行 2天',
        'devices': [
          {
            'id': '619204831',
            'name': '设计部渲染主机',
            'platform': 'Windows',
            'online': true,
            'controlled': false,
            'tags': ['公司', '开发机', '公司', '  '],
            'healthSummary': '24核 · 内存 28/64 GB · 磁盘余 512 GB · 运行 15天',
          },
          {
            'id': '738491205',
            'name': 'Legacy Node',
            'platform': 'Linux',
            'online': false,
            'controlled': false,
          },
        ],
      });

      expect(
        parsedState.deviceHealth,
        '16核 · 内存 12/32 GB · 磁盘余 240 GB · 运行 2天',
      );
      final updatedState = parsedState.copyWith(
        deviceHealth: '16核 · 内存 14/32 GB · 磁盘余 239 GB · 运行 2天',
      );
      expect(
        updatedState.deviceHealth,
        '16核 · 内存 14/32 GB · 磁盘余 239 GB · 运行 2天',
      );

      final devA = parsedState.devices.first;
      expect(devA.tags, ['公司', '开发机']);
      expect(devA.healthSummary, '24核 · 内存 28/64 GB · 磁盘余 512 GB · 运行 15天');
      expect(parsedState.devices.last.tags, isEmpty);
      expect(parsedState.devices.last.healthSummary, isEmpty);

      final devB = YqDeviceItem.fromJson(devA.toJson());
      expect(devA, equals(devB));
      expect(devA.hashCode, equals(devB.hashCode));

      // Deep list equality distinguishes tag order and content.
      final reordered = devA.copyWith(tags: ['开发机', '公司']);
      expect(reordered, isNot(equals(devA)));

      final diffHealth = devA.copyWith(healthSummary: '8核 · 内存 4/16 GB');
      expect(diffHealth, isNot(equals(devA)));
      expect(diffHealth.tags, ['公司', '开发机']);
    },
  );

  test(
    'YqFfiBridge.mock simulates set_device_tags with trim, deduplication, <=16 char clamp, and max 6 tags cap',
    () {
      final bridge = YqFfiBridge.mock();
      addTearDown(bridge.dispose);

      // Default mock state keeps clean empty tags/health so legacy tests stay unaffected.
      expect(bridge.state.deviceHealth, isEmpty);
      expect(bridge.state.devices.every((d) => d.tags.isEmpty), isTrue);

      bridge.clearMockInputLogs();
      final res = bridge.setDeviceTags(
        id: '619204831',
        tags: const [
          '  家里  ',
          '家里',
          '',
          '公司',
          '服务器',
          '客户',
          '开发机',
          '一二三四五六七八九十一二三四五六EXTRA',
          '第七个超限标签',
        ],
      );
      expect(res.ok, isTrue);
      expect(bridge.mockDispatchedCommands.last['op'], 'set_device_tags');
      expect(bridge.mockDispatchedCommands.last['id'], '619204831');

      final updated = bridge.state.devices.firstWhere(
        (d) => d.id == '619204831',
      );
      expect(updated.tags.length, 6);
      expect(updated.tags, [
        '家里',
        '公司',
        '服务器',
        '客户',
        '开发机',
        '一二三四五六七八九十一二三四五六',
      ]);
      expect(updated.tags.every((t) => t.runes.length <= 16), isTrue);

      // Clearing tags updates the device back to empty list.
      final clearRes = bridge.setDeviceTags(id: '619204831', tags: const []);
      expect(clearRes.ok, isTrue);
      expect(
        bridge.state.devices.firstWhere((d) => d.id == '619204831').tags,
        isEmpty,
      );
    },
  );

  testWidgets(
    'DevicesScreen supports editing preset & custom tags (including isSelf card), 6-tag limit hint, dynamic tag filter chips, and auto-reset when tag is deleted',
    (WidgetTester tester) async {
      final base = YqFfiBridge.mock().state;
      final bridge = YqFfiBridge.mock(
        initialState: base.copyWith(
          account: const YqAccountState(
            loggedIn: true,
            username: 'ops_lead',
            thisDeviceBound: true,
            peerCount: 3,
          ),
          devices: const [
            YqDeviceItem(
              id: '482910635',
              name: '本机主力工作站',
              platform: 'Windows',
              online: true,
              controlled: false,
              isSelf: true,
              accountBound: true,
            ),
            YqDeviceItem(
              id: '619204831',
              name: '设计部渲染主机',
              platform: 'Windows',
              online: true,
              controlled: false,
              accountBound: true,
            ),
            YqDeviceItem(
              id: '738491205',
              name: 'CI 构建节点 Ubuntu',
              platform: 'Linux',
              online: false,
              controlled: false,
              accountBound: true,
              mac: 'AA:BB:CC:DD:EE:01',
            ),
          ],
        ),
      );
      addTearDown(bridge.dispose);

      tester.view.physicalSize = const Size(1280, 880);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('nav_item_devices')));
      await tester.pumpAndSettle();

      // When no device has tags, dynamic tag filter bar is hidden.
      expect(find.byKey(const Key('devices_tag_filter_bar')), findsNothing);

      // 1. Self device card also exposes ⋯ -> 编辑标签 and 复制设备 ID.
      await tester.tap(find.byKey(const Key('device_more_menu_482910635')));
      await tester.pumpAndSettle();
      expect(find.text('复制设备 ID'), findsOneWidget);
      expect(
        find.byKey(const Key('device_menu_tags_482910635')),
        findsOneWidget,
      );
      await tester.tap(find.byKey(const Key('device_menu_tags_482910635')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('device_tags_dialog')), findsOneWidget);
      expect(find.textContaining('本机主力工作站'), findsWidgets);

      await tester.tap(find.byKey(const Key('tag_preset_家里')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('tag_save_btn')));
      await tester.pumpAndSettle();

      expect(
        bridge.state.devices.firstWhere((d) => d.id == '482910635').tags,
        ['家里'],
      );
      expect(find.byKey(const Key('device_tag_filter_家里')), findsOneWidget);

      // 2. Edit peer device tags: select presets, add custom tags, test 6-tag limit hint & click-to-remove.
      await tester.tap(find.byKey(const Key('device_more_menu_619204831')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_menu_tags_619204831')));
      await tester.pumpAndSettle();

      expect(find.byKey(const Key('device_tags_dialog')), findsOneWidget);
      expect(find.textContaining('设计部渲染主机'), findsWidgets);

      // Custom tag exceeding 16 characters is rejected with clear hint.
      await tester.enterText(
        find.byKey(const Key('tag_custom_input')),
        '一二三四五六七八九十一二三四五六七',
      );
      await tester.tap(find.byKey(const Key('tag_add_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('tag_limit_hint')), findsOneWidget);
      expect(find.textContaining('16 个字符'), findsWidgets);

      // Select all 5 built-in presets.
      for (final preset in ['家里', '公司', '服务器', '客户', '开发机']) {
        await tester.tap(find.byKey(Key('tag_preset_$preset')));
        await tester.pumpAndSettle();
      }

      // Add a 6th custom tag -> hits 6-tag limit and displays gentle limit hint.
      await tester.enterText(
        find.byKey(const Key('tag_custom_input')),
        'GPU集群',
      );
      await tester.tap(find.byKey(const Key('tag_add_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('tag_selected_GPU集群')), findsOneWidget);
      expect(find.byKey(const Key('tag_limit_hint')), findsOneWidget);
      expect(find.textContaining('6 个标签'), findsWidgets);

      // Attempting to add a 7th tag keeps count at 6 and shows gentle warning.
      await tester.enterText(
        find.byKey(const Key('tag_custom_input')),
        '超限标签',
      );
      await tester.tap(find.byKey(const Key('tag_add_btn')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('tag_selected_超限标签')), findsNothing);
      expect(find.byKey(const Key('tag_limit_hint')), findsOneWidget);

      // Click selected tags to delete '家里', '客户', '开发机' so peer keeps ['公司', '服务器', 'GPU集群'].
      await tester.tap(find.byKey(const Key('tag_selected_家里')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('tag_selected_客户')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('tag_selected_开发机')));
      await tester.pumpAndSettle();
      await tester.enterText(find.byKey(const Key('tag_custom_input')), '');
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const Key('tag_save_btn')));
      await tester.pumpAndSettle();

      expect(
        bridge.state.devices.firstWhere((d) => d.id == '619204831').tags,
        ['公司', '服务器', 'GPU集群'],
      );

      // 3. Dynamic tag filter chips filter the device wall accurately.
      expect(find.byKey(const Key('device_tag_filter_GPU集群')), findsOneWidget);
      expect(find.byKey(const Key('device_tag_filter_公司')), findsOneWidget);
      expect(find.byKey(const Key('device_tag_filter_家里')), findsOneWidget);

      // Filter by 'GPU集群' -> only '设计部渲染主机' remains visible.
      await tester.tap(find.byKey(const Key('device_tag_filter_GPU集群')));
      await tester.pumpAndSettle();
      expect(find.text('设计部渲染主机'), findsOneWidget);
      expect(find.text('本机主力工作站'), findsNothing);
      expect(find.text('CI 构建节点 Ubuntu'), findsNothing);

      // Tapping the selected tag chip again clears the tag filter.
      await tester.tap(find.byKey(const Key('device_tag_filter_GPU集群')));
      await tester.pumpAndSettle();
      expect(find.text('设计部渲染主机'), findsOneWidget);
      expect(find.text('本机主力工作站'), findsOneWidget);
      expect(find.text('CI 构建节点 Ubuntu'), findsOneWidget);

      // Select '家里' -> only '本机主力工作站' remains; tapping '全部' clears tag filter.
      await tester.tap(find.byKey(const Key('device_tag_filter_家里')));
      await tester.pumpAndSettle();
      expect(find.text('本机主力工作站'), findsOneWidget);
      expect(find.text('设计部渲染主机'), findsNothing);

      await tester.tap(find.byKey(const Key('devices_filter_all')));
      await tester.pumpAndSettle();
      expect(find.text('设计部渲染主机'), findsOneWidget);
      expect(find.text('本机主力工作站'), findsOneWidget);

      // 4. Auto-reset when selected filter tag is deleted from all devices.
      await tester.tap(find.byKey(const Key('device_tag_filter_GPU集群')));
      await tester.pumpAndSettle();
      expect(find.text('CI 构建节点 Ubuntu'), findsNothing);

      // Open tag editor on '619204831' and remove 'GPU集群'.
      await tester.tap(find.byKey(const Key('device_more_menu_619204831')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_menu_tags_619204831')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('tag_selected_GPU集群')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('tag_save_btn')));
      await tester.pumpAndSettle();

      // 'GPU集群' filter chip is gone and filter auto-resets to show all 3 devices.
      expect(find.byKey(const Key('device_tag_filter_GPU集群')), findsNothing);
      expect(find.text('本机主力工作站'), findsOneWidget);
      expect(find.text('设计部渲染主机'), findsOneWidget);
      expect(find.text('CI 构建节点 Ubuntu'), findsOneWidget);
    },
  );

  testWidgets(
    'Hardware health summary renders on device cards and SettingsScreen machine page, and passes 360x800 narrow viewport with zero overflow',
    (WidgetTester tester) async {
      final base = YqFfiBridge.mock().state;
      final bridge = YqFfiBridge.mock(
        initialState: base.copyWith(
          deviceHealth: '16核 · 内存 12/32 GB · 磁盘余 240 GB · 运行 2天',
          devices: const [
            YqDeviceItem(
              id: '619204831',
              name: '设计部渲染主机',
              platform: 'Windows',
              online: true,
              controlled: false,
              tags: ['家里', '公司', '服务器', '客户', '开发机', '超窄屏压力测试标签'],
              healthSummary: '32核 · 内存 48/128 GB · 磁盘余 1024 GB · 运行 42天',
            ),
            YqDeviceItem(
              id: '738491205',
              name: '无健康摘要离线主机',
              platform: 'Linux',
              online: false,
              controlled: false,
            ),
          ],
        ),
      );
      addTearDown(bridge.dispose);

      // Test on strict 360x800 narrow viewport to guarantee zero RenderFlex overflow.
      tester.view.physicalSize = const Size(360, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      await tester.pumpWidget(YqDeskApp(bridge: bridge));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      // Navigate to DevicesScreen (on narrow viewport via bottom NavigationBar).
      await tester.tap(
        find.descendant(
          of: find.byKey(const Key('mobile_navigation_bar')),
          matching: find.text('我的设备'),
        ),
      );
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      // Presence does not predict latency or the selected path.
      expect(find.text('在线'), findsOneWidget);
      expect(find.text('QUIC · 低延迟就绪'), findsNothing);

      // Health summary row is shown for 619204831 and omitted for 738491205.
      expect(
        find.byKey(const Key('device_health_619204831')),
        findsOneWidget,
      );
      expect(
        find.text('32核 · 内存 48/128 GB · 磁盘余 1024 GB · 运行 42天'),
        findsOneWidget,
      );
      expect(find.byKey(const Key('device_health_738491205')), findsNothing);

      // Switch to List view on 360x800 narrow viewport -> zero overflow.
      final listBtn = find.byKey(const Key('devices_view_list_btn'));
      await tester.ensureVisible(listBtn);
      await tester.tap(listBtn);
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      // Toggle Dark theme on 360x800 narrow viewport -> zero overflow.
      await tester.tap(find.byKey(const Key('mobile_theme_toggle')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('mobile_theme_toggle')));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      // Open YqDeviceTagsDialog on 360x800 narrow viewport -> zero overflow.
      final moreBtn = find.byKey(const Key('device_more_menu_619204831'));
      await tester.ensureVisible(moreBtn);
      await tester.tap(moreBtn);
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const Key('device_menu_tags_619204831')));
      await tester.pumpAndSettle();
      expect(find.byKey(const Key('device_tags_dialog')), findsOneWidget);
      expect(tester.takeException(), isNull);

      await tester.tap(find.text('取消'));
      await tester.pumpAndSettle();

      // Navigate to SettingsScreen -> 本机信息 on 360x800 -> renders settings_local_device_health cleanly.
      await tester.tap(
        find.descendant(
          of: find.byKey(const Key('mobile_navigation_bar')),
          matching: find.text('设置'),
        ),
      );
      await tester.pumpAndSettle();
      await tester.tap(find.text('本机信息'));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);

      expect(
        find.byKey(const Key('settings_local_device_health')),
        findsOneWidget,
      );
      expect(
        find.text('16核 · 内存 12/32 GB · 磁盘余 240 GB · 运行 2天'),
        findsOneWidget,
      );

      // When deviceHealth is empty, settings_local_device_health is hidden.
      bridge.setMockState(bridge.state.copyWith(deviceHealth: ''));
      await tester.pumpAndSettle();
      expect(
        find.byKey(const Key('settings_local_device_health')),
        findsNothing,
      );
    },
  );
}
