import 'dart:async';
import 'dart:convert';
import 'dart:ffi' as ffi;
import 'dart:io';
import 'dart:isolate';
import 'dart:math';
import 'dart:ui' show AppLifecycleState, FlutterView, PlatformDispatcher;

import 'package:ffi/ffi.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart' show ThemeMode;

import '../models/device_directory.dart';
import '../models/yq_state.dart';

export '../models/yq_state.dart' show YqActionResult;

part 'desktop_visibility.dart';
part 'yq_ffi_bridge_mock.dart';

// ---- Native C-ABI typedefs matching crates/yq-ffi ----

typedef _YqInitNative = ffi.Int32 Function(ffi.Pointer<Utf8> dataDir);
typedef _YqInitDart = int Function(ffi.Pointer<Utf8> dataDir);

typedef _YqShutdownNative = ffi.Void Function();
typedef _YqShutdownDart = void Function();

typedef _YqGetStateNative = ffi.Pointer<Utf8> Function();
typedef _YqGetStateDart = ffi.Pointer<Utf8> Function();

typedef _YqGetStateSinceNative = ffi.Pointer<Utf8> Function(
  ffi.Uint64 lastRevision,
  ffi.Pointer<ffi.Uint64> outRevision,
);
typedef _YqGetStateSinceDart = ffi.Pointer<Utf8> Function(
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

typedef _YqAndroidPollVideoNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Uint32> outMeta,
  ffi.Pointer<ffi.Uint8> outBuf,
  ffi.Size bufCap,
);
typedef _YqAndroidPollVideoDart = int Function(
  ffi.Pointer<ffi.Uint32> outMeta,
  ffi.Pointer<ffi.Uint8> outBuf,
  int bufCap,
);

