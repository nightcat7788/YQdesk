import 'dart:async';
import 'dart:convert';
import 'dart:ffi' as ffi;
import 'dart:io';
import 'dart:math';

import 'package:ffi/ffi.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import '../models/yq_state.dart';

export '../models/yq_state.dart' show YqActionResult;

// ---- Native C-ABI typedefs matching crates/yq-ffi ----

typedef _YqInitNative = ffi.Int32 Function(ffi.Pointer<Utf8> dataDir);
typedef _YqInitDart = int Function(ffi.Pointer<Utf8> dataDir);

typedef _YqShutdownNative = ffi.Void Function();
typedef _YqShutdownDart = void Function();

typedef _YqGetStateNative = ffi.Pointer<Utf8> Function();
typedef _YqGetStateDart = ffi.Pointer<Utf8> Function();

typedef _YqGetStateSinceNative =
    ffi.Pointer<Utf8> Function(
      ffi.Uint64 lastRevision,
      ffi.Pointer<ffi.Uint64> outRevision,
    );
typedef _YqGetStateSinceDart =
    ffi.Pointer<Utf8> Function(
      int lastRevision,
      ffi.Pointer<ffi.Uint64> outRevision,
    );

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

typedef _YqGamepadNative = ffi.Void Function(
  ffi.Uint8 padIndex,
  ffi.Uint16 buttons,
  ffi.Uint8 leftTrigger,
  ffi.Uint8 rightTrigger,
  ffi.Int16 thumbLx,
  ffi.Int16 thumbLy,
  ffi.Int16 thumbRx,
  ffi.Int16 thumbRy,
);
typedef _YqGamepadDart = void Function(
  int padIndex,
  int buttons,
  int leftTrigger,
  int rightTrigger,
  int thumbLx,
  int thumbLy,
  int thumbRx,
  int thumbRy,
);

