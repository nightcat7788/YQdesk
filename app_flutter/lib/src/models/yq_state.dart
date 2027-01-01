import 'dart:convert';

part 'connection_trace.dart';
part 'session_metrics.dart';

/// Built-in official HTTPS directory & GNB coordination endpoint.
const String kYqBuiltinServerUrl = 'https://desktop.homedns.net';

/// Directory URLs identify a server, never a login link or a bearer token.
bool isDirectoryAddress(String input) {
  if (input.contains(RegExp(r'[\s\\]'))) return false;
  final uri = Uri.tryParse(input);
  return uri != null &&
      (input.startsWith('https://') || input.startsWith('http://')) &&
      uri.host.isNotEmpty &&
      uri.port > 0 &&
      uri.port <= 65535 &&
      !uri.authority.contains('@') &&
      !uri.hasQuery &&
      !uri.hasFragment;
}

enum YqNetworkStatusKind { none, info, ok, error }

enum YqSessionPhase { idle, connecting, connected, reconnecting, error }

enum YqSessionRoute {
  lan('局域网直连'),
  gnb('GNB 跨网'),
  p2p('P2P 直连'),
  selfRelay('自建中继'),
  publicRelay('公共中继'),
  legacyRelay('Relay 中继'),
  unknown('正在确认线路');

  const YqSessionRoute(this.label);
  final String label;

  /// User-facing path of an established session, independent of dial policy.
  String get connectionLabel => switch (this) {
    p2p => '公网直连',
    legacyRelay => '中继',
    _ => label,
  };

  bool get isRelay =>
      this == selfRelay || this == publicRelay || this == legacyRelay;
  bool get isDirect => this == lan || this == gnb || this == p2p;
}

enum YqSignalLevel { none, poor, fair, good }

enum YqQualityTier {
  smooth('smooth', '流畅'),
  hd('hd', '高清'),
  original('original', '原画');

  const YqQualityTier(this.wireValue, this.label);
  final String wireValue;
  final String label;

  static YqQualityTier fromWire(Object? raw) {
    switch (_asString(raw).toLowerCase().trim()) {
      case 'smooth':
        return YqQualityTier.smooth;
      case 'original':
        return YqQualityTier.original;
      case 'hd':
      default:
        return YqQualityTier.hd;
    }
  }
}

enum YqTouchMode {
  pointer('pointer', '指针模式'),
  direct('direct', '触屏模式');

  const YqTouchMode(this.wireValue, this.label);
  final String wireValue;
  final String label;

  static YqTouchMode fromWire(Object? raw) {
    switch (_asString(raw).toLowerCase().trim()) {
      case 'direct':
        return YqTouchMode.direct;
      case 'pointer':
      default:
        return YqTouchMode.pointer;
    }
  }
}

enum YqColorMode {
  yuv420('yuv420', '4:2:0'),
  yuv444('yuv444', '4:4:4真彩');

  const YqColorMode(this.wireValue, this.label);
  final String wireValue;
  final String label;

  static YqColorMode fromWire(Object? raw) {
    switch (_asString(raw).toLowerCase().trim()) {
      case 'yuv444':
      case '444':
        return YqColorMode.yuv444;
      case 'yuv420':
      case '420':
      default:
        return YqColorMode.yuv420;
    }
  }
}

enum YqVirtualDisplayMode {
  off('off', '原屏'),
  match('match', '自适应'),
  extend('extend', '扩展副屏');

  const YqVirtualDisplayMode(this.wireValue, this.label);
  final String wireValue;
  final String label;

  static YqVirtualDisplayMode fromWire(Object? raw) {
    switch (_asString(raw).toLowerCase().trim()) {
      case 'match':
      case 'matchclient':
      case 'match_client':
        return YqVirtualDisplayMode.match;
      case 'extend':
      case 'extendsecond':
      case 'extend_second':
        return YqVirtualDisplayMode.extend;
      case 'off':
      default:
        return YqVirtualDisplayMode.off;
    }
  }
}

class YqXInputButtons {
  YqXInputButtons._();

  static const int dpadUp = 0x0001;
  static const int dpadDown = 0x0002;
  static const int dpadLeft = 0x0004;
  static const int dpadRight = 0x0008;
  static const int start = 0x0010;
  static const int back = 0x0020;
  static const int leftThumb = 0x0040;
  static const int rightThumb = 0x0080;
  static const int leftShoulder = 0x0100;
  static const int rightShoulder = 0x0200;
  static const int a = 0x1000;
  static const int b = 0x2000;
  static const int x = 0x4000;
  static const int y = 0x8000;
}

class YqPortForwardRule {
  const YqPortForwardRule({
    required this.id,
    this.name = '',
    required this.localPort,
    this.boundPort = 0,
    this.remoteHost = '127.0.0.1',
    required this.remotePort,
    this.enabled = true,
    this.activeConns = 0,
    this.txBytes = 0,
    this.rxBytes = 0,
    this.error = '',
  });

  final String id;
  final String name;
  final int localPort;
  final int boundPort;
  final String remoteHost;
  final int remotePort;
  final bool enabled;
  final int activeConns;
  final int txBytes;
  final int rxBytes;
  final String error;

  factory YqPortForwardRule.fromJson(Map<String, dynamic> json) {
    final host = _asString(json['remoteHost'], fallback: '127.0.0.1').trim();
    return YqPortForwardRule(
      id: _asString(json['id']),
      name: _asString(json['name']),
      localPort: _asInt(json['localPort']),
      boundPort: _asInt(json['boundPort']),
      remoteHost: host.isNotEmpty ? host : '127.0.0.1',
      remotePort: _asInt(json['remotePort']),
      enabled: _asBool(json['enabled'], fallback: true),
      activeConns: _asInt(json['activeConns']),
      txBytes: _asInt(json['txBytes']),
      rxBytes: _asInt(json['rxBytes']),
      error: _asString(json['error']),
    );
  }

  Map<String, dynamic> toJson() => {
    'id': id,
    'name': name,
    'localPort': localPort,
    'boundPort': boundPort,
    'remoteHost': remoteHost,
    'remotePort': remotePort,
    'enabled': enabled,
    'activeConns': activeConns,
    'txBytes': txBytes,
    'rxBytes': rxBytes,
    'error': error,
  };

  YqPortForwardRule copyWith({
    String? name,
    int? localPort,
    int? boundPort,
    String? remoteHost,
    int? remotePort,
    bool? enabled,
    int? activeConns,
    int? txBytes,
    int? rxBytes,
    String? error,
  }) {
    return YqPortForwardRule(
      id: id,
      name: name ?? this.name,
      localPort: localPort ?? this.localPort,
      boundPort: boundPort ?? this.boundPort,
      remoteHost: remoteHost ?? this.remoteHost,
      remotePort: remotePort ?? this.remotePort,
      enabled: enabled ?? this.enabled,
      activeConns: activeConns ?? this.activeConns,
      txBytes: txBytes ?? this.txBytes,
      rxBytes: rxBytes ?? this.rxBytes,
      error: error ?? this.error,
    );
  }
}

class YqKeymapBinding {
  const YqKeymapBinding({
    required this.id,
    required this.label,
    this.kind = 'key',
    this.scancode = 0,
    this.extended = false,
    this.mouseButton = 0,
    this.x = 0.5,
    this.y = 0.5,
    this.size = 52.0,
  });

  final String id;
  final String label;

  /// `'key' | 'mouse' | 'dpad'`
  final String kind;
  final int scancode;
  final bool extended;
  final int mouseButton;
  final double x;
  final double y;
  final double size;

  factory YqKeymapBinding.fromJson(Map<String, dynamic> json) {
    return YqKeymapBinding(
      id: _asString(json['id'], fallback: _asString(json['label'])),
      label: _asString(json['label']),
      kind: _asString(json['kind'], fallback: 'key'),
      scancode: _asInt(json['scancode']),
      extended: _asBool(json['extended']),
      mouseButton: _asInt(json['mouseButton']),
      x: _asDouble(json['x'], fallback: 0.5).clamp(0.05, 0.95),
      y: _asDouble(json['y'], fallback: 0.5).clamp(0.08, 0.92),
      size: _asDouble(json['size'], fallback: 52.0).clamp(36.0, 120.0),
    );
  }

  Map<String, dynamic> toJson() => {
    'id': id,
    'label': label,
    'kind': kind,
    'scancode': scancode,
    'extended': extended,
    'mouseButton': mouseButton,
    'x': x,
    'y': y,
    'size': size,
  };

  YqKeymapBinding copyWith({
    String? label,
    String? kind,
    int? scancode,
    bool? extended,
    int? mouseButton,
    double? x,
    double? y,
    double? size,
  }) {
    return YqKeymapBinding(
      id: id,
      label: label ?? this.label,
      kind: kind ?? this.kind,
      scancode: scancode ?? this.scancode,
      extended: extended ?? this.extended,
      mouseButton: mouseButton ?? this.mouseButton,
      x: x ?? this.x,
      y: y ?? this.y,
      size: size ?? this.size,
    );
  }
}

class YqKeymapPreset {
  const YqKeymapPreset({
    required this.id,
    required this.name,
    this.category = '自定义',
    this.builtin = false,
    this.bindings = const [],
  });

  final String id;
  final String name;
  final String category;
  final bool builtin;
  final List<YqKeymapBinding> bindings;

  factory YqKeymapPreset.fromJson(Map<String, dynamic> json) {
    final rawBindings = _asList(json['bindings']).isNotEmpty
        ? _asList(json['bindings'])
        : _asList(json['items']);
    return YqKeymapPreset(
      id: _asString(json['id']),
      name: _asString(json['name']),
      category: _asString(json['category'], fallback: '自定义'),
      builtin: _asBool(json['builtin'] ?? json['isBuiltin']),
      bindings: rawBindings
          .map((e) => YqKeymapBinding.fromJson(_asMap(e)))
          .toList(growable: false),
    );
  }

  Map<String, dynamic> toJson() => {
    'id': id,
    'name': name,
    'category': category,
    'builtin': builtin,
    'bindings': bindings.map((b) => b.toJson()).toList(growable: false),
  };

  YqKeymapPreset copyWith({
    String? name,
    String? category,
    bool? builtin,
    List<YqKeymapBinding>? bindings,
  }) {
    return YqKeymapPreset(
      id: id,
      name: name ?? this.name,
      category: category ?? this.category,
      builtin: builtin ?? this.builtin,
      bindings: bindings ?? this.bindings,
    );
  }

  static List<YqKeymapPreset> builtinDefaults() => const [
    YqKeymapPreset(
      id: 'builtin-fps',
      name: 'FPS 射击',
      category: '射击',
      builtin: true,
      bindings: [
        YqKeymapBinding(
          id: 'fps-wasd',
          label: 'WASD',
          kind: 'dpad',
          x: 0.16,
          y: 0.68,
          size: 108,
        ),
        YqKeymapBinding(
          id: 'fps-shift',
          label: 'Shift 冲刺',
          scancode: 0x2A,
          x: 0.14,
          y: 0.42,
        ),
        YqKeymapBinding(
          id: 'fps-r',
          label: 'R 换弹',
          scancode: 0x13,
          x: 0.72,
          y: 0.46,
        ),
        YqKeymapBinding(
          id: 'fps-space',
          label: '空格 跳跃',
          scancode: 0x39,
          x: 0.84,
          y: 0.74,
        ),
        YqKeymapBinding(
          id: 'fps-fire',
          label: '左键 开火',
          kind: 'mouse',
          mouseButton: 1,
          x: 0.84,
          y: 0.56,
          size: 64,
        ),
        YqKeymapBinding(
          id: 'fps-aim',
          label: '右键 开镜',
          kind: 'mouse',
          mouseButton: 2,
          x: 0.72,
          y: 0.64,
        ),
      ],
    ),
    YqKeymapPreset(
      id: 'builtin-moba',
      name: 'MOBA 轮盘',
      category: 'MOBA',
      builtin: true,
      bindings: [
        YqKeymapBinding(
          id: 'moba-wasd',
          label: '移动',
          kind: 'dpad',
          x: 0.16,
          y: 0.70,
          size: 108,
        ),
        YqKeymapBinding(
          id: 'moba-q',
          label: 'Q 技能',
          scancode: 0x10,
          x: 0.66,
          y: 0.72,
        ),
        YqKeymapBinding(
          id: 'moba-w',
          label: 'W 技能',
          scancode: 0x11,
          x: 0.74,
          y: 0.58,
        ),
        YqKeymapBinding(
          id: 'moba-e',
          label: 'E 技能',
          scancode: 0x12,
          x: 0.85,
          y: 0.50,
        ),
        YqKeymapBinding(
          id: 'moba-r',
          label: 'R 大招',
          scancode: 0x13,
          x: 0.86,
          y: 0.70,
          size: 60,
        ),
        YqKeymapBinding(
          id: 'moba-b',
          label: 'B 回城',
          scancode: 0x30,
          x: 0.55,
          y: 0.78,
        ),
      ],
    ),
    YqKeymapPreset(
      id: 'builtin-office',
      name: '办公效率',
      category: '效率',
      builtin: true,
      bindings: [
        YqKeymapBinding(
          id: 'off-esc',
          label: 'Esc',
          scancode: 0x01,
          x: 0.14,
          y: 0.28,
        ),
        YqKeymapBinding(
          id: 'off-tab',
          label: 'Tab',
          scancode: 0x0F,
          x: 0.14,
          y: 0.44,
        ),
        YqKeymapBinding(
          id: 'off-ctrl',
          label: 'Ctrl',
          scancode: 0x1D,
          x: 0.14,
          y: 0.60,
        ),
        YqKeymapBinding(
          id: 'off-enter',
          label: 'Enter',
          scancode: 0x1C,
          x: 0.85,
          y: 0.62,
        ),
        YqKeymapBinding(
          id: 'off-pgup',
          label: 'PgUp',
          scancode: 0x49,
          extended: true,
          x: 0.85,
          y: 0.34,
        ),
        YqKeymapBinding(
          id: 'off-pgdn',
          label: 'PgDn',
          scancode: 0x51,
          extended: true,
          x: 0.85,
          y: 0.48,
        ),
      ],
    ),
  ];
}

class YqMacroStep {
  const YqMacroStep({
    required this.scancode,
    this.extended = false,
    required this.down,
    this.delayMs = 20,
    this.label = '',
  });

  final int scancode;
  final bool extended;
  final bool down;
  final int delayMs;
  final String label;

  factory YqMacroStep.fromJson(Map<String, dynamic> json) {
    return YqMacroStep(
      scancode: _asInt(json['scancode']),
      extended: _asBool(json['extended']),
      down: _asBool(json['down'], fallback: true),
      delayMs: _asInt(json['delayMs'], fallback: 20),
      label: _asString(json['label']),
    );
  }

  Map<String, dynamic> toJson() => {
    'scancode': scancode,
    'extended': extended,
    'down': down,
    'delayMs': delayMs,
    'label': label,
  };
}

class YqShortcutMacro {
  const YqShortcutMacro({
    required this.id,
    required this.name,
    this.steps = const [],
  });

  final String id;
  final String name;
  final List<YqMacroStep> steps;

  factory YqShortcutMacro.fromJson(Map<String, dynamic> json) {
    return YqShortcutMacro(
      id: _asString(json['id']),
      name: _asString(json['name']),
      steps: _asList(json['steps'])
          .map((e) => YqMacroStep.fromJson(_asMap(e)))
          .toList(growable: false),
    );
  }

  Map<String, dynamic> toJson() => {
    'id': id,
    'name': name,
    'steps': steps.map((s) => s.toJson()).toList(growable: false),
  };