typedef _YqAndroidPollAudioNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Uint32> outRate,
  ffi.Pointer<ffi.Uint16> outChannels,
  ffi.Pointer<ffi.Uint8> outBuf,
  ffi.Size bufCap,
);
typedef _YqAndroidPollAudioDart = int Function(
  ffi.Pointer<ffi.Uint32> outRate,
  ffi.Pointer<ffi.Uint16> outChannels,
  ffi.Pointer<ffi.Uint8> outBuf,
  int bufCap,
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
      getStateJsonSince = YqFfiBridge.selectSnapshotReader(
        (symbol) => _tryLookupGetStateSince(lib, symbol),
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
      ),
      gamepad = _tryLookupGamepad(lib),
      androidPollVideo = _tryLookupAndroidPollVideo(lib),
      androidPollAudio = _tryLookupAndroidPollAudio(lib);

  static _YqAndroidPollVideoDart? _tryLookupAndroidPollVideo(
    ffi.DynamicLibrary lib,
  ) {
    try {
      return lib
          .lookupFunction<_YqAndroidPollVideoNative, _YqAndroidPollVideoDart>(
            'yq_ffi_android_poll_video_frame',
          );
    } catch (_) {
      return null;
    }
  }

  static _YqAndroidPollAudioDart? _tryLookupAndroidPollAudio(
    ffi.DynamicLibrary lib,
  ) {
    try {
      return lib
          .lookupFunction<_YqAndroidPollAudioNative, _YqAndroidPollAudioDart>(
            'yq_ffi_android_poll_audio_pcm',
          );
    } catch (_) {
      return null;
    }
  }

  static _YqGamepadDart? _tryLookupGamepad(ffi.DynamicLibrary lib) {
    try {
      return lib.lookupFunction<_YqGamepadNative, _YqGamepadDart>(
        'yq_ffi_input_gamepad',
      );
    } catch (_) {
      return null;
    }
  }

  static _YqGetStateSinceDart? _tryLookupGetStateSince(
    ffi.DynamicLibrary lib,
    String symbol,
  ) {
    try {
      return lib.lookupFunction<_YqGetStateSinceNative, _YqGetStateSinceDart>(
        symbol,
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
  final _YqAndroidPollVideoDart? androidPollVideo;
  final _YqAndroidPollAudioDart? androidPollAudio;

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
        if (Platform.isLinux) {
          candidates.add(_joinPath(exeDir.path, 'lib/$fileName'));
        }
        if (Platform.isMacOS) {
          candidates.add(_joinPath(exeDir.parent.path, 'Frameworks/$fileName'));
        }
        // Only a developer build may search the workspace for Cargo output.
        var cursor = exeDir;
        for (var depth = 0; kDebugMode && depth < 7; depth++) {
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
        // Packaged clients fail closed when their bundle cannot be located.
        if (!kDebugMode) return null;
      }
    }

    for (final candidate in candidates) {
      try {
        if (File(candidate).existsSync()) {
          return ffi.DynamicLibrary.open(candidate);
        }
      } catch (_) {
        if (!kDebugMode) return null;
      }
    }

    // Android resolves the packaged library through its native loader.
    if (!Platform.isAndroid && !kDebugMode) return null;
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
  static const _platform = MethodChannel('com.yqdesk/video_texture');

  static Future<String> androidDataDirectory() async {
    final path = await _platform.invokeMethod<String>('getDataDirectory');
    if (path == null || !path.startsWith('/') || path.length == 1) {
      throw YqStartupFailure.initializationFailed;
    }
    return path;
  }

  YqVideoTextureChannel({MethodChannel? channel})
    : _channel = channel ?? _platform {
    _channel.setMethodCallHandler(_handleNativeCall);
  }

  final MethodChannel _channel;
  VoidCallback? onSessionClose;
  ValueChanged<String>? onSessionWindow;
  ValueChanged<AppLifecycleState>? onSessionLifecycle;
  FlutterView? get sessionView {
    final platform = PlatformDispatcher.instance;
    return platform.views.where((v) => v != platform.implicitView).singleOrNull;
  }

  // Bind the drop to the current connection before another event can switch it.
  final StreamController<List<String>> _droppedFilesController =
      StreamController<List<String>>.broadcast(sync: true);
  bool _fileDragActive = false;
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
    if (!_disposed && !_fileDragActive && paths.isNotEmpty) {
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
    if (call.method == 'onSessionWindow' && call.arguments is String) {
      final event = call.arguments as String;
      switch (event) {
        case 'inactive':
          onSessionLifecycle?.call(AppLifecycleState.inactive);
        case 'hidden':
          onSessionLifecycle?.call(AppLifecycleState.hidden);
        case 'resumed':
          onSessionLifecycle?.call(AppLifecycleState.resumed);
        default:
          onSessionWindow?.call(event);
      }
      return true;
    }
    if (call.method == 'onSessionClose') {
      onSessionClose?.call();
      return true;
    }
    if (call.method == 'onAndroidFrameReady') {
      final args = call.arguments;
      if (args is Map && _markAndroidFrame(args['generation'])) {
        _onAndroidReady?.call();
      }
      return true;
    }
    if (call.method == 'onFilesDropped') {
      final raw = call.arguments;
      if (raw is List && !_fileDragActive && !_disposed) {
        final paths = raw
            .whereType<String>()
            .where((p) => p.trim().isNotEmpty && !p.contains('\x00'))
            .toList(growable: false);
        if (paths.isNotEmpty) {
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

  // The Windows QA runner optionally records the time of this callback.
  // No runtime state, device information or paths cross the channel.
  Future<void> markHomeFrame() async {
    try {
      await _channel.invokeMethod<void>('markHomeFrame');
    } on MissingPluginException {
      // Older Windows runners do not record timing markers.
    } on PlatformException {
      // Instrumentation is optional.
    }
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
    _clearAndroidFrame();
    try {
      await _channel.invokeMethod<dynamic>('disposeTexture');
    } on MissingPluginException {
      // Non-Windows or test harness without runner channel.
    } on PlatformException {
      // Ignore cleanup errors.
    }
  }

  Future<bool> enableChineseIme() async {
    try {
      return await _channel.invokeMethod<bool>('enableChineseIme') ?? false;
    } on MissingPluginException {
      return false;
    } on PlatformException {
      return false;
    }
  }

  Future<bool> setSessionWindow(String mode) =>
      _windowCommand('setSessionWindow', mode);

  Future<bool> sessionWindowAction(String action) =>
      _windowCommand('sessionWindowAction', action);

  Future<bool> _windowCommand(String method, String argument) async {
    try {
      return await _channel.invokeMethod<dynamic>(method, argument) == true;
    } on MissingPluginException {
      return false;
    } on PlatformException {
      return false;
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

  // Android decodes straight to SurfaceTexture and has no DXGI frameSeq.
  int _androidGeneration = 0;
  bool _hasAndroidFrame = false;
  (int, int, int)? _androidFormat;
  VoidCallback? _onAndroidReady;
  bool get hasAndroidFrame => _hasAndroidFrame;

  bool _markAndroidFrame(Object? generation) {
    if (_disposed ||
        generation is! int ||
        generation != _androidGeneration ||
        _androidFormat == null ||
        _hasAndroidFrame) {
      return false;
    }
    _hasAndroidFrame = true;
    return true;
  }

  void _clearAndroidFrame() {
    _androidGeneration++;
    _androidFormat = null;
    _hasAndroidFrame = false;
    if (!_disposed && defaultTargetPlatform == TargetPlatform.android) {
      unawaited(_resetAndroidVideo(_androidGeneration));
    }
  }

  Future<void> _resetAndroidVideo(int generation) async {
    try {
      await _channel.invokeMethod<void>('resetAndroidVideo', {
        'generation': generation,
      });
    } on MissingPluginException {
      // Older runners only support pushVideoFrame.
    } on PlatformException {
      // Late output is still rejected by the generation check.
    }
  }

  /// Returns true once, when the decoder releases its first output to this
  /// session's surface. Ignore late replies from a previous connection.
  Future<bool> pushAndroidVideoFrame({
    required int codec,
    required bool keyframe,
    required int width,
    required int height,
    required int ptsUs,
    required Uint8List data,
  }) async {
    if (_disposed) return false;
    final format = (codec, width, height);
    if (_androidFormat != null && _androidFormat != format) {
      final wasReady = _hasAndroidFrame;
      _clearAndroidFrame();
      if (wasReady) _onAndroidReady?.call();
    }
    _androidFormat = format;
    final generation = _androidGeneration;
    try {
      final rendered = await _channel.invokeMethod<bool>(
        'pushVideoFrame',
        <String, dynamic>{
          'generation': generation,
          'codec': codec,
          'keyframe': keyframe,
          'width': width,
          'height': height,
          'ptsUs': ptsUs,
          'data': data,
        },
      );
      return rendered == true && _markAndroidFrame(generation);
    } on MissingPluginException {
      // Non-Android runner.
    } on PlatformException {
      // Ignore transient MediaCodec reconfiguration errors.
    }
    return false;
  }

  Future<void> pushAndroidAudioPcm({
    required int sampleRate,
    required int channels,
    required Uint8List pcm,
  }) async {
    try {
      await _channel.invokeMethod<dynamic>('pushAudioPcm', <String, dynamic>{
        'sampleRate': sampleRate,
        'channels': channels,
        'pcm': pcm,
      });
    } on MissingPluginException {
      // Non-Android runner.
    } on PlatformException {
      // Ignore transient AudioTrack errors.
    }
  }

  Future<String> startFileDrag(YqTransferItem item, String receiveDir) async {
    if (_disposed || defaultTargetPlatform != TargetPlatform.windows) {
      return 'invalid';
    }
    if (_fileDragActive) return 'busy';
    _fileDragActive = true;
    try {
      return await _channel.invokeMethod<String>('startFileDrag', {
            'path': item.localPath,
            'receiveDir': receiveDir,
            'expectedSize': item.size,
          }) ??
          'error';
    } on MissingPluginException {
      return 'error';
    } on PlatformException {
      return 'error';
    } finally {
      _fileDragActive = false;
    }
  }

  Future<void> cancelFileDrag() async {
    if (!_fileDragActive || _disposed) return;
    try {
      await _channel.invokeMethod<void>('cancelFileDrag');
    } on MissingPluginException {
      // The runner is shutting down.
    } on PlatformException {
      // The native drag may already have ended.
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
    unawaited(cancelFileDrag());
    _disposed = true;
    _nativeRawMouseActive = false;
    onSessionClose = null;
    onSessionWindow = null;
    onSessionLifecycle = null;
    _onAndroidReady = null;
    _channel.setMethodCallHandler(null);
    unawaited(_droppedFilesController.close());
    unawaited(_cursorUnlockedController.close());
  }
}

/// A fixed support reference. Never include native error strings, paths or
/// snapshot contents in user-facing startup diagnostics.
enum YqStartupFailure implements Exception {
  libraryUnavailable('YQ-101'),
  incompatibleLibrary('YQ-102'),
  initializationFailed('YQ-103'),
  invalidState('YQ-104');

  const YqStartupFailure(this.reference);
  final String reference;
}

// A DynamicLibrary cannot cross isolate boundaries. Hold the worker's
// reference until the UI isolate has opened the same image. No FFI entry
// point, runtime, or platform channel is invoked here.
Future<void> _mapWindowsImage((String, SendPort) request) async {
  final (path, ready) = request;
  final library = ffi.DynamicLibrary.open(path);
  final release = ReceivePort();
  try {
    ready.send(release.sendPort);
    // Also release the temporary reference if the UI isolate exits.
    await release.first.timeout(
      const Duration(seconds: 30),
      onTimeout: () => null,
    );
  } finally {
    release.close();
    library.close();
  }
}

enum RemotePowerAction {
  restart('重启'),
  shutdown('关机');

  const RemotePowerAction(this.label);
  final String label;
}

typedef PowerPrompt = ({RemotePowerAction action, String name});

/// Unified state & input bridge between Flutter UI and `yq_ffi`.
class YqFfiBridge extends ChangeNotifier {
  YqFfiBridge._(
    this._native,
    this._state,
    this._isLoading, {
    YqVideoTextureChannel? videoTextureChannel,
  }) : videoTexture = videoTextureChannel ?? YqVideoTextureChannel() {
    videoTexture._onAndroidReady = () {
      if (!_disposed) notifyListeners();
    };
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
  }

  /// Creates a live bridge or throws a [YqStartupFailure]. Only explicit
  /// [YqFfiBridge.mock] callers may ever see the sample device and credentials.
  factory YqFfiBridge.create({
    String? dataDir,
    YqVideoTextureChannel? videoTextureChannel,
  }) => YqFfiBridge.fromNativeLibrary(
    _YqNativeBindings.tryOpenLibrary(),
    dataDir: dataDir,
    videoTextureChannel: videoTextureChannel,
  );

  // The Windows runner retains raw function pointers to the loaded DLL.
  // Keep one process-lifetime mapping across retries and runtime restarts.
  static ffi.DynamicLibrary? _windowsImage;

  @visibleForTesting
  static Future<ffi.DynamicLibrary> openWindowsImage(String path) async {
    final ready = ReceivePort();
    try {
      await Isolate.spawn(
        _mapWindowsImage,
        (path, ready.sendPort),
        onError: ready.sendPort,
        onExit: ready.sendPort,
      );
      final release = await ready.first;
      if (release is! SendPort) throw YqStartupFailure.libraryUnavailable;
      try {
        return ffi.DynamicLibrary.open(path);
      } finally {
        release.send(null);
      }
    } catch (_) {
      throw YqStartupFailure.libraryUnavailable;
    } finally {
      ready.close();
    }
  }

  /// Overlap the packaged DLL's cold load with painting the startup view.
  static String get _windowsLibraryPath => _YqNativeBindings._joinPath(
    File(Platform.resolvedExecutable).parent.path,
    'yq_ffi.dll',
  );

  static Future<ffi.DynamicLibrary?>? _preload;

  // Overlap image mapping with Flutter binding and widget initialization.
  // The worker never calls the ABI. Capture early failures until the first
  // mounted app can display them, then allow a fresh open on explicit retry.
  static void preloadWindowsImage() {
    if (!Platform.isWindows || kDebugMode || _windowsImage != null) return;
    _preload ??= _tryPreload();
  }

  static Future<ffi.DynamicLibrary?> _tryPreload() async {
    try {
      return await openWindowsImage(_windowsLibraryPath);
    } catch (_) {
      return null;
    }
  }

  /// Keep the existing ABI and access checks on the owning UI isolate.
  static Future<YqFfiBridge> createWindows({
    required bool Function() isActive,
  }) async {
    final path = _windowsLibraryPath;
    if (kDebugMode && !File(path).existsSync()) return YqFfiBridge.create();
    final pending = _preload;
    _preload = null;
    final image = _windowsImage ?? await (pending ?? openWindowsImage(path));
    if (image == null) throw YqStartupFailure.libraryUnavailable;
    if (_windowsImage == null) {
      _windowsImage = image;
    } else if (!identical(image, _windowsImage)) {
      image.close();
    }
    if (!isActive()) throw YqStartupFailure.initializationFailed;
    return YqFfiBridge.fromNativeLibrary(_windowsImage);
  }

  @visibleForTesting
  factory YqFfiBridge.fromNativeLibrary(
    ffi.DynamicLibrary? library, {
    String? dataDir,
    YqVideoTextureChannel? videoTextureChannel,
  }) {
    if (library == null) throw YqStartupFailure.libraryUnavailable;
    final _YqNativeBindings native;
    try {
      // Older runtimes could start accepting connections as part of init().
      // Confirm the consent-aware ABI before invoking any lifecycle method.
      final accessVersion = library
          .lookupFunction<ffi.Uint32 Function(), int Function()>(
            'yq_ffi_access_setup_version',
          );
      if (accessVersion() != 1) throw YqStartupFailure.incompatibleLibrary;
      native = _YqNativeBindings(library);
    } catch (_) {
      throw YqStartupFailure.incompatibleLibrary;
    }
    YqFfiBridge? bridge;
    var failure = YqStartupFailure.initializationFailed;
    try {
      // Without an explicit directory, Rust chooses the desktop default.
      final dirPtr = dataDir?.toNativeUtf8(allocator: calloc) ?? ffi.nullptr;
      try {
        if (native.init(dirPtr) != 0) throw failure;
      } finally {
        if (dirPtr != ffi.nullptr) calloc.free(dirPtr);
      }

      failure = YqStartupFailure.invalidState;
      final live = bridge = YqFfiBridge._(
        native,
        const YqState(),
        true,
        videoTextureChannel: videoTextureChannel,
      );
      live._refreshFromNative();
      if (live._isLoading) throw failure;
      return live;
    } catch (_) {
      // A retry must start with no live pollers, channel handlers or runtime.
      if (bridge == null) {
        native.shutdown();
      } else {
        bridge.dispose();
      }
      throw failure;
    }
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
  bool managingSessionWindow = false;

  final YqVideoTextureChannel videoTexture;
  StreamSubscription<void>? _cursorUnlockedSub;
  Timer? _pollTimer;
  Duration? _pollPeriod;
  ffi.Pointer<ffi.Uint64>? _revisionPtr;
  Timer? _androidMediaTimer;
  ffi.Pointer<ffi.Uint8>? _androidMediaBuf;
  int _androidMediaBufCap = 0;
  ffi.Pointer<ffi.Uint32>? _androidMetaPtr;
  ffi.Pointer<ffi.Uint32>? _androidRatePtr;
  ffi.Pointer<ffi.Uint16>? _androidChPtr;
  int _androidVideoInFlight = 0;
  int _androidAudioInFlight = 0;
  YqState _state;
  bool _isLoading;
  bool _disposed = false;
  bool _cursorLockedSynced = false;
  bool _nativeRawMouseActive = false;
  bool _hadBlockingModal = false;
  bool _refreshingFromNative = false;
  int _cursorLockSeq = 0;
  int _sessionEpoch = 0;
  late final desktopVisibility = YqDesktopVisibility._(this);
  // Each capability may arrive in a different update. Keep explicit choices
  // across reconnects, but never carry them to another session.
  bool _colorApplied = false;
  bool _fpsApplied = false;
  bool _padApplied = false;
  YqColorMode? _sessionColor;
  int? _sessionFps;
  bool? _sessionPad;
  bool _prefsHydratedFromNative = false;
  int _mockReleaseAllCount = 0;
  bool _mockServerExplicitlyCleared = false;
  YqColorMode _defaultColorMode = YqColorMode.yuv420;
  int _defaultTargetFps = 60;
  bool _defaultGamepadAutoEnable = false;

  YqColorMode get defaultColorMode => _defaultColorMode;
  int get defaultTargetFps => _defaultTargetFps;
  bool get defaultGamepadAutoEnable => _defaultGamepadAutoEnable;

  void saveThemeMode(ThemeMode mode) {
    final wire = switch (mode) {
      ThemeMode.light => 'light',
      ThemeMode.system => 'system',
      ThemeMode.dark => 'dark',
    };
    dispatch({'op': 'save_ui_preferences', 'themeMode': wire});
  }

  YqCommandResult saveHostVideoPreferences({
    bool? prioritizeMotion,
    bool? adaptiveText,
  }) => dispatch({
    'op': 'save_ui_preferences',
    'prioritizeMotion': ?prioritizeMotion,
    'adaptiveText': ?adaptiveText,
  });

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
    _prefsHydratedFromNative = true;
    dispatch({
      'op': 'save_ui_preferences',
      if (colorMode != null) 'defaultColorMode': colorMode.wireValue,
      if (targetFps != null &&
          (targetFps == 60 || targetFps == 120 || targetFps == 144))
        'defaultTargetFps': targetFps,
      'defaultGamepadAutoEnable': ?gamepadAutoEnable,
    });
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
  @visibleForTesting
  String? mockNextTextError;
  int _lastNativeRevision = 0;
  String _lastConnectTarget = '';
  String _lastConnectPermission = 'control';
  // Only a prompt survives the initial dial. Never retry a power command.
  PowerPrompt? _powerPrompt;
  PowerPrompt? get powerPrompt => _powerPrompt;
  void clearPowerPrompt() => _powerPrompt = null;
  bool _lastConnectHeadlessTerminal = false;
  bool _lastConnectHeadlessFiles = false;
  bool _startInDesktopPreview = false;
  bool get startInDesktopPreview => _startInDesktopPreview;
  String get lastConnectTarget => _lastConnectTarget;
  String get lastConnectModeLabel {
    if (_lastConnectHeadlessFiles) return '文件传输';
    if (_lastConnectHeadlessTerminal) return '终端';
    if (_startInDesktopPreview) return '桌面预览 · 仅观看';
    return _lastConnectPermission == 'view' ? '仅观看' : '远程控制';
  }

  @visibleForTesting
  final List<Map<String, dynamic>> mockDispatchedCommands = [];
  @visibleForTesting
  YqCommandResult Function(String op)? mockDisplayRecovery;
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
    desktopVisibility._observe(prev, next);
    if (next.phase != YqSessionPhase.connecting &&
        next.phase != YqSessionPhase.connected) {
      _powerPrompt = null;
    }
    if (prev.phase != next.phase ||
        prev.peerLabel != next.peerLabel ||
        (_pendingDisplay != null &&
            _pendingDisplay?.attempt != _state.connectionTrace?.attemptId)) {
      _pendingDisplay = null;
      videoTexture._clearAndroidFrame();
      _colorApplied = _fpsApplied = _padApplied = false;
    } else if (defaultTargetPlatform == TargetPlatform.android) {
      final active = prev.activeDisplay;
      if (prev.headlessTerminal != next.headlessTerminal ||
          prev.headlessFiles != next.headlessFiles ||
          (active != null && active.idLabel != next.activeDisplay?.idLabel)) {
        videoTexture._clearAndroidFrame();
      }
    }
    if (prev.isActive != next.isActive ||
        (next.isActive && prev.peerLabel != next.peerLabel)) {
      _sessionEpoch++;
      _sessionColor = null;
      _sessionFps = null;
      _sessionPad = null;
    } else if ((_canTransferFiles(prev) && !_canTransferFiles(next)) ||
        prev.activeDisplay?.idLabel != next.activeDisplay?.idLabel ||
        prev.headlessFiles != next.headlessFiles ||
        prev.headlessTerminal != next.headlessTerminal ||
        prev.fileTransfer.receiveDir != next.fileTransfer.receiveDir) {
      // Restoring access or switching back must not revive an old gesture.
      _sessionEpoch++;
    }
    final pending = _pendingDisplay;
    if (pending != null &&
        (defaultTargetPlatform == TargetPlatform.android ||
            next.frameSeq > pending.before) &&
        (pending.requestId == null ||
            (next.frameSeq > prev.frameSeq &&
                next.displays.where((d) => d.active).singleOrNull?.idLabel ==
                    pending.id &&
                next.displayReport.requestId == pending.requestId &&
                next.displayReport.displayId.toString() == pending.id)) &&
        (pending.id == null ||
            next.displays.any((d) => d.active && d.idLabel == pending.id))) {
      _pendingDisplay = null;
    }
  }

  // A live transport alone cannot tell us if a control surface is visible.
  // The screen owns registration. Media readiness belongs to this session.
  bool _controlSurfaceMounted = false;
  ({String? id, String? attempt, int before, int? requestId})? _pendingDisplay;
  bool get awaitingDisplay => _pendingDisplay != null;

  void setControlSurfaceMounted(bool mounted) {
    if (_disposed || _controlSurfaceMounted == mounted) return;
    _controlSurfaceMounted = mounted;
    _syncCursorLockFromState();
  }

  bool get hasDesktopFrame {
    final s = _state.session;
    return s.phase == YqSessionPhase.connected &&
        !s.isHeadless &&
        s.width > 0 &&
        s.height > 0 &&
        _pendingDisplay == null &&
        !desktopVisibility.waitingForFrame &&
        (s.frameSeq > 0 ||
            (defaultTargetPlatform != TargetPlatform.macOS &&
                videoTexture.hasAndroidFrame));
  }

  bool get canControlDesktop =>
      !_disposed &&
      (defaultTargetPlatform != TargetPlatform.macOS ||
          _lastConnectPermission != 'view') &&
      _controlSurfaceMounted &&
      hasDesktopFrame &&
      !_state.session.desktopReadOnly &&
      _state.session.pinAlert == null &&
      _state.prompt == null;

  void _syncCursorLockFromState({bool forceUnlock = false}) {
    final session = _state.session;
    final hasBlockingModal = _state.prompt != null || session.pinAlert != null;
    final enteredBlockingModal = hasBlockingModal && !_hadBlockingModal;
    _hadBlockingModal = hasBlockingModal;

    final shouldLock =
        !forceUnlock && canControlDesktop && session.relativeMouse;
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
    _state = next;
    _updateSessionEpoch(prevSession, _state.session);
    if (isLoading != null) {
      _isLoading = isLoading;
    }
    _syncCursorLockFromState();
    _applyDefaultStreamPreferencesIfConnected();
    notifyListeners();
  }

  void refresh() {
    if (_native != null) {
      dispatch({'op': 'refresh_devices'});
    } else {
      notifyListeners();
    }
  }

  /// Older libraries may only support the full snapshot entry point.
  @visibleForTesting
  static T? selectSnapshotReader<T>(T? Function(String symbol) lookup) =>
      lookup('yq_ffi_get_ui_json_since_v3') ??
      lookup('yq_ffi_get_ui_json_since_v2') ??
      lookup('yq_ffi_get_ui_json_since') ??
      lookup('yq_ffi_get_state_json_since');

  // Unlike legacy full snapshots, v2 transfer rows must be complete. Decoding
  // a malformed row with legacy defaults could hide active transfers.
  static YqTransferItem _decodeTransferRow(Object? row) {
    if (row
        case <String, dynamic>{
          'id': final String id,
          'name': String(),
          'direction': 'send' || 'recv',
          'state':
              'waiting' || 'transferring' || 'paused' || 'done' || 'failed',
          'stateLabel': String(),
          'size': int() && >= 0,
          'doneBytes': int() && >= 0,
          'progress': num() && >= 0 && <= 1,
          'localPath': String(),
          'error': String(),
          'canCancel': bool(),
          'canOpenFolder': bool(),
          'canPause': bool(),
          'canResume': bool(),
          'canRetry': bool(),
          'isFolder': bool(),
        }
        when id.isNotEmpty) {
      return YqTransferItem.fromJson(row);
    }
    throw YqStartupFailure.invalidState;
  }

  // Rust bounds scrollback at 128 KiB of UTF-8. A UTF-16 view cannot
  // contain more code units than that. Never split a surrogate pair.
  static YqTerminalState _appendTerminal(YqTerminalState old, Object? delta) {
    if (delta
        case <String, dynamic>{
          'termId': final int id,
          'baseSeq': final int base,
          'outputSeq': final int seq,
          'dropUtf16': final int drop,
          'append': final String append,
        }
        when delta.length == 5 &&
            (old.phase == YqTerminalPhase.open ||
                old.phase == YqTerminalPhase.opening) &&
            id > 0 &&
            id == old.termId &&
            base == old.outputSeq &&
            seq > base &&
            drop >= 0 &&
            drop <= old.output.length &&
            append.isNotEmpty &&
            old.output.length - drop + append.length <= 128 * 1024) {
      if (drop < old.output.length &&
          old.output.codeUnitAt(drop) & 0xfc00 == 0xdc00) {
        throw YqStartupFailure.invalidState;
      }
      return old.copyWith(
        output: old.output.substring(drop) + append,
        outputSeq: seq,
      );
    }
    throw YqStartupFailure.invalidState;
  }

  // The VM can parse JSON straight from UTF-8, without allocating a second
  // full-size string for every directory listing, terminal or HUD update.
  static final _snapshotDecoder = utf8.decoder.fuse(json.decoder);

  @visibleForTesting
  static YqState decodeNativeSnapshot(String raw, {YqState? previous}) =>
      decodeNativeSnapshotBytes(utf8.encode(raw), previous: previous);

  @visibleForTesting
  static YqState decodeNativeSnapshotBytes(List<int> raw, {YqState? previous}) {
    final dynamic json;
    try {
      json = _snapshotDecoder.convert(raw);
    } on FormatException {
      throw YqStartupFailure.invalidState;
    }
    if (json is Map<String, dynamic> &&
        (json.containsKey('hud') ||
            json.containsKey('transfers') ||
            json.containsKey('terminal'))) {
      final hud = json['hud'];
      final rows = json['transfers'];
      final hasTransfers = json.containsKey('transfers');
      final hasTerminal = json.containsKey('terminal');
      if (previous == null ||
          hud is! Map<String, dynamic> ||
          json.length != 1 + (hasTransfers ? 1 : 0) + (hasTerminal ? 1 : 0) ||
          (hasTransfers && rows is! List)) {
        throw YqStartupFailure.invalidState;
      }
      try {
        var session = previous.session.withHud(hud);
        if (rows is List) {
          final files = previous.session.fileTransfer;
          final old = files.transfers;
          var changed = rows.length != old.length;
          final items = List<YqTransferItem>.generate(rows.length, (index) {
            final item = _decodeTransferRow(rows[index]);
            if (index < old.length && item == old[index]) return old[index];
            changed = true;
            return item;
          }, growable: false);
          if (changed) {
            session = session.copyWith(
              fileTransfer: files.copyWith(transfers: items),
            );
          }
        }
        if (hasTerminal) {
          final terminal = _appendTerminal(
            previous.session.terminal,
            json['terminal'],
          );
          // A strictly newer outputSeq already proves the session changed.
          return previous.copyWith(
            session: session.copyWith(terminal: terminal),
          );
        }
        return session == previous.session
            ? previous
            : previous.copyWith(session: session);
      } on TypeError {
        throw YqStartupFailure.invalidState;
      }
    }
    // Rust emits {} on serialization errors. An empty ID is valid before
    // directory registration, but a missing ID or permission flag is not.
    if (json is! Map<String, dynamic> ||
        json['deviceId'] is! String ||
        json['needsAccessSetup'] is! bool ||
        json['allowRemote'] is! bool ||
        json['beingControlled'] is! bool ||
        json['session'] is! Map<String, dynamic> ||
        json['session']['phase'] is! String) {
      throw YqStartupFailure.invalidState;
    }
    return YqState.fromJson(json);
  }

  @visibleForTesting
  static Duration pollPeriodFor(YqSessionState session) {
    if (session.phase == YqSessionPhase.connecting ||
        session.phase == YqSessionPhase.reconnecting ||
        (session.phase == YqSessionPhase.connected &&
            (session.terminal.phase == YqTerminalPhase.open ||
                session.terminal.phase == YqTerminalPhase.opening))) {
      return const Duration(milliseconds: 40);
    }
    return session.phase == YqSessionPhase.connected
        ? const Duration(milliseconds: 100)
        : const Duration(milliseconds: 200);
  }

  void _syncPollers(_YqNativeBindings native) {
    final period = pollPeriodFor(_state.session);
    if (_pollPeriod != period) {
      _pollPeriod = period;
      _pollTimer?.cancel();
      _pollTimer = Timer.periodic(period, (_) => _refreshFromNative());
    }
    if (!Platform.isAndroid) return;
    if (_state.session.phase == YqSessionPhase.connected &&
        (native.androidPollVideo != null || native.androidPollAudio != null)) {
      _androidMediaTimer ??= Timer.periodic(
        const Duration(milliseconds: 8),
        (_) => _pumpAndroidMedia(),
      );
    } else {
      _androidMediaTimer?.cancel();
      _androidMediaTimer = null;
      _freeAndroidScratch();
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
        final revPtr = _revisionPtr ??= calloc<ffi.Uint64>();
        revPtr.value = _lastNativeRevision;
        ptr = sinceFn(_lastNativeRevision, revPtr);
        nextRevision = revPtr.value;
        if (ptr == ffi.nullptr) {
          _lastNativeRevision = nextRevision;
          return;
        }
      } else {
        ptr = native.getStateJson();
        if (ptr == ffi.nullptr) return;
      }

      final YqState next;
      try {
        // This view borrows the native buffer. Consume it synchronously and
        // release it before any callbacks (including listener re-entry).
        next = decodeNativeSnapshotBytes(
          ptr.cast<ffi.Uint8>().asTypedList(ptr.length),
          previous: _lastNativeRevision == 0 ? null : _state,
        );
      } catch (_) {
        _lastNativeRevision = 0;
        return;
      } finally {
        native.freeString(ptr);
      }

      try {
        final prevSession = _state.session;
        final prevPhase = prevSession.phase;
        if (identical(next, _state)) {
          _lastNativeRevision = nextRevision;
          return;
        }
        _state = next;
        if (prevPhase != next.session.phase ||
            prevSession.terminal.phase != next.session.terminal.phase ||
            _pollTimer == null) {
          _syncPollers(native);
        }
        if (!_prefsHydratedFromNative) {
          _prefsHydratedFromNative = true;
          _defaultColorMode = YqColorMode.fromWire(_state.defaultColorMode);
          if (_state.defaultTargetFps == 60 ||
              _state.defaultTargetFps == 120 ||
              _state.defaultTargetFps == 144) {
            _defaultTargetFps = _state.defaultTargetFps;
          }
          _defaultGamepadAutoEnable = _state.defaultGamepadAutoEnable;
        }
        _updateSessionEpoch(prevSession, _state.session);
        _lastNativeRevision = nextRevision;
        _isLoading = false;
        _syncCursorLockFromState();
        _applyDefaultStreamPreferencesIfConnected();
        notifyListeners();
      } catch (_) {
        // Keep the last known good state and request a complete replacement.
        _lastNativeRevision = 0;
      }
    } finally {
      _refreshingFromNative = false;
    }
  }

  void _applyDefaultStreamPreferencesIfConnected() {
    final s = _state.session;
    if (s.phase != YqSessionPhase.connected ||
        s.desktopReadOnly ||
        s.isHeadless ||
        s.pinAlert != null) {
      return;
    }

    if (!_colorApplied && s.colorSupported) {
      _colorApplied = true;
      final color = _sessionColor ?? _defaultColorMode;
      if ((_sessionColor != null || color != YqColorMode.yuv420) &&
          s.colorMode != color) {
        setColorMode(color);
      }
    }
    if (!_fpsApplied && s.highFpsSupported) {
      _fpsApplied = true;
      final fps = _sessionFps ?? _defaultTargetFps;
      if ((_sessionFps != null || fps != 60) && s.targetFps != fps) {
        setTargetFps(fps);
      }
    }
    if (!_padApplied && s.gamepadSupported) {
      _padApplied = true;
      final pad = _sessionPad ?? _defaultGamepadAutoEnable;
      if ((_sessionPad != null || pad) && s.gamepadEnabled != pad) {
        setGamepadEnabled(pad);
      }
    }
  }

  YqCommandResult dispatch(Map<String, dynamic> command) {
    if (_disposed) {
      return const YqCommandResult(ok: false, message: '桥接已释放');
    }
    if (const {
          'send_shortcut',
          'send_text',
          'macro_replay',
        }.contains(command['op']) &&
        !canControlDesktop) {
      return const YqCommandResult(
        ok: false,
        message: '当前无法控制桌面，请等待画面就绪并确认控制权限',
      );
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

  void setInputFeedback(bool enabled) {
    // Optional on older native libraries. No retries on ordinary HUD updates.
    dispatch({'op': 'set_input_feedback', 'enabled': enabled});
  }

  YqCommandResult toggleAllowRemote() =>
      dispatch({'op': 'toggle_allow_remote'});

  YqCommandResult setAllowRemote(bool enabled) =>
      dispatch({'op': 'toggle_allow_remote', 'enabled': enabled});

  YqCommandResult newTicket() => dispatch({'op': 'new_ticket'});

  YqCommandResult disconnectAll() => dispatch({'op': 'disconnect_all'});

  YqCommandResult disconnectControlled() =>
      dispatch({'op': 'disconnect_controlled'});

  YqCommandResult answerPrompt(
    String decision, {
    required String requestId,
    required bool trust,
  }) => dispatch({
    'op': 'prompt_answer',
    'requestId': requestId,
    'decision': decision,
    'trust': trust,
  });

  YqShareParseResult parseShareText(String text) {
    // Older invitations carry the device ID in the host. Resolve them the
    // same way in both connection forms before falling back to native parsing.
    final trimmed = text.trim();
    if (trimmed.startsWith('yq1://')) {
      final uri = Uri.tryParse(trimmed);
      if (uri == null ||
          uri.userInfo.isNotEmpty ||
          !RegExp(r'^\d{9}$').hasMatch(uri.host)) {
        return const YqShareParseResult(ok: false);
      }
      try {
        return YqShareParseResult(
          ok: true,
          id: uri.host,
          code: uri.queryParameters['code'],
          isTicket: true,
        );
      } on FormatException {
        return const YqShareParseResult(ok: false);
      }
    }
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

  YqCommandResult setNetworkRouteMode(String mode) =>
      dispatch({'op': 'set_network_route_mode', 'mode': mode});

  YqCommandResult triggerGnbHotUpgrade() =>
      dispatch({'op': 'trigger_gnb_hot_upgrade'});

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
    bool? accountPromptOnly,
  }) => dispatch({
    'op': 'save_security',
    'authCode': authCode,
    'authPrompt': authPrompt,
    'authDual': authDual,
    'refreshMode': refreshMode,
    'allowTerminal': ?allowTerminal,
    'accountAutoTrust': ?accountAutoTrust,
    'accountRequirePassword': ?accountRequirePassword,
    'accountPromptOnly': ?accountPromptOnly,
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
  }) => dispatch({'op': 'set_device_tags', 'id': id, 'tags': tags});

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

  YqCommandResult displayRecoveryStatus() =>
      dispatch({'op': 'display_recovery_status'});

  YqCommandResult retryDisplayRecovery() =>
      dispatch({'op': 'retry_display_recovery'});

  YqCommandResult setVirtualDisplay({
    required YqVirtualDisplayMode mode,
    required int width,
    required int height,
    int refreshHz = 60,
  }) => _dispatchDisplayChange({
    'op': 'set_virtual_display',
    'mode': mode.wireValue,
    'width': width,
    'height': height,
    'refreshHz': refreshHz,
  });

  // A mode can survive selecting a different (physical) screen. Only the
  // current peer report and a unique active screen may identify the target.
  int? get followDisplayId {
    final s = _state.session;
    final report = s.displayReport;
    if ((defaultTargetPlatform != TargetPlatform.windows &&
            defaultTargetPlatform != TargetPlatform.macOS) ||
        (defaultTargetPlatform == TargetPlatform.macOS &&
            _lastConnectPermission == 'view') ||
        s.phase != YqSessionPhase.connected ||
        s.desktopReadOnly ||
        s.isHeadless ||
        s.pinAlert != null ||
        _state.prompt != null ||
        !s.virtualDisplaySupported ||
        !s.virtualDisplayFollowSupported ||
        !s.remoteVddReady ||
        s.virtualDisplayMode == YqVirtualDisplayMode.off ||
        report.seq <= 0 ||
        report.displayId == null ||
        report.width <= 0 ||
        report.height <= 0 ||
        (report.requestId != 0 && !report.accepted)) {
      return null;
    }
    final active = s.displays.where((d) => d.active).singleOrNull;
    return active?.idLabel == report.displayId.toString()
        ? report.displayId
        : null;
  }

  YqCommandResult resizeVirtualDisplay({
    required int requestId,
    required int displayId,
    required int width,
    required int height,
    required int refreshHz,
  }) {
    if (requestId <= 0 || !hasDesktopFrame || followDisplayId != displayId) {
      return const YqCommandResult(ok: false, message: '当前虚拟屏不可调整');
    }
    return _dispatchDisplayChange(
      {
        'op': 'resize_virtual_display',
        'requestId': requestId,
        'displayId': displayId,
        'width': width,
        'height': height,
        'refreshHz': refreshHz,
      },
      id: displayId,
      requestId: requestId,
    );
  }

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
    bool preview = false,
    PowerPrompt? powerPrompt,
  }) {
    if (managingSessionWindow &&
        _state.session.isActive &&
        !(_state.session.phase == YqSessionPhase.error &&
            target.trim() == _lastConnectTarget)) {
      return const YqCommandResult(ok: false, message: '已有远控窗口，请先结束当前会话');
    }
    final trimmedTarget = target.trim();
    final headless = headlessTerminal || headlessFiles;
    final effectivePermission = headless
        ? 'control'
        : (DeviceAccess.macViewOnly ? 'view' : permission);
    _startInDesktopPreview =
        preview && effectivePermission == 'view' && !headless;
    if (trimmedTarget.isNotEmpty) {
      _lastConnectTarget = trimmedTarget;
      _lastConnectPermission = effectivePermission;
      _lastConnectHeadlessTerminal = headlessTerminal;
      _lastConnectHeadlessFiles = headlessFiles;
    }
    _powerPrompt = !headless && effectivePermission == 'control' && !preview
        ? powerPrompt
        : null;
    final result = dispatch({
      'op': 'connect',
      'target': target,
      'code': code,
      'permission': effectivePermission,
      'headlessTerminal': headlessTerminal,
      'headlessFiles': headlessFiles,
    });
    if (!result.ok) _powerPrompt = null;
    return result;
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
      preview: _startInDesktopPreview,
    );
  }

  YqCommandResult setVideoPaused(bool paused) {
    final result = dispatch({'op': 'set_video_paused', 'paused': paused});
    if (result.ok) {
      final pending = _pendingDisplay;
      if (!paused &&
          pending != null &&
          (defaultTargetPlatform == TargetPlatform.windows ||
              defaultTargetPlatform == TargetPlatform.macOS)) {
        // A manual restart asks the peer for its current active screen.
        // Require a fresh receipt even when the selected screen vanished.
        _pendingDisplay = (
          id: null,
          attempt: pending.attempt,
          before: max(pending.before, _state.session.frameSeq),
          requestId: null,
        );
      }
      desktopVisibility._videoChoice(paused);
    }
    return result;
  }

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

  YqCommandResult selectDisplay(Object id) {
    // A same-screen fallback may only send the numbered resize reply.
    // Do not replace its frame gate with an unrelated switch request.
    final pending = _pendingDisplay;
    if ((pending?.requestId != null && pending?.id == id.toString()) ||
        (pending == null &&
            _state.session.displays.any((d) => d.active && d.rawId == id))) {
      return const YqCommandResult(ok: true);
    }
    if ((defaultTargetPlatform == TargetPlatform.windows ||
            defaultTargetPlatform == TargetPlatform.macOS) &&
        _state.session.displays.isNotEmpty &&
        !_state.session.displays.any((d) => d.idLabel == id.toString())) {
      return const YqCommandResult(ok: false, message: '显示屏已不可用，请重新选择');
    }
    return _dispatchDisplayChange({'op': 'select_display', 'id': id}, id: id);
  }

  YqCommandResult _dispatchDisplayChange(
    Map<String, dynamic> change, {
    Object? id,
    int? requestId,
  }) {
    final android = defaultTargetPlatform == TargetPlatform.android;
    if (!(android && id != null) &&
        defaultTargetPlatform != TargetPlatform.macOS &&
        defaultTargetPlatform != TargetPlatform.windows) {
      return dispatch(change);
    }
    // The old screen remains current until the peer confirms the selection.
    // Block input now, then require a fresh native frame receipt on that screen.
    releaseAllInput();
    final previous = _pendingDisplay;
    _sessionEpoch++;
    _pendingDisplay = (
      id: id?.toString(),
      attempt: _state.connectionTrace?.attemptId,
      before: max(previous?.before ?? 0, _state.session.frameSeq),
      requestId: requestId,
    );
    final result = dispatch(change);
    if (!result.ok) {
      _pendingDisplay = previous;
    } else if (android && _pendingDisplay != null) {
      videoTexture._clearAndroidFrame();
    }
    if (!_disposed) notifyListeners();
    return result;
  }

  YqCommandResult setQualityTier(YqQualityTier tier) =>
      dispatch({'op': 'set_quality_tier', 'tier': tier.wireValue});

  YqCommandResult setPrivacyMode(bool enabled) =>
      dispatch({'op': 'set_privacy_mode', 'enabled': enabled});

  String get powerSessionId {
    final s = _state.session;
    if (_disposed ||
        _lastConnectPermission != 'control' ||
        s.phase != YqSessionPhase.connected ||
        s.isHeadless ||
        s.desktopReadOnly ||
        s.pinAlert != null ||
        _state.prompt != null) {
      return '';
    }
    return s.powerSessionId;
  }

  YqCommandResult remotePower(RemotePowerAction action, String sessionId) {
    if (sessionId.isEmpty || sessionId != powerSessionId) {
      return const YqCommandResult(ok: false, message: '控制会话已变化，已取消操作');
    }
    return dispatch({
      'op': 'remote_power',
      'action': action.name,
      'powerSessionId': sessionId,
    });
  }

  YqCommandResult setRelativeMouse(bool enabled) {
    final res = dispatch({'op': 'set_relative_mouse', 'enabled': enabled});
    final shouldLock =
        enabled &&
        res.ok &&
        _state.prompt == null &&
        _state.session.pinAlert == null &&
        _state.session.phase == YqSessionPhase.connected &&
        !_state.session.isHeadless &&
        !_state.session.desktopReadOnly;
    if (shouldLock != _cursorLockedSynced || !shouldLock) {
      _cursorLockedSynced = shouldLock;
      unawaited(_applyNativeCursorLock(shouldLock));
    }
    return res;
  }

  YqCommandResult setAudio(bool enabled) {
    final result = dispatch({'op': 'set_audio', 'enabled': enabled});
    if (result.ok) desktopVisibility._audioChoice(enabled);
    return result;
  }

  YqCommandResult setRemoteMute(bool muted) =>
      dispatch({'op': 'set_remote_mute', 'muted': muted});

  YqCommandResult setClipboard(bool enabled) =>
      dispatch({'op': 'set_clipboard', 'enabled': enabled});

  YqCommandResult sendShortcut(String combo) =>
      dispatch({'op': 'send_shortcut', 'combo': combo});

  YqCommandResult sendText(String text) =>
      dispatch({'op': 'send_text', 'text': text});

  // ---- Stage 4A True-Color & High-FPS + R2 UU Feature commands ----

  YqCommandResult setColorMode(YqColorMode mode) {
    final result = dispatch({'op': 'set_color_mode', 'mode': mode.wireValue});
    if (result.ok) {
      _colorApplied = true;
      _sessionColor = mode;
    }
    return result;
  }

  YqCommandResult setTargetFps(int fps) {
    final result = dispatch({'op': 'set_target_fps', 'fps': fps});
    if (result.ok) {
      _fpsApplied = true;
      _sessionFps = fps;
    }
    return result;
  }

  YqCommandResult setGamepadEnabled(bool enabled) {
    final result = dispatch({'op': 'set_gamepad_enabled', 'enabled': enabled});
    if (result.ok) {
      _padApplied = true;
      _sessionPad = enabled;
    }
    return result;
  }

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

  static bool _canTransferFiles(YqSessionState session) =>
      session.phase == YqSessionPhase.connected &&
      !session.readOnly &&
      session.fileSupported &&
      session.pinAlert == null;

  bool get canTransferFiles =>
      !_disposed &&
      !awaitingDisplay &&
      _state.prompt == null &&
      _canTransferFiles(_state.session);

  // Recheck at confirmation, even if a same-name reconnection occurred
  // between Flutter frames.
  Object fileSessionIdentity() =>
      (this, _sessionEpoch, _state.connectionTrace?.attemptId);

  YqCommandResult fileSend(List<String> paths, {bool mountClipboard = false}) =>
      dispatch({
        'op': 'file_send',
        'paths': paths,
        if (mountClipboard) 'mountClipboard': true,
      });

  YqCommandResult clipboardConfirmSync() =>
      dispatch({'op': 'clipboard_confirm_sync'});

  YqCommandResult clipboardCancelSync() =>
      dispatch({'op': 'clipboard_cancel_sync'});

  YqCommandResult clipboardDismiss() => dispatch({'op': 'clipboard_dismiss'});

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

  YqCommandResult exportDiagnosticBundle() =>
      dispatch({'op': 'export_diagnostic_bundle'});

  Future<YqCommandResult?> pickAndSendFiles() async {
    if (!canTransferFiles) return null;
    if (desktopVisibility._pickerOpen) return null;
    final identity = fileSessionIdentity();
    desktopVisibility.cancelPending();
    desktopVisibility._pickerOpen = true;
    final List<String> paths;
    try {
      paths = await videoTexture.pickFiles();
    } finally {
      desktopVisibility._pickerOpen = false;
    }
    if (paths.isEmpty ||
        !canTransferFiles ||
        fileSessionIdentity() != identity) {
      return null;
    }
    return fileSend(paths);
  }

  // ---- Zero-JSON high-frequency input C-ABI ----

  void sendMouseMove(double nx, double ny) {
    if (!canControlDesktop) return;
    final clampedX = nx.clamp(0.0, 1.0);
    final clampedY = ny.clamp(0.0, 1.0);
    if (_native != null) {
      _native.mouseMove(clampedX, clampedY);
    } else {
      mockMouseMoves.add((nx: clampedX, ny: clampedY));
    }
  }

  void sendMouseRel(int dx, int dy) {
    if (!canControlDesktop) return;
    if (_native != null) {
      _native.mouseRel(dx, dy);
    } else {
      mockMouseRels.add((dx: dx, dy: dy));
    }
  }

  void sendMouseButton(int button, bool down, double nx, double ny) {
    if (_pendingDisplay != null) return;
    // macOS releases held input at deactivation. Never send a late
    // button-up into a new screen or a view-only preview.
    if ((down || defaultTargetPlatform == TargetPlatform.macOS) &&
        !canControlDesktop) {
      return;
    }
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
    if (!canControlDesktop) return;
    final clampedX = nx.clamp(0.0, 1.0);
    final clampedY = ny.clamp(0.0, 1.0);
    if (_native != null) {
      _native.wheel(dx120, dy120, clampedX, clampedY);
    } else {
      mockWheels.add((dx120: dx120, dy120: dy120, nx: clampedX, ny: clampedY));
    }
  }

  void sendKey(int scancode, bool extended, bool down) {
    if (_pendingDisplay != null) return;
    if ((down || defaultTargetPlatform == TargetPlatform.macOS) &&
        !canControlDesktop) {
      return;
    }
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
    // Keep neutral packets available to release a previously held control.
    if (!canControlDesktop &&
        (buttons |
                leftTrigger |
                rightTrigger |
                thumbLx |
                thumbLy |
                thumbRx |
                thumbRy) !=
            0) {
      return;
    }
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
      if (_state.session.desktopReadOnly) return;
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
    desktopVisibility.cancelPending();
    _nativeRawMouseActive = false;
    _cursorUnlockedSub?.cancel();
    _pollTimer?.cancel();
    _androidMediaTimer?.cancel();
    final revision = _revisionPtr;
    if (revision != null) {
      calloc.free(revision);
      _revisionPtr = null;
    }
    _freeAndroidScratch();
    releaseAllInput();
    unawaited(videoTexture.setCursorLocked(false));
    unawaited(videoTexture.disposeTexture());
    videoTexture.dispose();
    _native?.shutdown();
    super.dispose();
  }

  void _freeAndroidScratch() {
    if (_androidMediaBuf != null) {
      calloc.free(_androidMediaBuf!);
      _androidMediaBuf = null;
      _androidMediaBufCap = 0;
    }
    if (_androidMetaPtr != null) {
      calloc.free(_androidMetaPtr!);
      _androidMetaPtr = null;
    }
    if (_androidRatePtr != null) {
      calloc.free(_androidRatePtr!);
      _androidRatePtr = null;
    }
    if (_androidChPtr != null) {
      calloc.free(_androidChPtr!);
      _androidChPtr = null;
    }
  }

  void _ensureAndroidScratch(int minCap) {
    if (_androidMediaBuf != null && _androidMediaBufCap >= minCap) return;
    if (_androidMediaBuf != null) {
      calloc.free(_androidMediaBuf!);
    }
    final nextCap = minCap < 256 * 1024 ? 256 * 1024 : minCap;
    _androidMediaBuf = calloc<ffi.Uint8>(nextCap);
    _androidMediaBufCap = nextCap;
  }

  void _pumpAndroidMedia() {
    final native = _native;
    if (_disposed ||
        native == null ||
        _state.session.phase != YqSessionPhase.connected) {
      return;
    }
    const maxVideoInFlight = 3;
    const maxAudioInFlight = 6;
    final pollVideo = native.androidPollVideo;
    // Video and state poll on separate timers. Leave the first keyframe in
    // the native queue until the display change is visible to this session.
    if (pollVideo != null &&
        _pendingDisplay == null &&
        !_state.session.isHeadless &&
        _androidVideoInFlight < maxVideoInFlight) {
      _ensureAndroidScratch(512 * 1024);
      final metaPtr = _androidMetaPtr ??= calloc<ffi.Uint32>(6);
      for (var i = 0; i < 4 && _androidVideoInFlight < maxVideoInFlight; i++) {
        var n = pollVideo(metaPtr, _androidMediaBuf!, _androidMediaBufCap);
        if (n < 0) {
          _ensureAndroidScratch(-n);
          n = pollVideo(metaPtr, _androidMediaBuf!, _androidMediaBufCap);
        }
        if (n <= 0) break;
        final codec = metaPtr[0];
        final keyframe = (metaPtr[1] & 1) != 0;
        final width = metaPtr[2];
        final height = metaPtr[3];
        final ptsUs = (metaPtr[5] << 32) | metaPtr[4];
        final copy = Uint8List.fromList(_androidMediaBuf!.asTypedList(n));
        _androidVideoInFlight++;
        unawaited(
          videoTexture
              .pushAndroidVideoFrame(
                codec: codec,
                keyframe: keyframe,
                width: width,
                height: height,
                ptsUs: ptsUs,
                data: copy,
              )
              .then((firstFrame) {
                if (firstFrame && !_disposed) notifyListeners();
              })
              .whenComplete(() {
                if (_androidVideoInFlight > 0) _androidVideoInFlight--;
              }),
        );
      }
    }
    final pollAudio = native.androidPollAudio;
    if (pollAudio != null &&
        _state.session.audioOn &&
        _androidAudioInFlight < maxAudioInFlight) {
      _ensureAndroidScratch(32 * 1024);
      final ratePtr = _androidRatePtr ??= calloc<ffi.Uint32>(1);
      final chPtr = _androidChPtr ??= calloc<ffi.Uint16>(1);
      for (var i = 0; i < 6 && _androidAudioInFlight < maxAudioInFlight; i++) {
        var n = pollAudio(
          ratePtr,
          chPtr,
          _androidMediaBuf!,
          _androidMediaBufCap,
        );
        if (n < 0) {
          _ensureAndroidScratch(-n);
          n = pollAudio(ratePtr, chPtr, _androidMediaBuf!, _androidMediaBufCap);
        }
        if (n <= 0) break;
        final copy = Uint8List.fromList(_androidMediaBuf!.asTypedList(n));
        _androidAudioInFlight++;
        unawaited(
          videoTexture
              .pushAndroidAudioPcm(
                sampleRate: ratePtr.value,
                channels: chPtr.value,
                pcm: copy,
              )
              .whenComplete(() {
                if (_androidAudioInFlight > 0) _androidAudioInFlight--;
              }),
        );
      }
    }
  }
}