class _YqNativeBindings {
  _YqNativeBindings(ffi.DynamicLibrary lib)
    : init = lib.lookupFunction<_YqInitNative, _YqInitDart>('yq_ffi_init'),
      shutdown = lib.lookupFunction<_YqShutdownNative, _YqShutdownDart>(
        'yq_ffi_shutdown',
      ),
      getStateJson = lib.lookupFunction<_YqGetStateNative, _YqGetStateDart>(
        'yq_ffi_get_state_json',
      ),
      getStateJsonSince = _tryLookupGetStateSince(lib),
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
      ),
      gamepad = _tryLookupGamepad(lib);

  static _YqGamepadDart? _tryLookupGamepad(ffi.DynamicLibrary lib) {
    try {
      return lib.lookupFunction<_YqGamepadNative, _YqGamepadDart>(
        'yq_ffi_input_gamepad',
      );
    } catch (_) {
      return null;
    }
  }

  static _YqGetStateSinceDart? _tryLookupGetStateSince(ffi.DynamicLibrary lib) {
    try {
      return lib.lookupFunction<_YqGetStateSinceNative, _YqGetStateSinceDart>(
        'yq_ffi_get_state_json_since',
      );
    } catch (_) {
      return null;
    }
  }

  final _YqInitDart init;
  final _YqShutdownDart shutdown;
  final _YqGetStateDart getStateJson;
  final _YqGetStateSinceDart? getStateJsonSince;
  final _YqDispatchDart dispatchJson;
  final _YqFreeStringDart freeString;
  final _YqMouseMoveDart mouseMove;
  final _YqMouseRelDart mouseRel;
  final _YqMouseButtonDart mouseButton;
  final _YqWheelDart wheel;
  final _YqKeyDart key;
  final _YqReleaseAllDart releaseAll;
  final _YqGamepadDart? gamepad;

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
  final StreamController<void> _cursorUnlockedController =
      StreamController<void>.broadcast();
  bool _nativeRawMouseActive = false;
  bool _disposed = false;

  /// Whether native Win32 `WM_INPUT` raw mouse capture is currently forwarding
  /// relative deltas directly to `yq_ffi.dll` on the C++ runner thread.
  bool get nativeRawMouseActive => _nativeRawMouseActive;

  /// Emits lists of UTF-8 file paths dropped onto the native top-level window.
  Stream<List<String>> get onFilesDropped => _droppedFilesController.stream;

  /// Emits when Win32 focus loss automatically unlocks `ClipCursor`/`WM_INPUT`.
  Stream<void> get onCursorUnlocked => _cursorUnlockedController.stream;

  /// Test helper allowing widget tests to simulate native OS file drops.
  @visibleForTesting
  void emitDroppedFilesForTest(List<String> paths) {
    if (!_disposed && paths.isNotEmpty) {
      _droppedFilesController.add(List<String>.unmodifiable(paths));
    }
  }

  /// Test helper simulating a native Win32 focus-loss cursor unlock callback.
  @visibleForTesting
  void emitCursorUnlockedForTest() {
    _nativeRawMouseActive = false;
    if (!_disposed) {
      _cursorUnlockedController.add(null);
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
    if (call.method == 'onCursorUnlocked') {
      _nativeRawMouseActive = false;
      if (!_disposed) {
        _cursorUnlockedController.add(null);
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

  Future<bool> setBorderless(bool enabled) async {
    try {
      final result = await _channel.invokeMethod<dynamic>(
        'setBorderless',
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
    if (!locked) {
      _nativeRawMouseActive = false;
    }
    try {
      final result = await _channel.invokeMethod<dynamic>(
        'setCursorLocked',
        <String, dynamic>{'locked': locked},
      );
      if (!locked) {
        _nativeRawMouseActive = false;
        return false;
      }
      if (result is Map) {
        final ok = result['locked'] == true;
        _nativeRawMouseActive = ok && result['rawInput'] != false;
        return ok;
      }
      final ok = result == true;
      _nativeRawMouseActive = ok;
      return ok;
    } on MissingPluginException {
      _nativeRawMouseActive = false;
      return locked;
    } on PlatformException {
      _nativeRawMouseActive = false;
      return locked;
    }
  }

  void dispose() {
    if (_disposed) return;
    _disposed = true;
    _nativeRawMouseActive = false;
    _channel.setMethodCallHandler(null);
    unawaited(_droppedFilesController.close());
    unawaited(_cursorUnlockedController.close());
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
    _cursorUnlockedSub = videoTexture.onCursorUnlocked.listen((_) {
      if (_disposed) return;
      _cursorLockedSynced = false;
      _nativeRawMouseActive = false;
      if (_state.session.relativeMouse) {
        setRelativeMouse(false);
      } else {
        notifyListeners();
      }
    });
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
        final dirPtr = dataDir != null
            ? dataDir.toNativeUtf8(allocator: calloc)
            : ffi.nullptr;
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
  StreamSubscription<void>? _cursorUnlockedSub;
  Timer? _pollTimer;
  Timer? _mockSessionTimer;
  YqState _state;
  bool _isLoading;
  bool _disposed = false;
  bool _cursorLockedSynced = false;
  bool _nativeRawMouseActive = false;
  bool _hadBlockingModal = false;
  bool _refreshingFromNative = false;
  int _cursorLockSeq = 0;
  int _sessionEpoch = 0;
  bool _appliedDefaultsForSession = false;
  int _mockReleaseAllCount = 0;
  bool _mockServerExplicitlyCleared = false;
  YqColorMode _defaultColorMode = YqColorMode.yuv420;
  int _defaultTargetFps = 60;
  bool _defaultGamepadAutoEnable = false;

  YqColorMode get defaultColorMode => _defaultColorMode;
  int get defaultTargetFps => _defaultTargetFps;
  bool get defaultGamepadAutoEnable => _defaultGamepadAutoEnable;

  void setDefaultStreamPreferences({
    YqColorMode? colorMode,
    int? targetFps,
    bool? gamepadAutoEnable,
  }) {
    if (colorMode != null) _defaultColorMode = colorMode;
    if (targetFps != null &&
        (targetFps == 60 || targetFps == 120 || targetFps == 144)) {
      _defaultTargetFps = targetFps;
    }
    if (gamepadAutoEnable != null) {
      _defaultGamepadAutoEnable = gamepadAutoEnable;
    }
    notifyListeners();
  }

  @visibleForTesting
  final List<({double nx, double ny})> mockMouseMoves = [];
  @visibleForTesting
  final List<({int dx, int dy})> mockMouseRels = [];
  @visibleForTesting
  final List<({int button, bool down, double nx, double ny})> mockMouseButtons =
      [];
  @visibleForTesting
  final List<({int dx120, int dy120, double nx, double ny})> mockWheels = [];
  @visibleForTesting
  final List<({int scancode, bool extended, bool down})> mockKeys = [];
  @visibleForTesting
  final List<
    ({
      int padIndex,
      int buttons,
      int leftTrigger,
      int rightTrigger,
      int thumbLx,
      int thumbLy,
      int thumbRx,
      int thumbRy,
    })
  >
  mockGamepads = [];

  YqState get state => _state;
  bool get isNative => _native != null;
  bool get isLoading => _isLoading;
  bool get nativeRawMouseActive => _nativeRawMouseActive;
  int get mockReleaseAllCount => _mockReleaseAllCount;
  Stream<List<String>> get onFilesDropped => videoTexture.onFilesDropped;

  @visibleForTesting
  void clearMockInputLogs() {
    mockMouseMoves.clear();
    mockMouseRels.clear();
    mockMouseButtons.clear();
    mockWheels.clear();
    mockKeys.clear();
    mockGamepads.clear();
    mockSentTexts.clear();
    mockDispatchedCommands.clear();
  }

  final List<String> mockSentTexts = <String>[];
  int _lastNativeRevision = 0;
  String _lastConnectTarget = '';
  String _lastConnectPermission = 'control';
  bool _lastConnectHeadlessTerminal = false;
  bool _lastConnectHeadlessFiles = false;
  String get lastConnectTarget => _lastConnectTarget;
  @visibleForTesting
  final List<Map<String, dynamic>> mockDispatchedCommands = [];
  @visibleForTesting
  String? mockLastConnectTarget;
  @visibleForTesting
  String? mockLastConnectCode;
  @visibleForTesting
  bool mockLastConnectHeadless = false;
  @visibleForTesting
  bool mockLastConnectHeadlessFiles = false;

  Future<void> unlockCursor() {
    _cursorLockedSynced = false;
    return _applyNativeCursorLock(false);
  }

  Future<void> _applyNativeCursorLock(bool shouldLock) async {
    final seq = ++_cursorLockSeq;
    if (!shouldLock && _nativeRawMouseActive) {
      _nativeRawMouseActive = false;
      if (!_disposed) {
        notifyListeners();
      }
    }
    final lockedResult = await videoTexture.setCursorLocked(shouldLock);
    if (_disposed || seq != _cursorLockSeq) return;
    if (shouldLock && !lockedResult) {
      _cursorLockedSynced = false;
    }
    final nextActive =
        shouldLock &&
        lockedResult &&
        _cursorLockedSynced &&
        videoTexture.nativeRawMouseActive;
    if (_nativeRawMouseActive != nextActive) {
      _nativeRawMouseActive = nextActive;
      notifyListeners();
    }
  }

  void _updateSessionEpoch(YqSessionState prev, YqSessionState next) {
    if (prev.isActive != next.isActive ||
        (next.isActive && prev.peerLabel != next.peerLabel)) {
      _sessionEpoch++;
    }
  }

  void _syncCursorLockFromState({bool forceUnlock = false}) {
    final session = _state.session;
    final hasBlockingModal =
        _state.prompt != null || session.pinAlert != null;
    final enteredBlockingModal = hasBlockingModal && !_hadBlockingModal;
    _hadBlockingModal = hasBlockingModal;

    final shouldLock =
        !forceUnlock &&
        !hasBlockingModal &&
        session.isActive &&
        session.phase == YqSessionPhase.connected &&
        session.relativeMouse &&
        !session.headlessTerminal &&
        !session.headlessFiles &&
        !session.readOnly;
    if (enteredBlockingModal) {
      releaseAllInput();
    }
    if (!shouldLock &&
        (_cursorLockedSynced || forceUnlock || enteredBlockingModal)) {
      _cursorLockedSynced = false;
      unawaited(_applyNativeCursorLock(false));
    } else if (shouldLock && !_cursorLockedSynced) {
      _cursorLockedSynced = true;
      unawaited(_applyNativeCursorLock(true));
    }
  }

  void setMockState(YqState next, {bool? isLoading}) {
    final prevSession = _state.session;
    final prevPhase = prevSession.phase;
    _state = next;
    _updateSessionEpoch(prevSession, _state.session);
    if (isLoading != null) {
      _isLoading = isLoading;
    }
    _syncCursorLockFromState();
    _applyDefaultStreamPreferencesIfConnected(prevPhase);
    notifyListeners();
  }

  void refresh() {
    if (_native != null) {
      dispatch({'op': 'refresh_devices'});
    } else {
      notifyListeners();
    }
  }

  void _refreshFromNative() {
    final native = _native;
    if (native == null || _disposed || _refreshingFromNative) return;
    _refreshingFromNative = true;

    try {
      ffi.Pointer<Utf8> ptr = ffi.nullptr;
      int nextRevision = _lastNativeRevision;
      final sinceFn = native.getStateJsonSince;
      if (sinceFn != null) {
        final revPtr = calloc<ffi.Uint64>();
        try {
          revPtr.value = _lastNativeRevision;
          ptr = sinceFn(_lastNativeRevision, revPtr);
          nextRevision = revPtr.value;
        } finally {
          calloc.free(revPtr);
        }
        if (ptr == ffi.nullptr) {
          _lastNativeRevision = nextRevision;
          return;
        }
      } else {
        ptr = native.getStateJson();
        if (ptr == ffi.nullptr) return;
      }

      String jsonText;
      try {
        jsonText = ptr.toDartString();
      } catch (_) {
        return;
      } finally {
        native.freeString(ptr);
      }

      if (jsonText.isEmpty) return;
      try {
        final prevSession = _state.session;
        final prevPhase = prevSession.phase;
        _state = YqState.fromJsonString(jsonText);
        _updateSessionEpoch(prevSession, _state.session);
        _lastNativeRevision = nextRevision;
        _isLoading = false;
        _syncCursorLockFromState();
        _applyDefaultStreamPreferencesIfConnected(prevPhase);
        notifyListeners();
      } catch (_) {
        // Keep last known good state on malformed snapshot.
      }
    } finally {
      _refreshingFromNative = false;
    }
  }

  void _applyDefaultStreamPreferencesIfConnected(YqSessionPhase prevPhase) {
    final session = _state.session;
    if (!session.isActive) {
      _appliedDefaultsForSession = false;
      return;
    }
    if (session.phase != YqSessionPhase.connected ||
        prevPhase == YqSessionPhase.connected ||
        _appliedDefaultsForSession) {
      return;
    }
    _appliedDefaultsForSession = true;
    if (session.readOnly) return;

    if (_defaultColorMode != YqColorMode.yuv420 &&
        session.colorSupported &&
        session.colorMode != _defaultColorMode) {
      setColorMode(_defaultColorMode);
    }
    if (_defaultTargetFps != 60 &&
        session.highFpsSupported &&
        session.targetFps != _defaultTargetFps) {
      setTargetFps(_defaultTargetFps);
    }
    if (_defaultGamepadAutoEnable &&
        session.gamepadSupported &&
        !session.gamepadEnabled) {
      setGamepadEnabled(true);
    }
  }

  YqCommandResult dispatch(Map<String, dynamic> command) {
    if (_disposed) {
      return const YqCommandResult(ok: false, message: '桥接已释放');
    }
    final native = _native;
    if (native == null) {
      final prevSession = _state.session;
      final result = _handleMockDispatch(command);
      _updateSessionEpoch(prevSession, _state.session);
      _syncCursorLockFromState();
      notifyListeners();
      return result;
    }

    final payload = jsonEncode(command);
    final cmdPtr = payload.toNativeUtf8(allocator: calloc);
    ffi.Pointer<Utf8> resPtr = ffi.nullptr;
    try {
      resPtr = native.dispatchJson(cmdPtr);
      if (resPtr == ffi.nullptr) {
        return const YqCommandResult(ok: false, message: '原生桥接返回空响应');
      }
      try {
        final resJson = resPtr.toDartString();
        return YqCommandResult.fromJsonString(resJson);
      } catch (_) {
        return const YqCommandResult(ok: false, message: '原生桥接响应解码失败');
      }
    } finally {
      calloc.free(cmdPtr);
      if (resPtr != ffi.nullptr) {
        native.freeString(resPtr);
      }
      if (!_disposed) {
        _refreshFromNative();
      }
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

  YqCommandResult setDirectPhysicalNic(bool enabled) =>
      dispatch({'op': 'set_direct_physical_nic', 'enabled': enabled});

  YqCommandResult refreshLan() => dispatch({'op': 'refresh_lan'});

  YqCommandResult setOverlayShow(bool show) =>
      dispatch({'op': 'set_overlay_show', 'show': show});

  YqCommandResult saveSecurity({
    required bool authCode,
    required bool authPrompt,
    required bool authDual,
    required int refreshMode,
    bool? allowTerminal,
    bool? accountAutoTrust,
    bool? accountRequirePassword,
  }) => dispatch({
    'op': 'save_security',
    'authCode': authCode,
    'authPrompt': authPrompt,
    'authDual': authDual,
    'refreshMode': refreshMode,
    'allowTerminal': ?allowTerminal,
    'accountAutoTrust': ?accountAutoTrust,
    'accountRequirePassword': ?accountRequirePassword,
  });

  // ---- Account & Multi-Device Binding commands ----

  YqCommandResult accountRegister({
    required String serverUrl,
    String registrationCode = '',
    required String username,
    required String password,
    bool bindThisDevice = true,
  }) => dispatch({
    'op': 'account_register',
    'serverUrl': serverUrl,
    'registrationCode': registrationCode,
    'username': username,
    'password': password,
    'bindThisDevice': bindThisDevice,
  });

  YqCommandResult accountLogin({
    required String serverUrl,
    String registrationCode = '',
    required String username,
    required String password,
    bool bindThisDevice = true,
  }) => dispatch({
    'op': 'account_login',
    'serverUrl': serverUrl,
    if (registrationCode.isNotEmpty) 'registrationCode': registrationCode,
    'username': username,
    'password': password,
    'bindThisDevice': bindThisDevice,
  });

  YqCommandResult accountLogout() => dispatch({'op': 'account_logout'});

  YqCommandResult accountBindLocal() => dispatch({'op': 'account_bind_local'});

  YqCommandResult accountUnbindLocal() =>
      dispatch({'op': 'account_unbind_local'});

  YqCommandResult accountUnbindDevice(String id) =>
      dispatch({'op': 'account_unbind_device', 'id': id});

  YqCommandResult accountRenameDevice(String id, String alias) =>
      dispatch({'op': 'account_rename_device', 'id': id, 'alias': alias});

  YqCommandResult setDeviceTags({
    required String id,
    required List<String> tags,
  }) => dispatch({
    'op': 'set_device_tags',
    'id': id,
    'tags': tags,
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

  // ---- v3 Phase 3 Virtual Display & VDD Driver commands ----

  YqCommandResult vddRefresh() => dispatch({'op': 'vdd_refresh'});

  YqCommandResult vddInstall() => dispatch({'op': 'vdd_install'});

  YqCommandResult setVirtualDisplay({
    required YqVirtualDisplayMode mode,
    required int width,
    required int height,
    int refreshHz = 60,
  }) => dispatch({
    'op': 'set_virtual_display',
    'mode': mode.wireValue,
    'width': width,
    'height': height,
    'refreshHz': refreshHz,
  });

  // ---- v3 Phase 4 Time-Limited Read-Only Web Share commands ----

  YqCommandResult shareCreate({int ttlSecs = 900}) =>
      dispatch({'op': 'share_create', 'ttlSecs': ttlSecs});

  YqCommandResult shareRevoke() => dispatch({'op': 'share_revoke'});

  // ---- v4 Phase 1 One-Click Network Doctor commands ----

  YqActionResult runNetworkDoctor() => dispatch({'op': 'network_doctor_run'});

  // ---- v4 Phase 3 AI Agent & CLI Skill integration commands ----

  YqCommandResult installAiSkill() => dispatch({'op': 'ai_skill_install'});

  YqCommandResult refreshAiSkill() => dispatch({'op': 'ai_skill_refresh'});

  // ---- v4 OpenGNB P2P Virtual Overlay Network commands ----

  YqCommandResult saveAndToggleGnb({
    required bool enabled,
    required String mode,
    String roomId = '',
    String passcode = '',
    String customConfDir = '',
    String indexAddr = '',
  }) => dispatch({
    'op': 'gnb_save_and_toggle',
    'enabled': enabled,
    'mode': mode,
    'roomId': roomId,
    'passcode': passcode,
    'customConfDir': customConfDir,
    'indexAddr': indexAddr,
  });

  YqCommandResult refreshGnb() => dispatch({'op': 'gnb_refresh'});

  YqCommandResult connect({
    required String target,
    required String code,
    required String permission,
    bool headlessTerminal = false,
    bool headlessFiles = false,
  }) {
    final trimmedTarget = target.trim();
    final effectivePermission = (headlessTerminal || headlessFiles)
        ? 'control'
        : permission;
    if (trimmedTarget.isNotEmpty) {
      _lastConnectTarget = trimmedTarget;
      _lastConnectPermission = effectivePermission;
      _lastConnectHeadlessTerminal = headlessTerminal;
      _lastConnectHeadlessFiles = headlessFiles;
    }
    return dispatch({
      'op': 'connect',
      'target': target,
      'code': code,
      'permission': effectivePermission,
      'headlessTerminal': headlessTerminal,
      'headlessFiles': headlessFiles,
    });
  }

  YqCommandResult retryLastConnectWithCode(String code) {
    final target = _lastConnectTarget.trim();
    if (target.isEmpty) {
      return const YqCommandResult(ok: false, message: '未找到最近连接目标，请返回主界面重新发起');
    }
    return connect(
      target: target,
      code: code.trim(),
      permission: _lastConnectPermission,
      headlessTerminal: _lastConnectHeadlessTerminal,
      headlessFiles: _lastConnectHeadlessFiles,
    );
  }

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
    unawaited(_applyNativeCursorLock(false));
    final res = dispatch({'op': 'disconnect_session'});
    if (_state.session.phase == YqSessionPhase.error) {
      _state = _state.copyWith(
        session: _state.session.copyWith(
          phase: YqSessionPhase.idle,
          error: '',
          notice: '',
        ),
      );
      notifyListeners();
    }
    return res;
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
        _state.prompt == null &&
        _state.session.pinAlert == null &&
        _state.session.phase == YqSessionPhase.connected &&
        !_state.session.headlessTerminal &&
        !_state.session.headlessFiles &&
        !_state.session.readOnly;
    if (shouldLock != _cursorLockedSynced || !shouldLock) {
      _cursorLockedSynced = shouldLock;
      unawaited(_applyNativeCursorLock(shouldLock));
    }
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

  // ---- Stage 4A True-Color & High-FPS + R2 UU Feature commands ----

  YqCommandResult setColorMode(YqColorMode mode) =>
      dispatch({'op': 'set_color_mode', 'mode': mode.wireValue});

  YqCommandResult setTargetFps(int fps) =>
      dispatch({'op': 'set_target_fps', 'fps': fps});

  YqCommandResult setGamepadEnabled(bool enabled) =>
      dispatch({'op': 'set_gamepad_enabled', 'enabled': enabled});

  YqCommandResult portForwardAdd({
    String name = '',
    required int localPort,
    String remoteHost = '127.0.0.1',
    required int remotePort,
  }) => dispatch({
    'op': 'port_forward_add',
    'name': name,
    'localPort': localPort,
    'remoteHost': remoteHost,
    'remotePort': remotePort,
  });

  YqCommandResult portForwardRemove(String id) =>
      dispatch({'op': 'port_forward_remove', 'id': id});

  YqCommandResult portForwardToggle(String id, bool enabled) =>
      dispatch({'op': 'port_forward_toggle', 'id': id, 'enabled': enabled});

  YqCommandResult keymapSelect(String id) =>
      dispatch({'op': 'keymap_select', 'id': id});

  YqCommandResult keymapSave(YqKeymapPreset preset) =>
      dispatch({'op': 'keymap_save', 'preset': preset.toJson()});

  YqCommandResult keymapDelete(String id) =>
      dispatch({'op': 'keymap_delete', 'id': id});

  YqCommandResult macroSave(YqShortcutMacro macro) =>
      dispatch({'op': 'macro_save', 'macro': macro.toJson()});

  YqCommandResult macroDelete(String id) =>
      dispatch({'op': 'macro_delete', 'id': id});

  YqCommandResult macroReplay(String id) =>
      dispatch({'op': 'macro_replay', 'id': id});

  // ---- Bidirectional File Transfer commands ----

  YqCommandResult fileBrowseLocal(String path) =>
      dispatch({'op': 'file_browse_local', 'path': path});

  YqCommandResult fileBackLocal() => dispatch({'op': 'file_back_local'});

  YqCommandResult fileBrowseRemote(String path) =>
      dispatch({'op': 'file_browse_remote', 'path': path});

  YqCommandResult fileBackRemote() => dispatch({'op': 'file_back_remote'});

  YqCommandResult fileMkdirRemote(String name) =>
      dispatch({'op': 'file_mkdir_remote', 'name': name});

  YqCommandResult fileSend(
    List<String> paths, {
    bool mountClipboard = false,
  }) => dispatch({
    'op': 'file_send',
    'paths': paths,
    if (mountClipboard) 'mountClipboard': true,
  });

  YqCommandResult clipboardConfirmSync() =>
      dispatch({'op': 'clipboard_confirm_sync'});

  YqCommandResult clipboardCancelSync() =>
      dispatch({'op': 'clipboard_cancel_sync'});

  YqCommandResult clipboardDismiss() =>
      dispatch({'op': 'clipboard_dismiss'});

  YqCommandResult clipboardPullResumable() =>
      dispatch({'op': 'clipboard_pull_resumable'});

  YqCommandResult filePull(List<String> paths) =>
      dispatch({'op': 'file_pull', 'paths': paths});

  YqCommandResult fileCancel(String id) =>
      dispatch({'op': 'file_cancel', 'id': id});

  YqCommandResult filePause(String id) =>
      dispatch({'op': 'file_pause', 'id': id});

  YqCommandResult fileResume(String id) =>
      dispatch({'op': 'file_resume', 'id': id});

  YqCommandResult fileRetry(String id) =>
      dispatch({'op': 'file_retry', 'id': id});

  YqCommandResult fileOpenLocation([String path = '']) =>
      dispatch({'op': 'file_open_location', 'path': path});

  Future<YqCommandResult?> pickAndSendFiles() async {
    if (_disposed) return null;
    final beforeSession = _state.session;
    if (beforeSession.phase != YqSessionPhase.connected ||
        beforeSession.readOnly) {
      return null;
    }
    final beforeEpoch = _sessionEpoch;
    final beforePeer = beforeSession.peerLabel;

    final paths = await videoTexture.pickFiles();
    if (_disposed || paths.isEmpty) {
      return null;
    }
    final afterSession = _state.session;
    if (_sessionEpoch != beforeEpoch ||
        afterSession.phase != YqSessionPhase.connected ||
        afterSession.readOnly ||
        afterSession.peerLabel != beforePeer) {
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
    if (_native != null) {
      _native.mouseRel(dx, dy);
    } else {
      mockMouseRels.add((dx: dx, dy: dy));
    }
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

  void sendGamepad({
    int padIndex = 0,
    int buttons = 0,
    int leftTrigger = 0,
    int rightTrigger = 0,
    int thumbLx = 0,
    int thumbLy = 0,
    int thumbRx = 0,
    int thumbRy = 0,
  }) {
    if (padIndex < 0 || padIndex >= 4) return;
    final lt = leftTrigger.clamp(0, 255);
    final rt = rightTrigger.clamp(0, 255);
    final lx = thumbLx.clamp(-32768, 32767);
    final ly = thumbLy.clamp(-32768, 32767);
    final rx = thumbRx.clamp(-32768, 32767);
    final ry = thumbRy.clamp(-32768, 32767);
    final btn = buttons & 0xFFFF;
    if (_native != null) {
      _native.gamepad?.call(padIndex, btn, lt, rt, lx, ly, rx, ry);
    } else {
      if (_state.session.readOnly) return;
      mockGamepads.add((
        padIndex: padIndex,
        buttons: btn,
        leftTrigger: lt,
        rightTrigger: rt,
        thumbLx: lx,
        thumbLy: ly,
        thumbRx: rx,
        thumbRy: ry,
      ));
    }
  }

  @override
  void dispose() {
    if (_disposed) return;
    _disposed = true;
    _nativeRawMouseActive = false;
    _cursorUnlockedSub?.cancel();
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
    return YqState(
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
      security: const YqSecurityState(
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
      service: const YqServiceState(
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
      vdd: const YqVddState(
        supported: true,
        installed: false,
        backend: '',
        statusMessage: '',
      ),
      aiSkill: YqAiSkillState(
        cliFound: true,
        cliPath: _defaultMockCliPath(),
        installedTargets: const [],
        busy: false,
        statusMessage: '',
        statusKind: 'none',
        lastAuditSummary: '',
      ),
      gnb: const YqGnbState(
        supported: true,
        binaryFound: true,
        wintunFound: true,
        enabled: false,
        running: false,
        busy: false,
        serviceManaged: false,
        mode: 'account',
        roomId: '',
        passcodeSet: false,
        customConfDir: '',
        indexAddr: kYqDefaultGnbIndexAddr,
        localNodeId: 0,
        virtualIp: '',
        directPeerCount: 0,
        statusMessage: '',
        statusKind: 'none',
        peers: [],
      ),
      devices: const [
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
      recentDevices: const [
        YqRecentDevice(
          id: '619204831',
          displayId: '619 204 831',
          name: '设计部渲染主机',
          platform: 'Windows',
          online: true,
        ),
      ],
      wolTargets: const [
        YqWolTarget(
          id: '738491205',
          name: 'CI 构建节点 Ubuntu',
          mac: 'AA:BB:CC:DD:EE:01',
          broadcast: '255.255.255.255',
          online: false,
        ),
      ],
      keymapPresets: YqKeymapPreset.builtinDefaults(),
      activeKeymapId: 'builtin-fps',
    );
  }

  YqCommandResult _handleMockDispatch(Map<String, dynamic> cmd) {
    mockDispatchedCommands.add(Map<String, dynamic>.unmodifiable(cmd));
    final op = cmd['op']?.toString() ?? '';
    switch (op) {
      case 'toggle_allow_remote':
        final next = !_state.allowRemote;
        _state = _state.copyWith(
          allowRemote: next,
          assistHint: next ? '已允许远程控制本机' : '已暂停接收远程协助连接',
          share: (!next && _state.share.active)
              ? const YqShareLinkState(
                  active: false,
                  busy: false,
                  shareId: '',
                  shareUrl: '',
                  expiresUnixMs: 0,
                  statusMessage: '已关闭允许远控，网页分享链接已自动撤回',
                  statusKind: 'info',
                )
              : _state.share,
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
          _mockServerExplicitlyCleared = true;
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
        _mockServerExplicitlyCleared = false;
        _state = _state.copyWith(
          serverUrl: serverUrl,
          registrationCode: regCode,
          networkStatus: '已成功注册并连接至目录服务器（${uri.host}）',
          networkStatusKind: YqNetworkStatusKind.ok,
          footerOnline: true,
          footerStatus: '已连接目录服务器',
        );
        return const YqCommandResult(ok: true, message: '注册成功');

      case 'set_direct_physical_nic':
        final enabled = cmd['enabled'] == true;
        _state = _state.copyWith(directPhysicalNic: enabled);
        notifyListeners();
        return YqCommandResult(
          ok: true,
          message: enabled
              ? '已开启物理网卡穿透代理直连，新会话将优先绕过 TUN 虚拟路由'
              : '已关闭物理网卡穿透代理直连，恢复系统默认路由',
        );

      case 'set_lan_discovery':
        final enabled = cmd['enabled'] == true;
        if (!enabled) {
          final cleanedDevices = _state.devices
              .where((d) => !(d.isLan && d.id.startsWith('lan:')))
              .map(
                (d) => d.isLan
                    ? d.copyWith(isLan: false, lanAddr: '', lanTarget: '')
                    : d,
              )
              .toList(growable: false);
          _state = _state.copyWith(
            lanDiscovery: false,
            lanScanning: false,
            lanDevices: const [],
            devices: cleanedDevices,
            discoveryStatus: '局域网发现已关闭',
          );
        } else {
          _state = _state.copyWith(
            lanDiscovery: true,
            discoveryStatus: '局域网 mDNS 发现已开启',
          );
        }
        return const YqCommandResult(ok: true);

      case 'refresh_lan':
        if (!_state.lanDiscovery) {
          _state = _state.copyWith(
            lanScanning: false,
            lanDevices: const [],
            discoveryStatus: '局域网发现已关闭',
          );
          return const YqCommandResult(ok: false, message: '请先开启局域网自动发现');
        }
        final gnbPeerIp = _state.gnb.running ? '10.199.0.2' : '';
        final mockLan = <YqLanDeviceItem>[
          const YqLanDeviceItem(
            id: 'lan:bGFuLW1lZXRpbmctNGs',
            endpointId:
                'aa11bb22cc33dd44ee55ff6600112233aa11bb22cc33dd44ee55ff6600112233',
            shortId: '',
            name: '会议室 4K 大屏',
            platform: 'Windows',
            lanAddr: '192.168.31.108:65057',
            ip: '192.168.31.108',
            accountBound: false,
            lastSeenUnixMs: 1766680000000,
          ),
          YqLanDeviceItem(
            id: 'lan:ZGVzaWduLXJlbmRlci1ob3N0',
            endpointId:
                '11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff',
            shortId: '619204831',
            name: '设计部渲染主机',
            platform: 'Windows',
            lanAddr: '192.168.31.93:65057',
            ip: '192.168.31.93',
            accountBound: true,
            lastSeenUnixMs: 1766680001000,
            gnbIp: gnbPeerIp,
          ),
        ];
        final mergedDevices = _mergeMockLanDevices(_state.devices, mockLan);
        _state = _state.copyWith(
          lanScanning: false,
          lanDevices: mockLan,
          devices: mergedDevices,
          discoveryStatus: '已发现 ${mockLan.length} 台局域网设备',
        );
        return YqCommandResult(
          ok: true,
          message: '已扫描到 ${mockLan.length} 台局域网设备',
        );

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
        final accountAutoTrust = cmd.containsKey('accountAutoTrust')
            ? cmd['accountAutoTrust'] == true
            : _state.security.accountAutoTrust;
        final accountRequirePassword = cmd.containsKey('accountRequirePassword')
            ? cmd['accountRequirePassword'] == true
            : _state.security.accountRequirePassword;
        final summary = authDual
            ? '验证码 + 弹窗双重验证'
            : (authCode && authPrompt)
            ? '验证码或弹窗确认'
            : authCode
            ? '仅访问验证码'
            : '仅弹窗手动同意';
        _state = _state.copyWith(
          authSummary: summary,
          account: _state.account.copyWith(
            autoTrustPeers: accountAutoTrust,
            requirePassword: accountRequirePassword,
          ),
          security: _state.security.copyWith(
            authCode: authCode,
            authPrompt: authPrompt,
            authDual: authDual,
            refreshMode: refreshMode,
            allowTerminal: allowTerminal,
            accountAutoTrust: accountAutoTrust,
            accountRequirePassword: accountRequirePassword,
          ),
        );
        return const YqCommandResult(ok: true, message: '安全策略已更新');

      case 'account_register':
      case 'account_login':
        return _handleMockAccountAuth(
          isRegister: op == 'account_register',
          cmd: cmd,
        );

      case 'refresh_devices':
      case 'account_refresh':
        return const YqCommandResult(ok: true);

      case 'account_logout':
        _state = _state.copyWith(
          account: YqAccountState(
            loggedIn: false,
            username: '',
            thisDeviceBound: false,
            autoTrustPeers: _state.security.accountAutoTrust,
            requirePassword: _state.security.accountRequirePassword,
            peerCount: 0,
            busy: false,
            statusMessage: '已退出账号并撤销同账号免密互信',
            statusKind: YqNetworkStatusKind.info,
          ),
        );
        return const YqCommandResult(ok: true, message: '已退出登录');

      case 'account_bind_local':
        if (!_state.account.loggedIn) {
          return const YqCommandResult(ok: false, message: '请先登录账号后再绑定本机');
        }
        final boundPeers = _state.devices.where((d) => d.accountBound).length;
        _state = _state.copyWith(
          account: _state.account.copyWith(
            thisDeviceBound: true,
            peerCount: boundPeers,
            busy: false,
            statusMessage: '本机已绑定至账号 ${_state.account.username}',
            statusKind: YqNetworkStatusKind.ok,
          ),
        );
        return const YqCommandResult(ok: true, message: '本机已绑定至当前账号');

      case 'account_unbind_local':
        if (!_state.account.loggedIn) {
          return const YqCommandResult(ok: false, message: '当前尚未登录账号');
        }
        _state = _state.copyWith(
          account: _state.account.copyWith(
            thisDeviceBound: false,
            peerCount: 0,
            busy: false,
            statusMessage: '已解绑本机并清空本地同账号免密互信列表',
            statusKind: YqNetworkStatusKind.info,
          ),
        );
        return const YqCommandResult(ok: true, message: '已解绑本机');

      case 'account_unbind_device':
        final id = (cmd['id'] ?? '').toString().trim();
        if (id.isEmpty) {
          return const YqCommandResult(ok: false, message: '设备 ID 不能为空');
        }
        final nextDevices = _state.devices
            .where((d) => d.id != id)
            .toList(growable: false);
        final nextBoundCount = nextDevices.where((d) => d.accountBound).length;
        _state = _state.copyWith(
          devices: nextDevices,
          account: _state.account.copyWith(
            peerCount: nextBoundCount,
            statusMessage: '已从账号移除设备 ${formatGroupedDeviceId(id)}',
            statusKind: YqNetworkStatusKind.info,
          ),
        );
        return const YqCommandResult(ok: true, message: '已从账号移除该设备');

      case 'account_rename_device':
        final id = (cmd['id'] ?? '').toString().trim();
        final alias = (cmd['alias'] ?? '').toString().trim();
        if (id.isEmpty) {
          return const YqCommandResult(ok: false, message: '设备 ID 不能为空');
        }
        if (alias.length > 64) {
          return const YqCommandResult(ok: false, message: '设备备注不能超过 64 个字符');
        }
        final updatedDevices = _state.devices
            .map((d) {
              if (d.id != id) return d;
              final fallbackName = d.hostname.isNotEmpty ? d.hostname : d.name;
              return d.copyWith(
                alias: alias,
                name: alias.isNotEmpty ? alias : fallbackName,
              );
            })
            .toList(growable: false);
        final updatedRecent = _state.recentDevices
            .map((r) {
              if (r.id != id) return r;
              final match = updatedDevices.where((d) => d.id == id).firstOrNull;
              return r.copyWith(name: match?.name ?? r.name);
            })
            .toList(growable: false);
        final msg = alias.isNotEmpty ? '已更新云端设备备注：$alias' : '已恢复设备默认主机名';
        _state = _state.copyWith(
          devices: updatedDevices,
          recentDevices: updatedRecent,
          account: _state.account.copyWith(
            statusMessage: msg,
            statusKind: YqNetworkStatusKind.ok,
          ),
        );
        return YqCommandResult(ok: true, message: msg);

      case 'set_device_tags':
        final id = (cmd['id'] ?? '').toString().trim();
        if (id.isEmpty) {
          return const YqCommandResult(ok: false, message: '设备 ID 不能为空');
        }
        final rawList = cmd['tags'];
        final normalizedTags = <String>[];
        final seenTags = <String>{};
        if (rawList is List) {
          for (final item in rawList) {
            var clean = (item ?? '').toString().trim();
            if (clean.isEmpty) continue;
            if (clean.runes.length > 16) {
              clean = String.fromCharCodes(clean.runes.take(16));
            }
            if (seenTags.add(clean)) {
              normalizedTags.add(clean);
              if (normalizedTags.length >= 6) break;
            }
          }
        }
        String compactId(String raw) =>
            raw.replaceAll(RegExp(r'[\s\u2009\u00A0]+'), '');
        final targetCompact = compactId(id);
        final updatedDevices = _state.devices
            .map((d) {
              if (d.id == id ||
                  (targetCompact.isNotEmpty &&
                      compactId(d.id) == targetCompact)) {
                return d.copyWith(tags: normalizedTags);
              }
              return d;
            })
            .toList(growable: false);
        _state = _state.copyWith(devices: updatedDevices);
        return YqCommandResult(
          ok: true,
          message: normalizedTags.isEmpty
              ? '已清空设备标签'
              : '已保存 ${normalizedTags.length} 个设备标签',
        );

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
        final code = (cmd['code'] ?? '').toString().trim();
        final headlessTerminal = cmd['headlessTerminal'] == true;
        final headlessFiles = cmd['headlessFiles'] == true && !headlessTerminal;
        final permission = (headlessTerminal || headlessFiles)
            ? 'control'
            : (cmd['permission'] ?? 'control').toString();
        if (target.isEmpty) {
          _state = _state.copyWith(assistHint: '请输入伙伴设备 ID 或分享票据');
          return const YqCommandResult(ok: false, message: '目标不能为空');
        }
        String peerLabel = target;
        String sessionNotice = headlessTerminal
            ? '已进入轻量免桌面终端模式'
            : headlessFiles
            ? '已进入免画面后台文件管理模式'
            : '离线演示会话';
        int rttMs = 14;
        if (target.startsWith('lan:')) {
          YqLanDeviceItem? matchedLan;
          for (final item in _state.lanDevices) {
            if (item.id == target) {
              matchedLan = item;
              break;
            }
          }
          YqDeviceItem? matchedDevice;
          for (final dev in _state.devices) {
            if (dev.lanTarget == target || dev.id == target) {
              matchedDevice = dev;
              break;
            }
          }
          final accountTrusted =
              ((matchedLan?.accountBound ?? false) ||
                  (matchedDevice?.accountBound ?? false)) &&
              !_state.security.accountRequirePassword;
          if (code.isEmpty && !accountTrusted) {
            return const YqCommandResult(
              ok: false,
              message: '请输入对方屏幕上的临时验证码或固定访问密码',
            );
          }
          final resolvedName = (matchedLan?.name.isNotEmpty ?? false)
              ? matchedLan!.name
              : (matchedDevice?.name ?? '');
          if (resolvedName.isNotEmpty) {
            peerLabel = resolvedName;
          }
          final addr = (matchedLan?.lanAddr.isNotEmpty ?? false)
              ? matchedLan!.lanAddr
              : (matchedDevice?.lanAddr ?? '');
          sessionNotice = headlessTerminal
              ? '局域网免桌面终端已直连'
              : headlessFiles
              ? '局域网免画面后台文件已直连'
              : (addr.isNotEmpty ? '局域网直连已建立 ($addr)' : '局域网直连已建立');
          rttMs = 2;
        }
        mockLastConnectTarget = target;
        mockLastConnectCode = code;
        mockLastConnectHeadless = headlessTerminal;
        mockLastConnectHeadlessFiles = headlessFiles;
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
            peerLabel: peerLabel,
            notice: sessionNotice,
            readOnly: isReadOnly,
            signal: YqSignalLevel.good,
            sessionTime: '00:01',
            hudTelemetry: '60 fps · $rttMs ms · H.265 DXGI',
            hudRelay: false,
            width: 1920,
            height: 1080,
            frameSeq: 1,
            rttMs: rttMs,
            fps: 60,
            bitrateKbps: 8000,
            qualityTier: YqQualityTier.hd,
            qualitySupported: true,
            privacyMode: false,
            privacySupported: !isReadOnly,
            fileSupported: !isReadOnly,
            headlessTerminal: headlessTerminal,
            headlessFiles: headlessFiles,
            touchMode: YqTouchMode.pointer,
            macKeySwap: false,
            terminalSupported: !isReadOnly,
            terminal: terminalState,
            colorMode: _defaultColorMode,
            colorSupported: true,
            targetFps: _defaultTargetFps,
            highFpsSupported: true,
            gamepadEnabled: !isReadOnly && _defaultGamepadAutoEnable,
            gamepadSupported: !isReadOnly,
            gamepadBackend: isReadOnly ? '' : 'fallback',
            portForwardSupported: !isReadOnly,
            virtualDisplayMode: YqVirtualDisplayMode.off,
            virtualDisplaySupported: true,
            remoteVddReady: true,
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
        _appliedDefaultsForSession = false;
        final resetRules = _state.portForwards
            .map((r) => r.copyWith(boundPort: 0, activeConns: 0))
            .toList(growable: false);
        _state = _state.copyWith(
          portForwards: resetRules,
          session: const YqSessionState(),
        );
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
        final enabled = cmd['enabled'] == true;
        _state = _state.copyWith(
          session: _state.session.copyWith(
            clipboardOn: enabled,
            clipboardSync: enabled
                ? _state.session.clipboardSync
                : const YqClipboardSyncState(),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'set_video_paused':
        final paused = cmd['paused'] == true;
        final keepHeadlessFiles = paused && _state.session.headlessFiles;
        final nextHeadlessTerminal = paused && !keepHeadlessFiles;
        _state = _state.copyWith(
          session: _state.session.copyWith(
            headlessTerminal: nextHeadlessTerminal,
            headlessFiles: keepHeadlessFiles,
            notice: paused
                ? (keepHeadlessFiles
                      ? '已暂停视频流（免画面后台文件）'
                      : '已暂停视频流（免桌面终端）')
                : '已开启远程桌面视频流',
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
          final trimmed = p.replaceAll(RegExp(r'[\\/]+$'), '');
          final name = trimmed.split(RegExp(r'[\\/]')).last;
          final isFolder = _isMockFolderPath(p, ft);
          added.add(
            isFolder
                ? YqTransferItem(
                    id: 'mock-send-${ft.transfers.length + i + 1}',
                    name: name.isNotEmpty ? name : p,
                    direction: YqTransferDirection.send,
                    state: YqTransferState.done,
                    stateLabel: '文件夹已发送',
                    size: 4096 * 1024,
                    doneBytes: 4096 * 1024,
                    progress: 1.0,
                    localPath: p,
                    canCancel: false,
                    canOpenFolder: true,
                    isFolder: true,
                  )
                : YqTransferItem(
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
                    canPause: true,
                  ),
          );
        }
        final mountClipboard = cmd['mountClipboard'] == true;
        final prevClip = _state.session.clipboardSync;
        final totalBytes = paths.length * 1024 * 1024;
        final transferredBytes = paths.length * 512 * 1024;
        final nextClip = (mountClipboard && _state.session.clipboardOn)
            ? YqClipboardSyncState(
                phase: 'syncing',
                direction: 'local_to_remote',
                kind: 'files',
                batchId: prevClip.batchId + 1,
                fileCount: paths.length,
                doneCount: 0,
                totalBytes: totalBytes,
                transferredBytes: transferredBytes,
                message: '正在同步 ${paths.length} 个文件到远端剪贴板',
                primaryPath: paths.first,
              )
            : prevClip;
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(transfers: [...added, ...ft.transfers]),
            clipboardSync: nextClip,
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
          final trimmed = p.replaceAll(RegExp(r'[\\/]+$'), '');
          final name = trimmed.split(RegExp(r'[\\/]')).last;
          final isFolder = _isMockFolderPath(p, ft);
          added.add(
            isFolder
                ? YqTransferItem(
                    id: 'mock-recv-${ft.transfers.length + i + 1}',
                    name: name.isNotEmpty ? name : p,
                    direction: YqTransferDirection.recv,
                    state: YqTransferState.done,
                    stateLabel: '文件夹已接收',
                    size: 4096 * 1024,
                    doneBytes: 4096 * 1024,
                    progress: 1.0,
                    localPath: ft.receiveDir.isNotEmpty && name.isNotEmpty
                        ? '${ft.receiveDir}\\$name'
                        : ft.receiveDir,
                    canCancel: false,
                    canOpenFolder: true,
                    isFolder: true,
                  )
                : YqTransferItem(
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
                    canPause: true,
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
                      canPause: false,
                      canResume: false,
                      canRetry: true,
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

      case 'file_pause':
        final id = (cmd['id'] ?? '').toString();
        final ft = _state.session.fileTransfer;
        var found = false;
        final updated = ft.transfers
            .map((t) {
              if (t.id != id) return t;
              found = true;
              if (t.state != YqTransferState.transferring && !t.canPause) {
                return t;
              }
              return t.copyWith(
                state: YqTransferState.paused,
                stateLabel: '已暂停',
                canCancel: true,
                canPause: false,
                canResume: true,
                canRetry: false,
              );
            })
            .toList(growable: false);
        if (!found) {
          return const YqCommandResult(ok: false, message: '未找到传输任务');
        }
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(transfers: updated),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'file_resume':
        final id = (cmd['id'] ?? '').toString();
        final ft = _state.session.fileTransfer;
        var found = false;
        final updated = ft.transfers
            .map((t) {
              if (t.id != id) return t;
              found = true;
              if (t.state != YqTransferState.paused && !t.canResume) {
                return t;
              }
              return t.copyWith(
                state: YqTransferState.transferring,
                stateLabel: '传输中',
                error: '',
                canCancel: true,
                canPause: true,
                canResume: false,
                canRetry: false,
              );
            })
            .toList(growable: false);
        if (!found) {
          return const YqCommandResult(ok: false, message: '未找到传输任务');
        }
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(transfers: updated),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'file_retry':
        final id = (cmd['id'] ?? '').toString();
        final ft = _state.session.fileTransfer;
        var found = false;
        final updated = ft.transfers
            .map((t) {
              if (t.id != id) return t;
              found = true;
              if (t.state != YqTransferState.failed && !t.canRetry) {
                return t;
              }
              return t.copyWith(
                state: YqTransferState.transferring,
                stateLabel: '断点续传中',
                error: '',
                canCancel: true,
                canPause: true,
                canResume: false,
                canRetry: false,
              );
            })
            .toList(growable: false);
        if (!found) {
          return const YqCommandResult(ok: false, message: '未找到传输任务');
        }
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(transfers: updated),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'file_open_location':
        return const YqCommandResult(ok: true);

      case 'clipboard_confirm_sync':
        final clip = _state.session.clipboardSync;
        if (clip.phase != 'confirm') {
          return const YqCommandResult(
            ok: false,
            message: '当前没有待确认的剪贴板同步批次',
          );
        }
        final batchId = clip.batchId > 0 ? clip.batchId : 1;
        final direction = clip.direction == 'none'
            ? 'remote_to_local'
            : clip.direction;
        final kind = clip.kind == 'none' ? 'files' : clip.kind;
        final count = clip.fileCount > 0 ? clip.fileCount : 1;
        final total = clip.totalBytes > 0
            ? clip.totalBytes
            : count * 64 * 1024 * 1024;
        final ft = _state.session.fileTransfer;
        final mockItem = YqTransferItem(
          id: 'mock-clip-$batchId',
          name: clip.primaryPath.isNotEmpty
              ? clip.primaryPath.split(RegExp(r'[\\/]')).last
              : 'clipboard-batch-$batchId',
          direction: direction == 'remote_to_local'
              ? YqTransferDirection.recv
              : YqTransferDirection.send,
          state: YqTransferState.transferring,
          stateLabel: '剪贴板同步中',
          size: total,
          doneBytes: total ~/ 4,
          progress: 0.25,
          localPath: clip.primaryPath.isNotEmpty
              ? clip.primaryPath
              : ft.receiveDir,
          canCancel: true,
        );
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: kind == 'files'
                ? ft.copyWith(transfers: [mockItem, ...ft.transfers])
                : ft,
            clipboardSync: clip.copyWith(
              phase: 'syncing',
              direction: direction,
              kind: kind,
              batchId: batchId,
              fileCount: count,
              doneCount: 0,
              totalBytes: total,
              transferredBytes: total ~/ 4,
              message: direction == 'remote_to_local'
                  ? '正在拉取 $count 个文件到本地剪贴板'
                  : '正在同步 $count 个文件到远端剪贴板',
            ),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'clipboard_cancel_sync':
        final clip = _state.session.clipboardSync;
        final ft = _state.session.fileTransfer;
        final updatedTransfers = ft.transfers
            .map((t) {
              final isClipBatch =
                  t.id == 'mock-clip-${clip.batchId}' ||
                  t.id.startsWith('mock-clip-') ||
                  (clip.phase == 'syncing' &&
                      clip.direction == 'local_to_remote' &&
                      t.isActive &&
                      t.direction == YqTransferDirection.send);
              if (!isClipBatch || !t.isActive) return t;
              return t.copyWith(
                state: YqTransferState.failed,
                stateLabel: '已取消',
                error: '用户已取消剪贴板文件同步',
                canCancel: false,
              );
            })
            .toList(growable: false);
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(transfers: updatedTransfers),
            clipboardSync: const YqClipboardSyncState(),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'clipboard_dismiss':
        _state = _state.copyWith(
          session: _state.session.copyWith(
            clipboardSync: const YqClipboardSyncState(),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'clipboard_pull_resumable':
        final clip = _state.session.clipboardSync;
        if (!clip.canPullResumable && clip.isIdle) {
          return const YqCommandResult(
            ok: false,
            message: '当前没有可断点续传的剪贴板批次',
          );
        }
        final batchId = clip.batchId > 0 ? clip.batchId : 1;
        final direction = clip.direction == 'none'
            ? 'remote_to_local'
            : clip.direction;
        final kind = clip.kind == 'none' ? 'files' : clip.kind;
        final count = clip.fileCount > 0 ? clip.fileCount : 1;
        final total = clip.totalBytes > 0
            ? clip.totalBytes
            : 3 * 1024 * 1024 * 1024;
        final done = clip.transferredBytes > 0
            ? clip.transferredBytes
            : total ~/ 10;
        final progress = total > 0 ? (done / total).clamp(0.0, 1.0) : 0.1;
        final ft = _state.session.fileTransfer;
        final transferId = 'mock-clip-resumable-$batchId';
        final itemName = clip.primaryPath.isNotEmpty
            ? clip.primaryPath.split(RegExp(r'[\\/]')).last
            : (clip.truncated
                  ? 'clipboard-folder-$batchId'
                  : 'clipboard-resumable-$batchId');
        final resumableItem = YqTransferItem(
          id: transferId,
          name: itemName,
          direction: YqTransferDirection.recv,
          state: YqTransferState.transferring,
          stateLabel: '断点续传中',
          size: total,
          doneBytes: done,
          progress: progress,
          localPath: clip.primaryPath.isNotEmpty
              ? clip.primaryPath
              : ft.receiveDir,
          canCancel: true,
          canPause: true,
          canResume: false,
          canRetry: false,
          isFolder: clip.truncated || count > 1,
        );
        final existingIdx = ft.transfers.indexWhere((t) => t.id == transferId);
        final nextTransfers = existingIdx >= 0
            ? [
                for (var i = 0; i < ft.transfers.length; i++)
                  if (i == existingIdx) resumableItem else ft.transfers[i],
              ]
            : [resumableItem, ...ft.transfers];
        _state = _state.copyWith(
          session: _state.session.copyWith(
            fileTransfer: ft.copyWith(transfers: nextTransfers),
            clipboardSync: clip.copyWith(
              phase: 'syncing',
              direction: direction,
              kind: kind,
              batchId: batchId,
              fileCount: count,
              doneCount: clip.doneCount,
              totalBytes: total,
              transferredBytes: done,
              message: '正在断点续传拉取 $count 项文件到本地剪贴板',
              canPullResumable: false,
            ),
          ),
        );
        return const YqCommandResult(ok: true);

      case 'service_install':
      case 'service_uninstall':
      case 'service_start':
      case 'service_stop':
      case 'service_sync':
        return _handleMockServiceOp(op);

      case 'vdd_refresh':
        final vdd = _state.vdd;
        if (vdd.busy) {
          return const YqCommandResult(
            ok: false,
            message: '虚拟显示器驱动正在下载或安装中，请稍候',
          );
        }
        if (!vdd.supported) {
          const msg = '当前系统暂不支持 Windows 虚拟显示器驱动检测';
          _state = _state.copyWith(vdd: vdd.copyWith(statusMessage: msg));
          return const YqCommandResult(ok: false, message: msg);
        }
        if (vdd.installed) {
          final backend = vdd.backend.isNotEmpty ? vdd.backend : 'MttVDD';
          final msg =
              '已检测到虚拟显示器驱动（$backend），支持自适应零黑边分辨率、无屏兜底与无线扩展副屏';
          _state = _state.copyWith(
            vdd: vdd.copyWith(backend: backend, statusMessage: msg),
          );
          return YqCommandResult(ok: true, message: msg);
        }
        const notFoundMsg =
            '未检测到本机虚拟显示器驱动，可点击「安装驱动」或前往开源 MttVDD 安装以启用无屏保底与扩展副屏';
        _state = _state.copyWith(
          vdd: vdd.copyWith(statusMessage: notFoundMsg),
        );
        return const YqCommandResult(ok: true, message: notFoundMsg);

      case 'vdd_install':
        final vdd = _state.vdd;
        if (vdd.busy) {
          return const YqCommandResult(
            ok: false,
            message: '虚拟显示器驱动正在下载或安装中，请勿重复点击',
          );
        }
        if (!vdd.supported) {
          const msg = '仅 Windows 被控端支持安装虚拟显示器驱动（MttVDD）';
          _state = _state.copyWith(
            vdd: vdd.copyWith(busy: false, statusMessage: msg),
          );
          return const YqCommandResult(ok: false, message: msg);
        }
        const installedMsg =
            '已安装并就绪虚拟显示器驱动（MttVDD），支持主控自适应分辨率、无屏远控与无线扩展副屏';
        _state = _state.copyWith(
          vdd: vdd.copyWith(
            installed: true,
            busy: false,
            backend: 'MttVDD',
            statusMessage: installedMsg,
          ),
        );
        return const YqCommandResult(ok: true, message: installedMsg);

      case 'set_virtual_display':
        if (_state.session.readOnly) {
          return const YqCommandResult(
            ok: false,
            message: '仅观看模式下不可切换虚拟显示模式',
          );
        }
        if (!_state.session.virtualDisplaySupported) {
          return const YqCommandResult(
            ok: false,
            message: '远端设备暂不支持虚拟显示器协议',
          );
        }
        final mode = YqVirtualDisplayMode.fromWire(cmd['mode']);
        final rawW = (cmd['width'] is num)
            ? (cmd['width'] as num).toInt()
            : 1920;
        final rawH = (cmd['height'] is num)
            ? (cmd['height'] as num).toInt()
            : 1080;
        final evenW = (rawW & ~1).clamp(640, 3840);
        final evenH = (rawH & ~1).clamp(480, 2160);
        final refreshHz = (cmd['refreshHz'] is num)
            ? (cmd['refreshHz'] as num).toInt()
            : (_state.session.targetFps > 0 ? _state.session.targetFps : 60);

        if (mode == YqVirtualDisplayMode.off) {
          _state = _state.copyWith(
            session: _state.session.copyWith(
              virtualDisplayMode: YqVirtualDisplayMode.off,
              width: 1920,
              height: 1080,
              notice: '已恢复被控端原屏物理分辨率 (1920×1080)',
            ),
          );
          return const YqCommandResult(ok: true);
        }

        if (mode == YqVirtualDisplayMode.extend &&
            !_state.session.remoteVddReady) {
          const fallbackNotice =
              '被控端未安装虚拟显示器驱动（MttVDD），暂无法开启扩展副屏';
          _state = _state.copyWith(
            session: _state.session.copyWith(
              virtualDisplayMode: YqVirtualDisplayMode.off,
              notice: fallbackNotice,
            ),
          );
          return const YqCommandResult(ok: true, message: fallbackNotice);
        }

        final notice = mode == YqVirtualDisplayMode.extend
            ? '已挂载无线虚拟扩展副屏 ($evenW×$evenH@${refreshHz}Hz)'
            : (_state.session.remoteVddReady
                  ? '已开启虚拟屏自适应分辨率 ($evenW×$evenH@${refreshHz}Hz)'
                  : '被控端未安装虚拟屏驱动，已按物理屏幕安全匹配分辨率 ($evenW×$evenH)');
        _state = _state.copyWith(
          session: _state.session.copyWith(
            virtualDisplayMode: mode,
            width: evenW,
            height: evenH,
            fps: refreshHz > 0 ? refreshHz : 60,
            notice: notice,
          ),
        );
        return const YqCommandResult(ok: true);

      case 'share_create':
        if (!_state.allowRemote) {
          const msg = '请先开启「允许远控」后再生成网页分享链接';
          _state = _state.copyWith(
            share: const YqShareLinkState(
              active: false,
              busy: false,
              statusMessage: msg,
              statusKind: 'error',
            ),
          );
          return const YqCommandResult(ok: false, message: msg);
        }
        final trimmedServer = _state.serverUrl.trim().replaceAll(
          RegExp(r'/+$'),
          '',
        );
        final isOfflineDemo =
            !_mockServerExplicitlyCleared &&
            (_state.footerStatus.contains('离线演示') ||
                _state.deviceId.trim().isNotEmpty);
        if (trimmedServer.isEmpty && !isOfflineDemo) {
          const msg = '尚未配置目录服务器地址，无法生成网页分享链接';
          _state = _state.copyWith(
            share: const YqShareLinkState(
              active: false,
              busy: false,
              statusMessage: msg,
              statusKind: 'error',
            ),
          );
          return const YqCommandResult(ok: false, message: msg);
        }
        final rawTtl = (cmd['ttlSecs'] is num)
            ? (cmd['ttlSecs'] as num).toInt()
            : 900;
        final ttlSecs = rawTtl.clamp(60, 3600);
        final mins = (ttlSecs / 60).round();
        final baseUrl = trimmedServer.isNotEmpty
            ? trimmedServer
            : 'https://demo.yqdesk.local:8710';
        final shareId = 'yq_demo_share_${mins}m';
        final shareUrl = '$baseUrl/s/$shareId';
        final expiresUnixMs =
            DateTime.now().millisecondsSinceEpoch + ttlSecs * 1000;
        _state = _state.copyWith(
          share: YqShareLinkState(
            active: true,
            busy: false,
            shareId: shareId,
            shareUrl: shareUrl,
            expiresUnixMs: expiresUnixMs,
            statusMessage: '限时只读网页分享链接已生效',
            statusKind: 'ok',
          ),
        );
        return YqCommandResult(
          ok: true,
          message: '已生成限时只读网页分享链接',
          raw: {
            'ok': true,
            'shareId': shareId,
            'shareUrl': shareUrl,
            'expiresUnixMs': expiresUnixMs,
          },
        );

      case 'share_revoke':
        const revokeMsg = '已撤回网页分享链接，访客画面已立即断开';
        _state = _state.copyWith(
          share: const YqShareLinkState(
            active: false,
            busy: false,
            shareId: '',
            shareUrl: '',
            expiresUnixMs: 0,
            statusMessage: revokeMsg,
            statusKind: 'info',
          ),
        );
        return const YqCommandResult(ok: true, message: revokeMsg);

      case 'send_shortcut':
        return const YqCommandResult(ok: true);
      case 'send_text':
        final txt = (cmd['text'] ?? '').toString();
        if (txt.isNotEmpty) {
          mockSentTexts.add(txt);
        }
        return const YqCommandResult(ok: true);

      case 'set_color_mode':
        if (_state.session.readOnly) {
          return const YqCommandResult(ok: false, message: '仅观看模式下不可切换色彩模式');
        }
        if (!_state.session.colorSupported) {
          return const YqCommandResult(ok: false, message: '远端暂不支持 4:4:4 真彩模式');
        }
        final mode = YqColorMode.fromWire(cmd['mode']);
        _state = _state.copyWith(
          session: _state.session.copyWith(
            colorMode: mode,
            notice: mode == YqColorMode.yuv444
                ? '已切换至 YUV 4:4:4 真彩无损文字模式'
                : '已切换至 YUV 4:2:0 均衡模式',
          ),
        );
        return const YqCommandResult(ok: true);

      case 'set_target_fps':
        if (_state.session.readOnly) {
          return const YqCommandResult(ok: false, message: '仅观看模式下不可调整目标帧率');
        }
        if (!_state.session.highFpsSupported) {
          return const YqCommandResult(ok: false, message: '远端暂不支持高帧率档位');
        }
        final fps = (cmd['fps'] is num) ? (cmd['fps'] as num).toInt() : 60;
        if (fps != 0 && fps != 60 && fps != 120 && fps != 144) {
          return const YqCommandResult(ok: false, message: '不支持的目标帧率档位');
        }
        _state = _state.copyWith(
          session: _state.session.copyWith(
            targetFps: fps,
            fps: fps == 0 ? 60 : fps,
            notice: fps == 0 ? '已切换至自动帧率' : '已切换至 $fps Hz 高刷档位',
          ),
        );
        return const YqCommandResult(ok: true);

      case 'set_gamepad_enabled':
        final enabled = cmd['enabled'] == true;
        if (_state.session.readOnly || !_state.session.gamepadSupported) {
          return const YqCommandResult(ok: false, message: '当前会话不支持手柄透传');
        }
        _state = _state.copyWith(
          session: _state.session.copyWith(
            gamepadEnabled: enabled,
            gamepadBackend: _state.session.gamepadBackend.isNotEmpty
                ? _state.session.gamepadBackend
                : 'fallback',
          ),
        );
        return const YqCommandResult(ok: true);

      case 'port_forward_add':
        if (_state.session.isActive &&
            (_state.session.readOnly || !_state.session.portForwardSupported)) {
          return const YqCommandResult(ok: false, message: '当前会话不支持端口映射');
        }
        final localPort = (cmd['localPort'] is num)
            ? (cmd['localPort'] as num).toInt()
            : 0;
        final remotePort = (cmd['remotePort'] is num)
            ? (cmd['remotePort'] as num).toInt()
            : 0;
        if (localPort < 1 ||
            localPort > 65535 ||
            remotePort < 1 ||
            remotePort > 65535) {
          return const YqCommandResult(
            ok: false,
            message: '端口号必须在 1 到 65535 之间',
          );
        }
        final remoteHost = (cmd['remoteHost'] ?? '127.0.0.1').toString().trim();
        final name = (cmd['name'] ?? '').toString().trim();
        final id = 'pf-${DateTime.now().microsecondsSinceEpoch}';
        final active =
            _state.session.phase == YqSessionPhase.connected &&
            !_state.session.readOnly;
        final rule = YqPortForwardRule(
          id: id,
          name: name.isNotEmpty ? name : '映射 :$localPort -> :$remotePort',
          localPort: localPort,
          boundPort: active ? localPort : 0,
          remoteHost: remoteHost.isNotEmpty ? remoteHost : '127.0.0.1',
          remotePort: remotePort,
          enabled: true,
          activeConns: 0,
        );
        _state = _state.copyWith(portForwards: [..._state.portForwards, rule]);
        return const YqCommandResult(ok: true, message: '已添加端口映射规则');

      case 'port_forward_remove':
        final id = (cmd['id'] ?? '').toString();
        _state = _state.copyWith(
          portForwards: _state.portForwards
              .where((r) => r.id != id)
              .toList(growable: false),
        );
        return const YqCommandResult(ok: true);

      case 'port_forward_toggle':
        if (_state.session.isActive &&
            (_state.session.readOnly || !_state.session.portForwardSupported)) {
          return const YqCommandResult(ok: false, message: '当前会话不支持端口映射');
        }
        final id = (cmd['id'] ?? '').toString();
        final enabled = cmd['enabled'] == true;
        final active =
            enabled &&
            _state.session.phase == YqSessionPhase.connected &&
            !_state.session.readOnly;
        _state = _state.copyWith(
          portForwards: _state.portForwards
              .map(
                (r) => r.id == id
                    ? r.copyWith(
                        enabled: enabled,
                        boundPort: active ? r.localPort : 0,
                        activeConns: active ? r.activeConns : 0,
                      )
                    : r,
              )
              .toList(growable: false),
        );
        return const YqCommandResult(ok: true);

      case 'keymap_select':
        final id = (cmd['id'] ?? '').toString();
        _state = _state.copyWith(activeKeymapId: id);
        return const YqCommandResult(ok: true);

      case 'keymap_save':
        final raw = cmd['preset'];
        if (raw is! Map) {
          return const YqCommandResult(ok: false, message: '键位配置格式无效');
        }
        final preset = YqKeymapPreset.fromJson(
          raw.map((k, v) => MapEntry(k.toString(), v)),
        );
        final presetId = preset.id.isNotEmpty
            ? preset.id
            : 'km-${DateTime.now().microsecondsSinceEpoch}';
        final saved = YqKeymapPreset(
          id: presetId,
          name: preset.name.isNotEmpty ? preset.name : '自定义方案',
          category: preset.category,
          builtin: preset.builtin,
          bindings: preset.bindings,
        );
        final existingIdx = _state.keymapPresets.indexWhere(
          (p) => p.id == presetId,
        );
        final nextPresets = [..._state.keymapPresets];
        if (existingIdx >= 0) {
          nextPresets[existingIdx] = saved;
        } else {
          nextPresets.add(saved);
        }
        _state = _state.copyWith(
          keymapPresets: nextPresets,
          activeKeymapId: saved.id,
        );
        return const YqCommandResult(ok: true, message: '已保存云键位方案');

      case 'keymap_delete':
        final id = (cmd['id'] ?? '').toString();
        final next = _state.keymapPresets
            .where((p) => p.id != id || p.builtin)
            .toList(growable: false);
        final nextActive = _state.activeKeymapId == id
            ? (next.isNotEmpty ? next.first.id : '')
            : _state.activeKeymapId;
        _state = _state.copyWith(
          keymapPresets: next,
          activeKeymapId: nextActive,
        );
        return const YqCommandResult(ok: true);

      case 'macro_save':
        final raw = cmd['macro'];
        if (raw is! Map) {
          return const YqCommandResult(ok: false, message: '快捷键宏格式无效');
        }
        final macro = YqShortcutMacro.fromJson(
          raw.map((k, v) => MapEntry(k.toString(), v)),
        );
        final macroId = macro.id.isNotEmpty
            ? macro.id
            : 'macro-${DateTime.now().microsecondsSinceEpoch}';
        final saved = YqShortcutMacro(
          id: macroId,
          name: macro.name.isNotEmpty ? macro.name : '快捷键宏',
          steps: macro.steps,
        );
        final existingIdx = _state.shortcutMacros.indexWhere(
          (m) => m.id == macroId,
        );
        final nextMacros = [..._state.shortcutMacros];
        if (existingIdx >= 0) {
          nextMacros[existingIdx] = saved;
        } else {
          nextMacros.add(saved);
        }
        _state = _state.copyWith(shortcutMacros: nextMacros);
        return const YqCommandResult(ok: true, message: '已保存快捷键宏');

      case 'macro_delete':
        final id = (cmd['id'] ?? '').toString();
        _state = _state.copyWith(
          shortcutMacros: _state.shortcutMacros
              .where((m) => m.id != id)
              .toList(growable: false),
        );
        return const YqCommandResult(ok: true);

      case 'macro_replay':
        if (_state.session.readOnly) {
          return const YqCommandResult(ok: false, message: '仅观看模式下不可回放快捷键宏');
        }
        final id = (cmd['id'] ?? '').toString();
        final found = _state.shortcutMacros
            .where((m) => m.id == id)
            .firstOrNull;
        if (found == null) {
          return const YqCommandResult(ok: false, message: '未找到指定快捷键宏');
        }
        for (final step in found.steps) {
          sendKey(step.scancode, step.extended, step.down);
        }
        return YqCommandResult(ok: true, message: '已回放快捷键宏「${found.name}」');

      case 'network_doctor_run':
        final parsedServer = Uri.tryParse(_state.serverUrl.trim());
        final hostLabel =
            (parsedServer != null && parsedServer.host.isNotEmpty)
            ? parsedServer.host
            : Uri.parse(kYqBuiltinServerUrl).host;
        final lanOk = _state.lanDiscovery;
        _state = _state.copyWith(
          doctor: YqNetworkDoctorState(
            running: false,
            grade: 'good',
            summary:
                '网络链路优良：双栈连通，自建中继 TCP/UDP 1380B 快速通道与 BBRv3 加速均已就绪',
            advice:
                '当前网络支持 P2P 直连与自建中继 UDP 1380B 低延迟转发，无需额外调整防火墙配置。',
            checkedUnixMs: DateTime.now().millisecondsSinceEpoch,
            items: [
              const YqDoctorItem(
                id: 'dual_stack',
                label: '双栈网卡 (IPv4 / IPv6)',
                status: 'ok',
                latencyMs: 0,
                detail: 'IPv4 已就绪 · 全局可路由 IPv6 已启用',
              ),
              YqDoctorItem(
                id: 'directory',
                label: '目录服务器 HTTPS',
                status: 'ok',
                latencyMs: 18,
                detail: 'HTTPS /health 连通正常 ($hostLabel)',
              ),
              const YqDoctorItem(
                id: 'relay_tcp',
                label: '自建中继 TCP 通道',
                status: 'ok',
                latencyMs: 15,
                detail: '/api/v1/relay 解析成功，中继端口 TCP 握手正常',
              ),
              const YqDoctorItem(
                id: 'relay_udp',
                label: '自建中继 UDP 快速通道',
                status: 'ok',
                latencyMs: 12,
                detail: 'YQUDP01 探针可达 · 1380B 满载 MTU 无分片截断',
              ),
              YqDoctorItem(
                id: 'lan_beacon',
                label: '局域网发现 (UDP 48710)',
                status: lanOk ? 'ok' : 'warn',
                latencyMs: 0,
                detail: lanOk
                    ? 'UDP 48710 局域网广播与发现端口可用'
                    : '局域网自动发现当前已在设置中关闭',
              ),
              YqDoctorItem(
                id: 'proxy_tun',
                label: '代理 / TUN 与直连穿透',
                status: 'ok',
                latencyMs: 0,
                detail: _state.directPhysicalNic
                    ? '已开启「物理网卡穿透直连」，P2P/局域网优先绕过代理 TUN'
                    : '未检测到代理 TUN/Fake-IP 劫持，直连通道干净',
              ),
            ],
            tunDetected: false,
            tunSummary: '',
            proxyRulesSnippet:
                '# YQdesk 直连分流规则 (Clash / Mihomo / Surge)\nrules:\n  - PROCESS-NAME,yqdesk_flutter.exe,DIRECT\n  - DOMAIN,$hostLabel,DIRECT',
            routerAiPrompt:
                '我正在使用基于 QUIC/iroh 的 YQdesk 远程桌面，服务器：$hostLabel，请帮我排查路由器 IPv6 / UPnP 与 Clash TUN 直连规则。',
          ),
        );
        return const YqCommandResult(ok: true, message: '网络诊断完成');

      case 'ai_skill_refresh':
        final ai = _state.aiSkill;
        if (ai.busy) {
          return const YqCommandResult(
            ok: false,
            message: 'AI Skill 操作正在执行中，请稍候',
          );
        }
        final resolvedPath = ai.cliPath.trim().isNotEmpty
            ? ai.cliPath.trim()
            : _defaultMockCliPath();
        final hasInstalled = ai.installedTargets.isNotEmpty;
        final refreshMsg = hasInstalled
            ? '已检测到 yq-cli 组件与已安装 AI Skill（${ai.installedTargets.join(' / ')}）'
            : '已检测到本机 yq-cli 组件，可一键安装 AI Skill';
        _state = _state.copyWith(
          aiSkill: ai.copyWith(
            cliFound: true,
            cliPath: resolvedPath,
            busy: false,
            statusMessage: refreshMsg,
            statusKind: hasInstalled ? 'ok' : 'info',
          ),
        );
        return YqCommandResult(ok: true, message: refreshMsg);

      case 'ai_skill_install':
        final ai = _state.aiSkill;
        if (ai.busy) {
          return const YqCommandResult(
            ok: false,
            message: 'AI Skill 操作正在执行中，请勿重复点击',
          );
        }
        if (!ai.cliFound) {
          const missingMsg = '未检测到同目录 yq-cli 命令行组件，请确认安装文件完整后重试';
          _state = _state.copyWith(
            aiSkill: ai.copyWith(
              busy: false,
              statusMessage: missingMsg,
              statusKind: 'error',
            ),
          );
          return const YqCommandResult(ok: false, message: missingMsg);
        }
        final resolvedPath = ai.cliPath.trim().isNotEmpty
            ? ai.cliPath.trim()
            : _defaultMockCliPath();
        const targets = <String>['Claude Code', 'Codex', 'Antigravity'];
        const installMsg =
            '已成功为 Claude Code、Codex、Antigravity 安装并同步 YQdesk AI Skill';
        _state = _state.copyWith(
          aiSkill: ai.copyWith(
            cliFound: true,
            cliPath: resolvedPath,
            installedTargets: targets,
            busy: false,
            statusMessage: installMsg,
            statusKind: 'ok',
          ),
        );
        return const YqCommandResult(ok: true, message: installMsg);

      case 'gnb_save_and_toggle':
        return _handleMockGnbSaveAndToggle(cmd);

      case 'gnb_refresh':
        return _handleMockGnbRefresh();

      default:
        return YqCommandResult(ok: false, message: '未知指令：$op');
    }
  }

  YqCommandResult _handleMockAccountAuth({
    required bool isRegister,
    required Map<String, dynamic> cmd,
  }) {
    final serverUrl = (cmd['serverUrl'] ?? '').toString().trim();
    final regCode = (cmd['registrationCode'] ?? '').toString().trim();
    final username = (cmd['username'] ?? '').toString().trim();
    final password = (cmd['password'] ?? '').toString();
    final bindThisDevice = cmd['bindThisDevice'] != false;

    final uri = Uri.tryParse(serverUrl);
    final validUrl =
        uri != null &&
        (uri.scheme == 'http' || uri.scheme == 'https') &&
        uri.host.isNotEmpty;
    if (!validUrl) {
      const msg = '请输入有效的目录服务器地址（需以 http:// 或 https:// 开头）';
      _state = _state.copyWith(
        account: _state.account.copyWith(
          busy: false,
          statusMessage: msg,
          statusKind: YqNetworkStatusKind.error,
        ),
      );
      return const YqCommandResult(ok: false, message: msg);
    }
    if (username.length < 3 ||
        username.length > 64 ||
        !RegExp(r'^[A-Za-z0-9_.\-@]+$').hasMatch(username)) {
      const msg = '用户名需为 3~64 位字母、数字或 _.-@';
      _state = _state.copyWith(
        account: _state.account.copyWith(
          busy: false,
          statusMessage: msg,
          statusKind: YqNetworkStatusKind.error,
        ),
      );
      return const YqCommandResult(ok: false, message: msg);
    }
    if (password.length < 8 || password.length > 128) {
      const msg = '密码长度需在 8~128 位之间';
      _state = _state.copyWith(
        account: _state.account.copyWith(
          busy: false,
          statusMessage: msg,
          statusKind: YqNetworkStatusKind.error,
        ),
      );
      return const YqCommandResult(ok: false, message: msg);
    }
    if (isRegister &&
        (regCode.toLowerCase() == 'invalid' || regCode == '0000')) {
      const msg = '服务器注册码无效或已过期';
      _state = _state.copyWith(
        account: _state.account.copyWith(
          busy: false,
          statusMessage: msg,
          statusKind: YqNetworkStatusKind.error,
        ),
      );
      return const YqCommandResult(ok: false, message: msg);
    }
    if (isRegister && username.toLowerCase() == 'taken') {
      const msg = '该用户名已被注册';
      _state = _state.copyWith(
        account: _state.account.copyWith(
          busy: false,
          statusMessage: msg,
          statusKind: YqNetworkStatusKind.error,
        ),
      );
      return const YqCommandResult(ok: false, message: msg);
    }
    if (!isRegister && password == 'wrongpass') {
      const msg = '用户名或密码错误';
      _state = _state.copyWith(
        account: _state.account.copyWith(
          busy: false,
          statusMessage: msg,
          statusKind: YqNetworkStatusKind.error,
        ),
      );
      return const YqCommandResult(ok: false, message: msg);
    }

    final boundPeers = _state.devices.where((d) => d.accountBound).length;
    final okMsg = isRegister
        ? (bindThisDevice ? '账号注册成功，已自动绑定本机' : '账号注册并登录成功')
        : (bindThisDevice ? '登录成功，已自动绑定本机' : '账号登录成功');
    _mockServerExplicitlyCleared = false;
    _state = _state.copyWith(
      serverUrl: serverUrl,
      registrationCode: isRegister && regCode.isNotEmpty
          ? regCode
          : _state.registrationCode,
      footerOnline: true,
      footerStatus: '已连接目录服务器',
      account: YqAccountState(
        loggedIn: true,
        username: username,
        thisDeviceBound: bindThisDevice,
        autoTrustPeers: _state.security.accountAutoTrust,
        requirePassword: _state.security.accountRequirePassword,
        peerCount: boundPeers,
        busy: false,
        statusMessage: okMsg,
        statusKind: YqNetworkStatusKind.ok,
      ),
    );
    return YqCommandResult(ok: true, message: okMsg);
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

  static List<YqDeviceItem> _mergeMockLanDevices(
    List<YqDeviceItem> existing,
    List<YqLanDeviceItem> lanItems,
  ) {
    final result = List<YqDeviceItem>.from(existing);
    for (final lan in lanItems) {
      final idx = result.indexWhere(
        (d) =>
            d.id == lan.id ||
            (d.lanTarget.isNotEmpty && d.lanTarget == lan.id) ||
            (lan.shortId.isNotEmpty && d.id == lan.shortId),
      );
      if (idx >= 0) {
        final prev = result[idx];
        result[idx] = prev.copyWith(
          online: true,
          isLan: true,
          lanAddr: lan.lanAddr,
          lanTarget: lan.id,
          accountBound: prev.accountBound || lan.accountBound,
          lastSeenUnixMs: lan.lastSeenUnixMs > 0
              ? lan.lastSeenUnixMs
              : prev.lastSeenUnixMs,
          gnbIp: lan.gnbIp.isNotEmpty ? lan.gnbIp : prev.gnbIp,
        );
      } else {
        result.add(lan.toDeviceItem());
      }
    }
    return List<YqDeviceItem>.unmodifiable(result);
  }

  static bool _isMockFolderPath(String p, YqFileTransferState ft) {
    final trimmed = p.replaceAll(RegExp(r'[\\/]+$'), '');
    if (ft.localEntries.any((e) => e.path == trimmed && e.isDir) ||
        ft.remoteEntries.any((e) => e.path == trimmed && e.isDir)) {
      return true;
    }
    if (ft.localEntries.any((e) => e.path == trimmed && !e.isDir) ||
        ft.remoteEntries.any((e) => e.path == trimmed && !e.isDir)) {
      return false;
    }
    if (p.endsWith(r'\') || p.endsWith('/')) return true;
    final name = trimmed.split(RegExp(r'[\\/]')).last;
    return name.isNotEmpty && !name.contains('.');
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

  YqCommandResult _handleMockGnbSaveAndToggle(Map<String, dynamic> cmd) {
    final gnb = _state.gnb;
    if (gnb.busy) {
      return const YqCommandResult(
        ok: false,
        message: 'OpenGNB 组网操作正在执行中，请勿重复点击',
      );
    }
    final enabled = cmd['enabled'] == true;
    final rawMode = (cmd['mode'] ?? gnb.mode).toString().trim().toLowerCase();
    final mode = switch (rawMode) {
      'room' => 'room',
      'custom_conf' || 'customconf' => 'custom_conf',
      'account' || '' => 'account',
      _ => '',
    };
    if (mode.isEmpty) {
      const badModeMsg = '不支持的 OpenGNB 组网模式';
      _state = _state.copyWith(
        gnb: gnb.copyWith(
          busy: false,
          statusMessage: badModeMsg,
          statusKind: 'error',
        ),
      );
      return const YqCommandResult(ok: false, message: badModeMsg);
    }

    final roomId = (cmd['roomId'] ?? '').toString().trim();
    final passcode = (cmd['passcode'] ?? '').toString().trim();
    final customConfDir = (cmd['customConfDir'] ?? '').toString().trim();
    final rawIndexAddr = (cmd['indexAddr'] ?? '').toString().trim();
    final indexAddr = rawIndexAddr.isEmpty
        ? kYqDefaultGnbIndexAddr
        : rawIndexAddr;
    final nextPasscodeSet = passcode.isNotEmpty || gnb.passcodeSet;

    if (!enabled) {
      final clearedDevices = _state.devices
          .map((d) => d.gnbIp.isEmpty ? d : d.copyWith(gnbIp: ''))
          .toList(growable: false);
      final clearedLan = _state.lanDevices
          .map((d) => d.gnbIp.isEmpty ? d : d.copyWith(gnbIp: ''))
          .toList(growable: false);
      const stopMsg = 'OpenGNB 虚拟专网已关闭';
      _state = _state.copyWith(
        devices: clearedDevices,
        lanDevices: clearedLan,
        gnb: gnb.copyWith(
          enabled: false,
          running: false,
          busy: false,
          mode: mode,
          roomId: roomId.isNotEmpty || mode == 'room' ? roomId : gnb.roomId,
          passcodeSet: nextPasscodeSet,
          customConfDir: customConfDir.isNotEmpty || mode == 'custom_conf'
              ? customConfDir
              : gnb.customConfDir,
          indexAddr: indexAddr,
          localNodeId: 0,
          virtualIp: '',
          directPeerCount: 0,
          statusMessage: stopMsg,
          statusKind: 'info',
          peers: const [],
        ),
      );
      return const YqCommandResult(ok: true, message: stopMsg);
    }

    if (!gnb.supported || !gnb.binaryFound || !gnb.wintunFound) {
      const missingMsg = '未检测到完整的 OpenGNB (gnb.exe) 或 WinTun 签名驱动组件';
      _state = _state.copyWith(
        gnb: gnb.copyWith(
          enabled: false,
          running: false,
          busy: false,
          mode: mode,
          indexAddr: indexAddr,
          statusMessage: missingMsg,
          statusKind: 'error',
        ),
      );
      return const YqCommandResult(ok: false, message: missingMsg);
    }

    if (mode == 'room' && roomId.isEmpty) {
      const roomErr = '房间号不能为空，请填写 1~32 位房间标识后再启用组网';
      final clearedDevices = _state.devices
          .map((d) => d.gnbIp.isEmpty ? d : d.copyWith(gnbIp: ''))
          .toList(growable: false);
      final clearedLan = _state.lanDevices
          .map((d) => d.gnbIp.isEmpty ? d : d.copyWith(gnbIp: ''))
          .toList(growable: false);
      _state = _state.copyWith(
        devices: clearedDevices,
        lanDevices: clearedLan,
        gnb: gnb.copyWith(
          enabled: false,
          running: false,
          busy: false,
          mode: mode,
          roomId: '',
          passcodeSet: nextPasscodeSet,
          indexAddr: indexAddr,
          localNodeId: 0,
          virtualIp: '',
          directPeerCount: 0,
          statusMessage: roomErr,
          statusKind: 'error',
          peers: const [],
        ),
      );
      return const YqCommandResult(ok: false, message: roomErr);
    }

    if (mode == 'custom_conf' && customConfDir.isEmpty) {
      const confErr = '请填写包含 node.conf 与 route.conf 的自定义配置目录路径';
      final clearedDevices = _state.devices
          .map((d) => d.gnbIp.isEmpty ? d : d.copyWith(gnbIp: ''))
          .toList(growable: false);
      final clearedLan = _state.lanDevices
          .map((d) => d.gnbIp.isEmpty ? d : d.copyWith(gnbIp: ''))
          .toList(growable: false);
      _state = _state.copyWith(
        devices: clearedDevices,
        lanDevices: clearedLan,
        gnb: gnb.copyWith(
          enabled: false,
          running: false,
          busy: false,
          mode: mode,
          customConfDir: '',
          indexAddr: indexAddr,
          localNodeId: 0,
          virtualIp: '',
          directPeerCount: 0,
          statusMessage: confErr,
          statusKind: 'error',
          peers: const [],
        ),
      );
      return const YqCommandResult(ok: false, message: confErr);
    }

    const mockPeers = <YqGnbPeer>[
      YqGnbPeer(
        nodeId: 1002,
        label: 'YQ-AMD',
        virtualIp: '10.199.0.2',
        direct: true,
        latencyMs: 8,
        rxBytes: 184320,
        txBytes: 96256,
      ),
    ];

    final selfId = _state.deviceId.replaceAll(RegExp(r'[\s\u2009\u00A0]+'), '');
    var assignedOnlinePeer = false;
    final linkedDevices = _state.devices
        .map((d) {
          final cleanId = d.id.replaceAll(RegExp(r'[\s\u2009\u00A0]+'), '');
          final isSelf = d.isSelf || (selfId.isNotEmpty && cleanId == selfId);
          if (d.online && !isSelf && !assignedOnlinePeer) {
            assignedOnlinePeer = true;
            return d.copyWith(gnbIp: '10.199.0.2');
          }
          return d.gnbIp.isEmpty ? d : d.copyWith(gnbIp: '');
        })
        .toList(growable: false);

    var assignedLanPeer = false;
    final linkedLan = _state.lanDevices
        .map((lan) {
          if (!assignedLanPeer &&
              (lan.shortId == '619204831' || lan.accountBound)) {
            assignedLanPeer = true;
            return lan.copyWith(gnbIp: '10.199.0.2');
          }
          return lan.gnbIp.isEmpty ? lan : lan.copyWith(gnbIp: '');
        })
        .toList(growable: false);

    final modeDesc = switch (mode) {
      'room' => '房间「$roomId」',
      'custom_conf' => '自定义配置目录',
      _ => '同账号自动组网',
    };
    final okMsg =
        'OpenGNB $modeDesc已启动：本机 10.199.0.1 (Node 1001)，已与 1 台对端建立 P2P 直连';

    _state = _state.copyWith(
      devices: linkedDevices,
      lanDevices: linkedLan,
      gnb: gnb.copyWith(
        enabled: true,
        running: true,
        busy: false,
        serviceManaged: _state.service.running || gnb.serviceManaged,
        mode: mode,
        roomId: mode == 'room' ? roomId : gnb.roomId,
        passcodeSet: mode == 'account' ? true : nextPasscodeSet,
        customConfDir: mode == 'custom_conf'
            ? customConfDir
            : gnb.customConfDir,
        indexAddr: indexAddr,
        localNodeId: 1001,
        virtualIp: '10.199.0.1',
        directPeerCount: 1,
        statusMessage: okMsg,
        statusKind: 'ok',
        peers: mockPeers,
      ),
    );
    return YqCommandResult(ok: true, message: okMsg);
  }

  YqCommandResult _handleMockGnbRefresh() {
    final gnb = _state.gnb;
    if (gnb.busy) {
      return const YqCommandResult(
        ok: false,
        message: 'OpenGNB 组网操作正在执行中，请稍候',
      );
    }
    if (gnb.running) {
      final directCount = gnb.peers.where((p) => p.direct).length;
      final msg =
          '已刷新 OpenGNB 节点状态：本机 ${gnb.virtualIp} (Node ${gnb.localNodeId}) · 直连 $directCount 台';
      _state = _state.copyWith(
        gnb: gnb.copyWith(
          directPeerCount: directCount,
          statusMessage: msg,
          statusKind: 'ok',
        ),
      );
      return YqCommandResult(ok: true, message: msg);
    }
    final ready = gnb.supported && gnb.binaryFound && gnb.wintunFound;
    final msg = ready
        ? 'OpenGNB 与 WinTun 签名驱动已就绪，开启后即可建立虚拟专网直连'
        : '未检测到完整的 OpenGNB 或 WinTun 驱动组件';
    _state = _state.copyWith(
      gnb: gnb.copyWith(
        statusMessage: msg,
        statusKind: ready ? 'info' : 'error',
      ),
    );
    return YqCommandResult(ok: ready, message: msg);
  }

  static String _defaultMockCliPath() => Platform.isWindows
      ? r'C:\Program Files\YQdesk\yq-cli.exe'
      : '/usr/local/bin/yq-cli';

  static String _randomCode(int length) {
    const alphabet = '23456789ABCDEFGHJKLMNPQRSTUVWXYZ';
    final rng = Random();
    return List.generate(
      length,
      (_) => alphabet[rng.nextInt(alphabet.length)],
    ).join();
  }
}