  YqShortcutMacro copyWith({String? name, List<YqMacroStep>? steps}) {
    return YqShortcutMacro(
      id: id,
      name: name ?? this.name,
      steps: steps ?? this.steps,
    );
  }
}

enum YqTerminalPhase { closed, opening, open, exited, error }

enum YqServicePhase {
  notInstalled,
  stopped,
  starting,
  running,
  stopping,
  unsupported,
}

class YqServiceState {
  const YqServiceState({
    this.supported = false,
    this.installed = false,
    this.running = false,
    this.busy = false,
    this.state = YqServicePhase.unsupported,
    this.activeDesktop = '',
    this.consoleSessionId = 0,
    this.binaryFound = false,
    this.accountUsername = '',
    this.accountBound = false,
    this.statusMessage = '',
    this.statusKind = YqNetworkStatusKind.none,
  });

  final bool supported;
  final bool installed;
  final bool running;
  final bool busy;
  final YqServicePhase state;
  final String activeDesktop;
  final int consoleSessionId;
  final bool binaryFound;
  final String accountUsername;
  final bool accountBound;
  final String statusMessage;
  final YqNetworkStatusKind statusKind;

  factory YqServiceState.fromJson(Map<String, dynamic> json) {
    final supported = _asBool(json['supported']);
    final statusMsg = _asString(json['statusMessage']);
    return YqServiceState(
      supported: supported,
      installed: _asBool(json['installed']),
      running: _asBool(json['running']),
      busy: _asBool(json['busy']),
      state: _parseServicePhase(json['state'], supported: supported),
      activeDesktop: _asString(json['activeDesktop']),
      consoleSessionId: _asInt(json['consoleSessionId']),
      binaryFound: _asBool(json['binaryFound']),
      accountUsername: _asString(json['accountUsername']),
      accountBound: _asBool(json['accountBound']),
      statusMessage: statusMsg,
      statusKind: _parseNetworkKind(json['statusKind'], statusMsg),
    );
  }

  YqServiceState copyWith({
    bool? supported,
    bool? installed,
    bool? running,
    bool? busy,
    YqServicePhase? state,
    String? activeDesktop,
    int? consoleSessionId,
    bool? binaryFound,
    String? accountUsername,
    bool? accountBound,
    String? statusMessage,
    YqNetworkStatusKind? statusKind,
  }) {
    return YqServiceState(
      supported: supported ?? this.supported,
      installed: installed ?? this.installed,
      running: running ?? this.running,
      busy: busy ?? this.busy,
      state: state ?? this.state,
      activeDesktop: activeDesktop ?? this.activeDesktop,
      consoleSessionId: consoleSessionId ?? this.consoleSessionId,
      binaryFound: binaryFound ?? this.binaryFound,
      accountUsername: accountUsername ?? this.accountUsername,
      accountBound: accountBound ?? this.accountBound,
      statusMessage: statusMessage ?? this.statusMessage,
      statusKind: statusKind ?? this.statusKind,
    );
  }
}

class YqVddState {
  const YqVddState({
    this.supported = false,
    this.installed = false,
    bool? ready,
    this.busy = false,
    this.backend = '',
    this.statusMessage = '',
  }) : ready = installed && (ready ?? true);

  final bool supported;
  final bool installed;
  final bool ready;
  final bool busy;
  final String backend;
  final String statusMessage;

  factory YqVddState.fromJson(Map<String, dynamic> json) {
    return YqVddState(
      supported: _asBool(json['supported']),
      installed: _asBool(json['installed']),
      // Older DLLs only report whether the driver is installed.
      ready: json.containsKey('ready') ? _asBool(json['ready']) : null,
      busy: _asBool(json['busy']),
      backend: _asString(json['backend']),
      statusMessage: _asString(json['statusMessage']),
    );
  }

  Map<String, dynamic> toJson() => {
    'supported': supported,
    'installed': installed,
    'ready': ready,
    'busy': busy,
    'backend': backend,
    'statusMessage': statusMessage,
  };

  YqVddState copyWith({
    bool? supported,
    bool? installed,
    bool? ready,
    bool? busy,
    String? backend,
    String? statusMessage,
  }) {
    return YqVddState(
      supported: supported ?? this.supported,
      installed: installed ?? this.installed,
      ready: ready ?? this.ready,
      busy: busy ?? this.busy,
      backend: backend ?? this.backend,
      statusMessage: statusMessage ?? this.statusMessage,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqVddState &&
        other.supported == supported &&
        other.installed == installed &&
        other.ready == ready &&
        other.busy == busy &&
        other.backend == backend &&
        other.statusMessage == statusMessage;
  }

  @override
  int get hashCode =>
      Object.hash(supported, installed, ready, busy, backend, statusMessage);
}

class YqShareLinkState {
  const YqShareLinkState({
    this.active = false,
    this.busy = false,
    this.shareId = '',
    this.shareUrl = '',
    this.expiresUnixMs = 0,
    this.statusMessage = '',
    this.statusKind = 'none',
  });

  final bool active;
  final bool busy;
  final String shareId;
  final String shareUrl;
  final int expiresUnixMs;
  final String statusMessage;

  /// `'none' | 'info' | 'ok' | 'error'`
  final String statusKind;

  YqNetworkStatusKind get resolvedStatusKind =>
      _parseNetworkKind(statusKind, statusMessage);

  int remainingMinutes({int? nowUnixMs}) {
    if (expiresUnixMs <= 0) {
      return active ? 15 : 0;
    }
    final now = nowUnixMs ?? DateTime.now().millisecondsSinceEpoch;
    final diffMs = expiresUnixMs - now;
    if (diffMs <= 0) return 0;
    return (diffMs / 60000).ceil();
  }

  factory YqShareLinkState.fromJson(Map<String, dynamic> json) {
    final statusMsg = _asString(json['statusMessage']);
    final rawExpires = _asInt(json['expiresUnixMs']);
    return YqShareLinkState(
      active: _asBool(json['active']),
      busy: _asBool(json['busy']),
      shareId: _asString(json['shareId']),
      shareUrl: _asString(json['shareUrl']),
      expiresUnixMs: rawExpires < 0 ? 0 : rawExpires,
      statusMessage: statusMsg,
      statusKind: _parseStatusKindString(json['statusKind'], statusMsg),
    );
  }

  Map<String, dynamic> toJson() => {
    'active': active,
    'busy': busy,
    'shareId': shareId,
    'shareUrl': shareUrl,
    'expiresUnixMs': expiresUnixMs,
    'statusMessage': statusMessage,
    'statusKind': statusKind,
  };

  YqShareLinkState copyWith({
    bool? active,
    bool? busy,
    String? shareId,
    String? shareUrl,
    int? expiresUnixMs,
    String? statusMessage,
    String? statusKind,
  }) {
    return YqShareLinkState(
      active: active ?? this.active,
      busy: busy ?? this.busy,
      shareId: shareId ?? this.shareId,
      shareUrl: shareUrl ?? this.shareUrl,
      expiresUnixMs: expiresUnixMs ?? this.expiresUnixMs,
      statusMessage: statusMessage ?? this.statusMessage,
      statusKind: statusKind ?? this.statusKind,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqShareLinkState &&
        other.active == active &&
        other.busy == busy &&
        other.shareId == shareId &&
        other.shareUrl == shareUrl &&
        other.expiresUnixMs == expiresUnixMs &&
        other.statusMessage == statusMessage &&
        other.statusKind == statusKind;
  }

  @override
  int get hashCode => Object.hash(
    active,
    busy,
    shareId,
    shareUrl,
    expiresUnixMs,
    statusMessage,
    statusKind,
  );
}

class YqDoctorItem {
  const YqDoctorItem({
    required this.id,
    this.label = '',
    this.status = 'ok',
    this.latencyMs = 0,
    this.detail = '',
  });

  final String id;
  final String label;

  /// `'ok' | 'warn' | 'error'`
  final String status;
  final int latencyMs;
  final String detail;

  factory YqDoctorItem.fromJson(Map<String, dynamic> json) {
    final rawLatency = _asInt(json['latencyMs']);
    return YqDoctorItem(
      id: _asString(json['id']),
      label: _asString(json['label']),
      status: _parseDoctorItemStatus(json['status']),
      latencyMs: rawLatency < 0 ? 0 : rawLatency,
      detail: _asString(json['detail']),
    );
  }

  Map<String, dynamic> toJson() => {
    'id': id,
    'label': label,
    'status': status,
    'latencyMs': latencyMs,
    'detail': detail,
  };

  YqDoctorItem copyWith({
    String? id,
    String? label,
    String? status,
    int? latencyMs,
    String? detail,
  }) {
    return YqDoctorItem(
      id: id ?? this.id,
      label: label ?? this.label,
      status: status ?? this.status,
      latencyMs: latencyMs ?? this.latencyMs,
      detail: detail ?? this.detail,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqDoctorItem &&
        other.id == id &&
        other.label == label &&
        other.status == status &&
        other.latencyMs == latencyMs &&
        other.detail == detail;
  }

  @override
  int get hashCode => Object.hash(id, label, status, latencyMs, detail);
}

class YqNetworkDoctorState {
  const YqNetworkDoctorState({
    this.running = false,
    this.grade = '',
    this.summary = '',
    this.advice = '',
    this.checkedUnixMs = 0,
    this.items = const [],
    this.tunDetected = false,
    this.tunSummary = '',
    this.proxyRulesSnippet = '',
    this.routerAiPrompt = '',
  });

  final bool running;

  /// `'' | 'good' | 'fair' | 'poor'`
  final String grade;
  final String summary;
  final String advice;
  final int checkedUnixMs;
  final List<YqDoctorItem> items;
  final bool tunDetected;
  final String tunSummary;
  final String proxyRulesSnippet;
  final String routerAiPrompt;

  bool get hasResult =>
      items.isNotEmpty ||
      checkedUnixMs > 0 ||
      summary.trim().isNotEmpty ||
      advice.trim().isNotEmpty ||
      grade == 'good' ||
      grade == 'fair' ||
      grade == 'poor' ||
      grade == 'error';

  factory YqNetworkDoctorState.fromJson(Map<String, dynamic> json) {
    final rawChecked = _asInt(json['checkedUnixMs']);
    return YqNetworkDoctorState(
      running: _asBool(json['running']),
      grade: _asString(json['grade']).trim().toLowerCase(),
      summary: _asString(json['summary']),
      advice: _asString(json['advice']),
      checkedUnixMs: rawChecked < 0 ? 0 : rawChecked,
      items: List<YqDoctorItem>.unmodifiable(
        _asList(json['items']).map((e) => YqDoctorItem.fromJson(_asMap(e))),
      ),
      tunDetected: _asBool(json['tunDetected']),
      tunSummary: _asString(json['tunSummary']),
      proxyRulesSnippet: _asString(json['proxyRulesSnippet']),
      routerAiPrompt: _asString(json['routerAiPrompt']),
    );
  }

  Map<String, dynamic> toJson() => {
    'running': running,
    'grade': grade,
    'summary': summary,
    'advice': advice,
    'checkedUnixMs': checkedUnixMs,
    'items': items.map((e) => e.toJson()).toList(growable: false),
    'tunDetected': tunDetected,
    'tunSummary': tunSummary,
    'proxyRulesSnippet': proxyRulesSnippet,
    'routerAiPrompt': routerAiPrompt,
  };

  YqNetworkDoctorState copyWith({
    bool? running,
    String? grade,
    String? summary,
    String? advice,
    int? checkedUnixMs,
    List<YqDoctorItem>? items,
    bool? tunDetected,
    String? tunSummary,
    String? proxyRulesSnippet,
    String? routerAiPrompt,
  }) {
    return YqNetworkDoctorState(
      running: running ?? this.running,
      grade: grade ?? this.grade,
      summary: summary ?? this.summary,
      advice: advice ?? this.advice,
      checkedUnixMs: checkedUnixMs ?? this.checkedUnixMs,
      items: items ?? this.items,
      tunDetected: tunDetected ?? this.tunDetected,
      tunSummary: tunSummary ?? this.tunSummary,
      proxyRulesSnippet: proxyRulesSnippet ?? this.proxyRulesSnippet,
      routerAiPrompt: routerAiPrompt ?? this.routerAiPrompt,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqNetworkDoctorState &&
        other.running == running &&
        other.grade == grade &&
        other.summary == summary &&
        other.advice == advice &&
        other.checkedUnixMs == checkedUnixMs &&
        _listEquals(other.items, items) &&
        other.tunDetected == tunDetected &&
        other.tunSummary == tunSummary &&
        other.proxyRulesSnippet == proxyRulesSnippet &&
        other.routerAiPrompt == routerAiPrompt;
  }

  @override
  int get hashCode => Object.hash(
    running,
    grade,
    summary,
    advice,
    checkedUnixMs,
    Object.hashAll(items),
    tunDetected,
    tunSummary,
    proxyRulesSnippet,
    routerAiPrompt,
  );
}

class YqAiSkillState {
  const YqAiSkillState({
    this.cliFound = false,
    this.cliPath = '',
    this.installedTargets = const [],
    this.busy = false,
    this.statusMessage = '',
    this.statusKind = 'none',
    this.lastAuditSummary = '',
  });

  final bool cliFound;
  final String cliPath;
  final List<String> installedTargets;
  final bool busy;
  final String statusMessage;

  /// `'none' | 'info' | 'ok' | 'error'`
  final String statusKind;
  final String lastAuditSummary;

  YqNetworkStatusKind get resolvedStatusKind =>
      _parseNetworkKind(statusKind, statusMessage.trim());

  factory YqAiSkillState.fromJson(Map<String, dynamic> json) {
    final statusMsg = _asString(json['statusMessage']);
    return YqAiSkillState(
      cliFound: _asBool(json['cliFound']),
      cliPath: _asString(json['cliPath']),
      installedTargets: List<String>.unmodifiable(
        _asList(json['installedTargets'])
            .map((e) => _asString(e).trim())
            .where((e) => e.isNotEmpty),
      ),
      busy: _asBool(json['busy']),
      statusMessage: statusMsg,
      statusKind: _parseStatusKindString(json['statusKind'], statusMsg.trim()),
      lastAuditSummary: _asString(json['lastAuditSummary']),
    );
  }

  Map<String, dynamic> toJson() => {
    'cliFound': cliFound,
    'cliPath': cliPath,
    'installedTargets': List<String>.from(installedTargets, growable: false),
    'busy': busy,
    'statusMessage': statusMessage,
    'statusKind': statusKind,
    'lastAuditSummary': lastAuditSummary,
  };

  YqAiSkillState copyWith({
    bool? cliFound,
    String? cliPath,
    List<String>? installedTargets,
    bool? busy,
    String? statusMessage,
    String? statusKind,
    String? lastAuditSummary,
  }) {
    return YqAiSkillState(
      cliFound: cliFound ?? this.cliFound,
      cliPath: cliPath ?? this.cliPath,
      installedTargets: installedTargets ?? this.installedTargets,
      busy: busy ?? this.busy,
      statusMessage: statusMessage ?? this.statusMessage,
      statusKind: statusKind ?? this.statusKind,
      lastAuditSummary: lastAuditSummary ?? this.lastAuditSummary,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqAiSkillState &&
        other.cliFound == cliFound &&
        other.cliPath == cliPath &&
        _listEquals(other.installedTargets, installedTargets) &&
        other.busy == busy &&
        other.statusMessage == statusMessage &&
        other.statusKind == statusKind &&
        other.lastAuditSummary == lastAuditSummary;
  }

  @override
  int get hashCode => Object.hash(
    cliFound,
    cliPath,
    Object.hashAll(installedTargets),
    busy,
    statusMessage,
    statusKind,
    lastAuditSummary,
  );
}

const String kYqDefaultGnbIndexAddr = '107.172.127.175/9001';

String _parseGnbMode(Object? raw) {
  switch (_asString(raw).trim().toLowerCase()) {
    case 'room':
      return 'room';
    case 'custom_conf':
    case 'customconf':
      return 'custom_conf';
    case 'account':
    default:
      return 'account';
  }
}

class YqGnbPeer {
  const YqGnbPeer({
    this.nodeId = 0,
    this.label = '',
    this.virtualIp = '',
    this.direct = false,
    this.latencyMs = 0,
    this.rxBytes = 0,
    this.txBytes = 0,
  });

