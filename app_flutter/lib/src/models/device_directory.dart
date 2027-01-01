import 'package:flutter/foundation.dart';

import 'gnb_network.dart';
import 'yq_state.dart';

extension DeviceName on YqDeviceItem {
  String cardName({required bool isSelf}) {
    final label = isSelf ? name : connectionName;
    return label.isEmpty ? id : label;
  }

  String get connectionName =>
      alias.trim().isNotEmpty ? alias.trim() : remoteDisplayName.trim();
}

String desktopPeerTitle(YqState state) {
  final peer = state.session.peerLabel;
  final id = connectionTargetKey(peer);
  if (RegExp(r'^\d{9}$').hasMatch(id)) {
    final match = state.devices
        .where(
          (d) => d.accountBound && !d.isSelf && connectionTargetKey(d.id) == id,
        )
        .singleOrNull;
    if (match != null && match.connectionName.isNotEmpty) {
      return match.connectionName;
    }
  }
  return peer;
}

extension RecentDeviceName on YqRecentDevice {
  String get connectionName {
    if (isMacPlatform(platform) && name.trim() == '本机') {
      return 'macOS 设备';
    }
    return name.isEmpty ? displayId : name;
  }
}

/// A single view of the native directory and discovery snapshot. A beacon's
/// self-reported short ID must never replace an account's dial target.
class DeviceDirectory {
  DeviceDirectory(this.state) {
    _local.add(connectionTargetKey(state.deviceId));
    for (final d in state.devices) {
      if (d.isSelf) {
        _local.add(connectionTargetKey(d.id));
        _local.add(connectionTargetKey(d.effectiveTarget));
      }
      _index(connectionTargetKey(d.id), d);
      _index(connectionTargetKey(d.effectiveTarget), d);
    }
    for (final lan in state.lanDevices) {
      final key = connectionTargetKey(lan.id);
      final id = connectionTargetKey(lan.shortId);
      if (_local.contains(id) && id.isNotEmpty) _local.add(key);
      final known = _devices[key];
      if (known == null) {
        final device = lan.toDeviceItem();
        _index(key, device);
        if (lan.accountBound && !_devices.containsKey(id)) _index(id, device);
      } else if (id.isNotEmpty &&
          _shortId.hasMatch(connectionTargetKey(known.id)) &&
          id != connectionTargetKey(known.id)) {
        _ambiguous.add(key);
      }
      if (lan.gnbIp.trim().isNotEmpty) {
        _lanGnb[key] = lan.gnbIp.trim();
        if (lan.accountBound && id.isNotEmpty) _lanGnb[id] = lan.gnbIp.trim();
      }
    }
  }

  final YqState state;
  late final overlay = GnbNetwork(state);
  final _local = {'local'};
  final _devices = <String, YqDeviceItem>{};
  final _resolved = Map<YqDeviceItem, DeviceAccess>.identity();
  final _ambiguous = <String>{};
  final _lanGnb = <String, String>{};
  static final _shortId = RegExp(r'^\d{9}$');
  static final _lanTarget = RegExp(r'^lan:[A-Za-z0-9_+/=-]+$');

  void _index(String key, YqDeviceItem d) {
    if (key.isEmpty) return;
    final previous = _devices.putIfAbsent(key, () => d);
    if (previous != d) _ambiguous.add(key);
  }

  bool isLocal(String key) => _local.contains(connectionTargetKey(key));
  bool isSelf(YqDeviceItem d) =>
      d.isSelf || isLocal(d.id) || isLocal(d.effectiveTarget);

  DeviceAccess? lookup(String target) {
    final device = _devices[connectionTargetKey(target)];
    return device == null ? null : access(device);
  }

  DeviceAccess access(YqDeviceItem d) =>
      _resolved.putIfAbsent(d, () => _resolve(d));

