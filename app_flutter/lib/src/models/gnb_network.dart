import 'yq_state.dart';

/// One snapshot of the overlay. A virtual address groups observations for
/// display only. Only a YQdesk device can supply an authenticated dial target.
class GnbNetwork {
  GnbNetwork(YqState state)
    : _gnb = state.gnb,
      _policyAllowsDial = const {
        'auto',
        'gnb_first',
      }.contains(state.networkRouteMode) {
    final local = <String>{_gnb.virtualIp.trim(), '', '0.0.0.0'};
    final self = <String>{'local', connectionTargetKey(state.deviceId)};
    for (final d in state.devices.where((d) => d.isSelf)) {
      self.addAll([connectionTargetKey(d.id), d.lanTarget.trim()]);
      local.add(d.gnbIp.trim());
    }
    self.remove('');
    for (final p in _gnb.peers) {
      if (p.nodeId > 0 && p.nodeId == _gnb.localNodeId) {
        local.add(p.virtualIp.trim());
      }
    }
    final groups = <String, _Observations>{};
    final nodeAddresses = <int, Set<String>>{};
    _Observations bucket(String ip) =>
        groups.putIfAbsent(ip, _Observations.new);
    for (final peer in _gnb.peers) {
      final ip = peer.virtualIp.trim();
      if (peer.nodeId > 0) (nodeAddresses[peer.nodeId] ??= {}).add(ip);
      if (!local.contains(ip)) bucket(ip).peers.add(peer);
    }
    final trusted = {
      for (final d in state.devices)
        if (d.accountBound)
          connectionTargetKey(d.id): connectionTargetKey(d.effectiveTarget),
    };
    final addresses = <String, Set<String>>{};
    void add(YqDeviceItem d) {
      final ip = d.gnbIp.trim();
      if (local.contains(ip)) return;
      final id = connectionTargetKey(d.id);
      final key = connectionTargetKey(d.effectiveTarget);
      final group = bucket(ip);
      if (d.isSelf || self.contains(id) || self.contains(key)) {
        group.local = true;
        return;
      }
      if (d.gnbDirect == false) group.negative = true;
      final lan = d.isLan && _lanTarget.hasMatch(key);
      // Older snapshots may carry a physical address but no LAN key. Their
      // directory ID is still resolvable, never use the address as a target.
      if (!lan && (d.lanTarget.isNotEmpty || !_shortId.hasMatch(key))) return;
      // A peer claiming another machine's short ID cannot take over an
      // account binding, even when it reuses the assigned virtual address.
      if (lan &&
          !d.accountBound &&
          trusted.containsKey(id) &&
          trusted[id] != key) {
        group.conflict = true;
      }
      if (lan && _shortId.hasMatch(id)) group.hasLanBinding = true;
      group.devices.add(d);
      for (final alias in {key, if (_shortId.hasMatch(id)) id}) {
        (addresses[alias] ??= {}).add(ip);
        group.keys.add(alias);
      }
    }

    for (final d in state.devices) {
      add(d);
    }
    for (final d in state.lanDevices) {
      add(d.toDeviceItem());
    }
    for (final entry in groups.entries) {
      final group = entry.value;
      if (group.local) continue;
      final ip = entry.key;
      final peer = group.peers.singleOrNull;
      final conflict =
          group.conflict ||
          group.peers.length > 1 ||
          (nodeAddresses[peer?.nodeId]?.length ?? 0) > 1 ||
          group.keys.any((k) => addresses[k]!.length > 1) ||
          group.keys.where(_shortId.hasMatch).length > 1 ||
          group.keys.where(_lanTarget.hasMatch).length > 1 ||
          (group.keys.length > 1 && !group.hasLanBinding);
      // A LAN beacon can outlive the tunnel in the discovery cache. Require
      // the live overlay peer as well, and never ignore a negative report.
      final direct =
          _gnb.running && !conflict && !group.negative && peer?.direct == true;
      final device = conflict ? null : group.preferred;
      final canConnect =
          direct &&
          _policyAllowsDial &&
          !_gnb.busy &&
          device != null &&
          device.online;
      _byIp[ip] = GnbNode(ip, peer, device, conflict, direct, canConnect);
    }
  }

  static final _lanTarget = RegExp(r'^lan:[A-Za-z0-9_+/=-]+$');
  static final _shortId = RegExp(r'^\d{9}$');
  final YqGnbState _gnb;
  final bool _policyAllowsDial;
  final _byIp = <String, GnbNode>{};

  GnbNode? at(String ip) => _byIp[ip.trim()];

  List<GnbNode> get nodes => _byIp.values.toList()
    ..sort((a, b) {
      final rank = a._rank.compareTo(b._rank);
      return rank != 0 ? rank : a.ip.compareTo(b.ip);
    });

  bool stillMatches(GnbNode original, YqGnbState previous) {
    final now = at(original.ip);
    return original.canConnect &&
        now != null &&
        now.canConnect &&
        now.peer?.nodeId == original.peer?.nodeId &&
        now.device?.effectiveTarget == original.device?.effectiveTarget &&
        now.device?.id == original.device?.id &&
        sameNetwork(_gnb, previous);
  }

  static bool sameNetwork(YqGnbState now, YqGnbState previous) =>
      now.generation == previous.generation &&
      now.localNodeId == previous.localNodeId &&
      now.virtualIp == previous.virtualIp &&
      now.mode == previous.mode &&
      now.roomId == previous.roomId &&
      now.customConfDir == previous.customConfDir &&
      now.indexAddr == previous.indexAddr;
}

class _Observations {
  final peers = <YqGnbPeer>[];
  final devices = <YqDeviceItem>[];
  final keys = <String>{};
  bool negative = false;
  bool conflict = false;
  bool local = false;
  bool hasLanBinding = false;

  // A discovered endpoint remains usable without a directory lookup.
  YqDeviceItem? get preferred =>
      devices.where((d) => d.isLan && d.online).firstOrNull ??
      devices.where((d) => d.online).firstOrNull ??
      devices.firstOrNull;
}

class GnbNode {
  const GnbNode(
    this.ip,
    this.peer,
    this.device,
    this.conflict,
    this.direct,
    this.canConnect,
  );
  final String ip;
  final YqGnbPeer? peer;
  final YqDeviceItem? device;
  final bool conflict;
  final bool direct;
  final bool canConnect;
  int get _rank => canConnect
      ? 0
      : direct
      ? 1
      : 2;

  String get name {
    if (conflict) return '地址映射冲突';
    for (final label in [
      device?.alias,
      device?.remoteDisplayName,
      peer?.label,
    ]) {
      if (label != null && label.trim().isNotEmpty) return label.trim();
    }
    return '内网节点';
  }

  bool matches(String query) {
    final q = query.trim().toLowerCase();
    return q.isEmpty ||
        (device != null &&
            connectionTargetKey(device!.id).contains(connectionTargetKey(q))) ||
        [
          ip,
          name,
          peer?.label,
          device?.id,
          device?.platform,
        ].any((v) => v?.toLowerCase().contains(q) == true);
  }
}