  final int nodeId;
  final String label;
  final String virtualIp;
  final bool direct;
  final int latencyMs;
  final int rxBytes;
  final int txBytes;

  factory YqGnbPeer.fromJson(Map<String, dynamic> json) {
    final rawNodeId = _asInt(json['nodeId']);
    final rawLatency = _asInt(json['latencyMs']);
    final rawRx = _asInt(json['rxBytes']);
    final rawTx = _asInt(json['txBytes']);
    return YqGnbPeer(
      nodeId: rawNodeId < 0 ? 0 : rawNodeId,
      label: _asString(json['label']),
      virtualIp: _asString(json['virtualIp']).trim(),
      direct: _asBool(json['direct']),
      latencyMs: rawLatency < 0 ? 0 : rawLatency,
      rxBytes: rawRx < 0 ? 0 : rawRx,
      txBytes: rawTx < 0 ? 0 : rawTx,
    );
  }

  Map<String, dynamic> toJson() => {
    'nodeId': nodeId,
    'label': label,
    'virtualIp': virtualIp,
    'direct': direct,
    'latencyMs': latencyMs,
    'rxBytes': rxBytes,
    'txBytes': txBytes,
  };

  YqGnbPeer copyWith({
    int? nodeId,
    String? label,
    String? virtualIp,
    bool? direct,
    int? latencyMs,
    int? rxBytes,
    int? txBytes,
  }) {
    return YqGnbPeer(
      nodeId: nodeId ?? this.nodeId,
      label: label ?? this.label,
      virtualIp: virtualIp ?? this.virtualIp,
      direct: direct ?? this.direct,
      latencyMs: latencyMs ?? this.latencyMs,
      rxBytes: rxBytes ?? this.rxBytes,
      txBytes: txBytes ?? this.txBytes,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqGnbPeer &&
        other.nodeId == nodeId &&
        other.label == label &&
        other.virtualIp == virtualIp &&
        other.direct == direct &&
        other.latencyMs == latencyMs &&
        other.rxBytes == rxBytes &&
        other.txBytes == txBytes;
  }

  @override
  int get hashCode => Object.hash(
    nodeId,
    label,
    virtualIp,
    direct,
    latencyMs,
    rxBytes,
    txBytes,
  );
}

class YqGnbState {
  const YqGnbState({
    this.supported = false,
    this.binaryFound = false,
    this.wintunFound = false,
    this.enabled = false,
    this.running = false,
    this.busy = false,
    this.serviceManaged = false,
    this.mode = 'account',
    this.roomId = '',
    this.passcodeSet = false,
    this.customConfDir = '',
    this.indexAddr = kYqDefaultGnbIndexAddr,
    this.localNodeId = 0,
    this.virtualIp = '',
    this.directPeerCount = 0,
    this.generation = 0,
    this.statusMessage = '',
    this.statusKind = 'none',
    this.peers = const [],
  });

  final bool supported;
  final bool binaryFound;
  final bool wintunFound;
  final bool enabled;
  final bool running;
  final bool busy;
  final bool serviceManaged;

  /// `'account' | 'room' | 'custom_conf'`
  final String mode;
  final String roomId;
  final bool passcodeSet;
  final String customConfDir;
  final String indexAddr;
  final int localNodeId;
  final String virtualIp;
  final int directPeerCount;

  /// Changes when the active mesh is reset, even if it reuses addresses.
  final int generation;
  final String statusMessage;

  /// `'none' | 'info' | 'ok' | 'error'`
  final String statusKind;
  final List<YqGnbPeer> peers;

  YqNetworkStatusKind get resolvedStatusKind =>
      _parseNetworkKind(statusKind, statusMessage.trim());

  factory YqGnbState.fromJson(Map<String, dynamic> json) {
    final statusMsg = _asString(json['statusMessage']);
    final rawIndex = _asString(json['indexAddr']).trim();
    final rawNodeId = _asInt(json['localNodeId']);
    final rawDirectCount = _asInt(json['directPeerCount']);
    return YqGnbState(
      supported: _asBool(json['supported']),
      binaryFound: _asBool(json['binaryFound']),
      wintunFound: _asBool(json['wintunFound']),
      enabled: _asBool(json['enabled']),
      running: _asBool(json['running']),
      busy: _asBool(json['busy']),
      serviceManaged: _asBool(json['serviceManaged']),
      mode: _parseGnbMode(json['mode']),
      roomId: _asString(json['roomId']).trim(),
      passcodeSet: _asBool(json['passcodeSet']),
      customConfDir: _asString(json['customConfDir']).trim(),
      indexAddr: rawIndex.isNotEmpty ? rawIndex : kYqDefaultGnbIndexAddr,
      localNodeId: rawNodeId < 0 ? 0 : rawNodeId,
      virtualIp: _asString(json['virtualIp']).trim(),
      directPeerCount: rawDirectCount < 0 ? 0 : rawDirectCount,
      generation: _asInt(json['generation']),
      statusMessage: statusMsg,
      statusKind: _parseStatusKindString(json['statusKind'], statusMsg.trim()),
      peers: List<YqGnbPeer>.unmodifiable(
        _asList(json['peers']).map((e) => YqGnbPeer.fromJson(_asMap(e))),
      ),
    );
  }

  Map<String, dynamic> toJson() => {
    'supported': supported,
    'binaryFound': binaryFound,
    'wintunFound': wintunFound,
    'enabled': enabled,
    'running': running,
    'busy': busy,
    'serviceManaged': serviceManaged,
    'mode': mode,
    'roomId': roomId,
    'passcodeSet': passcodeSet,
    'customConfDir': customConfDir,
    'indexAddr': indexAddr,
    'localNodeId': localNodeId,
    'virtualIp': virtualIp,
    'directPeerCount': directPeerCount,
    if (generation != 0) 'generation': generation,
    'statusMessage': statusMessage,
    'statusKind': statusKind,
    'peers': peers.map((e) => e.toJson()).toList(growable: false),
  };

  YqGnbState copyWith({
    bool? supported,
    bool? binaryFound,
    bool? wintunFound,
    bool? enabled,
    bool? running,
    bool? busy,
    bool? serviceManaged,
    String? mode,
    String? roomId,
    bool? passcodeSet,
    String? customConfDir,
    String? indexAddr,
    int? localNodeId,
    String? virtualIp,
    int? directPeerCount,
    int? generation,
    String? statusMessage,
    String? statusKind,
    List<YqGnbPeer>? peers,
  }) {
    return YqGnbState(
      supported: supported ?? this.supported,
      binaryFound: binaryFound ?? this.binaryFound,
      wintunFound: wintunFound ?? this.wintunFound,
      enabled: enabled ?? this.enabled,
      running: running ?? this.running,
      busy: busy ?? this.busy,
      serviceManaged: serviceManaged ?? this.serviceManaged,
      mode: mode ?? this.mode,
      roomId: roomId ?? this.roomId,
      passcodeSet: passcodeSet ?? this.passcodeSet,
      customConfDir: customConfDir ?? this.customConfDir,
      indexAddr: indexAddr ?? this.indexAddr,
      localNodeId: localNodeId ?? this.localNodeId,
      virtualIp: virtualIp ?? this.virtualIp,
      directPeerCount: directPeerCount ?? this.directPeerCount,
      generation: generation ?? this.generation,
      statusMessage: statusMessage ?? this.statusMessage,
      statusKind: statusKind ?? this.statusKind,
      peers: peers != null ? List<YqGnbPeer>.unmodifiable(peers) : this.peers,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqGnbState &&
        other.supported == supported &&
        other.binaryFound == binaryFound &&
        other.wintunFound == wintunFound &&
        other.enabled == enabled &&
        other.running == running &&
        other.busy == busy &&
        other.serviceManaged == serviceManaged &&
        other.mode == mode &&
        other.roomId == roomId &&
        other.passcodeSet == passcodeSet &&
        other.customConfDir == customConfDir &&
        other.indexAddr == indexAddr &&
        other.localNodeId == localNodeId &&
        other.virtualIp == virtualIp &&
        other.directPeerCount == directPeerCount &&
        other.generation == generation &&
        other.statusMessage == statusMessage &&
        other.statusKind == statusKind &&
        _listEquals(other.peers, peers);
  }

  @override
  int get hashCode => Object.hashAll([
    supported,
    binaryFound,
    wintunFound,
    enabled,
    running,
    busy,
    serviceManaged,
    mode,
    roomId,
    passcodeSet,
    customConfDir,
    indexAddr,
    localNodeId,
    virtualIp,
    directPeerCount,
    generation,
    statusMessage,
    statusKind,
    Object.hashAll(peers),
  ]);
}

class YqTerminalState {
  const YqTerminalState({
    this.phase = YqTerminalPhase.closed,
    this.termId = 0,
    this.shell = '',
    this.output = '',
    this.outputSeq = 0,
    this.exitCode = 0,
    this.error = '',
  });

  final YqTerminalPhase phase;
  final int termId;
  final String shell;
  final String output;
  final int outputSeq;
  final int exitCode;
  final String error;

  factory YqTerminalState.fromJson(Map<String, dynamic> json) {
    return YqTerminalState(
      phase: _parseTerminalPhase(json['phase']),
      termId: _asInt(json['termId']),
      shell: _asString(json['shell']),
      output: _asString(json['output']),
      outputSeq: _asInt(json['outputSeq']),
      exitCode: _asInt(json['exitCode']),
      error: _asString(json['error']),
    );
  }

  YqTerminalState copyWith({
    YqTerminalPhase? phase,
    int? termId,
    String? shell,
    String? output,
    int? outputSeq,
    int? exitCode,
    String? error,
  }) {
    return YqTerminalState(
      phase: phase ?? this.phase,
      termId: termId ?? this.termId,
      shell: shell ?? this.shell,
      output: output ?? this.output,
      outputSeq: outputSeq ?? this.outputSeq,
      exitCode: exitCode ?? this.exitCode,
      error: error ?? this.error,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqTerminalState &&
        other.phase == phase &&
        other.termId == termId &&
        other.shell == shell &&
        other.output == output &&
        other.outputSeq == outputSeq &&
        other.exitCode == exitCode &&
        other.error == error;
  }

  @override
  int get hashCode =>
      Object.hash(phase, termId, shell, output, outputSeq, exitCode, error);
}

class YqWolTarget {
  const YqWolTarget({
    required this.id,
    required this.name,
    required this.mac,
    this.broadcast = '',
    this.online = false,
  });

  final String id;
  final String name;
  final String mac;
  final String broadcast;
  final bool online;

  factory YqWolTarget.fromJson(Map<String, dynamic> json) {
    return YqWolTarget(
      id: _asString(json['id']),
      name: _asString(json['name']),
      mac: _asString(json['mac']),
      broadcast: _asString(json['broadcast']),
      online: _asBool(json['online']),
    );
  }

  YqWolTarget copyWith({
    String? name,
    String? mac,
    String? broadcast,
    bool? online,
  }) {
    return YqWolTarget(
      id: id,
      name: name ?? this.name,
      mac: mac ?? this.mac,
      broadcast: broadcast ?? this.broadcast,
      online: online ?? this.online,
    );
  }
}

enum YqTransferDirection { send, recv }

enum YqTransferState { waiting, transferring, paused, done, failed }

class YqFileEntry {
  const YqFileEntry({
    required this.name,
    required this.path,
    this.isDir = false,
    this.size = 0,
    this.modifiedMs = 0,
  });

  final String name;
  final String path;
  final bool isDir;
  final int size;
  final int modifiedMs;

  factory YqFileEntry.fromJson(Map<String, dynamic> json) {
    return YqFileEntry(
      name: _asString(json['name']),
      path: _asString(json['path']),
      isDir: _asBool(json['isDir']),
      size: _asInt(json['size']),
      modifiedMs: _asInt(json['modifiedMs']),
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqFileEntry &&
        other.name == name &&
        other.path == path &&
        other.isDir == isDir &&
        other.size == size &&
        other.modifiedMs == modifiedMs;
  }

  @override
  int get hashCode => Object.hash(name, path, isDir, size, modifiedMs);
}

class YqTransferItem {
  const YqTransferItem({
    required this.id,
    required this.name,
    this.direction = YqTransferDirection.send,
    this.state = YqTransferState.waiting,
    this.stateLabel = '',
    this.size = 0,
    this.doneBytes = 0,
    this.progress = 0.0,
    this.localPath = '',
    this.error = '',
    this.canCancel = false,
    this.canOpenFolder = false,
    this.canPause = false,
    this.canResume = false,
    this.canRetry = false,
    this.isFolder = false,
  });

  final String id;
  final String name;
  final YqTransferDirection direction;
  final YqTransferState state;
  final String stateLabel;
  final int size;
  final int doneBytes;
  final double progress;
  final String localPath;
  final String error;
  final bool canCancel;
  final bool canOpenFolder;
  final bool canPause;
  final bool canResume;
  final bool canRetry;
  final bool isFolder;

  bool get isActive =>
      state == YqTransferState.waiting ||
      state == YqTransferState.transferring ||
      state == YqTransferState.paused;

  String get displayStateLabel {
    if (stateLabel.isNotEmpty) return stateLabel;
    switch (state) {
      case YqTransferState.waiting:
        return '等待中';
      case YqTransferState.transferring:
        return '传输中';
      case YqTransferState.paused:
        return '已暂停';
      case YqTransferState.done:
        return direction == YqTransferDirection.send ? '已发送' : '已接收';
      case YqTransferState.failed:
        return '失败';
    }
  }

  factory YqTransferItem.fromJson(Map<String, dynamic> json) {
    final direction = _parseTransferDirection(json['direction']);
    final state = _parseTransferState(json['state']);
    final size = _asInt(json['size']);
    final doneBytes = _asInt(json['doneBytes']);
    var rawProgress = _asDouble(json['progress'], fallback: -1.0);
    double normalizedProgress;
    if (rawProgress < 0.0) {
      if (state == YqTransferState.done) {
        normalizedProgress = 1.0;
      } else if (size > 0 && doneBytes > 0) {
        normalizedProgress = (doneBytes / size).clamp(0.0, 1.0);
      } else {
        normalizedProgress = 0.0;
      }
    } else if (rawProgress > 1.0) {
      normalizedProgress = (rawProgress / 100.0).clamp(0.0, 1.0);
    } else {
      normalizedProgress = rawProgress.clamp(0.0, 1.0);
    }

    return YqTransferItem(
      id: _asString(json['id']),
      name: _asString(json['name']),
      direction: direction,
      state: state,
      stateLabel: _asString(json['stateLabel']),
      size: size,
      doneBytes: doneBytes,
      progress: normalizedProgress,
      localPath: _asString(json['localPath']),
      error: _asString(json['error']),
      canCancel: _asBool(json['canCancel']),
      canOpenFolder: _asBool(json['canOpenFolder']),
      canPause: _asBool(
        json['canPause'],
        fallback: state == YqTransferState.transferring,
      ),
      canResume: _asBool(
        json['canResume'],
        fallback: state == YqTransferState.paused,
      ),
      canRetry: _asBool(json['canRetry']),
      isFolder: _asBool(json['isFolder']),
    );
  }