  DeviceAccess _resolve(YqDeviceItem d) {
    final self = isSelf(d);
    final id = connectionTargetKey(d.id);
    final target = connectionTargetKey(d.effectiveTarget);
    final g = state.gnb;
    final ip = d.gnbIp.trim().isNotEmpty
        ? d.gnbIp.trim()
        : self
        ? (g.enabled || g.running ? g.virtualIp.trim() : '')
        : _lanGnb[target] ?? '';
    final node = self || ip.isEmpty ? null : overlay.at(ip);
    final bound = node?.device;
    final sameTarget =
        bound != null &&
        (target == connectionTargetKey(bound.effectiveTarget) ||
            (_shortId.hasMatch(target) &&
                target == connectionTargetKey(bound.id)));
    final conflict =
        _ambiguous.contains(id) ||
        _ambiguous.contains(target) ||
        (d.lanTarget.isNotEmpty && (!d.isLan || !_lanTarget.hasMatch(target)));
    final direct =
        !conflict &&
        d.online &&
        sameTarget &&
        node!.canConnect &&
        d.gnbDirect != false;
    // Both LAN broadcasts and signed GNB probes arrive via the discovery
    // cache. Never label the virtual socket as physical LAN evidence.
    final lan =
        !self &&
        d.online &&
        d.isLan &&
        (d.lanIp.isEmpty
            ? ip.isEmpty
            : d.lanIp != ip &&
                  d.lanIp != g.virtualIp &&
                  overlay.at(d.lanIp) == null);
    final overlayConflict =
        (ip.isNotEmpty && node == null && !self) ||
        node?.conflict == true ||
        (bound != null && !sameTarget);
    String? reason() {
      if (self) return '本机';
      if (!d.online) return '设备离线';
      if (conflict ||
          !(_shortId.hasMatch(target) ||
              (d.isLan && _lanTarget.hasMatch(target)))) {
        return '设备身份冲突';
      }
      if (lan || direct) return null;
      if (overlayConflict) return '地址映射冲突';
      // Directory resolution can still supply physical LAN candidates without
      // a beacon, independently of whether a virtual address is assigned.
      // Never apply this fallback to a discovery key or claimed beacon ID.
      if (!d.isLan && _shortId.hasMatch(id) && _devices[id] == d) return null;
      if (state.networkRouteMode == 'standard') return '仅允许局域网直连';
      if (g.busy) return '内网更新中';
      if (!g.running) return 'GNB 未运行';
      return 'GNB 待确认';
    }

    return DeviceAccess._(
      this,
      d,
      self,
      lan,
      ip,
      node,
      overlayConflict,
      self ? g.running : direct,
      reason(),
    );
  }
}

/// One screen owns one immutable directory snapshot. Keep only the sorted
/// rows and optional search text, never a list for every previous query.
class DeviceListIndex {
  DeviceListIndex(YqState state) : directory = DeviceDirectory(state) {
    final tags = <String>{};
    final names = Map<YqDeviceItem, String>.identity();
    for (final d in state.devices) {
      if (d.id.replaceAll(_spaces, '') == 'local') continue;
      final access = directory.access(d);
      if (!state.account.loggedIn && access.isSelf) continue;
      rows.add(d);
      if (d.online) online++;
      if (d.mac.isNotEmpty) wol++;
      if (access.lan) lan++;
      if (access.canConnect && access.gnbReady) gnb++;
      names[d] = access.displayName.toLowerCase();
      for (final tag in d.tags) {
        if (tag.trim().isNotEmpty) tags.add(tag.trim());
      }
    }
    availableTags = tags.toList()..sort();
    rows.sort((a, b) {
      if (a.online != b.online) return a.online ? -1 : 1;
      final left = directory.access(a);
      final right = directory.access(b);
      if (left.isSelf != right.isSelf) return left.isSelf ? -1 : 1;
      if (a.online && left.lan != right.lan) return left.lan ? -1 : 1;
      final ga = left.canConnect && left.gnbReady;
      final gb = right.canConnect && right.gnbReady;
      if (a.online && ga != gb) return ga ? -1 : 1;
      final byName = names[a]!.compareTo(names[b]!);
      return byName != 0 ? byName : a.id.compareTo(b.id);
    });
  }

