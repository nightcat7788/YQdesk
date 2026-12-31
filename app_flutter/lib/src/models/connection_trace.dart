part of 'yq_state.dart';

/// These codes are a closed vocabulary. Never forward raw native strings,
/// exception messages or other snapshot fields into a shareable report.
const _stages = {
  'started': '开始连接',
  'checking': '检查可用线路',
  'candidate': '找到候选线路',
  'unavailable': '线路不可用',
  'authorizing': '等待授权',
  'authorized': '授权通过',
  'selected': '线路已确认',
  'first_frame': '首帧已提交至显示层',
  'first_input': '对端已确认首次输入',
  'disconnected': '连接中断',
  'retrying': '正在重连',
  'recovered': '连接恢复',
  'failed': '连接失败',
  'cancelled': '已取消',
  'ended': '会话结束',
};

const _reasons = {
  'directory_unavailable': '目录服务不可用',
  'peer_offline': '对方设备离线',
  'no_lan_address': '未找到同网段地址',
  'lan_failed': '局域网直连失败',
  'gnb_disabled': '未启用 GNB 跨网',
  'gnb_not_running': 'GNB 未运行',
  'gnb_not_ready': 'GNB 尚未打通',
  'gnb_lease_invalid': 'GNB 地址租约缺失或已失效',
  'gnb_failed': 'GNB 跨网连接失败',
  'identity_changed': '设备身份已改变',
  'permission_denied': '授权未通过',
  'password_required': '需要连接密码',
  'password_rejected': '连接密码错误',
  'authorization_timeout': '等待授权超时',
  'busy': '设备正忙',
  'invalid_target': '连接目标无效',
  'ticket_expired': '连接凭证已过期',
  'timeout': '连接超时',
  'transport': '传输异常',
  'decode_failed': '画面解码失败',
  'input_failed': '输入未生效',
  'route_unconfirmed': '线路待确认',
  'connection_lost': '网络连接中断',
  'cancelled': '已取消',
};

typedef YqConnectionEvent = ({
  int elapsedMs,
  String stage,
  YqSessionRoute? route,
  String? reason,
});

extension YqConnectionEventLabel on YqConnectionEvent {
  String get stageLabel => stage == 'selected' && route == null
      ? '线路待确认'
      : _stages[stage] ?? '阶段待确认';

  String? get reasonLabel =>
      reason == null ? null : _reasons[reason] ?? '原因待确认';

  String get description =>
      <String>{stageLabel, ?route?.label, ?reasonLabel}.join(' · ');
}

/// Explicit, one-shot destinations from a failed session. Opening one never
/// changes connection policy, joins a room, or initiates another connection.
enum YqRepairDestination { devices, nearby, gnb, configure, route, refresh }

class YqConnectionTrace {
  YqConnectionTrace._(this.attemptId, this.events);

  final String attemptId;
  final List<YqConnectionEvent> events;

  static final _validId = RegExp(r'^[0-9a-f]{8}$');

  static YqConnectionTrace? tryParse(Object? raw) {
    if (raw is! Map) return null;
    final id = raw['attemptId'];
    final items = raw['events'];
    if (id is! String || !_validId.hasMatch(id)) return null;
    if (items is! List || items.isEmpty || items.length > 64) return null;

    final events = <YqConnectionEvent>[];
    var previousMs = 0;
    for (final item in items) {
      if (item is! Map) return null;
      final elapsed = item['elapsedMs'];
      if (elapsed is! int || elapsed < previousMs) return null;
      previousMs = elapsed;
      final stage = item['stage'];
      final reason = item['reason'];
      events.add((
        elapsedMs: elapsed,
        stage: stage is String && _stages.containsKey(stage)
            ? stage
            : 'unknown',
        route: switch (item['route']) {
          'lan' => YqSessionRoute.lan,
          'gnb' => YqSessionRoute.gnb,
          _ => null,
        },
        reason: reason == null
            ? null
            : reason is String && _reasons.containsKey(reason)
            ? reason
            : 'unknown',
      ));
    }
    return YqConnectionTrace._(id, List.unmodifiable(events));
  }

  // A candidate, an authorization and a successful probe are not route evidence.
  YqSessionRoute? get selectedRoute {
    for (final event in events.reversed) {
      switch (event.stage) {
        case 'selected':
          return event.route;
        case 'disconnected' ||
            'retrying' ||
            'failed' ||
            'cancelled' ||
            'unknown':
          return null;
      }
    }
    return null;
  }

  /// Restrict failures and media evidence to this dial. An automatic reconnect
  /// keeps its trace ID but starts another check and resets the selected route.
  Iterable<YqConnectionEvent> get currentEvents sync* {
    for (final e in events.reversed) {
      if (e.stage == 'checking' ||
          e.stage == 'retrying' ||
          e.stage == 'disconnected') {
        break;
      }
      yield e;
    }
  }

  late final bool firstFrameSubmitted = currentEvents.any(
    (e) => e.stage == 'first_frame',
  );

  YqConnectionEvent? failureOn(YqSessionRoute route) {
    for (final e in currentEvents) {
      if (e.route != route) continue;
      if (e.stage == 'candidate' || e.stage == 'selected') return null;
      if (e.stage == 'unavailable') return e;
    }
    return null;
  }

  // Older agents end a failed LAN dial with the unavailable GNB fallback.
  // Only prefer a recorded dial failure, never a missing LAN address or an
  // earlier attempt. Identity and authorization errors always take priority.
  String? get lanDialFailureLabel {
    final last = events.last;
    if (last.stage != 'failed' ||
        (last.reason != 'lan_failed' &&
            last.reason?.startsWith('gnb_') != true)) {
      return null;
    }
    return switch (failureOn(YqSessionRoute.lan)?.reason) {
      'timeout' => '局域网直连超时',
      'lan_failed' => '局域网直连失败',
      _ => null,
    };
  }

  String get summary {
    final latest = events.last;
    final lan = lanDialFailureLabel;
    if (lan != null) {
      return [lan, ?failureOn(YqSessionRoute.gnb)?.reasonLabel].join(' · ');
    }
    if (latest.stage == 'failed' || latest.stage == 'cancelled') {
      return latest.description;
    }
    return <String>{
      selectedRoute?.label ?? '线路待确认',
      latest.reasonLabel ?? latest.stageLabel,
    }.join(' · ');
  }

  String get report => jsonEncode({
    'attemptId': attemptId,
    'events': [
      for (final e in events)
        {
          'elapsedMs': e.elapsedMs,
          'stage': e.stage,
          'route': ?e.route?.name,
          'reason': ?e.reason,
        },
    ],
  });

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is YqConnectionTrace &&
          attemptId == other.attemptId &&
          _listEquals(events, other.events);

  @override
  int get hashCode => Object.hash(attemptId, Object.hashAll(events));
}