  Map<String, dynamic> toJson() => {
    'id': id,
    'name': name,
    'direction': direction.name,
    'state': state.name,
    'stateLabel': stateLabel,
    'size': size,
    'doneBytes': doneBytes,
    'progress': progress,
    'localPath': localPath,
    'error': error,
    'canCancel': canCancel,
    'canOpenFolder': canOpenFolder,
    'canPause': canPause,
    'canResume': canResume,
    'canRetry': canRetry,
    'isFolder': isFolder,
  };

  YqTransferItem copyWith({
    YqTransferState? state,
    String? stateLabel,
    int? doneBytes,
    double? progress,
    String? error,
    bool? canCancel,
    bool? canOpenFolder,
    bool? canPause,
    bool? canResume,
    bool? canRetry,
    bool? isFolder,
  }) {
    return YqTransferItem(
      id: id,
      name: name,
      direction: direction,
      state: state ?? this.state,
      stateLabel: stateLabel ?? this.stateLabel,
      size: size,
      doneBytes: doneBytes ?? this.doneBytes,
      progress: progress ?? this.progress,
      localPath: localPath,
      error: error ?? this.error,
      canCancel: canCancel ?? this.canCancel,
      canOpenFolder: canOpenFolder ?? this.canOpenFolder,
      canPause: canPause ?? this.canPause,
      canResume: canResume ?? this.canResume,
      canRetry: canRetry ?? this.canRetry,
      isFolder: isFolder ?? this.isFolder,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqTransferItem &&
        other.id == id &&
        other.name == name &&
        other.direction == direction &&
        other.state == state &&
        other.stateLabel == stateLabel &&
        other.size == size &&
        other.doneBytes == doneBytes &&
        other.progress == progress &&
        other.localPath == localPath &&
        other.error == error &&
        other.canCancel == canCancel &&
        other.canOpenFolder == canOpenFolder &&
        other.canPause == canPause &&
        other.canResume == canResume &&
        other.canRetry == canRetry &&
        other.isFolder == isFolder;
  }

  @override
  int get hashCode => Object.hash(
    id,
    name,
    direction,
    state,
    stateLabel,
    size,
    doneBytes,
    progress,
    localPath,
    error,
    canCancel,
    canOpenFolder,
    canPause,
    canResume,
    canRetry,
    isFolder,
  );
}

class YqFileTransferState {
  const YqFileTransferState({
    this.receiveDir = '',
    this.localPath = '',
    this.localCanBack = false,
    this.localError = '',
    this.localEntries = const [],
    this.remotePath = '',
    this.remoteCanBack = false,
    this.remoteError = '',
    this.remoteLoading = false,
    this.remoteEntries = const [],
    this.transfers = const [],
  });

  final String receiveDir;
  final String localPath;
  final bool localCanBack;
  final String localError;
  final List<YqFileEntry> localEntries;
  final String remotePath;
  final bool remoteCanBack;
  final String remoteError;
  final bool remoteLoading;
  final List<YqFileEntry> remoteEntries;
  final List<YqTransferItem> transfers;

  int get activeTransferCount => transfers.where((t) => t.isActive).length;

  factory YqFileTransferState.fromJson(Map<String, dynamic> json) {
    return YqFileTransferState(
      receiveDir: _asString(json['receiveDir']),
      localPath: _asString(json['localPath']),
      localCanBack: _asBool(json['localCanBack']),
      localError: _asString(json['localError']),
      localEntries: _asList(json['localEntries'])
          .map((e) => YqFileEntry.fromJson(_asMap(e)))
          .toList(growable: false),
      remotePath: _asString(json['remotePath']),
      remoteCanBack: _asBool(json['remoteCanBack']),
      remoteError: _asString(json['remoteError']),
      remoteLoading: _asBool(json['remoteLoading']),
      remoteEntries: _asList(json['remoteEntries'])
          .map((e) => YqFileEntry.fromJson(_asMap(e)))
          .toList(growable: false),
      transfers: _asList(json['transfers'])
          .map((e) => YqTransferItem.fromJson(_asMap(e)))
          .toList(growable: false),
    );
  }

  YqFileTransferState copyWith({
    String? receiveDir,
    String? localPath,
    bool? localCanBack,
    String? localError,
    List<YqFileEntry>? localEntries,
    String? remotePath,
    bool? remoteCanBack,
    String? remoteError,
    bool? remoteLoading,
    List<YqFileEntry>? remoteEntries,
    List<YqTransferItem>? transfers,
  }) {
    return YqFileTransferState(
      receiveDir: receiveDir ?? this.receiveDir,
      localPath: localPath ?? this.localPath,
      localCanBack: localCanBack ?? this.localCanBack,
      localError: localError ?? this.localError,
      localEntries: localEntries ?? this.localEntries,
      remotePath: remotePath ?? this.remotePath,
      remoteCanBack: remoteCanBack ?? this.remoteCanBack,
      remoteError: remoteError ?? this.remoteError,
      remoteLoading: remoteLoading ?? this.remoteLoading,
      remoteEntries: remoteEntries ?? this.remoteEntries,
      transfers: transfers ?? this.transfers,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqFileTransferState &&
        other.receiveDir == receiveDir &&
        other.localPath == localPath &&
        other.localCanBack == localCanBack &&
        other.localError == localError &&
        _listEquals(other.localEntries, localEntries) &&
        other.remotePath == remotePath &&
        other.remoteCanBack == remoteCanBack &&
        other.remoteError == remoteError &&
        other.remoteLoading == remoteLoading &&
        _listEquals(other.remoteEntries, remoteEntries) &&
        _listEquals(other.transfers, transfers);
  }

  @override
  int get hashCode => Object.hash(
    receiveDir,
    localPath,
    localCanBack,
    localError,
    Object.hashAll(localEntries),
    remotePath,
    remoteCanBack,
    remoteError,
    remoteLoading,
    Object.hashAll(remoteEntries),
    Object.hashAll(transfers),
  );
}

class YqTrustedDevice {
  const YqTrustedDevice({
    required this.key,
    required this.name,
    required this.permission,
  });

  final String key;
  final String name;
  final String permission;

  factory YqTrustedDevice.fromJson(Map<String, dynamic> json) {
    return YqTrustedDevice(
      key: _asString(json['key']),
      name: _asString(json['name']),
      permission: _asString(json['permission']),
    );
  }
}

class YqAccountState {
  const YqAccountState({
    this.loggedIn = false,
    this.username = '',
    this.thisDeviceBound = false,
    this.autoTrustPeers = true,
    this.requirePassword = false,
    this.peerCount = 0,
    this.busy = false,
    this.statusMessage = '',
    this.statusKind = YqNetworkStatusKind.none,
  });

  final bool loggedIn;
  final String username;
  final bool thisDeviceBound;
  final bool autoTrustPeers;
  final bool requirePassword;
  final int peerCount;
  final bool busy;
  final String statusMessage;
  final YqNetworkStatusKind statusKind;

  factory YqAccountState.fromJson(Map<String, dynamic> json) {
    final statusMsg = _asString(json['statusMessage']);
    return YqAccountState(
      loggedIn: _asBool(json['loggedIn']),
      username: _asString(json['username']),
      thisDeviceBound: _asBool(json['thisDeviceBound']),
      autoTrustPeers: _asBool(json['autoTrustPeers'], fallback: true),
      requirePassword: _asBool(json['requirePassword'], fallback: false),
      peerCount: _asInt(json['peerCount']),
      busy: _asBool(json['busy']),
      statusMessage: statusMsg,
      statusKind: _parseNetworkKind(json['statusKind'], statusMsg),
    );
  }

  YqAccountState copyWith({
    bool? loggedIn,
    String? username,
    bool? thisDeviceBound,
    bool? autoTrustPeers,
    bool? requirePassword,
    int? peerCount,
    bool? busy,
    String? statusMessage,
    YqNetworkStatusKind? statusKind,
  }) {
    return YqAccountState(
      loggedIn: loggedIn ?? this.loggedIn,
      username: username ?? this.username,
      thisDeviceBound: thisDeviceBound ?? this.thisDeviceBound,
      autoTrustPeers: autoTrustPeers ?? this.autoTrustPeers,
      requirePassword: requirePassword ?? this.requirePassword,
      peerCount: peerCount ?? this.peerCount,
      busy: busy ?? this.busy,
      statusMessage: statusMessage ?? this.statusMessage,
      statusKind: statusKind ?? this.statusKind,
    );
  }
}

class YqSecurityState {
  const YqSecurityState({
    this.authCode = true,
    this.authPrompt = true,
    this.authDual = false,
    this.refreshMode = 0,
    this.allowTerminal = true,
    this.accountAutoTrust = true,
    this.accountRequirePassword = false,
    this.accountPromptOnly = false,
    this.passwordStatus = '',
    this.trustedDevices = const [],
  });

  final bool authCode;
  final bool authPrompt;
  final bool authDual;
  final int refreshMode;
  final bool allowTerminal;
  final bool accountAutoTrust;
  final bool accountRequirePassword;
  final bool accountPromptOnly;
  final String passwordStatus;
  final List<YqTrustedDevice> trustedDevices;

  factory YqSecurityState.fromJson(Map<String, dynamic> json) {
    final authDual = _asBool(json['authDual']);
    return YqSecurityState(
      authCode: _asBool(json['authCode'], fallback: true),
      authPrompt: _asBool(json['authPrompt'], fallback: true),
      authDual: authDual,
      refreshMode: _asInt(json['refreshMode']).clamp(0, 2),
      allowTerminal: _asBool(json['allowTerminal'], fallback: true),
      accountAutoTrust: _asBool(json['accountAutoTrust'], fallback: true),
      accountRequirePassword: _asBool(
        json['accountRequirePassword'],
        fallback: false,
      ),
      // Older snapshots used dual authentication for local confirmation.
      accountPromptOnly: _asBool(json['accountPromptOnly'], fallback: authDual),
      passwordStatus: _asString(json['passwordStatus']),
      trustedDevices: _asList(json['trustedDevices'])
          .map((e) => YqTrustedDevice.fromJson(_asMap(e)))
          .toList(growable: false),
    );
  }

  YqSecurityState copyWith({
    bool? authCode,
    bool? authPrompt,
    bool? authDual,
    int? refreshMode,
    bool? allowTerminal,
    bool? accountAutoTrust,
    bool? accountRequirePassword,
    bool? accountPromptOnly,
    String? passwordStatus,
    List<YqTrustedDevice>? trustedDevices,
  }) {
    return YqSecurityState(
      authCode: authCode ?? this.authCode,
      authPrompt: authPrompt ?? this.authPrompt,
      authDual: authDual ?? this.authDual,
      refreshMode: refreshMode ?? this.refreshMode,
      allowTerminal: allowTerminal ?? this.allowTerminal,
      accountAutoTrust: accountAutoTrust ?? this.accountAutoTrust,
      accountRequirePassword:
          accountRequirePassword ?? this.accountRequirePassword,
      accountPromptOnly: accountPromptOnly ?? this.accountPromptOnly,
      passwordStatus: passwordStatus ?? this.passwordStatus,
      trustedDevices: trustedDevices ?? this.trustedDevices,
    );
  }
}

class YqLanDeviceItem {
  const YqLanDeviceItem({
    required this.id,
    required this.endpointId,
    this.shortId = '',
    required this.name,
    this.platform = '',
    this.lanAddr = '',
    this.ip = '',
    this.accountBound = false,
    this.lastSeenUnixMs = 0,
    this.gnbIp = '',
    this.gnbDirect,
  });

  final String id;
  final String endpointId;
  final String shortId;
  final String name;
  final String platform;
  final String lanAddr;
  final String ip;
  final bool accountBound;
  final int lastSeenUnixMs;
  final String gnbIp;
  final bool? gnbDirect;

  bool get isGnbDirect => gnbDirect == true && gnbIp.trim().isNotEmpty;
  String get displayIp => ip.isNotEmpty ? ip : _extractHostFromAddr(lanAddr);

  YqDeviceItem toDeviceItem() {
    return YqDeviceItem(
      id: shortId.isNotEmpty ? shortId : id,
      name: name,
      platform: platform,
      online: true,
      controlled: false,
      accountBound: accountBound,
      lastSeenUnixMs: lastSeenUnixMs,
      isLan: true,
      lanAddr: lanAddr,
      lanTarget: id,
      gnbIp: gnbIp,
      gnbDirect: gnbDirect,
    );
  }

  factory YqLanDeviceItem.fromJson(Map<String, dynamic> json) {
    final lanAddr = _asString(json['lanAddr']);
    final rawIp = _asString(json['ip']);
    return YqLanDeviceItem(
      id: _asString(json['id']),
      endpointId: _asString(json['endpointId']),
      shortId: _asString(json['shortId']),
      name: _asString(json['name']),
      platform: _asString(json['platform']),
      lanAddr: lanAddr,
      ip: rawIp.isNotEmpty ? rawIp : _extractHostFromAddr(lanAddr),
      accountBound: _asBool(json['accountBound']),
      lastSeenUnixMs: _asInt(json['lastSeenUnixMs']),
      gnbIp: _asString(json['gnbIp']).trim(),
      gnbDirect: json['gnbDirect'] is bool ? json['gnbDirect'] as bool : null,
    );
  }

  Map<String, dynamic> toJson() => {
    'id': id,
    'endpointId': endpointId,
    'shortId': shortId,
    'name': name,
    'platform': platform,
    'lanAddr': lanAddr,
    'ip': ip,
    'accountBound': accountBound,
    'lastSeenUnixMs': lastSeenUnixMs,
    'gnbIp': gnbIp,
    if (gnbDirect != null) 'gnbDirect': gnbDirect,
  };

  YqLanDeviceItem copyWith({
    String? id,
    String? endpointId,
    String? shortId,
    String? name,
    String? platform,
    String? lanAddr,
    String? ip,
    bool? accountBound,
    int? lastSeenUnixMs,
    String? gnbIp,
    bool? gnbDirect,
  }) {
    return YqLanDeviceItem(
      id: id ?? this.id,
      endpointId: endpointId ?? this.endpointId,
      shortId: shortId ?? this.shortId,
      name: name ?? this.name,
      platform: platform ?? this.platform,
      lanAddr: lanAddr ?? this.lanAddr,
      ip: ip ?? this.ip,
      accountBound: accountBound ?? this.accountBound,
      lastSeenUnixMs: lastSeenUnixMs ?? this.lastSeenUnixMs,
      gnbIp: gnbIp ?? this.gnbIp,
      gnbDirect: gnbDirect ?? this.gnbDirect,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqLanDeviceItem &&
        other.id == id &&
        other.endpointId == endpointId &&
        other.shortId == shortId &&
        other.name == name &&
        other.platform == platform &&
        other.lanAddr == lanAddr &&
        other.ip == ip &&
        other.accountBound == accountBound &&
        other.lastSeenUnixMs == lastSeenUnixMs &&
        other.gnbIp == gnbIp &&
        other.gnbDirect == gnbDirect;
  }

  @override
  int get hashCode => Object.hash(
    id,
    endpointId,
    shortId,
    name,
    platform,
    lanAddr,
    ip,
    accountBound,
    lastSeenUnixMs,
    gnbIp,
    gnbDirect,
  );
}

typedef YqLanDevice = YqLanDeviceItem;

String _extractHostFromAddr(String addr) {
  final trimmed = addr.trim();
  if (trimmed.isEmpty) return '';
  if (trimmed.startsWith('[')) {
    final endBracket = trimmed.indexOf(']');
    if (endBracket > 1) {
      return trimmed.substring(1, endBracket);
    }
    return trimmed;
  }
  final firstColon = trimmed.indexOf(':');
  final lastColon = trimmed.lastIndexOf(':');
  if (firstColon > 0 && firstColon == lastColon) {
    return trimmed.substring(0, lastColon);
  }
  return trimmed;
}

bool isMacPlatform(String value) => switch (value.trim().toLowerCase()) {
  'macos' || 'macos-desktop' => true,
  _ => false,
};

class YqDeviceItem {
  const YqDeviceItem({
    required this.id,
    required this.name,
    required this.platform,
    required this.online,
    required this.controlled,
    this.isSelf = false,
    this.mac = '',
    this.broadcast = '',
    this.alias = '',
    this.hostname = '',
    this.accountBound = false,
    this.lastSeenUnixMs = 0,
    this.isLan = false,
    this.lanAddr = '',
    this.lanTarget = '',
    this.tags = const [],
    this.healthSummary = '',
    this.gnbIp = '',
    this.gnbDirect,
  });