  static final _spaces = RegExp(r'[\s\u2009\u00A0]+');
  final DeviceDirectory directory;
  final rows = <YqDeviceItem>[];
  // Keep the complete inventory for search, wake and management. Shortcuts
  // follow the same eligibility and ordering as the desktop action.
  late final desktopRows = rows
      .where((d) => directory.access(d).canDesktop)
      .toList(growable: false);
  late final List<String> availableTags;
  int online = 0, wol = 0, lan = 0, gnb = 0;
  final _search = Map<YqDeviceItem, String>.identity();

  String searchText(YqDeviceItem d) => _search.putIfAbsent(d, () {
    final a = directory.access(d);
    return [
      d.id.replaceAll(_spaces, ''),
      a.displayName,
      d.alias,
      d.hostname,
      DeviceAccess.platformLabel(d.platform),
      a.isSelf ? directory.state.localLanIp : d.lanAddr,
      a.gnbIp,
      ...d.tags,
    ].join(' ').toLowerCase();
  });

  // Native HUD-only updates reuse the immutable identity and address objects.
  // Rebuild on any full snapshot, permission change or network transition.
  bool matches(YqState current) {
    final old = directory.state;
    return identical(current, old) ||
        (identical(current.devices, old.devices) &&
            identical(current.lanDevices, old.lanDevices) &&
            identical(current.gnb, old.gnb) &&
            identical(current.account, old.account) &&
            current.requiresAccountPassword == old.requiresAccountPassword &&
            current.deviceId == old.deviceId &&
            current.localLanIp == old.localLanIp &&
            current.serverUrl == old.serverUrl &&
            current.networkRouteMode == old.networkRouteMode);
  }
}

/// A file or terminal session can have a wider grant than the local
/// desktop player. Only the desktop controls inherit its rollout limit.
extension DesktopAccess on YqSessionState {
  bool get desktopReadOnly => readOnly || DeviceAccess.macViewOnly;
}

/// UI capability, not a prediction of the authenticated session route.
class DeviceAccess {
  const DeviceAccess._(
    this._directory,
    this.device,
    this.isSelf,
    this.lan,
    this.gnbIp,
    this.node,
    this.gnbConflict,
    this.gnbReady,
    this.unavailable,
  );

  final DeviceDirectory _directory;
  final YqDeviceItem device;
  final bool isSelf;
  final bool lan;
  final String gnbIp;
  final GnbNode? node;
  final bool gnbConflict;
  final bool gnbReady;
  final String? unavailable;

  String get displayName => device.cardName(isSelf: isSelf);

  String get displayHostname {
    final host = device.hostname.trim();
    // Legacy Macs registered the same fallback as both name and hostname.
    if (!isSelf &&
        isMacPlatform(device.platform) &&
        host == '本机' &&
        device.name.trim() == host &&
        device.alias.trim().isEmpty) {
      return '';
    }
    return host;
  }

  String get target => connectionTargetKey(device.effectiveTarget);
  int get latencyMs => gnbReady ? node?.peer?.latencyMs ?? 0 : 0;

  String get routeLabel => lan
      ? '局域网已发现'
      : gnbReady
      ? gnbLabel
      : '线路待确认';

  /// A GNB address can outlive its route policy or its verified assignment.
  /// Never label an available candidate as the selected session path.
  bool get awaitingGnbVerification =>
      !isSelf &&
      !gnbConflict &&
      !gnbReady &&
      gnbIp.isNotEmpty &&
      _directory.state.networkRouteMode != 'standard';

  String get gnbLabel {
    if (isSelf) return gnbReady ? 'GNB' : 'GNB 未就绪';
    if (_directory.state.networkRouteMode == 'standard') return 'GNB 未选用';
    if (gnbReady) return 'GNB 可用';
    if (gnbConflict && canConnect) return 'GNB 地址冲突';
    return 'GNB 待确认';
  }

  bool get canConnect => unavailable == null;
  bool get needsPassword =>
      _directory.state.requiresAccountPassword ||
      (device.isLan && !device.accountBound);

