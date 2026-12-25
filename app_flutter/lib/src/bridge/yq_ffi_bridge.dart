import 'dart:async';
import 'dart:convert';
import 'dart:ffi' as ffi;
import 'dart:io';
import 'dart:math';

import 'package:ffi/ffi.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import '../models/yq_state.dart';

// ---- Native C-ABI typedefs matching crates/yq-ffi ----

typedef _YqInitNative = ffi.Int32 Function(ffi.Pointer<Utf8> dataDir);
typedef _YqInitDart = int Function(ffi.Pointer<Utf8> dataDir);

typedef _YqShutdownNative = ffi.Void Function();
typedef _YqShutdownDart = void Function();

typedef _YqGetStateNative = ffi.Pointer<Utf8> Function();
typedef _YqGetStateDart = ffi.Pointer<Utf8> Function();

typedef _YqDispatchNative = ffi.Pointer<Utf8> Function(ffi.Pointer<Utf8> cmd);
typedef _YqDispatchDart = ffi.Pointer<Utf8> Function(ffi.Pointer<Utf8> cmd);

typedef _YqFreeStringNative = ffi.Void Function(ffi.Pointer<Utf8> ptr);
typedef _YqFreeStringDart = void Function(ffi.Pointer<Utf8> ptr);

typedef _YqMouseMoveNative = ffi.Void Function(ffi.Float nx, ffi.Float ny);
typedef _YqMouseMoveDart = void Function(double nx, double ny);

typedef _YqMouseRelNative = ffi.Void Function(ffi.Int32 dx, ffi.Int32 dy);
typedef _YqMouseRelDart = void Function(int dx, int dy);

typedef _YqMouseButtonNative = ffi.Void Function(
  ffi.Uint8 button,
  ffi.Bool down,
  ffi.Float nx,
  ffi.Float ny,
);
typedef _YqMouseButtonDart = void Function(
  int button,
  bool down,
  double nx,
  double ny,
);

typedef _YqWheelNative = ffi.Void Function(
  ffi.Int32 dx120,
  ffi.Int32 dy120,
  ffi.Float nx,
  ffi.Float ny,
);
typedef _YqWheelDart = void Function(
  int dx120,
  int dy120,
  double nx,
  double ny,
);

typedef _YqKeyNative = ffi.Void Function(
  ffi.Uint16 scancode,
  ffi.Bool extended,
  ffi.Bool down,
);
typedef _YqKeyDart = void Function(int scancode, bool extended, bool down);

typedef _YqReleaseAllNative = ffi.Void Function();
typedef _YqReleaseAllDart = void Function();

class _YqNativeBindings {
  _YqNativeBindings(ffi.DynamicLibrary lib)
    : init = lib.lookupFunction<_YqInitNative, _YqInitDart>('yq_ffi_init'),
      shutdown = lib.lookupFunction<_YqShutdownNative, _YqShutdownDart>(
        'yq_ffi_shutdown',
      ),
      getStateJson = lib.lookupFunction<_YqGetStateNative, _YqGetStateDart>(
        'yq_ffi_get_state_json',
      ),
      dispatchJson = lib.lookupFunction<_YqDispatchNative, _YqDispatchDart>(
        'yq_ffi_dispatch_json',
      ),
      freeString = lib.lookupFunction<_YqFreeStringNative, _YqFreeStringDart>(
        'yq_ffi_free_string',
      ),
      mouseMove = lib.lookupFunction<_YqMouseMoveNative, _YqMouseMoveDart>(
        'yq_ffi_input_mouse_move',
      ),
      mouseRel = lib.lookupFunction<_YqMouseRelNative, _YqMouseRelDart>(
        'yq_ffi_input_mouse_rel',
      ),
      mouseButton = lib
          .lookupFunction<_YqMouseButtonNative, _YqMouseButtonDart>(
            'yq_ffi_input_mouse_button',
          ),
      wheel = lib.lookupFunction<_YqWheelNative, _YqWheelDart>(
        'yq_ffi_input_wheel',
      ),
      key = lib.lookupFunction<_YqKeyNative, _YqKeyDart>('yq_ffi_input_key'),
      releaseAll = lib.lookupFunction<_YqReleaseAllNative, _YqReleaseAllDart>(
        'yq_ffi_input_release_all',
      );

  final _YqInitDart init;
  final _YqShutdownDart shutdown;
  final _YqGetStateDart getStateJson;
  final _YqDispatchDart dispatchJson;
  final _YqFreeStringDart freeString;
  final _YqMouseMoveDart mouseMove;
  final _YqMouseRelDart mouseRel;
  final _YqMouseButtonDart mouseButton;
  final _YqWheelDart wheel;
  final _YqKeyDart key;
  final _YqReleaseAllDart releaseAll;

  static ffi.DynamicLibrary? tryOpenLibrary() {
    if (kIsWeb) return null;

    if (Platform.isIOS) {
      try {
        return ffi.DynamicLibrary.process();
      } catch (_) {
        return null;
      }
    }

    final fileName = Platform.isWindows
        ? 'yq_ffi.dll'
        : Platform.isMacOS
        ? 'libyq_ffi.dylib'
        : 'libyq_ffi.so';

    final candidates = <String>[];

    if (Platform.isWindows || Platform.isLinux || Platform.isMacOS) {
      try {
        final exeDir = File(Platform.resolvedExecutable).parent;
        candidates.add(_joinPath(exeDir.path, fileName));
        // Dev workspace candidates: sibling / parent target/{release,debug}.
        var cursor = exeDir;
        for (var depth = 0; depth < 7; depth++) {
          final parent = cursor.parent;
          if (parent.path == cursor.path) break;
          cursor = parent;
          candidates.add(
            _joinPath(
              cursor.path,
              'target${Platform.pathSeparator}release${Platform.pathSeparator}$fileName',
            ),
          );
          candidates.add(
            _joinPath(
              cursor.path,
              'target${Platform.pathSeparator}debug${Platform.pathSeparator}$fileName',
            ),
          );
        }
      } catch (_) {
        // Ignore path resolution failures and fall back to default loader.
      }
    }

    for (final candidate in candidates) {
      try {
        if (File(candidate).existsSync()) {
          return ffi.DynamicLibrary.open(candidate);
        }
      } catch (_) {
        // Try next candidate.
      }
    }

    try {
      return ffi.DynamicLibrary.open(fileName);
    } catch (_) {
      return null;
    }
  }

  static String _joinPath(String dir, String tail) {
    final sep = Platform.pathSeparator;
    if (dir.endsWith(sep)) return '$dir$tail';
    return '$dir$sep$tail';
  }
}

/// Platform MethodChannel wrapper for the Windows C++ DXGI texture registrar,
/// native drag-and-drop file notifications, file picker, and cursor lock.
class YqVideoTextureChannel {
  YqVideoTextureChannel({MethodChannel? channel})
    : _channel = channel ?? const MethodChannel('com.yqdesk/video_texture') {
    _channel.setMethodCallHandler(_handleNativeCall);
  }

  final MethodChannel _channel;
  final StreamController<List<String>> _droppedFilesController =
      StreamController<List<String>>.broadcast();
  bool _disposed = false;

  /// Emits lists of UTF-8 file paths dropped onto the native top-level window.
  Stream<List<String>> get onFilesDropped => _droppedFilesController.stream;

  /// Test helper allowing widget tests to simulate native OS file drops.
  @visibleForTesting
  void emitDroppedFilesForTest(List<String> paths) {
    if (!_disposed && paths.isNotEmpty) {
      _droppedFilesController.add(List<String>.unmodifiable(paths));
    }
  }