  final String id;
  final String name;
  final String platform;
  final bool online;
  final bool controlled;
  final bool isSelf;
  final String mac;
  final String broadcast;
  final String alias;
  final String hostname;
  final bool accountBound;
  final int lastSeenUnixMs;
  final bool isLan;
  final String lanAddr;
  final String lanTarget;
  final List<String> tags;
  final String healthSummary;
  final String gnbIp;
  final bool? gnbDirect;

  bool get isGnbDirect => gnbDirect == true && gnbIp.trim().isNotEmpty;

  /// Legacy Mac clients can publish a local placeholder as their name.
  /// Only for remote labels. Keep the directory record and user alias intact.
  String get remoteDisplayName {
    if (isMacPlatform(platform) && name.trim() == '本机') {
      return alias.trim().isEmpty ? 'macOS 设备' : alias.trim();
    }
    return name;
  }

  String get effectiveTarget => lanTarget.isNotEmpty ? lanTarget : id;
  String get lanIp => _extractHostFromAddr(lanAddr);

  factory YqDeviceItem.fromJson(Map<String, dynamic> json) {
    final parsedTags = <String>[];
    final seenTags = <String>{};
    for (final rawTag in _asList(json['tags'])) {
      final clean = _asString(rawTag).trim();
      if (clean.isNotEmpty && seenTags.add(clean)) {
        parsedTags.add(clean);
      }
    }
    return YqDeviceItem(
      id: _asString(json['id']),
      name: _asString(json['name']),
      platform: _asString(json['platform']),
      online: _asBool(json['online']),
      controlled: _asBool(json['controlled']),
      isSelf: _asBool(json['isSelf']),
      mac: _asString(json['mac']),
      broadcast: _asString(json['broadcast']),
      alias: _asString(json['alias']),
      hostname: _asString(json['hostname']),
      accountBound: _asBool(json['accountBound']),
      lastSeenUnixMs: _asInt(json['lastSeenUnixMs']),
      isLan: _asBool(json['isLan']),
      lanAddr: _asString(json['lanAddr']),
      lanTarget: _asString(json['lanTarget']),
      tags: List<String>.unmodifiable(parsedTags),
      healthSummary: _asString(json['healthSummary']),
      gnbIp: _asString(json['gnbIp']).trim(),
      gnbDirect: json['gnbDirect'] is bool ? json['gnbDirect'] as bool : null,
    );
  }

  Map<String, dynamic> toJson() => {
    'id': id,
    'name': name,
    'platform': platform,
    'online': online,
    'controlled': controlled,
    'isSelf': isSelf,
    'mac': mac,
    'broadcast': broadcast,
    'alias': alias,
    'hostname': hostname,
    'accountBound': accountBound,
    'lastSeenUnixMs': lastSeenUnixMs,
    'isLan': isLan,
    'lanAddr': lanAddr,
    'lanTarget': lanTarget,
    'tags': List<String>.unmodifiable(tags),
    'healthSummary': healthSummary,
    'gnbIp': gnbIp,
    if (gnbDirect != null) 'gnbDirect': gnbDirect,
  };

  YqDeviceItem copyWith({
    String? name,
    String? platform,
    bool? online,
    bool? controlled,
    bool? isSelf,
    String? mac,
    String? broadcast,
    String? alias,
    String? hostname,
    bool? accountBound,
    int? lastSeenUnixMs,
    bool? isLan,
    String? lanAddr,
    String? lanTarget,
    List<String>? tags,
    String? healthSummary,
    String? gnbIp,
    bool? gnbDirect,
  }) {
    return YqDeviceItem(
      id: id,
      name: name ?? this.name,
      platform: platform ?? this.platform,
      online: online ?? this.online,
      controlled: controlled ?? this.controlled,
      isSelf: isSelf ?? this.isSelf,
      mac: mac ?? this.mac,
      broadcast: broadcast ?? this.broadcast,
      alias: alias ?? this.alias,
      hostname: hostname ?? this.hostname,
      accountBound: accountBound ?? this.accountBound,
      lastSeenUnixMs: lastSeenUnixMs ?? this.lastSeenUnixMs,
      isLan: isLan ?? this.isLan,
      lanAddr: lanAddr ?? this.lanAddr,
      lanTarget: lanTarget ?? this.lanTarget,
      tags: tags != null ? List<String>.unmodifiable(tags) : this.tags,
      healthSummary: healthSummary ?? this.healthSummary,
      gnbIp: gnbIp ?? this.gnbIp,
      gnbDirect: gnbDirect ?? this.gnbDirect,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqDeviceItem &&
        other.id == id &&
        other.name == name &&
        other.platform == platform &&
        other.online == online &&
        other.controlled == controlled &&
        other.isSelf == isSelf &&
        other.mac == mac &&
        other.broadcast == broadcast &&
        other.alias == alias &&
        other.hostname == hostname &&
        other.accountBound == accountBound &&
        other.lastSeenUnixMs == lastSeenUnixMs &&
        other.isLan == isLan &&
        other.lanAddr == lanAddr &&
        other.lanTarget == lanTarget &&
        _listEquals(other.tags, tags) &&
        other.healthSummary == healthSummary &&
        other.gnbIp == gnbIp &&
        other.gnbDirect == gnbDirect;
  }

  @override
  int get hashCode => Object.hashAll([
    id,
    name,
    platform,
    online,
    controlled,
    isSelf,
    mac,
    broadcast,
    alias,
    hostname,
    accountBound,
    lastSeenUnixMs,
    isLan,
    lanAddr,
    lanTarget,
    Object.hashAll(tags),
    healthSummary,
    gnbIp,
    gnbDirect,
  ]);
}

typedef YqDevice = YqDeviceItem;

class YqRecentDevice {
  const YqRecentDevice({
    required this.id,
    required this.displayId,
    required this.name,
    required this.platform,
    required this.online,
    this.mac = '',
    this.broadcast = '',
  });

  final String id;
  final String displayId;
  final String name;
  final String platform;
  final bool online;
  final String mac;
  final String broadcast;

  factory YqRecentDevice.fromJson(Map<String, dynamic> json) {
    final id = _asString(json['id']);
    final displayId = _asString(json['displayId']);
    return YqRecentDevice(
      id: id,
      displayId: displayId.isNotEmpty ? displayId : formatGroupedDeviceId(id),
      name: _asString(json['name']),
      platform: _asString(json['platform']),
      online: _asBool(json['online']),
      mac: _asString(json['mac']),
      broadcast: _asString(json['broadcast']),
    );
  }

  YqRecentDevice copyWith({
    String? name,
    String? platform,
    bool? online,
    String? mac,
    String? broadcast,
  }) {
    return YqRecentDevice(
      id: id,
      displayId: displayId,
      name: name ?? this.name,
      platform: platform ?? this.platform,
      online: online ?? this.online,
      mac: mac ?? this.mac,
      broadcast: broadcast ?? this.broadcast,
    );
  }
}

class YqPromptRequest {
  const YqPromptRequest({
    this.requestId = '',
    required this.text,
    required this.trustOffered,
  });

  final String requestId;
  final String text;
  final bool trustOffered;

  factory YqPromptRequest.fromJson(Map<String, dynamic> json) {
    return YqPromptRequest(
      requestId: json['requestId'] is String ? json['requestId'] as String : '',
      text: _asString(json['text']),
      trustOffered: _asBool(json['trustOffered']),
    );
  }

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is YqPromptRequest &&
          requestId == other.requestId &&
          text == other.text &&
          trustOffered == other.trustOffered;

  @override
  int get hashCode => Object.hash(requestId, text, trustOffered);
}

class YqDisplayInfo {
  const YqDisplayInfo({
    required this.rawId,
    required this.name,
    required this.width,
    required this.height,
    this.scalePermille = 0,
    required this.primary,
    required this.active,
  });

  /// Preserves the exact wire type (`int` or `String`) returned by `yq_ffi` so
  /// `select_display` echoes the matching JSON representation back to Rust.
  final Object rawId;
  final String name;
  final int width;
  final int height;

  /// Per-monitor effective DPI. Older snapshots omit this field.
  final int scalePermille;
  final bool primary;
  final bool active;

  String get idLabel => rawId.toString();

  factory YqDisplayInfo.fromJson(Map<String, dynamic> json) {
    final raw = json['id'];
    final Object normalizedId = raw is int || raw is String
        ? raw
        : (raw is num ? raw.toInt() : 0);
    return YqDisplayInfo(
      rawId: normalizedId,
      name: _asString(json['name'], fallback: '显示器 ${normalizedId.toString()}'),
      width: _asInt(json['width']),
      height: _asInt(json['height']),
      scalePermille: _asInt(json['scalePermille']),
      primary: _asBool(json['primary']),
      active: _asBool(json['active']),
    );
  }

  YqDisplayInfo copyWith({bool? active}) {
    return YqDisplayInfo(
      rawId: rawId,
      name: name,
      width: width,
      height: height,
      scalePermille: scalePermille,
      primary: primary,
      active: active ?? this.active,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqDisplayInfo &&
        other.rawId == rawId &&
        other.name == name &&
        other.width == width &&
        other.height == height &&
        other.scalePermille == scalePermille &&
        other.primary == primary &&
        other.active == active;
  }

  @override
  int get hashCode =>
      Object.hash(rawId, name, width, height, scalePermille, primary, active);
}

class YqPinAlert {
  const YqPinAlert({
    required this.peerId,
    required this.expectedKey,
    required this.actualKey,
  });

  final String peerId;
  final String expectedKey;
  final String actualKey;

  factory YqPinAlert.fromJson(Map<String, dynamic> json) {
    return YqPinAlert(
      peerId: _asString(json['peerId']),
      expectedKey: _asString(json['expectedKey']),
      actualKey: _asString(json['actualKey']),
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqPinAlert &&
        other.peerId == peerId &&
        other.expectedKey == expectedKey &&
        other.actualKey == actualKey;
  }

  @override
  int get hashCode => Object.hash(peerId, expectedKey, actualKey);
}

class YqClipboardSyncState {
  const YqClipboardSyncState({
    this.phase = 'idle',
    this.direction = 'none',
    this.kind = 'none',
    this.batchId = 0,
    this.transferIds = const [],
    this.fileCount = 0,
    this.doneCount = 0,
    this.totalBytes = 0,
    this.transferredBytes = 0,
    this.message = '',
    this.primaryPath = '',
    this.canPullResumable = false,
    this.truncated = false,
  });

  /// `'idle' | 'confirm' | 'virtual_ready' | 'syncing' | 'ready' | 'error'`
  final String phase;

  /// `'none' | 'remote_to_local' | 'local_to_remote'`
  final String direction;

  /// `'none' | 'files' | 'image'`
  final String kind;
  final int batchId;
  final List<String> transferIds;
  final int fileCount;
  final int doneCount;
  final int totalBytes;
  final int transferredBytes;
  final String message;
  final String primaryPath;
  final bool canPullResumable;
  final bool truncated;

  bool get isVisible => phase != 'idle' || isVirtualReady;
  bool get isIdle => phase == 'idle';
  bool get isConfirm => phase == 'confirm';
  bool get isVirtualReady => phase == 'virtual_ready';
  bool get isSyncing => phase == 'syncing';
  bool get isReady => phase == 'ready';
  bool get isError => phase == 'error';
  bool get isRemoteToLocal => direction == 'remote_to_local';
  bool get isLocalToRemote => direction == 'local_to_remote';

  double get progress {
    if (phase == 'ready') return 1.0;
    if (totalBytes > 0) {
      return (transferredBytes / totalBytes).clamp(0.0, 1.0);
    }
    if (fileCount > 0) {
      return (doneCount / fileCount).clamp(0.0, 1.0);
    }
    return 0.0;
  }

  factory YqClipboardSyncState.fromJson(Map<String, dynamic> json) {
    final batchId = _asInt(json['batchId']);
    final fileCount = _asInt(json['fileCount']);
    final doneCount = _asInt(json['doneCount']);
    final totalBytes = _asInt(json['totalBytes']);
    final transferredBytes = _asInt(json['transferredBytes']);
    return YqClipboardSyncState(
      phase: _parseClipboardSyncPhase(json['phase']),
      direction: _parseClipboardSyncDirection(json['direction']),
      kind: _parseClipboardSyncKind(json['kind']),
      batchId: batchId < 0 ? 0 : batchId,
      transferIds: _asList(json['transferIds'])
          .whereType<String>()
          .where((id) => id.isNotEmpty)
          .toList(growable: false),
      fileCount: fileCount < 0 ? 0 : fileCount,
      doneCount: doneCount < 0 ? 0 : doneCount,
      totalBytes: totalBytes < 0 ? 0 : totalBytes,
      transferredBytes: transferredBytes < 0 ? 0 : transferredBytes,
      message: _asString(json['message']),
      primaryPath: _asString(json['primaryPath']),
      canPullResumable: _asBool(json['canPullResumable']),
      truncated: _asBool(json['truncated']),
    );
  }

  Map<String, dynamic> toJson() => {
    'phase': phase,
    'direction': direction,
    'kind': kind,
    'batchId': batchId,
    'transferIds': transferIds,
    'fileCount': fileCount,
    'doneCount': doneCount,
    'totalBytes': totalBytes,
    'transferredBytes': transferredBytes,
    'message': message,
    'primaryPath': primaryPath,
    'canPullResumable': canPullResumable,
    'truncated': truncated,
  };

