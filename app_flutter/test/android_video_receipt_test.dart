import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

void main() {
  const channel = MethodChannel('com.yqdesk/video_texture');
  const codec = StandardMethodCodec();
  final android = TargetPlatformVariant.only(TargetPlatform.android);

  testWidgets('a delayed sole output opens the current video generation only', (
    tester,
  ) async {
    final messenger = tester.binding.defaultBinaryMessenger;
    final calls = <MethodCall>[];
    final delayed = Completer<bool>();
    var delayNext = false;
    messenger.setMockMethodCallHandler(channel, (call) async {
      calls.add(call);
      if (call.method != 'pushVideoFrame') return null;
      if (delayNext) {
        delayNext = false;
        return delayed.future;
      }
      return false;
    });
    final bridge = YqFfiBridge.mock();
    addTearDown(bridge.dispose);
    final texture = bridge.videoTexture;
    var notifications = 0;
    bridge.addListener(() => notifications++);
    Future<bool> push(int width) => texture.pushAndroidVideoFrame(
      codec: 0,
      keyframe: true,
      width: width,
      height: 720,
      ptsUs: 10,
      data: Uint8List(8),
    );
    int generation() =>
        calls
                .lastWhere((c) => c.method == 'pushVideoFrame')
                .arguments['generation']
            as int;
    Future<void> ack(int generation) async {
      await messenger.handlePlatformMessage(
        channel.name,
        codec.encodeMethodCall(
          MethodCall('onAndroidFrameReady', {'generation': generation}),
        ),
        (_) {},
      );
      await tester.pump();
    }

    expect(await push(1280), isFalse);
    final first = generation();
    expect(texture.hasAndroidFrame, isFalse);
    await ack(first);
    expect(texture.hasAndroidFrame, isTrue);
    expect(notifications, 1);
    await ack(first);
    expect(notifications, 1);

    delayNext = true;
    final late = push(1280);
    await tester.pump();
    expect(await push(1024), isFalse);
    final second = generation();
    expect(second, greaterThan(first));
    expect(texture.hasAndroidFrame, isFalse);
    delayed.complete(true);
    expect(await late, isFalse);
    await ack(first);
    expect(texture.hasAndroidFrame, isFalse);
    await ack(second);
    expect(texture.hasAndroidFrame, isTrue);

    // Initial display metadata can lag the only decoded keyframe.
    final prev = bridge.state;
    bridge.setMockState(
      prev.copyWith(
        session: prev.session.copyWith(
          displays: const [
            YqDisplayInfo(
              rawId: 1,
              name: '屏幕 1',
              width: 1024,
              height: 720,
              primary: true,
              active: true,
            ),
            YqDisplayInfo(
              rawId: 3,
              name: '屏幕 3',
              width: 1024,
              height: 720,
              primary: false,
              active: false,
            ),
          ],
        ),
      ),
    );
    await tester.pump();
    expect(texture.hasAndroidFrame, isTrue);
    expect(bridge.selectDisplay(1).ok, isTrue);
    expect(texture.hasAndroidFrame, isTrue);
    expect(bridge.selectDisplay(3).ok, isTrue);
    await tester.pump();
    expect(texture.hasAndroidFrame, isFalse);
    await ack(second);
    expect(texture.hasAndroidFrame, isFalse);
    expect(await push(1024), isFalse);
    final third = generation();
    expect(third, greaterThan(second));
    await ack(third);
    expect(texture.hasAndroidFrame, isTrue);
    await texture.disposeTexture();
    await ack(third);
    expect(texture.hasAndroidFrame, isFalse);
    expect(
      calls.where((c) => c.method == 'resetAndroidVideo').length,
      greaterThanOrEqualTo(3),
    );
  }, variant: android);
}