  Future<dynamic> _handleNativeCall(MethodCall call) async {
    if (call.method == 'onFilesDropped') {
      final raw = call.arguments;
      if (raw is List) {
        final paths = raw
            .map((e) => e?.toString() ?? '')
            .where((p) => p.isNotEmpty)
            .toList(growable: false);
        if (paths.isNotEmpty && !_disposed) {
          _droppedFilesController.add(paths);
        }
      }
      return true;
    }
    return null;
  }

  Future<int?> ensureTexture() async {
    try {
      final result = await _channel.invokeMethod<dynamic>('ensureTexture');
      if (result is int && result >= 0) {
        return result;
      }
      return null;
    } on MissingPluginException {
      return null;
    } on PlatformException {
      return null;
    }
  }

  Future<void> disposeTexture() async {
    try {
      await _channel.invokeMethod<dynamic>('disposeTexture');
    } on MissingPluginException {
      // Non-Windows or test harness without runner channel.
    } on PlatformException {
      // Ignore cleanup errors.
    }
  }

  Future<bool> setFullscreen(bool enabled) async {
    try {
      final result = await _channel.invokeMethod<dynamic>(
        'setFullscreen',
        enabled,
      );
      return result == true;
    } on MissingPluginException {
      return enabled;
    } on PlatformException {
      return enabled;
    }
  }

  Future<List<String>> pickFiles() async {
    try {
      final result = await _channel.invokeMethod<dynamic>('pickFiles');
      if (result is List) {
        return result
            .map((e) => e?.toString() ?? '')
            .where((p) => p.isNotEmpty)
            .toList(growable: false);
      }
      return const [];
    } on MissingPluginException {
      return const [];
    } on PlatformException {
      return const [];
    }
  }

  Future<bool> setCursorLocked(bool locked) async {
    try {
      final result = await _channel.invokeMethod<dynamic>(
        'setCursorLocked',
        <String, dynamic>{'locked': locked},
      );
      return result == true;
    } on MissingPluginException {
      return locked;
    } on PlatformException {
      return locked;
    }
  }

  void dispose() {
    if (_disposed) return;
    _disposed = true;
    _channel.setMethodCallHandler(null);
    unawaited(_droppedFilesController.close());
  }
}

/// Unified state & input bridge between Flutter UI and `yq_ffi` (with automatic
/// deterministic offline/mock fallback when the native library is absent).
class YqFfiBridge extends ChangeNotifier {
  YqFfiBridge._(
    this._native,
    this._state,
    this._isLoading, {
    YqVideoTextureChannel? videoTextureChannel,
  }) : videoTexture = videoTextureChannel ?? YqVideoTextureChannel() {
    if (_native != null) {
      _refreshFromNative();
      _pollTimer = Timer.periodic(
        const Duration(milliseconds: 200),
        (_) => _refreshFromNative(),
      );
    }
  }

  /// Creates the live bridge, probing `yq_ffi.dll`/`.so`/`.dylib` and falling
  /// back gracefully to offline mock mode if unavailable.
  factory YqFfiBridge.create({
    String? dataDir,
    YqVideoTextureChannel? videoTextureChannel,
  }) {
    final lib = _YqNativeBindings.tryOpenLibrary();
    if (lib != null) {
      try {
        final native = _YqNativeBindings(lib);
        // Pass NULL when no explicit override is provided so Rust's
        // `default_data_dir()` (`YQDESK_DATA_DIR` -> `%LOCALAPPDATA%\YQdesk`)
        // stays the single source of truth across desktop clients.
        final dirPtr = dataDir != null ? dataDir.toNativeUtf8() : ffi.nullptr;
        int rc;
        try {
          rc = native.init(dirPtr);
        } finally {
          if (dirPtr != ffi.nullptr) {
            calloc.free(dirPtr);
          }
        }
        if (rc == 0) {
          return YqFfiBridge._(
            native,
            const YqState(),
            false,
            videoTextureChannel: videoTextureChannel,
          );
        }
      } catch (_) {
        // Fall through to deterministic offline mode.
      }
    }

    return YqFfiBridge.mock(videoTextureChannel: videoTextureChannel);
  }

  /// Deterministic in-memory mock bridge for `flutter test` and offline demos.
  factory YqFfiBridge.mock({
    YqState? initialState,
    bool isLoading = false,
    YqVideoTextureChannel? videoTextureChannel,
  }) {
    return YqFfiBridge._(
      null,
      initialState ?? _defaultMockState(),
      isLoading,
      videoTextureChannel: videoTextureChannel,
    );
  }

  final _YqNativeBindings? _native;
  final YqVideoTextureChannel videoTexture;
  Timer? _pollTimer;
  Timer? _mockSessionTimer;
  YqState _state;
  bool _isLoading;
  bool _disposed = false;
  bool _cursorLockedSynced = false;
  int _mockReleaseAllCount = 0;

  @visibleForTesting
  final List<({double nx, double ny})> mockMouseMoves = [];
  @visibleForTesting
  final List<({int button, bool down, double nx, double ny})> mockMouseButtons =
      [];
  @visibleForTesting
  final List<({int dx120, int dy120, double nx, double ny})> mockWheels = [];
  @visibleForTesting
  final List<({int scancode, bool extended, bool down})> mockKeys = [];

  YqState get state => _state;
  bool get isNative => _native != null;
  bool get isLoading => _isLoading;
  int get mockReleaseAllCount => _mockReleaseAllCount;
  Stream<List<String>> get onFilesDropped => videoTexture.onFilesDropped;

  @visibleForTesting
  void clearMockInputLogs() {
    mockMouseMoves.clear();
    mockMouseButtons.clear();
    mockWheels.clear();
    mockKeys.clear();
  }

  void _syncCursorLockFromState({bool forceUnlock = false}) {
    final session = _state.session;
    final shouldLock =
        !forceUnlock &&
        session.isActive &&
        session.phase == YqSessionPhase.connected &&
        session.relativeMouse &&
        !session.readOnly;
    if (!shouldLock && (_cursorLockedSynced || forceUnlock)) {
      _cursorLockedSynced = false;
      unawaited(videoTexture.setCursorLocked(false));
    } else if (shouldLock && !_cursorLockedSynced) {
      _cursorLockedSynced = true;
      unawaited(videoTexture.setCursorLocked(true));
    }
  }

  void setMockState(YqState next, {bool? isLoading}) {
    _state = next;
    if (isLoading != null) {
      _isLoading = isLoading;
    }
    _syncCursorLockFromState();
    notifyListeners();
  }

  void refresh() {
    if (_native != null) {
      _refreshFromNative();
    } else {
      notifyListeners();
    }
  }

  void _refreshFromNative() {
    final native = _native;
    if (native == null || _disposed) return;

    final ptr = native.getStateJson();
    if (ptr == ffi.nullptr) return;
    String jsonText;
    try {
      jsonText = ptr.toDartString();
    } finally {
      native.freeString(ptr);
    }

    if (jsonText.isEmpty) return;
    try {
      _state = YqState.fromJsonString(jsonText);
      _isLoading = false;
      _syncCursorLockFromState();
      notifyListeners();
    } catch (_) {
      // Keep last known good state on malformed snapshot.
    }
  }

  YqCommandResult dispatch(Map<String, dynamic> command) {
    final native = _native;
    if (native == null) {
      final result = _handleMockDispatch(command);
      notifyListeners();
      return result;
    }

    final payload = jsonEncode(command);
    final cmdPtr = payload.toNativeUtf8();
    ffi.Pointer<Utf8> resPtr = ffi.nullptr;
    try {
      resPtr = native.dispatchJson(cmdPtr);
      if (resPtr == ffi.nullptr) {
        return const YqCommandResult(ok: false, message: '原生桥接返回空响应');
      }
      final resJson = resPtr.toDartString();
      return YqCommandResult.fromJsonString(resJson);
    } finally {
      calloc.free(cmdPtr);
      if (resPtr != ffi.nullptr) {
        native.freeString(resPtr);
      }
      _refreshFromNative();
    }
  }