  YqClipboardSyncState copyWith({
    String? phase,
    String? direction,
    String? kind,
    int? batchId,
    List<String>? transferIds,
    int? fileCount,
    int? doneCount,
    int? totalBytes,
    int? transferredBytes,
    String? message,
    String? primaryPath,
    bool? canPullResumable,
    bool? truncated,
  }) {
    return YqClipboardSyncState(
      phase: phase ?? this.phase,
      direction: direction ?? this.direction,
      kind: kind ?? this.kind,
      batchId: batchId ?? this.batchId,
      transferIds: transferIds ?? this.transferIds,
      fileCount: fileCount ?? this.fileCount,
      doneCount: doneCount ?? this.doneCount,
      totalBytes: totalBytes ?? this.totalBytes,
      transferredBytes: transferredBytes ?? this.transferredBytes,
      message: message ?? this.message,
      primaryPath: primaryPath ?? this.primaryPath,
      canPullResumable: canPullResumable ?? this.canPullResumable,
      truncated: truncated ?? this.truncated,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqClipboardSyncState &&
        other.phase == phase &&
        other.direction == direction &&
        other.kind == kind &&
        other.batchId == batchId &&
        _listEquals(other.transferIds, transferIds) &&
        other.fileCount == fileCount &&
        other.doneCount == doneCount &&
        other.totalBytes == totalBytes &&
        other.transferredBytes == transferredBytes &&
        other.message == message &&
        other.primaryPath == primaryPath &&
        other.canPullResumable == canPullResumable &&
        other.truncated == truncated;
  }

  @override
  int get hashCode => Object.hash(
    phase,
    direction,
    kind,
    batchId,
    Object.hashAll(transferIds),
    fileCount,
    doneCount,
    totalBytes,
    transferredBytes,
    message,
    primaryPath,
    canPullResumable,
    truncated,
  );
}

class YqSessionState {
  const YqSessionState({
    this.phase = YqSessionPhase.idle,
    this.peerLabel = '',
    this.notice = '',
    this.error = '',
    this.readOnly = false,
    this.signal = YqSignalLevel.none,
    this.sessionTime = '00:00',
    this.hudTelemetry = '',
    this.frameStats = const YqFrameStats(),
    this.displayReport = const YqDisplayReport(),
    this.hudRelay = false,
    this.hudPathKind = '',
    this.hudGnbUpgradeReady = false,
    this.hudPeerGnbIp = '',
    this.hudLocalGnbIp = '',
    this.width = 0,
    this.height = 0,
    this.frameSeq = 0,
    this.rttMs = 0,
    this.fps = 0,
    this.bitrateKbps = 0,
    this.qualityTier = YqQualityTier.hd,
    this.qualitySupported = true,
    this.privacyMode = false,
    this.privacySupported = false,
    this.powerSessionId = '',
    this.fileSupported = false,
    this.fileTransfer = const YqFileTransferState(),
    this.clipboardOn = true,
    this.clipboardSync = const YqClipboardSyncState(),
    this.audioOn = true,
    this.remoteMuted = false,
    this.relativeMouse = false,
    this.headlessTerminal = false,
    this.headlessFiles = false,
    this.touchMode = YqTouchMode.pointer,
    this.macKeySwap = false,
    this.terminalSupported = false,
    this.terminal = const YqTerminalState(),
    this.displays = const [],
    this.pinAlert,
    this.colorMode = YqColorMode.yuv420,
    this.colorSupported = false,
    this.targetFps = 0,
    this.highFpsSupported = false,
    this.gamepadEnabled = false,
    this.gamepadSupported = false,
    this.gamepadBackend = '',
    this.portForwardSupported = false,
    this.cursorShape = 'default',
    this.remoteCursorLocked = false,
    this.virtualDisplayMode = YqVirtualDisplayMode.off,
    this.virtualDisplaySupported = false,
    this.virtualDisplayFollowSupported = false,
    this.remoteVddReady = false,
  });

  final YqSessionPhase phase;
  final String peerLabel;
  final String notice;
  final String error;
  final bool readOnly;
  final YqSignalLevel signal;
  final String sessionTime;
  final String hudTelemetry;
  final YqFrameStats frameStats;
  final YqDisplayReport displayReport;
  final bool hudRelay;

  /// A missing path is legacy data. An explicit 'unknown' means no selection.
  final String hudPathKind;

  /// True when a relay session can switch to a recently verified GNB peer.
  final bool hudGnbUpgradeReady;

  /// Remote peer's OpenGNB virtual IP when known.
  final String hudPeerGnbIp;

  /// Local host's OpenGNB virtual IP when running.
  final String hudLocalGnbIp;
  final int width;
  final int height;
  final int frameSeq;
  final int rttMs;
  final int fps;
  final int bitrateKbps;
  final YqQualityTier qualityTier;
  final bool qualitySupported;
  final bool privacyMode;
  final bool privacySupported;
  final String powerSessionId;
  final bool fileSupported;
  final YqFileTransferState fileTransfer;
  final bool clipboardOn;
  final YqClipboardSyncState clipboardSync;
  final bool audioOn;
  final bool remoteMuted;
  final bool relativeMouse;
  final bool headlessTerminal;
  final bool headlessFiles;
  final YqTouchMode touchMode;
  final bool macKeySwap;
  final bool terminalSupported;
  final YqTerminalState terminal;
  final List<YqDisplayInfo> displays;
  final YqPinAlert? pinAlert;
  final YqColorMode colorMode;
  final bool colorSupported;
  final int targetFps;
  final bool highFpsSupported;
  final bool gamepadEnabled;
  final bool gamepadSupported;
  final String gamepadBackend;
  final bool portForwardSupported;
  final String cursorShape;
  final bool remoteCursorLocked;
  final YqVirtualDisplayMode virtualDisplayMode;
  final bool virtualDisplaySupported;
  final bool virtualDisplayFollowSupported;
  final bool remoteVddReady;

  bool get isActive => phase != YqSessionPhase.idle;
  bool get isConnectedOrReconnecting =>
      phase == YqSessionPhase.connected || phase == YqSessionPhase.reconnecting;
  bool get isHeadless => headlessTerminal || headlessFiles;
  String? get powerNotice =>
      phase == YqSessionPhase.connected &&
          (notice.contains('电源') ||
              notice.contains('重启') ||
              notice.contains('关机'))
      ? notice
      : null;

  YqDisplayInfo? get activeDisplay {
    for (final display in displays) {
      if (display.active) return display;
    }
    return null;
  }

  /// An old snapshot can affirm relay use. A missing or false flag cannot
  /// prove which direct path, if any, is selected.
  YqSessionRoute get activeRoute => switch (hudPathKind) {
    'lan' => YqSessionRoute.lan,
    'gnb' => YqSessionRoute.gnb,
    'p2p' => YqSessionRoute.p2p,
    'self_relay' => YqSessionRoute.selfRelay,
    'public_relay' => YqSessionRoute.publicRelay,
    '' when hudRelay => YqSessionRoute.legacyRelay,
    _ => YqSessionRoute.unknown,
  };

  String get resolvedLinkLabel => activeRoute.label;

  bool get canUpgradeToGnb =>
      phase == YqSessionPhase.connected &&
      activeRoute.isRelay &&
      hudGnbUpgradeReady;

  factory YqSessionState.fromJson(Map<String, dynamic> json) {
    return YqSessionState(
      phase: _parseSessionPhase(json['phase']),
      peerLabel: YqShareParseResult.safePeerLabel(_asString(json['peerLabel'])),
      notice: _asString(json['notice']),
      error: _asString(json['error']),
      readOnly: _asBool(json['readOnly']),
      signal: _parseSignalLevel(json['signal']),
      sessionTime: _asString(json['sessionTime'], fallback: '00:00'),
      hudTelemetry: _asString(json['hudTelemetry']),
      frameStats: YqFrameStats.fromJson(json['frameStats']),
      displayReport: YqDisplayReport.fromJson(json['displayReport']),
      hudRelay: _asBool(json['hudRelay']),
      hudPathKind: _asString(json['hudPathKind']),
      hudGnbUpgradeReady: _asBool(json['hudGnbUpgradeReady']),
      hudPeerGnbIp: _asString(json['hudPeerGnbIp']).trim(),
      hudLocalGnbIp: _asString(json['hudLocalGnbIp']).trim(),
      width: _asInt(json['width']),
      height: _asInt(json['height']),
      frameSeq: _asInt(json['frameSeq']),
      rttMs: _asInt(json['rttMs']),
      fps: _asInt(json['fps']),
      bitrateKbps: _asInt(json['bitrateKbps']),
      qualityTier: YqQualityTier.fromWire(json['qualityTier']),
      qualitySupported: _asBool(json['qualitySupported'], fallback: true),
      privacyMode: _asBool(json['privacyMode']),
      privacySupported: _asBool(json['privacySupported']),
      powerSessionId: _asString(json['powerSessionId']),
      fileSupported: _asBool(json['fileSupported']),
      fileTransfer: json['fileTransfer'] is Map
          ? YqFileTransferState.fromJson(_asMap(json['fileTransfer']))
          : const YqFileTransferState(),
      clipboardOn: _asBool(json['clipboardOn'], fallback: true),
      clipboardSync: json['clipboardSync'] is Map
          ? YqClipboardSyncState.fromJson(_asMap(json['clipboardSync']))
          : const YqClipboardSyncState(),
      audioOn: _asBool(json['audioOn'], fallback: true),
      remoteMuted: _asBool(json['remoteMuted']),
      relativeMouse: _asBool(json['relativeMouse']),
      headlessTerminal: _asBool(json['headlessTerminal']),
      headlessFiles: _asBool(json['headlessFiles']),
      touchMode: YqTouchMode.fromWire(json['touchMode']),
      macKeySwap: _asBool(json['macKeySwap']),
      terminalSupported: _asBool(json['terminalSupported']),
      terminal: json['terminal'] is Map
          ? YqTerminalState.fromJson(_asMap(json['terminal']))
          : const YqTerminalState(),
      displays: _asList(json['displays'])
          .map((e) => YqDisplayInfo.fromJson(_asMap(e)))
          .toList(growable: false),
      pinAlert: json['pinAlert'] is Map<String, dynamic>
          ? YqPinAlert.fromJson(json['pinAlert'] as Map<String, dynamic>)
          : null,
      colorMode: YqColorMode.fromWire(json['colorMode']),
      colorSupported: _asBool(json['colorSupported']),
      targetFps: _asInt(json['targetFps']),
      highFpsSupported: _asBool(json['highFpsSupported']),
      gamepadEnabled: _asBool(json['gamepadEnabled']),
      gamepadSupported: _asBool(json['gamepadSupported']),
      gamepadBackend: _asString(json['gamepadBackend']),
      portForwardSupported: _asBool(json['portForwardSupported']),
      cursorShape: _parseCursorShape(json['cursorShape']),
      remoteCursorLocked: _asBool(json['remoteCursorLocked']),
      virtualDisplayMode: YqVirtualDisplayMode.fromWire(
        json['virtualDisplayMode'],
      ),
      virtualDisplaySupported: _asBool(json['virtualDisplaySupported']),
      virtualDisplayFollowSupported: _asBool(
        json['virtualDisplayFollowSupported'],
      ),
      remoteVddReady: _asBool(json['remoteVddReady']),
    );
  }

  /// A telemetry packet never replaces session permissions or workspace data.
  /// Strict field types make an incompatible native packet trigger a resync.
  YqSessionState withHud(Map<String, dynamic> hud) => copyWith(
    signal: _parseSignalLevel(hud['signal'] as String),
    sessionTime: hud['sessionTime'] as String,
    hudTelemetry: hud['hudTelemetry'] as String,
    frameStats: YqFrameStats.fromJson(hud['frameStats']),
    hudRelay: hud['hudRelay'] as bool,
    hudPathKind: hud['hudPathKind'] as String,
    hudGnbUpgradeReady: hud['hudGnbUpgradeReady'] as bool,
    hudPeerGnbIp: hud['hudPeerGnbIp'] as String,
    hudLocalGnbIp: hud['hudLocalGnbIp'] as String,
    width: hud['width'] as int,
    height: hud['height'] as int,
    frameSeq: hud['frameSeq'] as int,
    rttMs: hud['rttMs'] as int,
    fps: hud['fps'] as int,
    bitrateKbps: hud['bitrateKbps'] as int,
    notice: hud['notice'] as String,
  );

  YqSessionState copyWith({
    YqSessionPhase? phase,
    String? peerLabel,
    String? notice,
    String? error,
    bool? readOnly,
    YqSignalLevel? signal,
    String? sessionTime,
    String? hudTelemetry,
    YqFrameStats? frameStats,
    YqDisplayReport? displayReport,
    bool? hudRelay,
    String? hudPathKind,
    bool? hudGnbUpgradeReady,
    String? hudPeerGnbIp,
    String? hudLocalGnbIp,
    int? width,
    int? height,
    int? frameSeq,
    int? rttMs,
    int? fps,
    int? bitrateKbps,
    YqQualityTier? qualityTier,
    bool? qualitySupported,
    bool? privacyMode,
    bool? privacySupported,
    String? powerSessionId,
    bool? fileSupported,
    YqFileTransferState? fileTransfer,
    bool? clipboardOn,
    YqClipboardSyncState? clipboardSync,
    bool? audioOn,
    bool? remoteMuted,
    bool? relativeMouse,
    bool? headlessTerminal,
    bool? headlessFiles,
    YqTouchMode? touchMode,
    bool? macKeySwap,
    bool? terminalSupported,
    YqTerminalState? terminal,
    List<YqDisplayInfo>? displays,
    YqPinAlert? pinAlert,
    bool clearPinAlert = false,
    YqColorMode? colorMode,
    bool? colorSupported,
    int? targetFps,
    bool? highFpsSupported,
    bool? gamepadEnabled,
    bool? gamepadSupported,
    String? gamepadBackend,
    bool? portForwardSupported,
    String? cursorShape,
    bool? remoteCursorLocked,
    YqVirtualDisplayMode? virtualDisplayMode,
    bool? virtualDisplaySupported,
    bool? virtualDisplayFollowSupported,
    bool? remoteVddReady,
  }) {
    return YqSessionState(
      phase: phase ?? this.phase,
      peerLabel: peerLabel ?? this.peerLabel,
      notice: notice ?? this.notice,
      error: error ?? this.error,
      readOnly: readOnly ?? this.readOnly,
      signal: signal ?? this.signal,
      sessionTime: sessionTime ?? this.sessionTime,
      hudTelemetry: hudTelemetry ?? this.hudTelemetry,
      frameStats: frameStats ?? this.frameStats,
      displayReport: displayReport ?? this.displayReport,
      hudRelay: hudRelay ?? this.hudRelay,
      hudPathKind: hudPathKind ?? this.hudPathKind,
      hudGnbUpgradeReady: hudGnbUpgradeReady ?? this.hudGnbUpgradeReady,
      hudPeerGnbIp: hudPeerGnbIp ?? this.hudPeerGnbIp,
      hudLocalGnbIp: hudLocalGnbIp ?? this.hudLocalGnbIp,
      width: width ?? this.width,
      height: height ?? this.height,
      frameSeq: frameSeq ?? this.frameSeq,
      rttMs: rttMs ?? this.rttMs,
      fps: fps ?? this.fps,
      bitrateKbps: bitrateKbps ?? this.bitrateKbps,
      qualityTier: qualityTier ?? this.qualityTier,
      qualitySupported: qualitySupported ?? this.qualitySupported,
      privacyMode: privacyMode ?? this.privacyMode,
      privacySupported: privacySupported ?? this.privacySupported,
      powerSessionId: powerSessionId ?? this.powerSessionId,
      fileSupported: fileSupported ?? this.fileSupported,
      fileTransfer: fileTransfer ?? this.fileTransfer,
      clipboardOn: clipboardOn ?? this.clipboardOn,
      clipboardSync: clipboardSync ?? this.clipboardSync,
      audioOn: audioOn ?? this.audioOn,
      remoteMuted: remoteMuted ?? this.remoteMuted,
      relativeMouse: relativeMouse ?? this.relativeMouse,
      headlessTerminal: headlessTerminal ?? this.headlessTerminal,
      headlessFiles: headlessFiles ?? this.headlessFiles,
      touchMode: touchMode ?? this.touchMode,
      macKeySwap: macKeySwap ?? this.macKeySwap,
      terminalSupported: terminalSupported ?? this.terminalSupported,
      terminal: terminal ?? this.terminal,
      displays: displays ?? this.displays,
      pinAlert: clearPinAlert ? null : (pinAlert ?? this.pinAlert),
      colorMode: colorMode ?? this.colorMode,
      colorSupported: colorSupported ?? this.colorSupported,
      targetFps: targetFps ?? this.targetFps,
      highFpsSupported: highFpsSupported ?? this.highFpsSupported,
      gamepadEnabled: gamepadEnabled ?? this.gamepadEnabled,
      gamepadSupported: gamepadSupported ?? this.gamepadSupported,
      gamepadBackend: gamepadBackend ?? this.gamepadBackend,
      portForwardSupported: portForwardSupported ?? this.portForwardSupported,
      cursorShape: cursorShape ?? this.cursorShape,
      remoteCursorLocked: remoteCursorLocked ?? this.remoteCursorLocked,
      virtualDisplayMode: virtualDisplayMode ?? this.virtualDisplayMode,
      virtualDisplaySupported:
          virtualDisplaySupported ?? this.virtualDisplaySupported,
      virtualDisplayFollowSupported:
          virtualDisplayFollowSupported ?? this.virtualDisplayFollowSupported,
      remoteVddReady: remoteVddReady ?? this.remoteVddReady,
    );
  }

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    return other is YqSessionState &&
        other.phase == phase &&
        other.peerLabel == peerLabel &&
        other.notice == notice &&
        other.error == error &&
        other.readOnly == readOnly &&
        other.signal == signal &&
        other.sessionTime == sessionTime &&
        other.hudTelemetry == hudTelemetry &&
        other.frameStats == frameStats &&
        other.displayReport == displayReport &&
        other.hudRelay == hudRelay &&
        other.hudPathKind == hudPathKind &&
        other.hudGnbUpgradeReady == hudGnbUpgradeReady &&
        other.hudPeerGnbIp == hudPeerGnbIp &&
        other.hudLocalGnbIp == hudLocalGnbIp &&
        other.width == width &&
        other.height == height &&
        other.frameSeq == frameSeq &&
        other.rttMs == rttMs &&
        other.fps == fps &&
        other.bitrateKbps == bitrateKbps &&
        other.qualityTier == qualityTier &&
        other.qualitySupported == qualitySupported &&
        other.privacyMode == privacyMode &&
        other.privacySupported == privacySupported &&
        other.powerSessionId == powerSessionId &&
        other.fileSupported == fileSupported &&
        other.fileTransfer == fileTransfer &&
        other.clipboardOn == clipboardOn &&
        other.clipboardSync == clipboardSync &&
        other.audioOn == audioOn &&
        other.remoteMuted == remoteMuted &&
        other.relativeMouse == relativeMouse &&
        other.headlessTerminal == headlessTerminal &&
        other.headlessFiles == headlessFiles &&
        other.touchMode == touchMode &&
        other.macKeySwap == macKeySwap &&
        other.terminalSupported == terminalSupported &&
        other.terminal == terminal &&
        _listEquals(other.displays, displays) &&
        other.pinAlert == pinAlert &&
        other.colorMode == colorMode &&
        other.colorSupported == colorSupported &&
        other.targetFps == targetFps &&
        other.highFpsSupported == highFpsSupported &&
        other.gamepadEnabled == gamepadEnabled &&
        other.gamepadSupported == gamepadSupported &&
        other.gamepadBackend == gamepadBackend &&
        other.portForwardSupported == portForwardSupported &&
        other.cursorShape == cursorShape &&
        other.remoteCursorLocked == remoteCursorLocked &&
        other.virtualDisplayMode == virtualDisplayMode &&
        other.virtualDisplaySupported == virtualDisplaySupported &&
        other.virtualDisplayFollowSupported == virtualDisplayFollowSupported &&
        other.remoteVddReady == remoteVddReady;
  }

