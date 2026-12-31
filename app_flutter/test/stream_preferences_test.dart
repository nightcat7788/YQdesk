import 'package:flutter_test/flutter_test.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const pending = YqSessionState(
    phase: YqSessionPhase.connected,
    peerLabel: 'Office',
  );
  const ready = YqSessionState(
    phase: YqSessionPhase.connected,
    peerLabel: 'Office',
    colorSupported: true,
    highFpsSupported: true,
    gamepadSupported: true,
  );
  late YqFfiBridge bridge;
  void update(YqSessionState session) =>
      bridge.setMockState(bridge.state.copyWith(session: session));

  setUp(() {
    bridge = YqFfiBridge.mock(initialState: const YqState());
    addTearDown(bridge.dispose);
    bridge.setDefaultStreamPreferences(
      colorMode: YqColorMode.yuv444,
      targetFps: 120,
      gamepadAutoEnable: true,
    );
    bridge.clearMockInputLogs();
  });

  test('capabilities can arrive separately and repeated snapshots do not retry settings', () {
    update(pending);
    expect(bridge.mockDispatchedCommands, isEmpty);
    update(ready.copyWith(highFpsSupported: false, gamepadSupported: false));
    expect(bridge.mockDispatchedCommands, hasLength(1));
    update(ready);
    update(ready);
    expect(bridge.mockDispatchedCommands.map((c) => c['op']), [
      'set_color_mode',
      'set_target_fps',
      'set_gamepad_enabled',
    ]);
  });

  test('reconnect restores explicit choices and a new session gets its own defaults', () {
    update(ready);
    expect(bridge.state.session.targetFps, 120);
    bridge.setTargetFps(144);
    bridge.setGamepadEnabled(false);
    bridge.setColorMode(YqColorMode.yuv420);
    update(ready.copyWith(phase: YqSessionPhase.reconnecting));
    update(pending);
    update(ready);
    expect(bridge.state.session.targetFps, 144);
    expect(bridge.state.session.gamepadEnabled, isFalse);
    expect(bridge.state.session.colorMode, YqColorMode.yuv420);
    update(const YqSessionState());
    update(ready);
    expect(bridge.state.session.targetFps, 120);
    expect(bridge.state.session.gamepadEnabled, isTrue);
    expect(bridge.state.session.colorMode, YqColorMode.yuv444);
  });

  test('only a desktop with control permission applies defaults', () {
    update(ready.copyWith(readOnly: true));
    update(ready.copyWith(headlessFiles: true));
    update(ready.copyWith(headlessTerminal: true));
    expect(bridge.mockDispatchedCommands, isEmpty);
    update(ready);
    expect(bridge.mockDispatchedCommands, hasLength(3));
  });
}