  // ---- Typed command helpers ----

  YqCommandResult toggleAllowRemote() =>
      dispatch({'op': 'toggle_allow_remote'});

  YqCommandResult newTicket() => dispatch({'op': 'new_ticket'});

  YqCommandResult disconnectAll() => dispatch({'op': 'disconnect_all'});

  YqCommandResult answerPrompt(String decision, {required bool trust}) =>
      dispatch({'op': 'prompt_answer', 'decision': decision, 'trust': trust});

  YqShareParseResult parseShareText(String text) {
    final res = dispatch({'op': 'parse_share_text', 'text': text});
    if (!res.ok) {
      return const YqShareParseResult(ok: false);
    }
    final id = res.raw['id']?.toString();
    final code = res.raw['code']?.toString();
    final isTicket = res.raw['isTicket'] == true;
    return YqShareParseResult(
      ok: true,
      id: (id != null && id.isNotEmpty) ? id : null,
      code: (code != null && code.isNotEmpty) ? code : null,
      isTicket: isTicket,
    );
  }

  YqCommandResult saveAlias(String alias) =>
      dispatch({'op': 'save_alias', 'alias': alias});

  YqCommandResult saveNetwork({
    required String serverUrl,
    required String registrationCode,
  }) => dispatch({
    'op': 'save_network',
    'serverUrl': serverUrl,
    'registrationCode': registrationCode,
  });

  YqCommandResult setLanDiscovery(bool enabled) =>
      dispatch({'op': 'set_lan_discovery', 'enabled': enabled});

  YqCommandResult setOverlayShow(bool show) =>
      dispatch({'op': 'set_overlay_show', 'show': show});

  YqCommandResult saveSecurity({
    required bool authCode,
    required bool authPrompt,
    required bool authDual,
    required int refreshMode,
    bool? allowTerminal,
  }) => dispatch({
    'op': 'save_security',
    'authCode': authCode,
    'authPrompt': authPrompt,
    'authDual': authDual,
    'refreshMode': refreshMode,
    'allowTerminal': ?allowTerminal,
  });

  String? generatePassword() {
    final res = dispatch({'op': 'generate_password'});
    if (!res.ok) return null;
    final pw = res.raw['password']?.toString();
    return (pw != null && pw.isNotEmpty) ? pw : null;
  }

  YqCommandResult changePassword({
    required String password,
    required String confirm,
  }) => dispatch({
    'op': 'change_password',
    'password': password,
    'confirm': confirm,
  });

  YqCommandResult untrustDevice(String key) =>
      dispatch({'op': 'untrust_device', 'key': key});

  // ---- Stage 3C Unattended Windows System Service commands ----

  YqCommandResult serviceInstall() => dispatch({'op': 'service_install'});

  YqCommandResult serviceUninstall() => dispatch({'op': 'service_uninstall'});

  YqCommandResult serviceStart() => dispatch({'op': 'service_start'});

  YqCommandResult serviceStop() => dispatch({'op': 'service_stop'});

  YqCommandResult serviceSync() => dispatch({'op': 'service_sync'});

  YqCommandResult connect({
    required String target,
    required String code,
    required String permission,
    bool headlessTerminal = false,
  }) => dispatch({
    'op': 'connect',
    'target': target,
    'code': code,
    'permission': permission,
    'headlessTerminal': headlessTerminal,
  });

  YqCommandResult setVideoPaused(bool paused) =>
      dispatch({'op': 'set_video_paused', 'paused': paused});

  YqCommandResult setTouchMode(YqTouchMode mode) =>
      dispatch({'op': 'set_touch_mode', 'mode': mode.wireValue});

  YqCommandResult setMacKeySwap(bool enabled) =>
      dispatch({'op': 'set_mac_key_swap', 'enabled': enabled});

  YqCommandResult terminalOpen({int cols = 120, int rows = 36}) =>
      dispatch({'op': 'terminal_open', 'cols': cols, 'rows': rows});

  YqCommandResult terminalInput(String data) =>
      dispatch({'op': 'terminal_input', 'data': data});

  YqCommandResult terminalClear() => dispatch({'op': 'terminal_clear'});

  YqCommandResult terminalClose() => dispatch({'op': 'terminal_close'});

  YqCommandResult wolBind({
    required String id,
    required String name,
    required String mac,
    String broadcast = '',
  }) => dispatch({
    'op': 'wol_bind',
    'id': id,
    'name': name,
    'mac': mac,
    'broadcast': broadcast,
  });

  YqCommandResult wolUnbind(String id) =>
      dispatch({'op': 'wol_unbind', 'id': id});

  YqCommandResult wolWake({
    String id = '',
    String mac = '',
    String broadcast = '',
    bool viaActiveSession = false,
  }) => dispatch({
    'op': 'wol_wake',
    'id': id,
    'mac': mac,
    'broadcast': broadcast,
    'viaActiveSession': viaActiveSession,
  });

  YqCommandResult disconnectSession() {
    _cursorLockedSynced = false;
    unawaited(videoTexture.setCursorLocked(false));
    return dispatch({'op': 'disconnect_session'});
  }

  YqCommandResult answerPin({required bool trust}) =>
      dispatch({'op': 'pin_answer', 'trust': trust});

  YqCommandResult selectDisplay(Object id) =>
      dispatch({'op': 'select_display', 'id': id});

  YqCommandResult setQualityTier(YqQualityTier tier) =>
      dispatch({'op': 'set_quality_tier', 'tier': tier.wireValue});

  YqCommandResult setPrivacyMode(bool enabled) =>
      dispatch({'op': 'set_privacy_mode', 'enabled': enabled});

  YqCommandResult setRelativeMouse(bool enabled) {
    final res = dispatch({'op': 'set_relative_mouse', 'enabled': enabled});
    final shouldLock =
        enabled &&
        res.ok &&
        _state.session.phase == YqSessionPhase.connected &&
        !_state.session.readOnly;
    _cursorLockedSynced = shouldLock;
    unawaited(videoTexture.setCursorLocked(shouldLock));
    return res;
  }

  YqCommandResult setAudio(bool enabled) =>
      dispatch({'op': 'set_audio', 'enabled': enabled});

  YqCommandResult setRemoteMute(bool muted) =>
      dispatch({'op': 'set_remote_mute', 'muted': muted});

  YqCommandResult setClipboard(bool enabled) =>
      dispatch({'op': 'set_clipboard', 'enabled': enabled});

  YqCommandResult sendShortcut(String combo) =>
      dispatch({'op': 'send_shortcut', 'combo': combo});

  YqCommandResult sendText(String text) =>
      dispatch({'op': 'send_text', 'text': text});

  // ---- Bidirectional File Transfer commands ----

  YqCommandResult fileBrowseLocal(String path) =>
      dispatch({'op': 'file_browse_local', 'path': path});

  YqCommandResult fileBackLocal() => dispatch({'op': 'file_back_local'});

  YqCommandResult fileBrowseRemote(String path) =>
      dispatch({'op': 'file_browse_remote', 'path': path});

  YqCommandResult fileBackRemote() => dispatch({'op': 'file_back_remote'});

  YqCommandResult fileMkdirRemote(String name) =>
      dispatch({'op': 'file_mkdir_remote', 'name': name});

  YqCommandResult fileSend(List<String> paths) =>
      dispatch({'op': 'file_send', 'paths': paths});

  YqCommandResult filePull(List<String> paths) =>
      dispatch({'op': 'file_pull', 'paths': paths});