  @override
  int get hashCode => Object.hashAll([
    phase,
    peerLabel,
    notice,
    error,
    readOnly,
    signal,
    sessionTime,
    hudTelemetry,
    frameStats,
    displayReport,
    hudRelay,
    hudPathKind,
    hudGnbUpgradeReady,
    hudPeerGnbIp,
    hudLocalGnbIp,
    width,
    height,
    frameSeq,
    rttMs,
    fps,
    bitrateKbps,
    qualityTier,
    qualitySupported,
    privacyMode,
    privacySupported,
    powerSessionId,
    fileSupported,
    fileTransfer,
    clipboardOn,
    clipboardSync,
    audioOn,
    remoteMuted,
    relativeMouse,
    headlessTerminal,
    headlessFiles,
    touchMode,
    macKeySwap,
    terminalSupported,
    terminal,
    Object.hashAll(displays),
    pinAlert,
    colorMode,
    colorSupported,
    targetFps,
    highFpsSupported,
    gamepadEnabled,
    gamepadSupported,
    gamepadBackend,
    portForwardSupported,
    cursorShape,
    remoteCursorLocked,
    virtualDisplayMode,
    virtualDisplaySupported,
    virtualDisplayFollowSupported,
    remoteVddReady,
  ]);
}

/// The authenticated incoming connection, independent of our outgoing desktop.
class YqControlledSession {
  const YqControlledSession({
    required this.startedAtMs,
    this.peerLabel = '',
    this.readOnly = true,
    this.sameAccount = false,
  });

  final int startedAtMs;
  final String peerLabel;
  final bool readOnly;
  final bool sameAccount;

  factory YqControlledSession.fromJson(Map<String, dynamic> json) =>
      YqControlledSession(
        startedAtMs: _asInt(json['startedAtMs']),
        peerLabel: YqShareParseResult.safePeerLabel(
          _asString(json['peerLabel']),
        ),
        readOnly: json['readOnly'] != false,
        sameAccount: json['sameAccount'] == true,
      );
}

class YqState {
  const YqState({
    this.deviceName = 'YQdesk 设备',
    this.deviceId = '',
    this.deviceCode = '',
    this.deviceHealth = '',
    this.allowRemote = true,
    this.needsAccessSetup = false,
    this.beingControlled = false,
    this.controlledSession,
    this.controlledTransfers = const [],
    this.ticket = '',
    this.authSummary = '验证码或弹窗确认',
    this.footerStatus = '等待连接服务',
    this.footerOnline = false,
    this.assistHint = '',
    this.serverUrl = '',
    this.registrationCode = '',
    this.lanDiscovery = true,
    this.directPhysicalNic = false,
    this.networkRouteMode = 'auto',
    this.localLanIp = '',
    this.lanScanning = false,
    this.lanDevices = const [],
    this.discoveryStatus = '',
    this.networkStatus = '',
    this.networkStatusKind = YqNetworkStatusKind.none,
    this.machineAlias = '',
    this.aliasStatus = '',
    this.overlayShow = true,
    this.themeMode = '',
    this.defaultColorMode = 'yuv420',
    this.defaultTargetFps = 60,
    this.defaultGamepadAutoEnable = false,
    this.prioritizeMotion = false,
    this.adaptiveText = false,
    this.account = const YqAccountState(),
    this.security = const YqSecurityState(),
    this.service = const YqServiceState(),
    this.vdd = const YqVddState(),
    this.share = const YqShareLinkState(),
    this.doctor = const YqNetworkDoctorState(),
    this.connectionTrace,
    this.aiSkill = const YqAiSkillState(),
    this.gnb = const YqGnbState(),
    this.devices = const [],
    this.recentDevices = const [],
    this.wolTargets = const [],
    this.prompt,
    this.session = const YqSessionState(),
    this.portForwards = const [],
    this.keymapPresets = const [],
    this.activeKeymapId = '',
    this.shortcutMacros = const [],
  });

  final String deviceName;
  final String deviceId;
  final String deviceCode;
  final String deviceHealth;
  final bool allowRemote;
  final bool needsAccessSetup;
  final bool beingControlled;
  final YqControlledSession? controlledSession;
  final List<YqTransferItem> controlledTransfers;
  final String ticket;
  final String authSummary;
  final String footerStatus;
  final bool footerOnline;
  final String assistHint;
  final String serverUrl;
  final String registrationCode;
  final bool lanDiscovery;
  final bool directPhysicalNic;

  /// Dual-mode routing strategy: `'auto' | 'standard' | 'gnb_first'`.
  final String networkRouteMode;
  final String localLanIp;

  bool get usesGnbRoute =>
      networkRouteMode == 'gnb_first' ||
      (networkRouteMode == 'auto' && (gnb.enabled || gnb.running));
  final bool lanScanning;
  final List<YqLanDeviceItem> lanDevices;
  final String discoveryStatus;
  final String networkStatus;
  final YqNetworkStatusKind networkStatusKind;
  final String machineAlias;
  final String aliasStatus;
  final bool overlayShow;
  final String themeMode;
  final String defaultColorMode;
  final int defaultTargetFps;
  final bool defaultGamepadAutoEnable;
  final bool prioritizeMotion;
  final bool adaptiveText;
  final YqAccountState account;
  final YqSecurityState security;
  final YqServiceState service;
  final YqVddState vdd;
  final YqShareLinkState share;
  final YqNetworkDoctorState doctor;
  final YqConnectionTrace? connectionTrace;
  final YqAiSkillState aiSkill;
  final YqGnbState gnb;
  final List<YqDeviceItem> devices;
  final List<YqRecentDevice> recentDevices;
  final List<YqWolTarget> wolTargets;
  final YqPromptRequest? prompt;
  final YqSessionState session;
  final List<YqPortForwardRule> portForwards;
  final List<YqKeymapPreset> keymapPresets;
  final String activeKeymapId;
  final List<YqShortcutMacro> shortcutMacros;

  String get formattedDeviceId => formatGroupedDeviceId(deviceId);

  bool get requiresAccountPassword =>
      account.requirePassword || security.accountRequirePassword;

  bool isLocalTarget(String target) {
    final key = connectionTargetKey(target);
    if (key.isEmpty) return false;
    return key == 'local' ||
        key == connectionTargetKey(deviceId) ||
        devices.any(
          (d) =>
              d.isSelf &&
              (connectionTargetKey(d.id) == key ||
                  connectionTargetKey(d.lanTarget) == key),
        );
  }

  factory YqState.fromJsonString(String raw) {
    final decoded = jsonDecode(raw);
    if (decoded is! Map<String, dynamic>) {
      return const YqState();
    }
    return YqState.fromJson(decoded);
  }

  factory YqState.fromJson(Map<String, dynamic> json) {
    final statusText = _asString(json['networkStatus']);
    final parsedKind = _parseNetworkKind(json['networkStatusKind'], statusText);
    final incoming = _asBool(json['beingControlled']);
    final controller = incoming && json['controlledSession'] is Map
        ? YqControlledSession.fromJson(_asMap(json['controlledSession']))
        : null;
    return YqState(
      deviceName: _asString(json['deviceName'], fallback: 'YQdesk 设备'),
      deviceId: _asString(json['deviceId']),
      deviceCode: _asString(json['deviceCode']),
      deviceHealth: _asString(json['deviceHealth']),
      allowRemote: _asBool(json['allowRemote'], fallback: true),
      needsAccessSetup: _asBool(json['needsAccessSetup']),
      beingControlled: incoming,
      controlledSession: controller,
      controlledTransfers: controller?.readOnly == false
          ? _asList(json['controlledTransfers'])
                .map((e) => YqTransferItem.fromJson(_asMap(e)))
                .where((item) => item.id.isNotEmpty)
                .toList(growable: false)
          : const [],
      ticket: _asString(json['ticket']),
      authSummary: _asString(json['authSummary']),
      footerStatus: _asString(json['footerStatus']),
      footerOnline: _asBool(json['footerOnline']),
      assistHint: _asString(json['assistHint']),
      serverUrl: _asString(json['serverUrl']),
      registrationCode: _asString(json['registrationCode']),
      lanDiscovery: _asBool(json['lanDiscovery'], fallback: true),
      directPhysicalNic: _asBool(json['directPhysicalNic']),
      networkRouteMode: _asString(json['networkRouteMode'], fallback: 'auto'),
      localLanIp: _asString(json['localLanIp']),
      lanScanning: _asBool(json['lanScanning']),
      lanDevices: _asList(json['lanDevices'])
          .map((e) => YqLanDeviceItem.fromJson(_asMap(e)))
          .toList(growable: false),
      discoveryStatus: _asString(json['discoveryStatus']),
      networkStatus: statusText,
      networkStatusKind: parsedKind,
      machineAlias: _asString(json['machineAlias']),
      aliasStatus: _asString(json['aliasStatus']),
      overlayShow: _asBool(json['overlayShow'], fallback: true),
      themeMode: _asString(json['themeMode']).trim().toLowerCase(),
      defaultColorMode: _asString(json['defaultColorMode'], fallback: 'yuv420'),
      defaultTargetFps: _asInt(json['defaultTargetFps'], fallback: 60),
      defaultGamepadAutoEnable: _asBool(json['defaultGamepadAutoEnable']),
      prioritizeMotion: _asBool(json['prioritizeMotion']),
      adaptiveText: _asBool(json['adaptiveText']),
      account: YqAccountState.fromJson(_asMap(json['account'])),
      security: YqSecurityState.fromJson(_asMap(json['security'])),
      service: YqServiceState.fromJson(_asMap(json['service'])),
      vdd: YqVddState.fromJson(_asMap(json['vdd'])),
      share: YqShareLinkState.fromJson(_asMap(json['share'])),
      doctor: YqNetworkDoctorState.fromJson(_asMap(json['doctor'])),
      connectionTrace: YqConnectionTrace.tryParse(json['connectionTrace']),
      aiSkill: YqAiSkillState.fromJson(_asMap(json['aiSkill'])),
      gnb: YqGnbState.fromJson(_asMap(json['gnb'])),
      // Collapse exact repeats only. Conflicting targets must reach DeviceDirectory.
      devices: _asList(json['devices'])
          .map((e) => YqDeviceItem.fromJson(_asMap(e)))
          .toSet()
          .toList(growable: false),
      recentDevices: _asList(json['recentDevices'])
          .map((e) => YqRecentDevice.fromJson(_asMap(e)))
          .toList(growable: false),
      wolTargets: _asList(json['wolTargets'])
          .map((e) => YqWolTarget.fromJson(_asMap(e)))
          .toList(growable: false),
      prompt: json['prompt'] is Map<String, dynamic>
          ? YqPromptRequest.fromJson(json['prompt'] as Map<String, dynamic>)
          : null,
      session: YqSessionState.fromJson(_asMap(json['session'])),
      portForwards: _asList(json['portForwards'])
          .map((e) => YqPortForwardRule.fromJson(_asMap(e)))
          .toList(growable: false),
      keymapPresets: _asList(json['keymapPresets'])
          .map((e) => YqKeymapPreset.fromJson(_asMap(e)))
          .toList(growable: false),
      activeKeymapId: _asString(json['activeKeymapId']),
      shortcutMacros: _asList(json['shortcutMacros'])
          .map((e) => YqShortcutMacro.fromJson(_asMap(e)))
          .toList(growable: false),
    );
  }

