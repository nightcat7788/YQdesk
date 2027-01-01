import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:yqdesk_flutter/main.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/device_directory.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';
import 'package:yqdesk_flutter/src/widgets/mac_host_permissions.dart';

const _mac = YqDeviceItem(
  id: '710001001',
  name: '本机',
  platform: 'macos-desktop',
  online: true,
  controlled: false,
  accountBound: true,
  healthSummary: 'Mac 内存 8 GB',
  tags: ['家庭'],
);

const _pc = YqDeviceItem(
  id: '710001002',
  name: '办公室',
  platform: 'windows',
  online: true,
  controlled: false,
  accountBound: true,
  healthSummary: 'Windows 内存 12 GB',
  isLan: true,
  lanAddr: '192.168.10.41:6555',
);

const _state = YqState(
  deviceId: '710001000',
  account: YqAccountState(
    loggedIn: true,
    thisDeviceBound: true,
    username: '工作组',
  ),
  devices: [_mac, _pc],
);

void main() {
  testWidgets(
    'Mac hints allow negotiation and changed targets invalidate pending actions',
    (tester) async {
      final access = DeviceDirectory(_state).access(_mac);
      expect(access.canDesktop, isTrue);
      expect(access.isSelf, isFalse);
      expect(access.target, isNotEmpty);
      final old = _state.copyWith(devices: [_mac.copyWith(platform: 'macos')]);
      expect(access.stillValid(old), isFalse);
      final legacy = DeviceDirectory(old).access(old.devices.first);
      expect(legacy.canDesktop, isTrue);
      expect(legacy.needsMacHandshake, isTrue);
      expect(access.needsMacHandshake, isFalse);
      expect(legacy.stillValid(_state), isFalse);
      expect(DeviceAccess.desktopRestriction('linux'), isNotNull);
      expect(DeviceAccess.desktopRestriction('android'), isNotNull);
      expect(DeviceAccess.desktopRestriction('ios'), isNotNull);
      expect(DeviceAccess.platformLabel(_mac.platform), 'macOS');
      expect(_mac.connectionName, 'macOS 设备');
    },
    variant: TargetPlatformVariant.only(TargetPlatform.windows),
  );

  for (final size in [const Size(1280, 860), const Size(360, 800)]) {
    testWidgets(
      'list retains routes and shows only one details panel at $size',
      (tester) async {
        tester.view.physicalSize = size;
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);
        final bridge = YqFfiBridge.mock(initialState: _state);
        addTearDown(bridge.dispose);
        await tester.pumpWidget(YqDeskApp(bridge: bridge));
        await tester.pumpAndSettle();
        await tester.tap(
          size.width < 600
              ? find.text('我的设备')
              : find.byKey(const Key('nav_item_devices')),
        );
        await tester.pumpAndSettle();
        expect(find.text('macos-desktop'), findsNothing);
        expect(
          find.byKey(const Key('device_desktop_710001001')),
          findsOneWidget,
        );
        await tester.tap(find.byKey(const Key('devices_view_list_btn')));
        await tester.pumpAndSettle();
        expect(find.text('192.168.10.41'), findsOneWidget);
        expect(find.text('Mac 内存 8 GB'), findsNothing);
        for (final d in [_pc, _mac]) {
          final button = find.byKey(Key('device_details_${d.id}'));
          await tester.ensureVisible(button);
          await tester.tap(button);
          await tester.pumpAndSettle();
          expect(find.text(d.healthSummary), findsOneWidget);
          expect(
            find.text(d == _mac ? _pc.healthSummary : _mac.healthSummary),
            findsNothing,
          );
          expect(bridge.state.session.isActive, isFalse);
        }
        final search = find.byKey(const Key('devices_search_field'));
        await tester.ensureVisible(search);
        await tester.enterText(search, '家庭');
        await tester.pumpAndSettle();
        expect(find.text('macOS 设备'), findsOneWidget);
        expect(find.text('办公室'), findsNothing);
        expect(find.text('Mac 内存 8 GB'), findsNothing);
        expect(tester.takeException(), isNull);
      },
      variant: TargetPlatformVariant.only(TargetPlatform.windows),
    );
  }

  testWidgets('Mac consent is local, explicit and rechecked on resume', (
    tester,
  ) async {
    const channel = MethodChannel('yqdesk/mac_host');
    const appPath = '/Applications/YQdesk.app';
    final messenger = tester.binding.defaultBinaryMessenger;
    final calls = <String>[];
    final status = <String, Object>{
      'appPath': appPath,
      'supported': true,
      'control': true,
      'screen': false,
      'input': false,
    };
    messenger.setMockMethodCallHandler(channel, (call) async {
      calls.add(call.method);
      return call.method == 'status' ? status : true;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
    await tester.pumpWidget(
      const MaterialApp(home: Scaffold(body: MacHostPermissions())),
    );
    await tester.pumpAndSettle();
    expect(calls, ['status']);
    expect(find.text('查看桌面需要屏幕录制权限，操作键鼠还需要辅助功能权限'), findsOneWidget);
    expect(find.textContaining('退出 YQdesk'), findsOneWidget);
    expect(find.text(appPath), findsNothing);
    await tester.tap(find.text('查看应用路径'));
    await tester.pumpAndSettle();
    expect(find.text(appPath), findsOneWidget);
    await tester.tap(find.text('收起应用路径'));
    await tester.pumpAndSettle();
    expect(find.text(appPath), findsNothing);
    status['screen'] = true;
    await tester.tap(find.text('屏幕录制'));
    await tester.pumpAndSettle();
    expect(calls, ['status', 'screen', 'status']);
    expect(find.textContaining('仅可观看'), findsOneWidget);
    await tester.tap(find.text('辅助功能'));
    await tester.pumpAndSettle();
    status['input'] = true;
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(find.text('屏幕与键鼠权限已就绪'), findsOneWidget);
    expect(find.textContaining('退出 YQdesk'), findsNothing);
    status.remove('appPath');
    status['screen'] = false;
    await tester.tap(find.byTooltip('重新检查权限'));
    await tester.pumpAndSettle();
    expect(find.text('允许屏幕录制后，对端才能查看这台 Mac'), findsOneWidget);
    expect(find.text('查看应用路径'), findsNothing);
    expect(find.text('辅助功能'), findsNothing);
    status['screen'] = true;
    status['control'] = false;
    await tester.tap(find.byTooltip('重新检查权限'));
    await tester.pumpAndSettle();
    expect(find.text('当前构建仅支持观看屏幕'), findsOneWidget);
    expect(find.text('辅助功能'), findsNothing);
    status['supported'] = false;
    await tester.tap(find.byTooltip('重新检查权限'));
    await tester.pumpAndSettle();
    expect(find.textContaining('12.3'), findsOneWidget);
    expect(calls.where((c) => c != 'status'), ['screen', 'input']);
  });
}