  YqCommandResult fileCancel(String id) =>
      dispatch({'op': 'file_cancel', 'id': id});

  YqCommandResult fileOpenLocation([String path = '']) =>
      dispatch({'op': 'file_open_location', 'path': path});

  Future<YqCommandResult?> pickAndSendFiles() async {
    final paths = await videoTexture.pickFiles();
    if (paths.isEmpty) {
      return null;
    }
    return fileSend(paths);
  }

  // ---- Zero-JSON high-frequency input C-ABI ----

  void sendMouseMove(double nx, double ny) {
    final clampedX = nx.clamp(0.0, 1.0);
    final clampedY = ny.clamp(0.0, 1.0);
    if (_native != null) {
      _native.mouseMove(clampedX, clampedY);
    } else {
      mockMouseMoves.add((nx: clampedX, ny: clampedY));
    }
  }

  void sendMouseRel(int dx, int dy) {
    _native?.mouseRel(dx, dy);
  }

  void sendMouseButton(int button, bool down, double nx, double ny) {
    final clampedX = nx.clamp(0.0, 1.0);
    final clampedY = ny.clamp(0.0, 1.0);
    if (_native != null) {
      _native.mouseButton(button, down, clampedX, clampedY);
    } else {
      mockMouseButtons.add((
        button: button,
        down: down,
        nx: clampedX,
        ny: clampedY,
      ));
    }
  }

  void sendWheel(int dx120, int dy120, double nx, double ny) {
    final clampedX = nx.clamp(0.0, 1.0);
    final clampedY = ny.clamp(0.0, 1.0);
    if (_native != null) {
      _native.wheel(dx120, dy120, clampedX, clampedY);
    } else {
      mockWheels.add((dx120: dx120, dy120: dy120, nx: clampedX, ny: clampedY));
    }
  }

  void sendKey(int scancode, bool extended, bool down) {
    if (_native != null) {
      // Native yq_ffi_input_key applies macKeySwap on the Rust input layer.
      _native.key(scancode, extended, down);
    } else {
      var code = scancode;
      var ext = extended;
      if (_state.session.macKeySwap) {
        if (code == 0x1D && !ext) {
          code = 0x5B;
          ext = true;
        } else if (code == 0x1D && ext) {
          code = 0x5C;
          ext = true;
        } else if (code == 0x5B && ext) {
          code = 0x1D;
          ext = false;
        } else if (code == 0x5C && ext) {
          code = 0x1D;
          ext = true;
        }
      }
      mockKeys.add((scancode: code, extended: ext, down: down));
    }
  }

  void releaseAllInput() {
    if (_native != null) {
      _native.releaseAll();
    } else {
      _mockReleaseAllCount++;
    }
  }

  @override
  void dispose() {
    if (_disposed) return;
    _disposed = true;
    _pollTimer?.cancel();
    _mockSessionTimer?.cancel();
    releaseAllInput();
    unawaited(videoTexture.setCursorLocked(false));
    unawaited(videoTexture.disposeTexture());
    videoTexture.dispose();
    _native?.shutdown();
    super.dispose();
  }

  // ---- Deterministic Offline / Mock implementation ----

  static YqState _defaultMockState() {
    return const YqState(
      deviceName: 'YQ-WORKSTATION',
      deviceId: '482910635',
      deviceCode: 'A7K9M2',
      allowRemote: true,
      beingControlled: false,
      ticket: 'yq1://482910635?code=A7K9M2',
      authSummary: '验证码或弹窗确认',
      footerStatus: '离线演示模式（未加载 yq_ffi）',
      footerOnline: true,
      assistHint: '',
      serverUrl: '',
      registrationCode: '',
      lanDiscovery: true,
      discoveryStatus: '局域网 mDNS 发现已开启',
      networkStatus: '',
      networkStatusKind: YqNetworkStatusKind.none,
      machineAlias: 'YQ-WORKSTATION',
      aliasStatus: '',
      overlayShow: true,
      security: YqSecurityState(
        authCode: true,
        authPrompt: true,
        authDual: false,
        refreshMode: 0,
        passwordStatus: '',
        trustedDevices: [
          YqTrustedDevice(
            key: 'dev-studio-01',
            name: '研发主力机 MacBook Pro',
            permission: '控制桌面',
          ),
        ],
      ),
      service: YqServiceState(
        supported: true,
        installed: false,
        running: false,
        busy: false,
        state: YqServicePhase.notInstalled,
        activeDesktop: '',
        consoleSessionId: 0,
        binaryFound: true,
        statusMessage: '',
        statusKind: YqNetworkStatusKind.none,
      ),
      devices: [
        YqDeviceItem(
          id: '619204831',
          name: '设计部渲染主机',
          platform: 'Windows',
          online: true,
          controlled: false,
        ),
        YqDeviceItem(
          id: '738491205',
          name: 'CI 构建节点 Ubuntu',
          platform: 'Linux',
          online: false,
          controlled: false,
          mac: 'AA:BB:CC:DD:EE:01',
          broadcast: '255.255.255.255',
        ),
      ],
      recentDevices: [
        YqRecentDevice(
          id: '619204831',
          displayId: '619 204 831',
          name: '设计部渲染主机',
          platform: 'Windows',
          online: true,
        ),
      ],
      wolTargets: [
        YqWolTarget(
          id: '738491205',
          name: 'CI 构建节点 Ubuntu',
          mac: 'AA:BB:CC:DD:EE:01',
          broadcast: '255.255.255.255',
          online: false,
        ),
      ],
    );
  }

