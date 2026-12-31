import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:yqdesk_flutter/src/bridge/yq_ffi_bridge.dart';
import 'package:yqdesk_flutter/src/models/yq_state.dart';

void main() {
  const session = YqSessionState(
    phase: YqSessionPhase.connected,
    peerLabel: 'YQ-AMD',
    readOnly: true,
    terminal: YqTerminalState(output: 'preserved'),
  );
  const previous = YqState(
    deviceId: '123456789',
    devices: [
      YqDeviceItem(
        id: '123456789',
        name: 'YQ-NB',
        platform: 'windows',
        online: true,
        controlled: false,
      ),
    ],
    session: session,
  );
  const hud = {
    'signal': 'good',
    'sessionTime': '00:01',
    'hudTelemetry': '60 FPS',
    'hudRelay': false,
    'hudPathKind': 'gnb',
    'hudGnbUpgradeReady': false,
    'hudPeerGnbIp': '10.199.0.2',
    'hudLocalGnbIp': '10.199.0.1',
    'width': 1920,
    'height': 1080,
    'frameSeq': 1,
    'rttMs': 5,
    'fps': 60,
    'bitrateKbps': 12000,
    'notice': '',
  };
  final raw = jsonEncode({'hud': hud});

  test('display observations survive video patches and old libraries remain readable', () {
    final live = YqSessionState.fromJson({
      ...hud,
      'displayReport': {
        'seq': 1,
        'displayId': 0,
        'width': 2560,
        'height': 1440,
        'message': '等待画面',
      },
      'frameStats': {
        'networkSeq': 42,
        'videoSeq': 1234,
        'decodeP50Ns': 4000000,
        'decodeSamples': 86,
      },
    });
    expect(live.displayReport.displayId, 0);
    expect(live.frameStats.supported, isTrue);
    expect(live.frameStats.decodeSamples, 86);
    expect(live.frameStats.renderP50Ns, isNull);
    expect(live.copyWith(), live);
    expect(live.copyWith().hashCode, live.hashCode);
    final next = YqFfiBridge.decodeNativeSnapshot(
      jsonEncode({
        'hud': {
          ...hud,
          'width': 1280,
          'height': 720,
          'frameStats': {
            'networkSeq': 43,
            'videoSeq': 1235,
            'renderP50Ns': 0,
            'renderSamples': 1,
          },
        },
      }),
      previous: previous.copyWith(session: live),
    ).session;
    expect(next.width, 1280);
    expect(next.displayReport, same(live.displayReport));
    expect(next.displayReport.width, 2560);
    expect(next.frameStats.networkSeq, 43);
    expect(next.frameStats.decodeP50Ns, isNull);
    expect(next.frameStats.renderP50Ns, 0);
    expect(next.frameStats.renderSamples, 1);
    expect(next, isNot(equals(next.copyWith(frameStats: live.frameStats))));
    expect(session.withHud(hud).frameStats.supported, isFalse);
    expect(YqSessionState.fromJson(hud).displayReport.seq, 0);
  });

  const transfer = YqTransferItem(
    id: 'a1',
    name: 'demo',
    direction: YqTransferDirection.recv,
    state: YqTransferState.transferring,
    size: 100,
    doneBytes: 10,
    progress: 0.1,
    canCancel: true,
    canPause: true,
    isFolder: true,
  );
  const files = YqFileTransferState(
    localPath: '/local',
    remotePath: '/remote',
    localEntries: [YqFileEntry(name: 'a', path: '/local/a')],
    remoteEntries: [YqFileEntry(name: 'b', path: '/remote/b')],
    transfers: [
      transfer,
      YqTransferItem(id: 'b2', name: 'archive.zip'),
    ],
  );
  final baseline = previous.copyWith(
    session: session.copyWith(fileTransfer: files),
  );
  final updated = transfer.copyWith(doneBytes: 20, progress: 0.2);
  final packet = jsonEncode({
    'hud': hud,
    'transfers': [updated.toJson(), files.transfers.last.toJson()],
  });

  test('native lookup prefers v3 and supports every previous ABI', () {
    const candidates = [
      'yq_ffi_get_ui_json_since_v3',
      'yq_ffi_get_ui_json_since_v2',
      'yq_ffi_get_ui_json_since',
      'yq_ffi_get_state_json_since',
    ];
    for (var i = 0; i <= candidates.length; i++) {
      final attempted = <String>[];
      final available = candidates.skip(i);
      final selected = YqFfiBridge.selectSnapshotReader((symbol) {
        attempted.add(symbol);
        return available.contains(symbol) ? symbol : null;
      });
      expect(selected, available.firstOrNull);
      expect(attempted, candidates.take(i + 1));
    }
  });

  const active = YqTerminalState(
    phase: YqTerminalPhase.open,
    termId: 3,
    shell: 'test',
    output: '🚀汉kept',
    outputSeq: 5,
  );
  final open = baseline.copyWith(
    session: baseline.session.copyWith(terminal: active),
  );
  const delta = {
    'termId': 3,
    'baseSeq': 5,
    'outputSeq': 8,
    'dropUtf16': 3,
    'append': 'aé中',
  };

  test(
    'v3 updates output, HUD and transfers atomically across skipped ticks',
    () {
      final wire = jsonEncode({
        'hud': hud,
        'terminal': delta,
        'transfers': [updated.toJson()],
      });
      final next = YqFfiBridge.decodeNativeSnapshot(wire, previous: open);
      expect(
        next.session.terminal,
        active.copyWith(output: 'keptaé中', outputSeq: 8),
      );
      expect(next.session.fileTransfer.transfers.single, updated);
      expect(next.session.fileTransfer.localEntries, same(files.localEntries));
      expect(
        next.session.fileTransfer.remoteEntries,
        same(files.remoteEntries),
      );
      expect(next.devices, same(open.devices));
      expect(next.session.rttMs, 5);
      expect(next.session.readOnly, isTrue);
      expect(open.session.terminal, same(active));
      expect(
        () => YqFfiBridge.decodeNativeSnapshot(wire, previous: next),
        throwsA(YqStartupFailure.invalidState),
      );
      final old = next.session.terminal;
      final following = YqFfiBridge.decodeNativeSnapshot(
        jsonEncode({
          'hud': hud,
          'terminal': {...delta, 'baseSeq': 8, 'outputSeq': 9, 'dropUtf16': 0},
        }),
        previous: next,
      );
      expect(following.session.terminal.output, '${old.output}aé中');
      expect(following.session.fileTransfer, same(next.session.fileTransfer));
    },
  );

  test('v3 rejects wrong baselines, stale shells and split surrogates', () {
    for (final previous in [
      null,
      baseline,
      open.copyWith(
        session: open.session.copyWith(
          terminal: active.copyWith(phase: YqTerminalPhase.exited),
        ),
      ),
    ]) {
      expect(
        () => YqFfiBridge.decodeNativeSnapshot(
          jsonEncode({'hud': hud, 'terminal': delta}),
          previous: previous,
        ),
        throwsA(YqStartupFailure.invalidState),
      );
    }
    for (final invalid in [
      {'terminal': delta},
      {'hud': hud, 'terminal': delta, 'session': {}},
      for (final bad in [
        null,
        {},
        {...delta, 'termId': 4},
        {...delta, 'baseSeq': 4},
        {...delta, 'outputSeq': 5},
        {...delta, 'dropUtf16': 1},
        {...delta, 'dropUtf16': -1},
        {...delta, 'dropUtf16': active.output.length + 1},
        {...delta, 'append': ''},
        {...delta, 'append': 3},
        {...delta, 'append': 'x' * (128 * 1024)},
        {...delta, 'phase': 'closed'},
      ])
        {'hud': hud, 'terminal': bad, 'transfers': []},
    ]) {
      expect(
        () => YqFfiBridge.decodeNativeSnapshot(
          jsonEncode(invalid),
          previous: open,
        ),
        throwsA(YqStartupFailure.invalidState),
      );
    }
    expect(open.session.terminal, same(active));
    expect(open.session.fileTransfer, same(files));
  });

  test('v2 patches HUD and transfers together without copying directories', () {
    final next = YqFfiBridge.decodeNativeSnapshot(packet, previous: baseline);
    final changed = next.session.fileTransfer;
    expect(next.session.rttMs, 5);
    expect(next.session.hudPathKind, 'gnb');
    expect(next.session.terminal, same(session.terminal));
    expect(next.session.readOnly, isTrue);
    expect(next.devices, same(baseline.devices));
    expect(changed.localEntries, same(files.localEntries));
    expect(changed.remoteEntries, same(files.remoteEntries));
    expect(changed.localPath, files.localPath);
    expect(changed.remotePath, files.remotePath);
    expect(changed.transfers.first, updated);
    expect(changed.transfers.last, same(files.transfers.last));
    expect(baseline.session.fileTransfer.transfers.first, same(transfer));
    expect(
      YqFfiBridge.decodeNativeSnapshot(packet, previous: next),
      same(next),
    );
    final hudOnly = YqFfiBridge.decodeNativeSnapshot(
      jsonEncode({
        'hud': {...hud, 'rttMs': 8},
      }),
      previous: next,
    );
    expect(hudOnly.session.fileTransfer, same(changed));
    final replay = YqFfiBridge.decodeNativeSnapshot(packet, previous: hudOnly);
    expect(replay.session.rttMs, 5);
    expect(replay.session.fileTransfer, same(changed));
  });

  test(
    'v2 replaces the whole transfer list, including when it becomes empty',
    () {
      final next = YqFfiBridge.decodeNativeSnapshot(
        jsonEncode({
          'hud': hud,
          'transfers': [files.transfers.last.toJson()],
        }),
        previous: baseline,
      );
      expect(next.session.fileTransfer.transfers.single, files.transfers.last);
      final cleared = YqFfiBridge.decodeNativeSnapshot(
        jsonEncode({'hud': hud, 'transfers': []}),
        previous: next,
      );
      expect(cleared.session.fileTransfer.transfers, isEmpty);
      expect(
        cleared.session.fileTransfer.remoteEntries,
        same(files.remoteEntries),
      );
      expect(cleared.session.terminal, same(session.terminal));
      expect(next.session.fileTransfer.transfers, hasLength(1));
    },
  );

  test(
    'v2 rejects missing baselines, mixed envelopes and invalid rows atomically',
    () {
      expect(
        () => YqFfiBridge.decodeNativeSnapshot(packet),
        throwsA(YqStartupFailure.invalidState),
      );
      final row = updated.toJson();
      for (final invalid in [
        {
          'transfers': [row],
        },
        {
          'hud': hud,
          'transfers': [row],
          'session': {},
        },
        {'hud': hud, 'transfers': null},
        {'hud': hud, 'transfers': row},
        {
          'hud': {},
          'transfers': [row],
        },
        for (final malformed in [
          null,
          'transfer',
          {},
          {...row, 'id': ''},
          {...row, 'state': 'unknown'},
          {...row, 'direction': 'unknown'},
          {...row, 'doneBytes': -1},
          {...row, 'progress': '0.5'},
          {...row, 'canPause': 1},
          {...row}..remove('name'),
        ])
          {
            'hud': hud,
            'transfers': [row, malformed],
          },
      ]) {
        expect(
          () => YqFfiBridge.decodeNativeSnapshot(
            jsonEncode(invalid),
            previous: baseline,
          ),
          throwsA(YqStartupFailure.invalidState),
        );
      }
      expect(baseline.session.rttMs, 0);
      expect(baseline.session.fileTransfer, same(files));
      expect(baseline.session.fileTransfer.transfers.first, same(transfer));
    },
  );

  test('a HUD update preserves the current connection trace by reference', () {
    final record = YqConnectionTrace.tryParse({
      'attemptId': 'acdf0532',
      'events': [
        {'stage': 'started', 'elapsedMs': 0},
        {'stage': 'selected', 'elapsedMs': 15, 'route': 'gnb'},
      ],
    })!;
    final next = YqFfiBridge.decodeNativeSnapshot(
      raw,
      previous: previous.copyWith(connectionTrace: record),
    );
    expect(next.session.rttMs, 5);
    expect(next.connectionTrace, same(record));
    final legacy = YqFfiBridge.decodeNativeSnapshot(
      jsonEncode({
        'deviceId': '123456789',
        'allowRemote': false,
        'needsAccessSetup': false,
        'beingControlled': false,
        'session': {'phase': 'idle'},
      }),
      previous: next,
    );
    expect(legacy.connectionTrace, isNull);
  });

  test('native UTF-8 snapshots own their strings and reject invalid bytes', () {
    const name = '笔记本 🖥️';
    final bytes = utf8.encode(
      jsonEncode({
        'deviceName': name,
        'deviceId': '123456789',
        'allowRemote': false,
        'needsAccessSetup': true,
        'beingControlled': false,
        'session': {'phase': 'idle'},
      }),
    );
    final state = YqFfiBridge.decodeNativeSnapshotBytes(bytes);
    bytes.fillRange(0, bytes.length, 0);
    expect(state.deviceName, name);
    expect(state.deviceId, '123456789');
    expect(state.allowRemote, isFalse);
    expect(state.needsAccessSetup, isTrue);
    final invalid = utf8.encode(
      jsonEncode({
        'deviceName': 'X',
        'deviceId': '',
        'allowRemote': false,
        'needsAccessSetup': true,
        'beingControlled': false,
        'session': {'phase': 'idle'},
      }),
    );
    invalid[invalid.indexOf('X'.codeUnitAt(0))] = 0xff;
    expect(
      () => YqFfiBridge.decodeNativeSnapshotBytes(invalid),
      throwsA(YqStartupFailure.invalidState),
    );
  });

  test('telemetry reuses the desktop, transfer and terminal data', () {
    final next = YqFfiBridge.decodeNativeSnapshot(raw, previous: previous);
    expect(next.devices, same(previous.devices));
    expect(next.session.terminal, same(session.terminal));
    expect(next.session.fileTransfer, same(session.fileTransfer));
    expect(next.session.phase, session.phase);
    expect(next.session.readOnly, isTrue);
    expect(next.session.peerLabel, session.peerLabel);
    expect(next.session.signal, YqSignalLevel.good);
    expect(next.session.rttMs, 5);
    expect(next.session.bitrateKbps, 12000);
    expect(next.session.hudPathKind, 'gnb');
    expect(next.session.hudPeerGnbIp, '10.199.0.2');
    expect(YqFfiBridge.decodeNativeSnapshot(raw, previous: next), same(next));
    final full = YqFfiBridge.decodeNativeSnapshot(
      jsonEncode({
        'deviceId': '123456789',
        'allowRemote': false,
        'needsAccessSetup': false,
        'beingControlled': false,
        'session': {'phase': 'idle'},
      }),
      previous: next,
    );
    expect(full.session.hudPathKind, isEmpty);
    expect(full.session.rttMs, 0);
    expect(full.allowRemote, isFalse);
  });

  test('telemetry cannot initialize a session or partially replace it', () {
    expect(
      () => YqFfiBridge.decodeNativeSnapshot(raw),
      throwsA(YqStartupFailure.invalidState),
    );
    for (final invalid in [
      {
        'hud': {'rttMs': 5},
      },
      {
        'hud': {...hud, 'fps': '60'},
      },
      {'hud': hud, 'allowRemote': true},
    ]) {
      expect(
        () => YqFfiBridge.decodeNativeSnapshot(
          jsonEncode(invalid),
          previous: previous,
        ),
        throwsA(YqStartupFailure.invalidState),
      );
    }
    expect(previous.session.rttMs, 0);
  });

  test('faster feedback is limited to active sessions and terminal input', () {
    int milliseconds(YqSessionState state) =>
        YqFfiBridge.pollPeriodFor(state).inMilliseconds;
    expect(milliseconds(const YqSessionState()), 200);
    expect(milliseconds(session), 100);
    expect(
      milliseconds(session.copyWith(phase: YqSessionPhase.connecting)),
      40,
    );
    expect(
      milliseconds(session.copyWith(phase: YqSessionPhase.reconnecting)),
      40,
    );
    expect(
      milliseconds(
        session.copyWith(
          terminal: const YqTerminalState(phase: YqTerminalPhase.open),
        ),
      ),
      40,
    );
  });
}
