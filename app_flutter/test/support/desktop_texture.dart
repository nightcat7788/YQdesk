import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

/// Simulate a successful native surface for keyboard/gesture tests.
/// Tests of failure or delayed registration supply their own channel.
void mockDesktopTexture() {
  const channel = MethodChannel('com.yqdesk/video_texture');
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  messenger.setMockMethodCallHandler(
    channel,
    (call) async => call.method == 'ensureTexture' ? 77 : null,
  );
  addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
}