  YqState copyWith({
    String? deviceName,
    String? deviceId,
    String? deviceCode,
    String? deviceHealth,
    bool? allowRemote,
    bool? needsAccessSetup,
    bool? beingControlled,
    YqControlledSession? controlledSession,
    List<YqTransferItem>? controlledTransfers,
    String? ticket,
    String? authSummary,
    String? footerStatus,
    bool? footerOnline,
    String? assistHint,
    String? serverUrl,
    String? registrationCode,
    bool? lanDiscovery,
    bool? directPhysicalNic,
    String? networkRouteMode,
    String? localLanIp,
    bool? lanScanning,
    List<YqLanDeviceItem>? lanDevices,
    String? discoveryStatus,
    String? networkStatus,
    YqNetworkStatusKind? networkStatusKind,
    String? machineAlias,
    String? aliasStatus,
    bool? overlayShow,
    String? themeMode,
    String? defaultColorMode,
    int? defaultTargetFps,
    bool? defaultGamepadAutoEnable,
    bool? prioritizeMotion,
    bool? adaptiveText,
    YqAccountState? account,
    YqSecurityState? security,
    YqServiceState? service,
    YqVddState? vdd,
    YqShareLinkState? share,
    YqNetworkDoctorState? doctor,
    YqConnectionTrace? connectionTrace,
    bool clearConnectionTrace = false,
    YqAiSkillState? aiSkill,
    YqGnbState? gnb,
    List<YqDeviceItem>? devices,
    List<YqRecentDevice>? recentDevices,
    List<YqWolTarget>? wolTargets,
    YqPromptRequest? prompt,
    bool clearPrompt = false,
    YqSessionState? session,
    List<YqPortForwardRule>? portForwards,
    List<YqKeymapPreset>? keymapPresets,
    String? activeKeymapId,
    List<YqShortcutMacro>? shortcutMacros,
  }) {
    final controller = (beingControlled ?? this.beingControlled)
        ? controlledSession ?? this.controlledSession
        : null;
    return YqState(
      deviceName: deviceName ?? this.deviceName,
      deviceId: deviceId ?? this.deviceId,
      deviceCode: deviceCode ?? this.deviceCode,
      deviceHealth: deviceHealth ?? this.deviceHealth,
      allowRemote: allowRemote ?? this.allowRemote,
      needsAccessSetup: needsAccessSetup ?? this.needsAccessSetup,
      beingControlled: beingControlled ?? this.beingControlled,
      controlledSession: controller,
      controlledTransfers: controller == null || controller.readOnly
          ? const []
          : controlledTransfers ??
                (controller.startedAtMs == this.controlledSession?.startedAtMs
                    ? this.controlledTransfers
                    : const []),
      ticket: ticket ?? this.ticket,
      authSummary: authSummary ?? this.authSummary,
      footerStatus: footerStatus ?? this.footerStatus,
      footerOnline: footerOnline ?? this.footerOnline,
      assistHint: assistHint ?? this.assistHint,
      serverUrl: serverUrl ?? this.serverUrl,
      registrationCode: registrationCode ?? this.registrationCode,
      lanDiscovery: lanDiscovery ?? this.lanDiscovery,
      directPhysicalNic: directPhysicalNic ?? this.directPhysicalNic,
      networkRouteMode: networkRouteMode ?? this.networkRouteMode,
      localLanIp: localLanIp ?? this.localLanIp,
      lanScanning: lanScanning ?? this.lanScanning,
      lanDevices: lanDevices ?? this.lanDevices,
      discoveryStatus: discoveryStatus ?? this.discoveryStatus,
      networkStatus: networkStatus ?? this.networkStatus,
      networkStatusKind: networkStatusKind ?? this.networkStatusKind,
      machineAlias: machineAlias ?? this.machineAlias,
      aliasStatus: aliasStatus ?? this.aliasStatus,
      overlayShow: overlayShow ?? this.overlayShow,
      themeMode: themeMode ?? this.themeMode,
      defaultColorMode: defaultColorMode ?? this.defaultColorMode,
      defaultTargetFps: defaultTargetFps ?? this.defaultTargetFps,
      defaultGamepadAutoEnable:
          defaultGamepadAutoEnable ?? this.defaultGamepadAutoEnable,
      prioritizeMotion: prioritizeMotion ?? this.prioritizeMotion,
      adaptiveText: adaptiveText ?? this.adaptiveText,
      account: account ?? this.account,
      security: security ?? this.security,
      service: service ?? this.service,
      vdd: vdd ?? this.vdd,
      share: share ?? this.share,
      doctor: doctor ?? this.doctor,
      connectionTrace: clearConnectionTrace
          ? null
          : connectionTrace ?? this.connectionTrace,
      aiSkill: aiSkill ?? this.aiSkill,
      gnb: gnb ?? this.gnb,
      devices: devices ?? this.devices,
      recentDevices: recentDevices ?? this.recentDevices,
      wolTargets: wolTargets ?? this.wolTargets,
      prompt: clearPrompt ? null : (prompt ?? this.prompt),
      session: session ?? this.session,
      portForwards: portForwards ?? this.portForwards,
      keymapPresets: keymapPresets ?? this.keymapPresets,
      activeKeymapId: activeKeymapId ?? this.activeKeymapId,
      shortcutMacros: shortcutMacros ?? this.shortcutMacros,
    );
  }
}

class YqCommandResult {
  const YqCommandResult({
    required this.ok,
    this.message = '',
    this.raw = const {},
  });

  final bool ok;
  final String message;
  final Map<String, dynamic> raw;

  factory YqCommandResult.fromJsonString(String rawStr) {
    try {
      final decoded = jsonDecode(rawStr);
      if (decoded is Map<String, dynamic>) {
        return YqCommandResult(
          ok: _asBool(decoded['ok'], fallback: false),
          message: _asString(decoded['message']),
          raw: decoded,
        );
      }
    } catch (_) {
      // Fallback below.
    }
    return const YqCommandResult(ok: false, message: '无法解析原生内核响应');
  }
}

typedef YqActionResult = YqCommandResult;

class YqShareParseResult {
  // Hide potential secrets even when a pasted invitation is incomplete.
  static final _credential = RegExp(
    r'YQ1\.|yq1://|验证码|密码|访问码|(?:pass(?:word)?|pin|code)(?:\s+|[:：=])',
    caseSensitive: false,
  );

  static bool containsCredentials(String text) => _credential.hasMatch(text);

  static String safePeerLabel(String label) =>
      containsCredentials(label) ? '远程桌面' : label;

  const YqShareParseResult({
    required this.ok,
    this.id,
    this.code,
    this.isTicket = false,
  });

  final bool ok;
  final String? id;
  final String? code;
  final bool isTicket;
}

/// Strip display separators from a numeric ID only. Tickets, network host
/// names and LAN keys have meaningful punctuation and case.
String connectionTargetKey(String raw) {
  final text = raw.trim();
  if (!RegExp(r'^\d[\d\s-]*\d$').hasMatch(text)) return text;
  return text.replaceAll(RegExp(r'[\s-]+'), '');
}

/// Formats a purely numeric device ID into readable 3-digit groups
/// (e.g. `123 456 789`). Non-digit strings (tickets, host keys) are returned
/// trimmed and unchanged; empty or unregistered IDs render as `'未注册'`.
String formatGroupedDeviceId(String raw) {
  final compact = raw.replaceAll(RegExp(r'[\s\u2009\u00A0]+'), '');
  if (compact.isEmpty || compact == '未注册') {
    return '未注册';
  }
  if (!RegExp(r'^\d+$').hasMatch(compact)) {
    return raw.trim();
  }
  final buffer = StringBuffer();
  for (var i = 0; i < compact.length; i++) {
    if (i > 0 && i % 3 == 0) {
      buffer.write(' ');
    }
    buffer.write(compact[i]);
  }
  return buffer.toString();
}

String _asString(Object? value, {String fallback = ''}) {
  if (value == null) return fallback;
  if (value is String) return value;
  return value.toString();
}

bool _asBool(Object? value, {bool fallback = false}) {
  if (value is bool) return value;
  if (value is num) return value != 0;
  if (value is String) {
    final lower = value.toLowerCase();
    if (lower == 'true' || lower == '1') return true;
    if (lower == 'false' || lower == '0') return false;
  }
  return fallback;
}

int _asInt(Object? value, {int fallback = 0}) {
  if (value is int) return value;
  if (value is num) return value.toInt();
  if (value is String) return int.tryParse(value) ?? fallback;
  return fallback;
}

double _asDouble(Object? value, {double fallback = 0.0}) {
  if (value is double) return value;
  if (value is num) return value.toDouble();
  if (value is String) return double.tryParse(value) ?? fallback;
  return fallback;
}

YqTransferDirection _parseTransferDirection(Object? raw) {
  switch (_asString(raw).toLowerCase().trim()) {
    case 'recv':
    case 'receive':
    case 'download':
      return YqTransferDirection.recv;
    case 'send':
    case 'upload':
    default:
      return YqTransferDirection.send;
  }
}

YqTransferState _parseTransferState(Object? raw) {
  switch (_asString(raw).toLowerCase().trim()) {
    case 'transferring':
    case 'running':
    case 'active':
      return YqTransferState.transferring;
    case 'paused':
      return YqTransferState.paused;
    case 'done':
    case 'completed':
    case 'finished':
      return YqTransferState.done;
    case 'failed':
    case 'error':
    case 'cancelled':
    case 'canceled':
      return YqTransferState.failed;
    case 'waiting':
    case 'queued':
    default:
      return YqTransferState.waiting;
  }
}

Map<String, dynamic> _asMap(Object? value) {
  if (value is Map<String, dynamic>) return value;
  if (value is Map) {
    return value.map((k, v) => MapEntry(k.toString(), v));
  }
  return const {};
}

List<dynamic> _asList(Object? value) {
  if (value is List) return value;
  return const [];
}

String _parseStatusKindString(Object? raw, String text) {
  final s = _asString(raw).toLowerCase().trim();
  if (s == 'none') return 'none';
  switch (_parseNetworkKind(raw, text)) {
    case YqNetworkStatusKind.ok:
      return 'ok';
    case YqNetworkStatusKind.error:
      return 'error';
    case YqNetworkStatusKind.info:
      return 'info';
    case YqNetworkStatusKind.none:
      return 'none';
  }
}

YqNetworkStatusKind _parseNetworkKind(Object? raw, String text) {
  final s = _asString(raw).toLowerCase().trim();
  switch (s) {
    case 'ok':
    case 'success':
    case 'connected':
      return YqNetworkStatusKind.ok;
    case 'error':
    case 'err':
    case 'fail':
    case 'failed':
      return YqNetworkStatusKind.error;
    case 'info':
    case 'pending':
    case 'connecting':
    case 'working':
      return YqNetworkStatusKind.info;
    case 'none':
    case '':
      return text.isNotEmpty
          ? YqNetworkStatusKind.info
          : YqNetworkStatusKind.none;
    default:
      return text.isNotEmpty
          ? YqNetworkStatusKind.info
          : YqNetworkStatusKind.none;
  }
}

YqTerminalPhase _parseTerminalPhase(Object? raw) {
  switch (_asString(raw).toLowerCase().trim()) {
    case 'opening':
      return YqTerminalPhase.opening;
    case 'open':
      return YqTerminalPhase.open;
    case 'exited':
      return YqTerminalPhase.exited;
    case 'error':
      return YqTerminalPhase.error;
    case 'closed':
    default:
      return YqTerminalPhase.closed;
  }
}

YqServicePhase _parseServicePhase(Object? raw, {bool supported = false}) {
  switch (_asString(raw).toLowerCase().trim()) {
    case 'not_installed':
      return YqServicePhase.notInstalled;
    case 'stopped':
      return YqServicePhase.stopped;
    case 'starting':
      return YqServicePhase.starting;
    case 'running':
      return YqServicePhase.running;
    case 'stopping':
      return YqServicePhase.stopping;
    case 'unsupported':
      return YqServicePhase.unsupported;
    default:
      return supported
          ? YqServicePhase.notInstalled
          : YqServicePhase.unsupported;
  }
}

YqSessionPhase _parseSessionPhase(Object? raw) {
  switch (_asString(raw).toLowerCase().trim()) {
    case 'connecting':
      return YqSessionPhase.connecting;
    case 'connected':
      return YqSessionPhase.connected;
    case 'reconnecting':
      return YqSessionPhase.reconnecting;
    case 'error':
      return YqSessionPhase.error;
    case 'idle':
    default:
      return YqSessionPhase.idle;
  }
}

YqSignalLevel _parseSignalLevel(Object? raw) {
  if (raw is num) {
    final n = raw.toInt();
    if (n >= 3) return YqSignalLevel.good;
    if (n == 2) return YqSignalLevel.fair;
    if (n == 1) return YqSignalLevel.poor;
    return YqSignalLevel.none;
  }
  switch (_asString(raw).toLowerCase().trim()) {
    case 'good':
    case 'green':
    case 'excellent':
    case 'ok':
      return YqSignalLevel.good;
    case 'fair':
    case 'yellow':
    case 'medium':
    case 'warn':
      return YqSignalLevel.fair;
    case 'poor':
    case 'red':
    case 'bad':
    case 'weak':
      return YqSignalLevel.poor;
    default:
      return YqSignalLevel.none;
  }
}

String _parseClipboardSyncPhase(Object? raw) {
  switch (_asString(raw).toLowerCase().trim()) {
    case 'confirm':
      return 'confirm';
    case 'virtual_ready':
      return 'virtual_ready';
    case 'syncing':
      return 'syncing';
    case 'ready':
      return 'ready';
    case 'error':
      return 'error';
    case 'idle':
    default:
      return 'idle';
  }
}

String _parseClipboardSyncDirection(Object? raw) {
  switch (_asString(raw).toLowerCase().trim()) {
    case 'remote_to_local':
      return 'remote_to_local';
    case 'local_to_remote':
      return 'local_to_remote';
    case 'none':
    default:
      return 'none';
  }
}

String _parseClipboardSyncKind(Object? raw) {
  switch (_asString(raw).toLowerCase().trim()) {
    case 'files':
      return 'files';
    case 'image':
      return 'image';
    case 'none':
    default:
      return 'none';
  }
}

String _parseCursorShape(Object? raw) {
  final normalized = _asString(raw, fallback: 'default').trim().toLowerCase();
  if (normalized.isEmpty) {
    return 'default';
  }
  if (normalized == 'not-allowed' || normalized == 'notallowed') {
    return 'not_allowed';
  }
  return normalized;
}

String _parseDoctorItemStatus(Object? raw) {
  switch (_asString(raw).trim().toLowerCase()) {
    case '':
    case 'ok':
    case 'good':
    case 'pass':
      return 'ok';
    case 'warn':
    case 'warning':
    case 'fair':
      return 'warn';
    case 'error':
    case 'err':
    case 'fail':
    case 'failed':
    case 'poor':
      return 'error';
    default:
      return 'warn';
  }
}

bool _listEquals<T>(List<T> a, List<T> b) {
  if (identical(a, b)) return true;
  if (a.length != b.length) return false;
  for (var i = 0; i < a.length; i++) {
    if (a[i] != b[i]) return false;
  }
  return true;
}

/// Formats byte counts cleanly from `B` up to `TB` (`>= 1024 GiB`).
String formatYqBytes(int bytes) {
  const int kKiB = 1024;
  const int kMiB = 1024 * 1024;
  const int kGiB = 1024 * 1024 * 1024;
  const int kTiB = 1024 * 1024 * 1024 * 1024;
  if (bytes <= 0) return '0 B';
  if (bytes < kKiB) return '$bytes B';
  if (bytes < kMiB) return '${(bytes / kKiB).toStringAsFixed(1)} KB';
  if (bytes < kGiB) return '${(bytes / kMiB).toStringAsFixed(1)} MB';
  if (bytes < kTiB) return '${(bytes / kGiB).toStringAsFixed(2)} GB';
  return '${(bytes / kTiB).toStringAsFixed(2)} TB';
}