  YqCommandResult _handleMockDispatch(Map<String, dynamic> cmd) {
    final op = cmd['op']?.toString() ?? '';
    switch (op) {
      case 'toggle_allow_remote':
        final next = !_state.allowRemote;
        _state = _state.copyWith(
          allowRemote: next,
          assistHint: next ? '已允许远程控制本机' : '已暂停接收远程协助连接',
        );
        return const YqCommandResult(ok: true);

      case 'new_ticket':
        final code = _randomCode(6);
        _state = _state.copyWith(
          deviceCode: code,
          ticket: 'yq1://${_state.deviceId}?code=$code',
          assistHint: '已刷新临时连接票据与验证码',
        );
        return const YqCommandResult(ok: true);

      case 'disconnect_all':
        _state = _state.copyWith(
          beingControlled: false,
          assistHint: '已断开所有正在控制本机的连接',
        );
        return const YqCommandResult(ok: true);

      case 'prompt_answer':
        final action = (cmd['action'] ?? cmd['decision'] ?? 'reject')
            .toString();
        _state = _state.copyWith(
          clearPrompt: true,
          beingControlled: action == 'control' || action == 'view',
          assistHint: action == 'reject' ? '已拒绝远程协助请求' : '已授权远端会话',
        );
        return const YqCommandResult(ok: true);

      case 'parse_share_text':
        final text = (cmd['text'] ?? '').toString().trim();
        return _mockParseShareText(text);

      case 'save_alias':
        final alias = (cmd['alias'] ?? '').toString().trim();
        if (alias.isEmpty) {
          _state = _state.copyWith(aliasStatus: '设备别名不能为空');
          return const YqCommandResult(ok: false, message: '设备别名不能为空');
        }
        _state = _state.copyWith(
          machineAlias: alias,
          deviceName: alias,
          aliasStatus: '已保存设备别名：$alias',
        );
        return const YqCommandResult(ok: true, message: '已保存');

      case 'save_network':
        final serverUrl = (cmd['serverUrl'] ?? '').toString().trim();
        final regCode = (cmd['registrationCode'] ?? '').toString().trim();
        if (serverUrl.isEmpty) {
          _state = _state.copyWith(
            serverUrl: '',
            registrationCode: regCode,
            networkStatus: '已清空目录服务器地址，当前仅使用直连/局域网模式',
            networkStatusKind: YqNetworkStatusKind.info,
          );
          return const YqCommandResult(ok: true);
        }
        final uri = Uri.tryParse(serverUrl);
        final validHost =
            uri != null &&
            (uri.scheme == 'http' ||
                uri.scheme == 'https' ||
                uri.scheme == 'wss' ||
                uri.scheme == 'ws') &&
            uri.host.isNotEmpty;
        if (!validHost) {
          _state = _state.copyWith(
            serverUrl: serverUrl,
            registrationCode: regCode,
            networkStatus: '注册失败：服务器地址格式无效，请使用 https:// 或 http://',
            networkStatusKind: YqNetworkStatusKind.error,
            footerOnline: false,
            footerStatus: '目录服务器连接异常',
          );
          return const YqCommandResult(ok: false, message: '服务器地址格式无效');
        }
        if (regCode.toLowerCase() == 'invalid' || regCode == '0000') {
          _state = _state.copyWith(
            serverUrl: serverUrl,
            registrationCode: regCode,
            networkStatus: '注册被拒绝：注册码无效或已过期，请核对后重试',
            networkStatusKind: YqNetworkStatusKind.error,
            footerOnline: false,
            footerStatus: '目录注册失败',
          );
          return const YqCommandResult(ok: false, message: '注册码无效');
        }
        _state = _state.copyWith(
          serverUrl: serverUrl,
          registrationCode: regCode,
          networkStatus: '已成功注册并连接至目录服务器（${uri.host}）',
          networkStatusKind: YqNetworkStatusKind.ok,
          footerOnline: true,
          footerStatus: '已连接目录服务器',
        );
        return const YqCommandResult(ok: true, message: '注册成功');

      case 'set_lan_discovery':
        final enabled = cmd['enabled'] == true;
        _state = _state.copyWith(
          lanDiscovery: enabled,
          discoveryStatus: enabled ? '局域网 mDNS 发现已开启' : '局域网发现已关闭',
        );
        return const YqCommandResult(ok: true);

      case 'set_overlay_show':
        _state = _state.copyWith(overlayShow: cmd['show'] == true);
        return const YqCommandResult(ok: true);

      case 'save_security':
        final authCode = cmd['authCode'] == true;
        final authPrompt = cmd['authPrompt'] == true;
        final authDual = cmd['authDual'] == true;
        final refreshMode = (cmd['refreshMode'] is num)
            ? (cmd['refreshMode'] as num).toInt().clamp(0, 2)
            : 0;
        final allowTerminal = cmd.containsKey('allowTerminal')
            ? cmd['allowTerminal'] == true
            : _state.security.allowTerminal;
        final summary = authDual
            ? '验证码 + 弹窗双重验证'
            : (authCode && authPrompt)
            ? '验证码或弹窗确认'
            : authCode
            ? '仅访问验证码'
            : '仅弹窗手动同意';
        _state = _state.copyWith(
          authSummary: summary,
          security: _state.security.copyWith(
            authCode: authCode,
            authPrompt: authPrompt,
            authDual: authDual,
            refreshMode: refreshMode,
            allowTerminal: allowTerminal,
          ),
        );
        return const YqCommandResult(ok: true, message: '安全策略已更新');

      case 'generate_password':
        final pw = _randomCode(16);
        return YqCommandResult(ok: true, raw: {'ok': true, 'password': pw});

      case 'change_password':
        final pw = (cmd['password'] ?? '').toString();
        final confirm = (cmd['confirm'] ?? '').toString();
        if (pw.length < 12) {
          _state = _state.copyWith(
            security: _state.security.copyWith(passwordStatus: '密码长度至少 12 位'),
          );
          return const YqCommandResult(ok: false, message: '密码长度至少 12 位');
        }
        if (pw != confirm) {
          _state = _state.copyWith(
            security: _state.security.copyWith(passwordStatus: '两次输入的访问密码不一致'),
          );
          return const YqCommandResult(ok: false, message: '两次输入不一致');
        }
        _state = _state.copyWith(
          deviceCode: pw,
          security: _state.security.copyWith(passwordStatus: '访问密码已更新'),
        );
        return const YqCommandResult(ok: true, message: '访问密码已更新');

      case 'untrust_device':
        final key = (cmd['key'] ?? '').toString();
        final remaining = _state.security.trustedDevices
            .where((d) => d.key != key)
            .toList(growable: false);
        _state = _state.copyWith(
          security: _state.security.copyWith(trustedDevices: remaining),
        );
        return const YqCommandResult(ok: true);

      case 'connect':
        final target = (cmd['target'] ?? '').toString().trim();
        final permission = (cmd['permission'] ?? 'control').toString();
        final headlessTerminal = cmd['headlessTerminal'] == true;
        if (target.isEmpty) {
          _state = _state.copyWith(assistHint: '请输入伙伴设备 ID 或分享票据');
          return const YqCommandResult(ok: false, message: '目标不能为空');
        }
        final isReadOnly = permission == 'view';
        final terminalState = headlessTerminal
            ? (isReadOnly
                  ? const YqTerminalState(
                      phase: YqTerminalPhase.error,
                      error: '只读观摩模式不允许打开远程终端',
                    )
                  : (!_state.security.allowTerminal
                        ? const YqTerminalState(
                            phase: YqTerminalPhase.error,
                            error: '被控端已在安全设置中关闭远程终端权限',
                          )
                        : const YqTerminalState(
                            phase: YqTerminalPhase.open,
                            termId: 1,
                            shell: 'PowerShell',
                            output: 'YQdesk 加密远程终端已连接 (PowerShell UTF-8)\nPS C:\\Users\\Remote> ',
                            outputSeq: 1,
                          )))
            : const YqTerminalState();
        _state = _state.copyWith(
          assistHint: '',
          session: YqSessionState(
            phase: YqSessionPhase.connected,
            peerLabel: target,
            notice: headlessTerminal ? '已进入轻量免桌面终端模式' : '离线演示会话',
            readOnly: isReadOnly,
            signal: YqSignalLevel.good,
            sessionTime: '00:01',
            hudTelemetry: '60 fps · 14 ms · H.265 DXGI',
            hudRelay: false,
            width: 1920,
            height: 1080,
            frameSeq: 1,
            rttMs: 14,
            fps: 60,
            bitrateKbps: 8000,
            qualityTier: YqQualityTier.hd,
            qualitySupported: true,
            privacyMode: false,
            privacySupported: !isReadOnly,
            fileSupported: !isReadOnly,
            headlessTerminal: headlessTerminal,
            touchMode: YqTouchMode.pointer,
            macKeySwap: false,
            terminalSupported: !isReadOnly,
            terminal: terminalState,
            fileTransfer: const YqFileTransferState(
              receiveDir: r'C:\Users\Demo\Downloads\YQdesk',
              localPath: r'C:\Users\Demo\Desktop',
              localCanBack: true,
              localEntries: [
                YqFileEntry(
                  name: '项目资料',
                  path: r'C:\Users\Demo\Desktop\项目资料',
                  isDir: true,
                ),
                YqFileEntry(
                  name: '架构说明.pdf',
                  path: r'C:\Users\Demo\Desktop\架构说明.pdf',
                  size: 2457600,
                  modifiedMs: 1735000000000,
                ),
              ],
              remotePath: r'C:\Users\Remote\Desktop',
              remoteCanBack: true,
              remoteEntries: [
                YqFileEntry(
                  name: '渲染导出',
                  path: r'C:\Users\Remote\Desktop\渲染导出',
                  isDir: true,
                ),
                YqFileEntry(
                  name: 'demo_preview.mp4',
                  path: r'C:\Users\Remote\Desktop\demo_preview.mp4',
                  size: 18874368,
                  modifiedMs: 1735000000000,
                ),
              ],
            ),
            clipboardOn: true,
            audioOn: true,
            remoteMuted: false,
            displays: const [
              YqDisplayInfo(
                rawId: 0,
                name: '主显示器 1 (1920×1080)',
                width: 1920,
                height: 1080,
                primary: true,
                active: true,
              ),
              YqDisplayInfo(
                rawId: 1,
                name: '扩展显示器 2 (2560×1440)',
                width: 2560,
                height: 1440,
                primary: false,
                active: false,
              ),
            ],
          ),
        );
        return const YqCommandResult(ok: true);

      case 'disconnect_session':
        _state = _state.copyWith(session: const YqSessionState());
        return const YqCommandResult(ok: true);

      case 'pin_answer':
        final trust = cmd['trust'] == true;
        if (trust) {
          _state = _state.copyWith(
            session: _state.session.copyWith(
              clearPinAlert: true,
              phase: YqSessionPhase.connected,
            ),
          );
        } else {
          _state = _state.copyWith(session: const YqSessionState());
        }
        return const YqCommandResult(ok: true);

      case 'select_display':
        final targetId = cmd['id']?.toString();
        final updatedDisplays = _state.session.displays
            .map((d) => d.copyWith(active: d.idLabel == targetId))
            .toList(growable: false);
        _state = _state.copyWith(
          session: _state.session.copyWith(displays: updatedDisplays),
        );
        return const YqCommandResult(ok: true);

      case 'set_quality_tier':
        if (!_state.session.qualitySupported) {
          return const YqCommandResult(ok: false, message: '远端暂不支持画质切换');
        }
        final tier = YqQualityTier.fromWire(cmd['tier']);
        final targetBitrate = switch (tier) {
          YqQualityTier.smooth => 4000,
          YqQualityTier.hd => 8000,
          YqQualityTier.original => _state.session.hudRelay ? 20000 : 24000,
        };
        _state = _state.copyWith(
          session: _state.session.copyWith(
            qualityTier: tier,
            bitrateKbps: targetBitrate,
          ),
        );
        return const YqCommandResult(ok: true);

      case 'set_privacy_mode':
        final enabled = cmd['enabled'] == true;
        if (_state.session.readOnly || !_state.session.privacySupported) {
          return const YqCommandResult(ok: false, message: '当前会话不支持隐私屏');
        }
        _state = _state.copyWith(
          session: _state.session.copyWith(
            privacyMode: enabled,
            remoteMuted: enabled ? true : _state.session.remoteMuted,
          ),
        );
        return const YqCommandResult(ok: true);

      case 'set_relative_mouse':
        final enabled = cmd['enabled'] == true;
        if (enabled && _state.session.readOnly) {
          return const YqCommandResult(ok: false, message: '仅观看模式下不可开启游戏鼠标');
        }
        _state = _state.copyWith(
          session: _state.session.copyWith(relativeMouse: enabled),
        );
        return const YqCommandResult(ok: true);

      case 'set_audio':
        _state = _state.copyWith(
          session: _state.session.copyWith(audioOn: cmd['enabled'] == true),
        );
        return const YqCommandResult(ok: true);

      case 'set_remote_mute':
        _state = _state.copyWith(
          session: _state.session.copyWith(remoteMuted: cmd['muted'] == true),
        );
        return const YqCommandResult(ok: true);

      case 'set_clipboard':
        _state = _state.copyWith(
          session: _state.session.copyWith(clipboardOn: cmd['enabled'] == true),
        );
        return const YqCommandResult(ok: true);

      case 'set_video_paused':
        final paused = cmd['paused'] == true;
        _state = _state.copyWith(
          session: _state.session.copyWith(
            headlessTerminal: paused,
            notice: paused ? '已暂停视频流（免桌面终端）' : '已开启远程桌面视频流',
          ),
        );
        return const YqCommandResult(ok: true);

      case 'set_touch_mode':
        final mode = YqTouchMode.fromWire(cmd['mode']);
        _state = _state.copyWith(
          session: _state.session.copyWith(touchMode: mode),
        );
        return const YqCommandResult(ok: true);

      case 'set_mac_key_swap':
        final enabled = cmd['enabled'] == true;
        _state = _state.copyWith(
          session: _state.session.copyWith(macKeySwap: enabled),
        );
        return const YqCommandResult(ok: true);

      case 'terminal_open':
        if (_state.session.readOnly) {
          _state = _state.copyWith(
            session: _state.session.copyWith(
              terminal: _state.session.terminal.copyWith(
                phase: YqTerminalPhase.error,
                error: '只读观摩模式不允许打开远程终端',
              ),
            ),
          );
          return const YqCommandResult(ok: false, message: '只读观摩模式不允许打开远程终端');
        }
        if (!_state.security.allowTerminal) {
          _state = _state.copyWith(
            session: _state.session.copyWith(
              terminal: _state.session.terminal.copyWith(
                phase: YqTerminalPhase.error,
                error: '被控端已在安全设置中关闭远程终端权限',
              ),
            ),
          );
          return const YqCommandResult(
            ok: false,
            message: '被控端已在安全设置中关闭远程终端权限',
          );
        }
        final prevTerm = _state.session.terminal;
        _state = _state.copyWith(
          session: _state.session.copyWith(
            terminalSupported: true,
            terminal: YqTerminalState(
              phase: YqTerminalPhase.open,
              termId: prevTerm.termId + 1,
              shell: 'PowerShell',
              output:
                  'YQdesk 加密远程终端已连接 (PowerShell UTF-8)\nPS C:\\Users\\Remote> ',
              outputSeq: prevTerm.outputSeq + 1,
              exitCode: 0,
              error: '',
            ),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'terminal_input':
        final data = (cmd['data'] ?? '').toString();
        final term = _state.session.terminal;
        if (term.phase != YqTerminalPhase.open) {
          return const YqCommandResult(ok: false, message: '终端未处于打开状态');
        }
        if (data == '\x03') {
          _state = _state.copyWith(
            session: _state.session.copyWith(
              terminal: term.copyWith(
                output: '${term.output}^C\nPS C:\\Users\\Remote> ',
                outputSeq: term.outputSeq + 1,
              ),
            ),
          );
          return const YqCommandResult(ok: true);
        }
        final trimmed = data.trim();
        if (trimmed == 'exit') {
          _state = _state.copyWith(
            session: _state.session.copyWith(
              terminal: term.copyWith(
                phase: YqTerminalPhase.exited,
                exitCode: 0,
                output: '${term.output}exit\n[进程已退出，退出码 0]\n',
                outputSeq: term.outputSeq + 1,
              ),
            ),
          );
          return const YqCommandResult(ok: true);
        }
        final reply = trimmed.isEmpty
            ? '\nPS C:\\Users\\Remote> '
            : '$trimmed\n[mock] executed: $trimmed\nPS C:\\Users\\Remote> ';
        _state = _state.copyWith(
          session: _state.session.copyWith(
            terminal: term.copyWith(
              output: '${term.output}$reply',
              outputSeq: term.outputSeq + 1,
            ),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'terminal_clear':
        final term = _state.session.terminal;
        _state = _state.copyWith(
          session: _state.session.copyWith(
            terminal: term.copyWith(output: '', outputSeq: term.outputSeq + 1),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'terminal_close':
        _state = _state.copyWith(
          session: _state.session.copyWith(
            terminal: _state.session.terminal.copyWith(
              phase: YqTerminalPhase.closed,
            ),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'wol_bind':
        final id = (cmd['id'] ?? '').toString().trim();
        final name = (cmd['name'] ?? '').toString().trim();
        final rawMac = (cmd['mac'] ?? '').toString().trim();
        final broadcast = (cmd['broadcast'] ?? '').toString().trim();
        final normalizedMac = _normalizeMac(rawMac);
        if (id.isEmpty || normalizedMac == null) {
          return const YqCommandResult(
            ok: false,
            message: 'MAC 地址格式无效，请输入如 AA:BB:CC:DD:EE:FF',
          );
        }
        final updatedDevices = _state.devices
            .map(
              (d) => d.id == id
                  ? d.copyWith(mac: normalizedMac, broadcast: broadcast)
                  : d,
            )
            .toList(growable: false);
        final updatedRecent = _state.recentDevices
            .map(
              (d) => d.id == id
                  ? d.copyWith(mac: normalizedMac, broadcast: broadcast)
                  : d,
            )
            .toList(growable: false);
        final matchingDev = updatedDevices.where((d) => d.id == id).firstOrNull;
        final target = YqWolTarget(
          id: id,
          name: name.isNotEmpty ? name : (matchingDev?.name ?? id),
          mac: normalizedMac,
          broadcast: broadcast,
          online: matchingDev?.online ?? false,
        );
        final nextTargets = [
          ..._state.wolTargets.where((t) => t.id != id),
          target,
        ];
        _state = _state.copyWith(
          devices: updatedDevices,
          recentDevices: updatedRecent,
          wolTargets: nextTargets,
        );
        return YqCommandResult(ok: true, message: '已绑定 MAC：$normalizedMac');

      case 'wol_unbind':
        final id = (cmd['id'] ?? '').toString().trim();
        final updatedDevices = _state.devices
            .map((d) => d.id == id ? d.copyWith(mac: '', broadcast: '') : d)
            .toList(growable: false);
        final updatedRecent = _state.recentDevices
            .map((d) => d.id == id ? d.copyWith(mac: '', broadcast: '') : d)
            .toList(growable: false);
        final nextTargets = _state.wolTargets
            .where((t) => t.id != id)
            .toList(growable: false);
        _state = _state.copyWith(
          devices: updatedDevices,
          recentDevices: updatedRecent,
          wolTargets: nextTargets,
        );
        return const YqCommandResult(ok: true, message: '已解除 MAC 绑定');

      case 'wol_wake':
        final id = (cmd['id'] ?? '').toString().trim();
        var rawMac = (cmd['mac'] ?? '').toString().trim();
        final viaSession = cmd['viaActiveSession'] == true;
        if (rawMac.isEmpty && id.isNotEmpty) {
          final found =
              _state.wolTargets.where((t) => t.id == id).firstOrNull?.mac ??
              _state.devices.where((d) => d.id == id).firstOrNull?.mac ??
              '';
          rawMac = found;
        }
        final normalizedMac = _normalizeMac(rawMac);
        if (normalizedMac == null) {
          return const YqCommandResult(
            ok: false,
            message: 'MAC 地址格式无效，无法发送 WOL 魔术包',
          );
        }
        if (viaSession && !_state.session.isActive) {
          return const YqCommandResult(
            ok: false,
            message: '当前没有活跃远控会话，无法代发唤醒包',
          );
        }
        return YqCommandResult(
          ok: true,
          message: viaSession
              ? '已通过当前远控会话节点代发 WOL 魔术包（$normalizedMac）'
              : '已向局域网广播 WOL 魔术包（$normalizedMac）',
        );

      case 'file_browse_local':
        final path = (cmd['path'] ?? '').toString();
        final ft = _state.session.fileTransfer;
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(
              localPath: path.isNotEmpty ? path : ft.localPath,
              localError: '',
            ),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'file_back_local':
        final ft = _state.session.fileTransfer;
        final parent = _mockParentDir(ft.localPath);
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(
              localPath: parent,
              localCanBack: parent.contains(r'\') && parent.length > 3,
              localError: '',
            ),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'file_browse_remote':
        final path = (cmd['path'] ?? '').toString();
        final ft = _state.session.fileTransfer;
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(
              remotePath: path.isNotEmpty ? path : ft.remotePath,
              remoteLoading: false,
              remoteError: '',
            ),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'file_back_remote':
        final ft = _state.session.fileTransfer;
        final parent = _mockParentDir(ft.remotePath);
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(
              remotePath: parent,
              remoteCanBack: parent.contains(r'\') && parent.length > 3,
              remoteLoading: false,
              remoteError: '',
            ),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'file_mkdir_remote':
        final name = (cmd['name'] ?? '').toString().trim();
        if (name.isEmpty) {
          return const YqCommandResult(ok: false, message: '文件夹名称不能为空');
        }
        final ft = _state.session.fileTransfer;
        final base = ft.remotePath.isEmpty ? r'C:\' : ft.remotePath;
        final sep = base.endsWith(r'\') ? '' : r'\';
        final nextEntries = [
          YqFileEntry(name: name, path: '$base$sep$name', isDir: true),
          ...ft.remoteEntries,
        ];
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(
              remoteEntries: nextEntries,
              remoteError: '',
            ),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'file_send':
        if (_state.session.readOnly || !_state.session.fileSupported) {
          return const YqCommandResult(ok: false, message: '当前会话不支持文件传输');
        }
        final rawPaths = cmd['paths'];
        final paths = rawPaths is List
            ? rawPaths
                  .map((e) => e.toString())
                  .where((p) => p.isNotEmpty)
                  .toList()
            : const <String>[];
        if (paths.isEmpty) {
          return const YqCommandResult(ok: false, message: '未选择文件');
        }
        final ft = _state.session.fileTransfer;
        final added = <YqTransferItem>[];
        for (var i = 0; i < paths.length; i++) {
          final p = paths[i];
          final name = p.split(RegExp(r'[\\/]')).last;
          added.add(
            YqTransferItem(
              id: 'mock-send-${ft.transfers.length + i + 1}',
              name: name.isNotEmpty ? name : p,
              direction: YqTransferDirection.send,
              state: YqTransferState.transferring,
              stateLabel: '传输中',
              size: 1024 * 1024,
              doneBytes: 512 * 1024,
              progress: 0.5,
              localPath: p,
              canCancel: true,
            ),
          );
        }
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(transfers: [...added, ...ft.transfers]),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'file_pull':
        if (_state.session.readOnly || !_state.session.fileSupported) {
          return const YqCommandResult(ok: false, message: '当前会话不支持文件传输');
        }
        final rawPaths = cmd['paths'];
        final paths = rawPaths is List
            ? rawPaths
                  .map((e) => e.toString())
                  .where((p) => p.isNotEmpty)
                  .toList()
            : const <String>[];
        if (paths.isEmpty) {
          return const YqCommandResult(ok: false, message: '未选择文件');
        }
        final ft = _state.session.fileTransfer;
        final added = <YqTransferItem>[];
        for (var i = 0; i < paths.length; i++) {
          final p = paths[i];
          final name = p.split(RegExp(r'[\\/]')).last;
          added.add(
            YqTransferItem(
              id: 'mock-recv-${ft.transfers.length + i + 1}',
              name: name.isNotEmpty ? name : p,
              direction: YqTransferDirection.recv,
              state: YqTransferState.transferring,
              stateLabel: '传输中',
              size: 2048 * 1024,
              doneBytes: 512 * 1024,
              progress: 0.25,
              localPath: ft.receiveDir,
              canCancel: true,
            ),
          );
        }
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(transfers: [...added, ...ft.transfers]),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'file_cancel':
        final id = (cmd['id'] ?? '').toString();
        final ft = _state.session.fileTransfer;
        final updated = ft.transfers
            .map(
              (t) => t.id == id
                  ? t.copyWith(
                      state: YqTransferState.failed,
                      stateLabel: '已取消',
                      error: '用户已取消传输',
                      canCancel: false,
                    )
                  : t,
            )
            .toList(growable: false);
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(transfers: updated),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'file_open_location':
        return const YqCommandResult(ok: true);

      case 'service_install':
      case 'service_uninstall':
      case 'service_start':
      case 'service_stop':
      case 'service_sync':
        return _handleMockServiceOp(op);

      case 'send_shortcut':
      case 'send_text':
        return const YqCommandResult(ok: true);

      default:
        return YqCommandResult(ok: false, message: '未知指令：$op');
    }
  }

  YqCommandResult _handleMockServiceOp(String op) {
    final svc = _state.service;
    if (!svc.supported) {
      const msg = '当前系统不支持 Windows 无人值守系统服务';
      _state = _state.copyWith(
        service: svc.copyWith(
          statusMessage: msg,
          statusKind: YqNetworkStatusKind.error,
        ),
      );
      return const YqCommandResult(ok: false, message: msg);
    }
    if (svc.busy) {
      return const YqCommandResult(ok: false, message: '系统服务操作正在执行中，请稍候');
    }
    if (!svc.binaryFound) {
      const msg = '未检测到同目录 yq-service.exe 服务组件，请确认安装文件完整';
      _state = _state.copyWith(
        service: svc.copyWith(
          statusMessage: msg,
          statusKind: YqNetworkStatusKind.error,
        ),
      );
      return const YqCommandResult(ok: false, message: msg);
    }

    switch (op) {
      case 'service_install':
        const msg = '无人值守系统服务已安装并启动，已继承当前设备 ID 与访问密码';
        _state = _state.copyWith(
          service: svc.copyWith(
            installed: true,
            running: true,
            busy: false,
            state: YqServicePhase.running,
            activeDesktop: 'Default',
            consoleSessionId: 1,
            statusMessage: msg,
            statusKind: YqNetworkStatusKind.ok,
          ),
        );
        return const YqCommandResult(ok: true, message: msg);

      case 'service_sync':
        if (!svc.installed) {
          const msg = '系统服务尚未安装，请先一键安装并启动服务';
          _state = _state.copyWith(
            service: svc.copyWith(
              statusMessage: msg,
              statusKind: YqNetworkStatusKind.error,
            ),
          );
          return const YqCommandResult(ok: false, message: msg);
        }
        const msg = '已将当前设备配置、访问密码与可信设备同步到系统服务';
        _state = _state.copyWith(
          service: svc.copyWith(
            statusMessage: msg,
            statusKind: YqNetworkStatusKind.ok,
          ),
        );
        return const YqCommandResult(ok: true, message: msg);

      case 'service_stop':
        if (!svc.installed) {
          const msg = '系统服务尚未安装';
          _state = _state.copyWith(
            service: svc.copyWith(
              statusMessage: msg,
              statusKind: YqNetworkStatusKind.error,
            ),
          );
          return const YqCommandResult(ok: false, message: msg);
        }
        const msg = '无人值守系统服务已停止，已自动恢复便携模式被控监听';
        _state = _state.copyWith(
          service: svc.copyWith(
            installed: true,
            running: false,
            busy: false,
            state: YqServicePhase.stopped,
            activeDesktop: '',
            consoleSessionId: 0,
            statusMessage: msg,
            statusKind: YqNetworkStatusKind.info,
          ),
        );
        return const YqCommandResult(ok: true, message: msg);

      case 'service_start':
        if (!svc.installed) {
          const msg = '系统服务尚未安装，请先一键安装并启动服务';
          _state = _state.copyWith(
            service: svc.copyWith(
              statusMessage: msg,
              statusKind: YqNetworkStatusKind.error,
            ),
          );
          return const YqCommandResult(ok: false, message: msg);
        }
        const msg = '无人值守系统服务已启动，已开启 UAC 与锁屏穿透';
        _state = _state.copyWith(
          service: svc.copyWith(
            installed: true,
            running: true,
            busy: false,
            state: YqServicePhase.running,
            activeDesktop: 'Default',
            consoleSessionId: 1,
            statusMessage: msg,
            statusKind: YqNetworkStatusKind.ok,
          ),
        );
        return const YqCommandResult(ok: true, message: msg);

      case 'service_uninstall':
        if (!svc.installed) {
          const msg = '系统服务当前未安装';
          _state = _state.copyWith(
            service: svc.copyWith(
              statusMessage: msg,
              statusKind: YqNetworkStatusKind.info,
            ),
          );
          return const YqCommandResult(ok: true, message: msg);
        }
        const msg = '无人值守系统服务已卸载，已恢复免安装绿色便携模式';
        _state = _state.copyWith(
          service: svc.copyWith(
            installed: false,
            running: false,
            busy: false,
            state: YqServicePhase.notInstalled,
            activeDesktop: '',
            consoleSessionId: 0,
            statusMessage: msg,
            statusKind: YqNetworkStatusKind.info,
          ),
        );
        return const YqCommandResult(ok: true, message: msg);

      default:
        return YqCommandResult(ok: false, message: '未知指令：$op');
    }
  }

  YqCommandResult _mockParseShareText(String text) {
    if (text.isEmpty) {
      return const YqCommandResult(ok: false);
    }
    if (text.startsWith('YQ1.')) {
      return YqCommandResult(
        ok: true,
        raw: {'ok': true, 'id': text, 'code': '', 'isTicket': true},
      );
    }
    if (text.startsWith('yq1://')) {
      final uri = Uri.tryParse(text);
      if (uri != null && uri.host.isNotEmpty) {
        return YqCommandResult(
          ok: true,
          raw: {
            'ok': true,
            'id': uri.host,
            'code': uri.queryParameters['code'] ?? '',
            'isTicket': true,
          },
        );
      }
    }

    final idMatch = RegExp(
      r'(?:设备\s*ID|ID|伙伴\s*ID)\s*[:：]\s*([0-9][0-9\s-]{5,})',
      caseSensitive: false,
    ).firstMatch(text);
    final codeMatch = RegExp(
      r'(?:验证码|密码|访问码|code)\s*[:：]\s*([A-Za-z0-9]{4,16})',
      caseSensitive: false,
    ).firstMatch(text);

    if (idMatch != null || codeMatch != null) {
      final rawId = idMatch?.group(1)?.replaceAll(RegExp(r'[\s-]+'), '') ?? '';
      final rawCode = codeMatch?.group(1)?.trim() ?? '';
      if (rawId.isNotEmpty || rawCode.isNotEmpty) {
        return YqCommandResult(
          ok: true,
          raw: {'ok': true, 'id': rawId, 'code': rawCode, 'isTicket': false},
        );
      }
    }
    return const YqCommandResult(ok: false);
  }

  static String _mockParentDir(String path) {
    final trimmed = path.replaceAll(RegExp(r'[\\/]+$'), '');
    final idx = trimmed.lastIndexOf(RegExp(r'[\\/]'));
    if (idx <= 0) return trimmed;
    final parent = trimmed.substring(0, idx);
    return parent.endsWith(':') ? '$parent\\' : parent;
  }

  static String? _normalizeMac(String raw) {
    final cleaned = raw.replaceAll(RegExp(r'[:\-\.\s]'), '').toUpperCase();
    if (!RegExp(r'^[0-9A-F]{12}$').hasMatch(cleaned)) {
      return null;
    }
    return List.generate(
      6,
      (i) => cleaned.substring(i * 2, i * 2 + 2),
    ).join(':');
  }

  static String _randomCode(int length) {
    const alphabet = '23456789ABCDEFGHJKLMNPQRSTUVWXYZ';
    final rng = Random();
    return List.generate(
      length,
      (_) => alphabet[rng.nextInt(alphabet.length)],
    ).join();
  }
}