  /// Skip the discovery card's prompt only for an authenticated account peer.
  /// The remote endpoint still decides whether a password is required.
  bool get canTryAccountConnect {
    final state = _directory.state;
    if (!canConnect ||
        gnbConflict ||
        needsPassword ||
        !state.account.loggedIn ||
        !state.account.thisDeviceBound ||
        !device.accountBound) {
      return false;
    }
    // A directory row can merge by short ID. A LAN target also needs the
    // native peer-key match for that specific discovered endpoint.
    if (!target.startsWith('lan:')) return true;
    return state.lanDevices
            .where((lan) => connectionTargetKey(lan.id) == target)
            .singleOrNull
            ?.accountBound ==
        true;
  }

  // Permission to try the authenticated handshake, not a grant of screen access.
  bool get canDesktop => desktopUnavailable == null;
  bool get needsMacHandshake =>
      canDesktop && device.platform.trim().toLowerCase() == 'macos';
  String? get desktopUnavailable =>
      unavailable ?? desktopRestriction(device.platform);

  // Keep the first Mac controller rollout view-only until hardware sign-off.
  static bool get macViewOnly =>
      defaultTargetPlatform == TargetPlatform.macOS &&
      !const bool.fromEnvironment('YQ_MAC_CONTROL');

  static String? get localDesktopRestriction {
    if (defaultTargetPlatform != TargetPlatform.windows &&
        defaultTargetPlatform != TargetPlatform.macOS &&
        defaultTargetPlatform != TargetPlatform.android) {
      return '本机暂不支持远程桌面';
    }
    return null;
  }

  static String platformLabel(String platform) =>
      isMacPlatform(platform) ? 'macOS' : platform;

  static String? desktopRestriction(String platform) {
    // Old directories keep the first 'macos' label even after a host upgrade.
    // The native controller requires FEATURE_MAC_HOST and FEATURE_MAC_SCREEN
    // from the authenticated peer, including for view-only connections.
    return localDesktopRestriction ??
        switch (platform.trim().toLowerCase()) {
          'macos' || 'macos-desktop' => null,
          'linux' || 'ios' || 'android' => '对方暂不支持桌面',
          _ => null,
        };
  }

  /// Recheck after a password prompt, shortcut or menu outlives its row. Do
  /// not redirect an existing user selection to a newly observed endpoint.
  bool stillValid(YqState current, {bool desktop = true, bool viaGnb = false}) {
    final before = _directory.state;
    if (!canConnect ||
        (desktop && !canDesktop) ||
        current.session.isActive ||
        current.prompt != null ||
        current.session.pinAlert != null ||
        current.account.loggedIn != before.account.loggedIn ||
        current.account.username != before.account.username ||
        current.account.thisDeviceBound != before.account.thisDeviceBound ||
        current.requiresAccountPassword != before.requiresAccountPassword ||
        current.serverUrl != before.serverUrl ||
        current.networkRouteMode != before.networkRouteMode ||
        (gnbIp.isNotEmpty &&
            !GnbNetwork.sameNetwork(current.gnb, before.gnb)) ||
        connectionTargetKey(current.deviceId) !=
            connectionTargetKey(before.deviceId)) {
      return false;
    }
    final directory = identical(current, before)
        ? _directory
        : DeviceDirectory(current);
    final now = directory.lookup(target);
    if (now == null ||
        !now.canConnect ||
        (desktop && !now.canDesktop) ||
        now.target != target ||
        connectionTargetKey(now.device.id) != connectionTargetKey(device.id) ||
        now.device.accountBound != device.accountBound ||
        now.device.isLan != device.isLan ||
        now.device.platform != device.platform ||
        now.node?.peer?.nodeId != node?.peer?.nodeId ||
        now.node?.device?.effectiveTarget != node?.device?.effectiveTarget ||
        now.node?.direct != node?.direct ||
        now.gnbReady != gnbReady ||
        now.gnbIp != gnbIp ||
        now.lan != lan) {
      return false;
    }
    if (viaGnb || (!lan && gnbReady)) {
      final original = node;
      return gnbReady &&
          original != null &&
          directory.overlay.stillMatches(original, before.gnb);
    }
    return true;
  }
}
