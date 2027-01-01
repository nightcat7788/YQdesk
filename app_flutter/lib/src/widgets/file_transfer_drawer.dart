import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

class _BreadcrumbSegment {
  const _BreadcrumbSegment({required this.label, required this.prefixPath});

  final String label;
  final String prefixPath;
}

List<_BreadcrumbSegment> _parsePathBreadcrumbs(String rawPath) {
  final trimmed = rawPath.trim();
  if (trimmed.isEmpty) return const <_BreadcrumbSegment>[];

  final isUnc = trimmed.startsWith(r'\\');
  final isPosixAbs = !isUnc && trimmed.startsWith('/');
  final usesBackslash = isUnc || trimmed.contains(r'\');
  final sep = usesBackslash ? r'\' : '/';

  final parts = trimmed
      .split(RegExp(r'[\\/]+'))
      .where((p) => p.isNotEmpty)
      .toList(growable: false);

  if (parts.isEmpty) {
    if (isPosixAbs) {
      return const [_BreadcrumbSegment(label: '/', prefixPath: '/')];
    }
    return [_BreadcrumbSegment(label: trimmed, prefixPath: trimmed)];
  }

  final segments = <_BreadcrumbSegment>[];
  if (isUnc) {
    var accum = '\\\\${parts.first}';
    segments.add(_BreadcrumbSegment(label: accum, prefixPath: accum));
    for (var i = 1; i < parts.length; i++) {
      accum = '$accum\\${parts[i]}';
      segments.add(_BreadcrumbSegment(label: parts[i], prefixPath: accum));
    }
    return segments;
  }

  if (isPosixAbs) {
    segments.add(const _BreadcrumbSegment(label: '/', prefixPath: '/'));
    var accum = '';
    for (final part in parts) {
      accum = '$accum/$part';
      segments.add(_BreadcrumbSegment(label: part, prefixPath: accum));
    }
    return segments;
  }

  for (var i = 0; i < parts.length; i++) {
    final part = parts[i];
    if (i == 0 && RegExp(r'^[A-Za-z]:$').hasMatch(part)) {
      segments.add(_BreadcrumbSegment(label: part, prefixPath: '$part$sep'));
    } else {
      final prev = segments.isEmpty ? '' : segments.last.prefixPath;
      final cleanPrev = prev.endsWith(sep)
          ? prev.substring(0, prev.length - sep.length)
          : prev;
      final nextPrefix = cleanPrev.isEmpty ? part : '$cleanPrev$sep$part';
      segments.add(_BreadcrumbSegment(label: part, prefixPath: nextPrefix));
    }
  }
  return segments;
}

({IconData icon, String kindTag}) _resolveFileVisual(YqFileEntry entry) {
  if (entry.isDir) return (icon: Icons.folder_outlined, kindTag: '文件夹');

  final dotIdx = entry.name.lastIndexOf('.');
  final ext = dotIdx >= 0 && dotIdx < entry.name.length - 1
      ? entry.name.substring(dotIdx + 1).toLowerCase()
      : '';

  const codeExts = <String>{
    'dart',
    'rs',
    'py',
    'js',
    'ts',
    'tsx',
    'jsx',
    'json',
    'toml',
    'yaml',
    'yml',
    'sh',
    'ps1',
    'c',
    'cc',
    'cpp',
    'h',
    'hpp',
    'go',
    'java',
    'kt',
    'html',
    'css',
    'sql',
    'xml',
  };
  const imageExts = <String>{
    'png',
    'jpg',
    'jpeg',
    'webp',
    'gif',
    'svg',
    'bmp',
    'ico',
    'heic',
  };
  const mediaExts = <String>{
    'mp4',
    'mkv',
    'mov',
    'webm',
    'avi',
    'mp3',
    'wav',
    'flac',
    'aac',
    'm4a',
  };
  const archiveExts = <String>{
    'zip',
    '7z',
    'rar',
    'tar',
    'gz',
    'tgz',
    'bz2',
    'xz',
    'zst',
    'yqdir',
  };
  const docExts = <String>{
    'pdf',
    'doc',
    'docx',
    'xls',
    'xlsx',
    'ppt',
    'pptx',
    'md',
    'txt',
    'csv',
    'rtf',
    'log',
  };
  const execExts = <String>{
    'exe',
    'msi',
    'bat',
    'cmd',
    'app',
    'dmg',
    'deb',
    'rpm',
    'apk',
    'dll',
    'sys',
  };

  if (codeExts.contains(ext)) return (icon: Icons.code_rounded, kindTag: '代码');
  if (imageExts.contains(ext)) {
    return (icon: Icons.image_outlined, kindTag: '图片');
  }
  if (mediaExts.contains(ext)) {
    return (icon: Icons.movie_outlined, kindTag: '媒体');
  }
  if (archiveExts.contains(ext)) {
    return (icon: Icons.folder_zip_outlined, kindTag: '压缩包');
  }
  if (docExts.contains(ext)) {
    return (icon: Icons.description_outlined, kindTag: '文档');
  }
  if (execExts.contains(ext)) {
    return (icon: Icons.terminal_rounded, kindTag: '程序');
  }
  return (icon: Icons.insert_drive_file_outlined, kindTag: '文件');
}

typedef _FileDrop = ({
  YqFileEntry entry,
  Object sessionIdentity,
  bool fromRemote,
  String peer,
  String receiveDir,
});

/// Responsive bidirectional file manager & transfer queue component reused across
/// BOTH modes:
/// - `fullScreen: false`: 468px right-hand drawer on desktop
///   (`>= 600px`) and bottom sheet on narrow viewports (`< 600px`).
/// - `fullScreen: true`: standalone headless background file workbench
///   (`session.headlessFiles`) with side-by-side dual panes on wide viewports
///   (`>= 820px`) and compact single-pane tabs on narrow viewports (`< 820px`).
class YqFileTransferDrawer extends StatefulWidget {
  const YqFileTransferDrawer({
    super.key,
    this.fullScreen = false,
    required this.session,
    required this.fileSessionIdentity,
    required this.onClose,
    required this.onPickAndSendFiles,
    required this.onOpenLocation,
    this.onDragFile,
    required this.onBrowseLocal,
    required this.onBackLocal,
    required this.onBrowseRemote,
    required this.onBackRemote,
    required this.onMkdirRemote,
    required this.onSendFiles,
    required this.onPullFiles,
    required this.onCancelTransfer,
    this.onPauseTransfer,
    this.onResumeTransfer,
    this.onRetryTransfer,
    required this.onTextInputFocusChanged,
    this.onSwitchToDesktop,
    this.onRequestDisconnect,
  });

  final bool fullScreen;
  final YqSessionState session;
  final Object Function() fileSessionIdentity;
  final VoidCallback onClose;
  final VoidCallback onPickAndSendFiles;
  final ValueChanged<String> onOpenLocation;
  final ValueChanged<YqTransferItem>? onDragFile;
  final ValueChanged<String> onBrowseLocal;
  final VoidCallback onBackLocal;
  final ValueChanged<String> onBrowseRemote;
  final VoidCallback onBackRemote;
  final ValueChanged<String> onMkdirRemote;
  final ValueChanged<List<String>> onSendFiles;
  final ValueChanged<List<String>> onPullFiles;
  final ValueChanged<String> onCancelTransfer;
  final ValueChanged<String>? onPauseTransfer;
  final ValueChanged<String>? onResumeTransfer;
  final ValueChanged<String>? onRetryTransfer;
  final ValueChanged<bool> onTextInputFocusChanged;
  final VoidCallback? onSwitchToDesktop;
  final VoidCallback? onRequestDisconnect;

  @override
  State<YqFileTransferDrawer> createState() => _YqFileTransferDrawerState();
}

class _YqFileTransferDrawerState extends State<YqFileTransferDrawer> {
  bool _isRemoteTab = false;
  bool _showMkdirBar = false;

  final TextEditingController _mkdirController = TextEditingController();
  final FocusNode _mkdirFocusNode = FocusNode(debugLabel: 'FileDrawerMkdir');

  final TextEditingController _localFilterController = TextEditingController();
  final FocusNode _localFilterFocusNode = FocusNode(
    debugLabel: 'FileLocalFilter',
  );

  final TextEditingController _remoteFilterController = TextEditingController();
  final FocusNode _remoteFilterFocusNode = FocusNode(
    debugLabel: 'FileRemoteFilter',
  );

  String _localFilterQuery = '';
  String _remoteFilterQuery = '';
  bool _lastReportedFocus = false;
  _FileDrop? _pendingDrop;
  ({PointerDownEvent down, Object owner, YqTransferItem item})? _filePress;

  bool _localPathCopied = false;
  bool _remotePathCopied = false;
  Timer? _localCopyTimer;
  Timer? _remoteCopyTimer;

  bool get _canTransfer =>
      widget.session.fileSupported && !widget.session.readOnly;

  bool get _canDrop =>
      _canTransfer &&
      widget.session.phase == YqSessionPhase.connected &&
      widget.session.pinAlert == null;

  bool _isCurrentDrop(_FileDrop drop) {
    final ft = widget.session.fileTransfer;
    if (!_canDrop ||
        widget.fileSessionIdentity() != drop.sessionIdentity ||
        widget.session.peerLabel != drop.peer) {
      return false;
    }
    if (drop.fromRemote) {
      return !ft.remoteLoading &&
          ft.remoteError.isEmpty &&
          ft.receiveDir == drop.receiveDir &&
          ft.remoteEntries.contains(drop.entry);
    }
    return ft.localError.isEmpty && ft.localEntries.contains(drop.entry);
  }

  bool get _anyInputFocused =>
      _mkdirFocusNode.hasFocus ||
      _localFilterFocusNode.hasFocus ||
      _remoteFilterFocusNode.hasFocus;

  @override
  void initState() {
    super.initState();
    for (final node in [
      _mkdirFocusNode,
      _localFilterFocusNode,
      _remoteFilterFocusNode,
    ]) {
      node.addListener(_syncTextInputFocus);
    }
    _localFilterController.addListener(_handleLocalFilterChanged);
    _remoteFilterController.addListener(_handleRemoteFilterChanged);

    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      final ft = widget.session.fileTransfer;
      if (widget.fullScreen) {
        widget.onBrowseLocal('');
        if (_canTransfer && !ft.remoteLoading) {
          widget.onBrowseRemote('');
        }
      } else if (ft.localPath.isEmpty &&
          ft.localEntries.isEmpty &&
          ft.localError.isEmpty) {
        widget.onBrowseLocal('');
      }
    });
  }

  @override
  void didUpdateWidget(covariant YqFileTransferDrawer oldWidget) {
    super.didUpdateWidget(oldWidget);
    final pending = _pendingDrop;
    if (pending != null && !_isCurrentDrop(pending)) _pendingDrop = null;
    if (widget.fullScreen) {
      final becameFullScreen = !oldWidget.fullScreen;
      final becameTransferable =
          !(oldWidget.session.fileSupported && !oldWidget.session.readOnly) &&
          _canTransfer;
      if (becameFullScreen || becameTransferable) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (!mounted) return;
          if (becameFullScreen) {
            widget.onBrowseLocal('');
          }
          if (_canTransfer && !widget.session.fileTransfer.remoteLoading) {
            widget.onBrowseRemote('');
          }
        });
      }
    }
  }

  void _syncTextInputFocus() {
    final focused = _anyInputFocused;
    if (_lastReportedFocus != focused) {
      _lastReportedFocus = focused;
      widget.onTextInputFocusChanged(focused);
    }
  }

  void _handleLocalFilterChanged() {
    final next = _localFilterController.text;
    if (next != _localFilterQuery) {
      setState(() => _localFilterQuery = next);
    }
  }

  void _handleRemoteFilterChanged() {
    final next = _remoteFilterController.text;
    if (next != _remoteFilterQuery) {
      setState(() => _remoteFilterQuery = next);
    }
  }

  @override
  void dispose() {
    _localCopyTimer?.cancel();
    _remoteCopyTimer?.cancel();
    for (final node in [
      _mkdirFocusNode,
      _localFilterFocusNode,
      _remoteFilterFocusNode,
    ]) {
      node.removeListener(_syncTextInputFocus);
      node.dispose();
    }
    _localFilterController.removeListener(_handleLocalFilterChanged);
    _remoteFilterController.removeListener(_handleRemoteFilterChanged);
    _localFilterController.dispose();
    _remoteFilterController.dispose();
    _mkdirController.dispose();
    super.dispose();
  }

  void _handleCloseDrawer() {
    FocusScope.of(context).unfocus();
    if (_lastReportedFocus) {
      _lastReportedFocus = false;
      widget.onTextInputFocusChanged(false);
    }
    widget.onClose();
  }

  void _switchTab(bool remote) {
    if (_isRemoteTab == remote) return;
    setState(() {
      _isRemoteTab = remote;
      if (!remote) {
        _showMkdirBar = false;
        _mkdirFocusNode.unfocus();
        _remoteFilterFocusNode.unfocus();
      } else {
        _localFilterFocusNode.unfocus();
      }
    });
    if (remote) {
      final ft = widget.session.fileTransfer;
      if (ft.remotePath.isEmpty &&
          ft.remoteEntries.isEmpty &&
          ft.remoteError.isEmpty &&
          !ft.remoteLoading &&
          _canTransfer) {
        widget.onBrowseRemote('');
      }
    }
  }

  void _submitMkdir() {
    final name = _mkdirController.text.trim();
    if (name.isEmpty) return;
    widget.onMkdirRemote(name);
    _mkdirController.clear();
    setState(() => _showMkdirBar = false);
    _mkdirFocusNode.unfocus();
  }

  void _refreshCurrentDir() {
    final ft = widget.session.fileTransfer;
    if (_isRemoteTab) {
      widget.onBrowseRemote(ft.remotePath);
    } else {
      widget.onBrowseLocal(ft.localPath);
    }
  }

  void _navigateToDirectory({required bool isRemote, required String path}) {
    final ft = widget.session.fileTransfer;
    final current = isRemote ? ft.remotePath : ft.localPath;
    if (path.isNotEmpty && path == current) {
      return;
    }
    // Clear active filter on directory jump so the new folder contents show cleanly.
    if (isRemote && _remoteFilterController.text.isNotEmpty) {
      _remoteFilterController.clear();
    } else if (!isRemote && _localFilterController.text.isNotEmpty) {
      _localFilterController.clear();
    }
    if (isRemote) {
      widget.onBrowseRemote(path);
    } else {
      widget.onBrowseLocal(path);
    }
  }

  Future<void> _copyDirectoryPath({
    required bool isRemote,
    required String path,
  }) async {
    if (path.trim().isEmpty) return;
    await Clipboard.setData(ClipboardData(text: path));
    if (!mounted) return;
    if (isRemote) {
      _remoteCopyTimer?.cancel();
      setState(() => _remotePathCopied = true);
      _remoteCopyTimer = Timer(const Duration(milliseconds: 1500), () {
        if (mounted) setState(() => _remotePathCopied = false);
      });
    } else {
      _localCopyTimer?.cancel();
      setState(() => _localPathCopied = true);
      _localCopyTimer = Timer(const Duration(milliseconds: 1500), () {
        if (mounted) setState(() => _localPathCopied = false);
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final drop = _pendingDrop;
    return Stack(
      fit: StackFit.passthrough,
      children: [
        ExcludeFocus(excluding: drop != null, child: _buildPanel(context)),
        if (drop != null) ...[
          ModalBarrier(color: Colors.black45, onDismiss: _cancelDrop),
          CallbackShortcuts(
            bindings: {
              const SingleActivator(LogicalKeyboardKey.escape): _cancelDrop,
            },
            child: AlertDialog(
              scrollable: true,
              title: Text(drop.fromRemote ? '下载到本机' : '发送到远端'),
              content: Text(
                '${drop.entry.isDir ? '整个文件夹' : '文件'}　${drop.entry.name}\n'
                '来源　${drop.fromRemote ? _peerName(drop) : '本机'}\n'
                '${drop.entry.path}\n\n'
                '接收位置　${_destination(drop)}',
              ),
              actions: [
                TextButton(
                  autofocus: true,
                  onPressed: _cancelDrop,
                  child: const Text('取消'),
                ),
                FilledButton(
                  key: const Key('file_drop_confirm'),
                  onPressed: () {
                    if (_pendingDrop != drop || !_isCurrentDrop(drop)) return;
                    _cancelDrop();
                    final transfer = drop.fromRemote
                        ? widget.onPullFiles
                        : widget.onSendFiles;
                    transfer([drop.entry.path]);
                  },
                  child: Text(drop.fromRemote ? '确认下载' : '确认发送'),
                ),
              ],
            ),
          ),
        ],
      ],
    );
  }

  void _cancelDrop() => setState(() => _pendingDrop = null);

  String _peerName(_FileDrop drop) => drop.peer.isEmpty ? '远端设备' : drop.peer;

  // The transport always uses the receiver's configured folder, even when
  // another folder is being browsed in the destination pane.
  String _destination(_FileDrop drop) => drop.fromRemote
      ? '本机 · ${drop.receiveDir.isEmpty ? '本机接收目录' : drop.receiveDir}'
      : '${_peerName(drop)} · 远端接收目录';

  Widget _dropZone(Widget child, {bool? remotePane}) {
    return DragTarget<_FileDrop>(
      key: remotePane == null ? const Key('file_queue_drop_zone') : null,
      onWillAcceptWithDetails: (details) =>
          _pendingDrop == null &&
          remotePane != details.data.fromRemote &&
          _isCurrentDrop(details.data),
      onAcceptWithDetails: (details) {
        if (_pendingDrop == null && _isCurrentDrop(details.data)) {
          setState(() => _pendingDrop = details.data);
        }
      },
      builder: (context, candidates, rejected) {
        final drop = candidates.firstOrNull;
        final p = YqTheme.paletteOf(context);
        return Stack(
          fit: StackFit.expand,
          children: [
            child,
            if (drop != null)
              ColoredBox(
                color: p.navActiveBg,
                child: Center(
                  child: Text(
                    '松开后确认传输\n${_destination(drop)}',
                    maxLines: 3,
                    overflow: TextOverflow.ellipsis,
                    textAlign: TextAlign.center,
                    style: TextStyle(color: p.navActiveFg, fontSize: 13),
                  ),
                ),
              ),
          ],
        );
      },
    );
  }

  Widget _buildPanel(BuildContext context) {
    final ft = widget.session.fileTransfer;
    if (widget.fullScreen) {
      return _buildFullScreenWorkbench(context, ft);
    }

    final p = YqTheme.paletteOf(context);
    final screenSize = MediaQuery.sizeOf(context);
    final isDesktop = screenSize.width >= 600;
    final radius = isDesktop
        ? const BorderRadius.horizontal(left: Radius.circular(12))
        : const BorderRadius.vertical(top: Radius.circular(12));
    final innerKey = widget.key == const Key('file_transfer_drawer')
        ? null
        : const Key('file_transfer_drawer');

    final panel = Material(
      key: innerKey,
      color: p.cardBg,
      elevation: 6,
      shadowColor: p.cardShadow,
      surfaceTintColor: Colors.transparent,
      shape: RoundedRectangleBorder(
        borderRadius: radius,
        side: BorderSide(color: p.border),
      ),
      clipBehavior: Clip.antiAlias,
      child: LayoutBuilder(
        builder: (context, constraints) {
          final queueHeight = isDesktop
              ? math.min(206.0, constraints.maxHeight * 0.30)
              : math.min(180.0, constraints.maxHeight * 0.27);
          return Column(
            children: [
              _buildHeader(ft, p),
              if (!_canTransfer) _buildCapabilityBanner(p),
              _buildTabAndToolbar(context, ft, p),
              if (_isRemoteTab && _showMkdirBar && _canTransfer)
                _buildMkdirBar(p),
              Divider(height: 1, thickness: 1, color: p.border),
              Expanded(flex: 6, child: _buildDirectoryBrowser(context, ft)),
              Divider(height: 1, thickness: 1, color: p.border),
              SizedBox(
                height: queueHeight,
                child: _dropZone(_buildTransferQueue(context, ft, p)),
              ),
            ],
          );
        },
      ),
    );

    if (isDesktop) {
      return Align(
        alignment: Alignment.centerRight,
        child: SizedBox(
          width: math.max(1.0, math.min(468.0, screenSize.width - 24.0)),
          height: double.infinity,
          child: panel,
        ),
      );
    }

    return Align(
      alignment: Alignment.bottomCenter,
      child: SizedBox(
        width: double.infinity,
        height: math.min(screenSize.height * 0.85, 650.0),
        child: panel,
      ),
    );
  }

  Widget _buildFullScreenWorkbench(
    BuildContext context,
    YqFileTransferState ft,
  ) {
    final p = YqTheme.paletteOf(context);

    return ColoredBox(
      key: const Key('headless_files_workbench'),
      color: p.canvasBg,
      child: SafeArea(
        child: LayoutBuilder(
          builder: (context, constraints) {
            final isDualPane = constraints.maxWidth >= 820.0;
            final queueHeight = isDualPane
                ? math.min(
                    ft.transfers.isEmpty ? 78.0 : 195.0,
                    constraints.maxHeight * 0.28,
                  )
                : math.min(162.0, constraints.maxHeight * 0.24);

            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                _buildFullScreenHeader(ft, p),
                if (!_canTransfer) _buildCapabilityBanner(p),
                Divider(height: 1, thickness: 1, color: p.border),
                if (isDualPane)
                  Expanded(
                    child: Padding(
                      padding: const EdgeInsets.all(14),
                      child: Row(
                        key: const Key('headless_files_dual_pane'),
                        crossAxisAlignment: CrossAxisAlignment.stretch,
                        children: [
                          Expanded(
                            child: _dropZone(
                              _buildDualPaneColumn(
                                context: context,
                                ft: ft,
                                isRemote: false,
                                p: p,
                              ),
                              remotePane: false,
                            ),
                          ),
                          const SizedBox(width: 12),
                          Expanded(
                            child: _dropZone(
                              _buildDualPaneColumn(
                                context: context,
                                ft: ft,
                                isRemote: true,
                                p: p,
                              ),
                              remotePane: true,
                            ),
                          ),
                        ],
                      ),
                    ),
                  )
                else ...[
                  _buildTabAndToolbar(context, ft, p),
                  if (_isRemoteTab && _showMkdirBar && _canTransfer)
                    _buildMkdirBar(p),
                  Divider(height: 1, thickness: 1, color: p.border),
                  Expanded(child: _buildDirectoryBrowser(context, ft)),
                ],
                if (!isDualPane) Divider(height: 1, color: p.border),
                Container(
                  margin: isDualPane
                      ? const EdgeInsets.fromLTRB(14, 0, 14, 14)
                      : null,
                  height: queueHeight,
                  decoration: isDualPane
                      ? BoxDecoration(
                          color: p.cardBg,
                          borderRadius: BorderRadius.circular(10),
                          border: Border.all(color: p.border),
                        )
                      : null,
                  child: _dropZone(_buildTransferQueue(context, ft, p)),
                ),
              ],
            );
          },
        ),
      ),
    );
  }

  Widget _buildFullScreenHeader(YqFileTransferState ft, YqPalette p) {
    final session = widget.session;
    final activeCount = ft.activeTransferCount;
    final peerTitle = session.peerLabel.isNotEmpty
        ? session.peerLabel
        : '远程后台文件';
    final secondary = OutlinedButton.styleFrom(
      visualDensity: VisualDensity.standard,
      minimumSize: const Size(0, 34),
      padding: const EdgeInsets.symmetric(horizontal: 12),
      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
    );
    return Container(
      color: p.cardBg,
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
      child: Wrap(
        spacing: 10,
        runSpacing: 8,
        alignment: WrapAlignment.spaceBetween,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: [
          Wrap(
            spacing: 8,
            runSpacing: 5,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Icon(Icons.folder_copy_outlined, size: 20, color: p.textPrimary),
              ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 185),
                child: Text(
                  peerTitle,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    color: p.textPrimary,
                    fontSize: 14,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              Container(
                key: const Key('headless_files_mode_badge'),
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
                decoration: BoxDecoration(
                  color: p.cardSubtleBg,
                  borderRadius: BorderRadius.circular(6),
                ),
                child: Text(
                  '免画面后台文件',
                  style: TextStyle(
                    color: p.textSecondary,
                    fontSize: 12,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              if (session.rttMs > 0)
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 7,
                    vertical: 2,
                  ),
                  decoration: BoxDecoration(
                    color: p.cardSubtleBg,
                    borderRadius: BorderRadius.circular(6),
                    border: Border.all(color: p.border),
                  ),
                  child: Text(
                    '${session.rttMs} ms',
                    style: YqTheme.monoStyle(
                      color: p.textSecondary,
                      fontSize: 11,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ),
              if (activeCount > 0)
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 7,
                    vertical: 2,
                  ),
                  decoration: BoxDecoration(
                    color: YqTheme.actionFill,
                    borderRadius: BorderRadius.circular(6),
                  ),
                  child: Text(
                    '$activeCount 进行中',
                    style: const TextStyle(
                      color: Colors.white,
                      fontSize: 10.5,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
            ],
          ),
          Wrap(
            spacing: 8,
            runSpacing: 6,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              FilledButton.icon(
                key: const Key('file_drawer_pick_upload_btn'),
                style: FilledButton.styleFrom(
                  visualDensity: VisualDensity.standard,
                  minimumSize: const Size(0, 34),
                  padding: const EdgeInsets.symmetric(horizontal: 12),
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: _canTransfer ? widget.onPickAndSendFiles : null,
                icon: const Icon(Icons.upload_file_rounded, size: 15),
                label: const Text(
                  '选择文件上传',
                  style: TextStyle(fontSize: 13, fontWeight: FontWeight.w600),
                ),
              ),
              OutlinedButton.icon(
                key: const Key('file_drawer_open_recv_btn'),
                style: secondary,
                onPressed: () => widget.onOpenLocation(''),
                icon: const Icon(Icons.folder_open_rounded, size: 15),
                label: const Text(
                  '打开接收目录',
                  style: TextStyle(fontSize: 13, fontWeight: FontWeight.w600),
                ),
              ),
              if (widget.onSwitchToDesktop != null)
                OutlinedButton.icon(
                  key: const Key('headless_files_switch_desktop_btn'),
                  style: secondary,
                  onPressed: widget.onSwitchToDesktop,
                  icon: const Icon(Icons.desktop_windows_rounded, size: 15),
                  label: const Text(
                    '切换到远程桌面',
                    style: TextStyle(fontSize: 13, fontWeight: FontWeight.w600),
                  ),
                ),
              if (widget.onRequestDisconnect != null)
                OutlinedButton.icon(
                  key: const Key('headless_files_disconnect_btn'),
                  style: secondary.copyWith(
                    foregroundColor: WidgetStatePropertyAll(p.errorFg),
                  ),
                  onPressed: widget.onRequestDisconnect,
                  icon: const Icon(Icons.call_end_rounded, size: 14),
                  label: const Text(
                    '断开连接',
                    style: TextStyle(fontSize: 13, fontWeight: FontWeight.w600),
                  ),
                ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildDualPaneColumn({
    required BuildContext context,
    required YqFileTransferState ft,
    required bool isRemote,
    required YqPalette p,
  }) {
    final canBack = isRemote ? ft.remoteCanBack : ft.localCanBack;
    final currentPath = isRemote ? ft.remotePath : ft.localPath;
    final paneKey = isRemote
        ? const Key('headless_files_remote_pane')
        : const Key('headless_files_local_pane');

    return Container(
      key: paneKey,
      decoration: BoxDecoration(
        color: p.cardBg,
        border: Border.all(color: p.border),
        borderRadius: BorderRadius.circular(10),
      ),
      clipBehavior: Clip.antiAlias,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Container(
            padding: const EdgeInsets.all(12),
            color: p.cardBg,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(
                  children: [
                    Icon(
                      isRemote
                          ? Icons.desktop_windows_outlined
                          : Icons.laptop_mac_outlined,
                      size: 18,
                      color: p.textPrimary,
                    ),
                    const SizedBox(width: 6),
                    Text(
                      isRemote ? '远端目录' : '本机目录',
                      style: TextStyle(
                        color: p.textPrimary,
                        fontSize: 12.5,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    const SizedBox(width: 8),
                    Expanded(
                      child: Text(
                        !isRemote && ft.receiveDir.isNotEmpty
                            ? '接收目录：${ft.receiveDir}'
                            : (isRemote
                                  ? '点击打开文件夹，右侧按钮下载整夹'
                                  : '点击打开文件夹，右侧按钮发送整夹'),
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        textAlign: TextAlign.right,
                        style: TextStyle(color: p.textMuted, fontSize: 11),
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 7),
                Row(
                  children: [
                    _MiniIconButton(
                      key: Key(
                        isRemote
                            ? 'file_remote_back_btn'
                            : 'file_local_back_btn',
                      ),
                      icon: Icons.arrow_upward_rounded,
                      tooltip: '返回上级目录',
                      onPressed: canBack
                          ? (isRemote
                                ? widget.onBackRemote
                                : widget.onBackLocal)
                          : null,
                    ),
                    const SizedBox(width: 6),
                    Expanded(
                      child: _PathBreadcrumbBar(
                        key: Key(
                          isRemote
                              ? 'file_remote_breadcrumbs'
                              : 'file_local_breadcrumbs',
                        ),
                        isRemote: isRemote,
                        currentPath: currentPath,
                        onSelectPath: (prefix) => _navigateToDirectory(
                          isRemote: isRemote,
                          path: prefix,
                        ),
                      ),
                    ),
                    const SizedBox(width: 5),
                    _CopyPathMiniButton(
                      key: Key(
                        isRemote
                            ? 'file_remote_copy_path_btn'
                            : 'file_local_copy_path_btn',
                      ),
                      copied: isRemote ? _remotePathCopied : _localPathCopied,
                      enabled: currentPath.trim().isNotEmpty,
                      onTap: () => unawaited(
                        _copyDirectoryPath(
                          isRemote: isRemote,
                          path: currentPath,
                        ),
                      ),
                    ),
                    const SizedBox(width: 4),
                    _MiniIconButton(
                      key: Key(
                        isRemote
                            ? 'file_remote_refresh_btn'
                            : 'file_local_refresh_btn',
                      ),
                      icon: Icons.refresh_rounded,
                      tooltip: '刷新目录',
                      onPressed: () {
                        if (isRemote) {
                          widget.onBrowseRemote(ft.remotePath);
                        } else {
                          widget.onBrowseLocal(ft.localPath);
                        }
                      },
                    ),
                    if (isRemote) ...[
                      const SizedBox(width: 4),
                      _MiniIconButton(
                        key: const Key('file_remote_mkdir_btn'),
                        icon: Icons.create_new_folder_outlined,
                        tooltip: _canTransfer ? '在远端新建文件夹' : '当前会话不可新建文件夹',
                        active: _showMkdirBar,
                        onPressed: _canTransfer
                            ? () => setState(() {
                                _showMkdirBar = !_showMkdirBar;
                                if (!_showMkdirBar) {
                                  _mkdirFocusNode.unfocus();
                                }
                              })
                            : null,
                      ),
                    ],
                  ],
                ),
                const SizedBox(height: 6),
                _buildFilterInputRow(isRemote: isRemote, p: p),
              ],
            ),
          ),
          if (isRemote && _showMkdirBar && _canTransfer) _buildMkdirBar(p),
          Divider(height: 1, thickness: 1, color: p.border),
          Expanded(
            child: _buildPaneDirectoryBrowser(
              context,
              ft,
              isRemote: isRemote,
              dualPane: true,
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildHeader(YqFileTransferState ft, YqPalette p) {
    final activeCount = ft.activeTransferCount;
    return Container(
      padding: const EdgeInsets.fromLTRB(14, 9, 12, 10),
      decoration: BoxDecoration(
        border: Border(bottom: BorderSide(color: p.border, width: 1.0)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(Icons.swap_horiz_rounded, size: 21, color: p.textPrimary),
              const SizedBox(width: 10),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Row(
                      children: [
                        Text(
                          '双向文件传输',
                          style: TextStyle(
                            color: p.textPrimary,
                            fontSize: 15,
                            fontWeight: FontWeight.w700,
                          ),
                        ),
                        if (activeCount > 0) ...[
                          const SizedBox(width: 8),
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 7,
                              vertical: 2,
                            ),
                            decoration: BoxDecoration(
                              color: YqTheme.actionFill,
                              borderRadius: BorderRadius.circular(6),
                            ),
                            child: Text(
                              '$activeCount 进行中',
                              style: const TextStyle(
                                color: Colors.white,
                                fontSize: 10.5,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                          ),
                        ],
                      ],
                    ),
                    if (ft.receiveDir.isNotEmpty)
                      Text(
                        '接收目录：${ft.receiveDir}',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(color: p.textSecondary, fontSize: 11),
                      ),
                  ],
                ),
              ),
              IconButton(
                key: const Key('file_drawer_close_btn'),
                tooltip: '关闭文件面板',
                onPressed: _handleCloseDrawer,
                icon: Icon(
                  Icons.close_rounded,
                  color: p.textSecondary,
                  size: 20,
                ),
              ),
            ],
          ),
          const SizedBox(height: 9),
          Row(
            children: [
              Expanded(
                child: Tooltip(
                  message: _canTransfer
                      ? '选择本机文件并发送至远端'
                      : (widget.session.readOnly
                            ? '仅观看模式下不可上传文件'
                            : '远端暂不支持文件传输'),
                  child: FilledButton.icon(
                    key: const Key('file_drawer_pick_upload_btn'),
                    style: FilledButton.styleFrom(
                      backgroundColor: YqTheme.actionFill,
                      foregroundColor: Colors.white,
                      disabledBackgroundColor: p.cardSubtleBg,
                      disabledForegroundColor: p.textMuted,
                      padding: const EdgeInsets.symmetric(
                        horizontal: 12,
                        vertical: 9,
                      ),
                    ),
                    onPressed: _canTransfer ? widget.onPickAndSendFiles : null,
                    icon: const Icon(Icons.upload_file_rounded, size: 16),
                    label: const Text(
                      '选择文件上传',
                      style: TextStyle(
                        fontSize: 12.5,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                ),
              ),
              const SizedBox(width: 8),
              OutlinedButton.icon(
                key: const Key('file_drawer_open_recv_btn'),
                style: OutlinedButton.styleFrom(
                  foregroundColor: p.textPrimary,
                  backgroundColor: p.cardSubtleBg,
                  side: BorderSide(color: p.border),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 12,
                    vertical: 9,
                  ),
                ),
                onPressed: () => widget.onOpenLocation(''),
                icon: const Icon(Icons.folder_open_rounded, size: 16),
                label: const Text(
                  '打开接收目录',
                  style: TextStyle(fontSize: 12.5, fontWeight: FontWeight.w600),
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildCapabilityBanner(YqPalette p) {
    final msg = widget.session.readOnly
        ? '当前为仅观看模式，已禁用文件上传、下载与目录写入'
        : '远端设备暂不支持双向文件传输协议';
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 7),
      decoration: BoxDecoration(
        color: p.warnBg,
        border: Border(bottom: BorderSide(color: p.warnBorder.withAlpha(140))),
      ),
      child: Row(
        children: [
          Icon(Icons.info_outline_rounded, size: 15, color: p.warnFg),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              msg,
              style: TextStyle(
                color: p.warnFg,
                fontSize: 12,
                fontWeight: FontWeight.w600,
              ),
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildTabAndToolbar(
    BuildContext context,
    YqFileTransferState ft,
    YqPalette p,
  ) {
    final canBack = _isRemoteTab ? ft.remoteCanBack : ft.localCanBack;
    final currentPath = _isRemoteTab ? ft.remotePath : ft.localPath;

    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 9, 12, 8),
      child: Column(
        children: [
          Container(
            padding: const EdgeInsets.all(3),
            decoration: BoxDecoration(
              color: p.cardSubtleBg,
              borderRadius: BorderRadius.circular(11),
              border: Border.all(color: p.border),
            ),
            child: Row(
              children: [
                Expanded(
                  child: _SegmentTab(
                    key: const Key('file_tab_local'),
                    label: '本机文件',
                    icon: Icons.laptop_mac_outlined,
                    selected: !_isRemoteTab,
                    onTap: () => _switchTab(false),
                  ),
                ),
                const SizedBox(width: 4),
                Expanded(
                  child: _SegmentTab(
                    key: const Key('file_tab_remote'),
                    label: '远端文件',
                    icon: Icons.desktop_windows_outlined,
                    selected: _isRemoteTab,
                    onTap: () => _switchTab(true),
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 7),
          Row(
            children: [
              _MiniIconButton(
                key: const Key('file_nav_back_btn'),
                icon: Icons.arrow_upward_rounded,
                tooltip: '返回上级目录',
                onPressed: canBack
                    ? () {
                        if (_isRemoteTab) {
                          widget.onBackRemote();
                        } else {
                          widget.onBackLocal();
                        }
                      }
                    : null,
              ),
              const SizedBox(width: 6),
              Expanded(
                child: _PathBreadcrumbBar(
                  key: Key(
                    _isRemoteTab
                        ? 'file_remote_breadcrumbs'
                        : 'file_local_breadcrumbs',
                  ),
                  isRemote: _isRemoteTab,
                  currentPath: currentPath,
                  onSelectPath: (prefix) => _navigateToDirectory(
                    isRemote: _isRemoteTab,
                    path: prefix,
                  ),
                ),
              ),
              const SizedBox(width: 5),
              _CopyPathMiniButton(
                key: Key(
                  _isRemoteTab
                      ? 'file_remote_copy_path_btn'
                      : 'file_local_copy_path_btn',
                ),
                copied: _isRemoteTab ? _remotePathCopied : _localPathCopied,
                enabled: currentPath.trim().isNotEmpty,
                onTap: () => unawaited(
                  _copyDirectoryPath(isRemote: _isRemoteTab, path: currentPath),
                ),
              ),
              const SizedBox(width: 4),
              _MiniIconButton(
                key: const Key('file_nav_refresh_btn'),
                icon: Icons.refresh_rounded,
                tooltip: '刷新目录',
                onPressed: _refreshCurrentDir,
              ),
              if (_isRemoteTab) ...[
                const SizedBox(width: 4),
                _MiniIconButton(
                  key: const Key('file_remote_mkdir_btn'),
                  icon: Icons.create_new_folder_outlined,
                  tooltip: _canTransfer ? '在远端新建文件夹' : '当前会话不可新建文件夹',
                  active: _showMkdirBar,
                  onPressed: _canTransfer
                      ? () => setState(() {
                          _showMkdirBar = !_showMkdirBar;
                          if (!_showMkdirBar) {
                            _mkdirFocusNode.unfocus();
                          }
                        })
                      : null,
                ),
              ],
            ],
          ),
          const SizedBox(height: 6),
          _buildFilterInputRow(isRemote: _isRemoteTab, p: p),
        ],
      ),
    );
  }

  Widget _buildFilterInputRow({required bool isRemote, required YqPalette p}) {
    final controller = isRemote
        ? _remoteFilterController
        : _localFilterController;
    final focusNode = isRemote ? _remoteFilterFocusNode : _localFilterFocusNode;
    final query = isRemote ? _remoteFilterQuery : _localFilterQuery;

    return SizedBox(
      height: 34,
      child: TextField(
        key: Key(
          isRemote ? 'file_remote_filter_input' : 'file_local_filter_input',
        ),
        controller: controller,
        focusNode: focusNode,
        style: TextStyle(color: p.textPrimary, fontSize: 12),
        decoration: InputDecoration(
          isDense: true,
          filled: true,
          fillColor: p.cardBg,
          hintText: isRemote ? '筛选远端当前目录…' : '筛选本机当前目录…',
          hintStyle: TextStyle(color: p.textMuted, fontSize: 12.5),
          prefixIcon: Icon(Icons.search_rounded, size: 15, color: p.textMuted),
          prefixIconConstraints: const BoxConstraints(
            minWidth: 30,
            minHeight: 30,
          ),
          suffixIcon: query.isNotEmpty
              ? IconButton(
                  key: Key(
                    isRemote
                        ? 'file_remote_filter_clear_btn'
                        : 'file_local_filter_clear_btn',
                  ),
                  tooltip: '清空过滤词',
                  padding: EdgeInsets.zero,
                  constraints: const BoxConstraints.tightFor(
                    width: 28,
                    height: 28,
                  ),
                  onPressed: controller.clear,
                  icon: Icon(
                    Icons.close_rounded,
                    size: 14,
                    color: p.textSecondary,
                  ),
                )
              : null,
          suffixIconConstraints: const BoxConstraints(
            minWidth: 28,
            minHeight: 28,
          ),
          contentPadding: const EdgeInsets.symmetric(
            horizontal: 8,
            vertical: 6,
          ),
          enabledBorder: OutlineInputBorder(
            borderRadius: BorderRadius.circular(8),
            borderSide: BorderSide(color: p.border),
          ),
          focusedBorder: OutlineInputBorder(
            borderRadius: BorderRadius.circular(8),
            borderSide: BorderSide(color: p.infoFg, width: 1.4),
          ),
        ),
      ),
    );
  }

  Widget _buildMkdirBar(YqPalette p) {
    return Padding(
      padding: const EdgeInsets.fromLTRB(12, 0, 12, 8),
      child: Row(
        children: [
          Expanded(
            child: TextField(
              key: const Key('file_remote_mkdir_input'),
              controller: _mkdirController,
              focusNode: _mkdirFocusNode,
              style: TextStyle(color: p.textPrimary, fontSize: 12.5),
              decoration: InputDecoration(
                isDense: true,
                filled: true,
                fillColor: p.cardBg,
                hintText: '输入远端新建文件夹名称',
                hintStyle: TextStyle(color: p.textMuted, fontSize: 12),
                enabledBorder: OutlineInputBorder(
                  borderRadius: const BorderRadius.all(Radius.circular(8)),
                  borderSide: BorderSide(color: p.border),
                ),
                focusedBorder: OutlineInputBorder(
                  borderRadius: const BorderRadius.all(Radius.circular(8)),
                  borderSide: BorderSide(color: p.infoFg, width: 1.4),
                ),
                contentPadding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 8,
                ),
              ),
              onSubmitted: (_) => _submitMkdir(),
            ),
          ),
          const SizedBox(width: 6),
          FilledButton(
            key: const Key('file_remote_mkdir_confirm_btn'),
            style: FilledButton.styleFrom(
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
              minimumSize: Size.zero,
              tapTargetSize: MaterialTapTargetSize.shrinkWrap,
              backgroundColor: YqTheme.actionFill,
              foregroundColor: Colors.white,
            ),
            onPressed: _submitMkdir,
            child: const Text('创建', style: TextStyle(fontSize: 12)),
          ),
        ],
      ),
    );
  }

  Widget _buildDirectoryBrowser(BuildContext context, YqFileTransferState ft) {
    return _buildPaneDirectoryBrowser(
      context,
      ft,
      isRemote: _isRemoteTab,
      dualPane: false,
    );
  }

  Widget _buildPaneDirectoryBrowser(
    BuildContext context,
    YqFileTransferState ft, {
    required bool isRemote,
    required bool dualPane,
  }) {
    final p = YqTheme.paletteOf(context);
    final isLocalInitialLoading =
        !isRemote &&
        ft.localPath.isEmpty &&
        ft.localEntries.isEmpty &&
        ft.localError.isEmpty;
    final isLoading = (isRemote && ft.remoteLoading) || isLocalInitialLoading;
    final error = isRemote ? ft.remoteError : ft.localError;
    final entries = isRemote ? ft.remoteEntries : ft.localEntries;
    final keyPrefix = dualPane
        ? (isRemote ? 'file_remote_browser' : 'file_local_browser')
        : 'file_browser';

    // 1. Loading state
    if (isLoading) {
      return Center(
        key: Key('${keyPrefix}_loading'),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            SizedBox(
              width: 26,
              height: 26,
              child: CircularProgressIndicator(
                strokeWidth: 2.6,
                color: p.navActiveFg,
              ),
            ),
            const SizedBox(height: 12),
            Text(
              isRemote ? '正在加载远端目录...' : '正在加载本机目录...',
              style: TextStyle(color: p.textSecondary, fontSize: 12.5),
            ),
          ],
        ),
      );
    }

    // 2. Error state
    if (error.isNotEmpty) {
      return Center(
        key: Key('${keyPrefix}_error'),
        child: Padding(
          padding: const EdgeInsets.all(20),
          child: Container(
            padding: const EdgeInsets.all(16),
            decoration: BoxDecoration(
              color: p.errorBg,
              borderRadius: BorderRadius.circular(12),
              border: Border.all(color: p.errorBorder),
            ),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(Icons.error_outline_rounded, color: p.errorFg, size: 30),
                const SizedBox(height: 8),
                Text(
                  error,
                  textAlign: TextAlign.center,
                  style: TextStyle(
                    color: p.errorFg,
                    fontSize: 12.5,
                    height: 1.4,
                  ),
                ),
                const SizedBox(height: 12),
                OutlinedButton.icon(
                  key: Key('${keyPrefix}_retry_btn'),
                  style: OutlinedButton.styleFrom(
                    foregroundColor: p.errorFg,
                    side: BorderSide(color: p.errorBorder),
                  ),
                  onPressed: () {
                    if (isRemote) {
                      widget.onBrowseRemote(ft.remotePath);
                    } else {
                      widget.onBrowseLocal(ft.localPath);
                    }
                  },
                  icon: const Icon(Icons.refresh_rounded, size: 15),
                  label: const Text('重试'),
                ),
              ],
            ),
          ),
        ),
      );
    }

    // 3. Empty directory state
    if (entries.isEmpty) {
      return Center(
        key: Key('${keyPrefix}_empty'),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(Icons.folder_off_outlined, size: 34, color: p.textMuted),
            const SizedBox(height: 8),
            Text(
              isRemote ? '远端当前目录为空' : '本机当前目录为空',
              style: TextStyle(
                color: p.textSecondary,
                fontSize: 13,
                fontWeight: FontWeight.w600,
              ),
            ),
          ],
        ),
      );
    }

    final filterText = (isRemote ? _remoteFilterQuery : _localFilterQuery)
        .trim()
        .toLowerCase();
    final filteredEntries = filterText.isEmpty
        ? entries
        : entries
              .where((e) => e.name.toLowerCase().contains(filterText))
              .toList(growable: false);

    if (filteredEntries.isEmpty) {
      final rawQuery = (isRemote ? _remoteFilterQuery : _localFilterQuery)
          .trim();
      return Center(
        key: Key('${keyPrefix}_filter_empty'),
        child: Padding(
          padding: const EdgeInsets.all(16),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(Icons.filter_alt_off_outlined, size: 30, color: p.textMuted),
              const SizedBox(height: 8),
              Text(
                '未找到匹配 "$rawQuery" 的项',
                textAlign: TextAlign.center,
                style: TextStyle(
                  color: p.textSecondary,
                  fontSize: 12.5,
                  fontWeight: FontWeight.w600,
                ),
              ),
              const SizedBox(height: 8),
              TextButton.icon(
                onPressed: () {
                  if (isRemote) {
                    _remoteFilterController.clear();
                  } else {
                    _localFilterController.clear();
                  }
                },
                icon: const Icon(Icons.clear_rounded, size: 14),
                label: const Text('清空过滤条件', style: TextStyle(fontSize: 12)),
              ),
            ],
          ),
        ),
      );
    }

    final columns =
        dualPane &&
        MediaQuery.sizeOf(context).width >= 1080 &&
        MediaQuery.textScalerOf(context).scale(12) <= 15;
    final list = ListView.separated(
      key: Key('${keyPrefix}_list'),
      padding: EdgeInsets.zero,
      itemCount: filteredEntries.length,
      separatorBuilder: (_, _) => Divider(height: 1, color: p.border),
      itemBuilder: (context, index) {
        final entry = filteredEntries[index];
        final tile = _FileEntryTile(
          index: index,
          columns: columns,
          entry: entry,
          isRemote: isRemote,
          canTransfer: _canTransfer,
          onOpenDir: () =>
              _navigateToDirectory(isRemote: isRemote, path: entry.path),
          onTransferFile: () {
            if (isRemote) {
              widget.onPullFiles([entry.path]);
            } else {
              widget.onSendFiles([entry.path]);
            }
          },
        );
        if (!_canDrop || entry.path.trim().isEmpty) return tile;
        final drop = (
          entry: entry,
          sessionIdentity: widget.fileSessionIdentity(),
          fromRemote: isRemote,
          peer: widget.session.peerLabel,
          receiveDir: ft.receiveDir,
        );
        final feedback = Material(
          color: p.navActiveBg,
          borderRadius: BorderRadius.circular(8),
          elevation: 3,
          child: Container(
            constraints: const BoxConstraints(maxWidth: 260),
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            child: Text(
              entry.name,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(color: p.navActiveFg, fontSize: 13),
            ),
          ),
        );
        if (MediaQuery.sizeOf(context).width < 600) {
          return LongPressDraggable<_FileDrop>(
            data: drop,
            feedback: feedback,
            maxSimultaneousDrags: 1,
            child: tile,
          );
        }
        return Draggable<_FileDrop>(
          data: drop,
          feedback: feedback,
          maxSimultaneousDrags: 1,
          child: tile,
        );
      },
    );
    if (!columns) return list;
    return Column(
      children: [
        Container(
          color: p.sidebarBg,
          padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
          child: Row(
            children: [
              Expanded(
                child: Text(
                  '名称',
                  style: TextStyle(color: p.textSecondary, fontSize: 12),
                ),
              ),
              _fileMetadata(p, '修改时间', '大小'),
              const SizedBox(width: 88),
            ],
          ),
        ),
        Divider(color: p.border, height: 1),
        Expanded(child: list),
      ],
    );
  }

  Widget? _dragHandle(YqTransferItem item, YqPalette p) {
    // The receiver marks a regular file done only after final verification.
    if (widget.onDragFile == null ||
        !_canDrop ||
        widget.session.fileTransfer.receiveDir.trim().isEmpty ||
        item.direction != YqTransferDirection.recv ||
        item.state != YqTransferState.done ||
        item.isFolder ||
        item.error.isNotEmpty ||
        item.size < 0 ||
        item.doneBytes != item.size ||
        item.localPath.trim().isEmpty) {
      return null;
    }
    final owner = widget.fileSessionIdentity();
    return Tooltip(
      message: '按住左键拖到本机资源管理器，复制已接收的文件',
      child: MouseRegion(
        cursor: SystemMouseCursors.grab,
        child: Listener(
          key: Key('transfer_drag_${item.id}'),
          behavior: HitTestBehavior.opaque,
          onPointerDown: (event) {
            if (event.kind == PointerDeviceKind.mouse &&
                event.buttons == kPrimaryMouseButton) {
              _filePress = (down: event, owner: owner, item: item);
            }
          },
          onPointerUp: (_) => _filePress = null,
          onPointerCancel: (_) => _filePress = null,
          onPointerMove: (event) {
            final press = _filePress;
            if (press == null ||
                press.down.pointer != event.pointer ||
                (event.position - press.down.position).distance <
                    kPrecisePointerPanSlop) {
              return;
            }
            _filePress = null;
            if (!mounted ||
                event.buttons != kPrimaryMouseButton ||
                press.item != item ||
                press.owner != widget.fileSessionIdentity() ||
                _pendingDrop != null) {
              return;
            }
            // Windows takes over the pointer and may consume its button-up.
            WidgetsBinding.instance.cancelPointer(event.pointer);
            widget.onDragFile?.call(item);
          },
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 10),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(
                  Icons.drag_indicator_rounded,
                  size: 18,
                  color: p.navActiveFg,
                ),
                Text(
                  '拖出',
                  style: TextStyle(fontSize: 12, color: p.navActiveFg),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildTransferQueue(
    BuildContext context,
    YqFileTransferState ft,
    YqPalette p,
  ) {
    return Container(
      padding: const EdgeInsets.fromLTRB(12, 8, 12, 8),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(Icons.sync_alt_rounded, size: 15, color: p.navActiveFg),
              const SizedBox(width: 6),
              Text(
                '传输队列',
                style: TextStyle(
                  color: p.textPrimary,
                  fontSize: 12.5,
                  fontWeight: FontWeight.w700,
                ),
              ),
              const SizedBox(width: 6),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1),
                decoration: BoxDecoration(
                  color: p.cardSubtleBg,
                  borderRadius: BorderRadius.circular(6),
                  border: Border.all(color: p.border),
                ),
                child: Text(
                  '${ft.transfers.length}',
                  style: YqTheme.monoStyle(
                    color: p.textSecondary,
                    fontSize: 11,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  !_canDrop
                      ? '当前不可拖放'
                      : MediaQuery.sizeOf(context).width < 600
                      ? '长按拖到此处，确认后传输'
                      : '拖动条目到此处，确认后传输',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  textAlign: TextAlign.end,
                  style: TextStyle(color: p.textMuted, fontSize: 11),
                ),
              ),
            ],
          ),
          const SizedBox(height: 7),
          Expanded(
            child: ft.transfers.isEmpty
                ? Center(
                    key: const Key('file_queue_empty'),
                    child: Text(
                      '暂无传输任务',
                      textAlign: TextAlign.center,
                      style: TextStyle(color: p.textMuted, fontSize: 12),
                    ),
                  )
                : ListView.separated(
                    key: const Key('file_queue_list'),
                    itemCount: ft.transfers.length,
                    separatorBuilder: (_, _) => const SizedBox(height: 6),
                    itemBuilder: (context, index) {
                      final item = ft.transfers[index];
                      return _TransferItemCard(
                        item: item,
                        dragHandle: _dragHandle(item, p),
                        onCancel: () => widget.onCancelTransfer(item.id),
                        onOpenFolder: () =>
                            widget.onOpenLocation(item.localPath),
                        onPause: widget.onPauseTransfer == null
                            ? null
                            : () => widget.onPauseTransfer!(item.id),
                        onResume: widget.onResumeTransfer == null
                            ? null
                            : () => widget.onResumeTransfer!(item.id),
                        onRetry: widget.onRetryTransfer == null
                            ? null
                            : () => widget.onRetryTransfer!(item.id),
                      );
                    },
                  ),
          ),
        ],
      ),
    );
  }
}

class _PathBreadcrumbBar extends StatelessWidget {
  const _PathBreadcrumbBar({
    super.key,
    required this.isRemote,
    required this.currentPath,
    required this.onSelectPath,
  });

  final bool isRemote;
  final String currentPath;
  final ValueChanged<String> onSelectPath;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final segments = _parsePathBreadcrumbs(currentPath);

    return Container(
      height: 32,
      padding: const EdgeInsets.symmetric(horizontal: 6),
      alignment: Alignment.centerLeft,
      decoration: BoxDecoration(
        color: p.cardBg,
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: p.border),
      ),
      child: segments.isEmpty
          ? Padding(
              padding: const EdgeInsets.symmetric(horizontal: 4),
              child: Text(
                '根目录',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: YqTheme.monoStyle(color: p.textMuted, fontSize: 11.5),
              ),
            )
          : SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  for (var i = 0; i < segments.length; i++) ...[
                    if (i > 0)
                      Padding(
                        padding: const EdgeInsets.symmetric(horizontal: 1),
                        child: Icon(
                          Icons.chevron_right_rounded,
                          size: 14,
                          color: p.textMuted,
                        ),
                      ),
                    _BreadcrumbPill(
                      key: Key(
                        'file_${isRemote ? 'remote' : 'local'}_crumb_$i',
                      ),
                      label: segments[i].label,
                      tooltip: segments[i].prefixPath,
                      isCurrent: i == segments.length - 1,
                      onTap: () => onSelectPath(segments[i].prefixPath),
                    ),
                  ],
                ],
              ),
            ),
    );
  }
}

class _BreadcrumbPill extends StatefulWidget {
  const _BreadcrumbPill({
    super.key,
    required this.label,
    required this.tooltip,
    required this.isCurrent,
    required this.onTap,
  });

  final String label;
  final String tooltip;
  final bool isCurrent;
  final VoidCallback onTap;

  @override
  State<_BreadcrumbPill> createState() => _BreadcrumbPillState();
}

class _BreadcrumbPillState extends State<_BreadcrumbPill> {
  bool _hovered = false;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Tooltip(
      message: widget.tooltip,
      child: MouseRegion(
        cursor: SystemMouseCursors.click,
        onEnter: (_) {
          if (!_hovered) setState(() => _hovered = true);
        },
        onExit: (_) {
          if (_hovered) setState(() => _hovered = false);
        },
        child: Material(
          color: Colors.transparent,
          borderRadius: BorderRadius.circular(6),
          child: InkWell(
            borderRadius: BorderRadius.circular(6),
            onTap: widget.onTap,
            child: AnimatedContainer(
              duration: const Duration(milliseconds: 130),
              padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 3),
              decoration: BoxDecoration(
                color: _hovered ? p.cardHoverBg : Colors.transparent,
                borderRadius: BorderRadius.circular(5),
              ),
              child: Text(
                widget.label,
                style: TextStyle(
                  color: widget.isCurrent ? p.textPrimary : p.textSecondary,
                  fontSize: 12.5,
                  fontWeight: widget.isCurrent
                      ? FontWeight.w700
                      : FontWeight.w600,
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _CopyPathMiniButton extends StatelessWidget {
  const _CopyPathMiniButton({
    super.key,
    required this.copied,
    required this.enabled,
    required this.onTap,
  });

  final bool copied;
  final bool enabled;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Tooltip(
      message: copied ? '已复制当前路径' : '复制当前目录路径',
      child: Material(
        color: copied ? p.okBg : Colors.transparent,
        borderRadius: BorderRadius.circular(8),
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: enabled ? onTap : null,
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 160),
            width: 32,
            height: 32,
            child: AnimatedSwitcher(
              duration: const Duration(milliseconds: 160),
              child: Icon(
                copied ? Icons.check_rounded : Icons.copy_rounded,
                key: ValueKey<bool>(copied),
                size: 15,
                color: !enabled
                    ? p.textMuted.withAlpha(120)
                    : (copied ? p.okFg : p.textSecondary),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _SegmentTab extends StatelessWidget {
  const _SegmentTab({
    super.key,
    required this.label,
    required this.icon,
    required this.selected,
    required this.onTap,
  });

  final String label;
  final IconData icon;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    return Material(
      color: Colors.transparent,
      borderRadius: BorderRadius.circular(8),
      child: InkWell(
        borderRadius: BorderRadius.circular(8),
        onTap: onTap,
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 150),
          padding: const EdgeInsets.symmetric(vertical: 6),
          decoration: BoxDecoration(
            color: selected ? p.cardBg : Colors.transparent,
            borderRadius: BorderRadius.circular(8),
            boxShadow: selected
                ? [
                    BoxShadow(
                      color: p.cardShadow,
                      blurRadius: 3,
                      offset: const Offset(0, 1),
                    ),
                  ]
                : null,
          ),
          child: Row(
            mainAxisAlignment: MainAxisAlignment.center,
            children: [
              Icon(
                icon,
                size: 15,
                color: selected ? p.textPrimary : p.textSecondary,
              ),
              const SizedBox(width: 6),
              Text(
                label,
                style: TextStyle(
                  color: selected ? p.textPrimary : p.textSecondary,
                  fontSize: 12.5,
                  fontWeight: FontWeight.w700,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _MiniIconButton extends StatelessWidget {
  const _MiniIconButton({
    super.key,
    required this.icon,
    required this.tooltip,
    this.active = false,
    required this.onPressed,
  });

  final IconData icon;
  final String tooltip;
  final bool active;
  final VoidCallback? onPressed;

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final enabled = onPressed != null;
    return Tooltip(
      message: tooltip,
      child: Material(
        color: active ? p.infoBg : Colors.transparent,
        borderRadius: BorderRadius.circular(8),
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: onPressed,
          child: SizedBox(
            width: 32,
            height: 32,
            child: Icon(
              icon,
              size: 16,
              color: enabled
                  ? (active ? p.infoFg : p.textPrimary)
                  : p.textMuted.withAlpha(120),
            ),
          ),
        ),
      ),
    );
  }
}

Widget _fileMetadata(YqPalette p, String date, String size) {
  final style = TextStyle(
    color: p.textSecondary,
    fontSize: 12,
    fontFeatures: const [FontFeature.tabularFigures()],
  );
  return Row(
    mainAxisSize: MainAxisSize.min,
    children: [
      SizedBox(width: 150, child: Text(date, maxLines: 1, style: style)),
      SizedBox(
        width: 72,
        child: Text(
          size,
          maxLines: 1,
          textAlign: TextAlign.right,
          style: style,
        ),
      ),
    ],
  );
}

class _FileEntryTile extends StatefulWidget {
  const _FileEntryTile({
    required this.index,
    required this.columns,
    required this.entry,
    required this.isRemote,
    required this.canTransfer,
    required this.onOpenDir,
    required this.onTransferFile,
  });

  final int index;
  final bool columns;
  final YqFileEntry entry;
  final bool isRemote;
  final bool canTransfer;
  final VoidCallback onOpenDir;
  final VoidCallback onTransferFile;

  @override
  State<_FileEntryTile> createState() => _FileEntryTileState();
}

class _FileEntryTileState extends State<_FileEntryTile> {
  bool _hovered = false;
  int _lastDirTapEpochMs = 0;

  /// Enters subdirectory immediately on single tap (avoiding
  /// `DoubleTapGestureRecognizer`'s 300ms delay & `pumpAndSettle` pending
  /// timer hazard) while cleanly absorbing/supporting desktop double-click.
  void _handleFolderActivate() {
    final nowMs = DateTime.now().millisecondsSinceEpoch;
    if (nowMs - _lastDirTapEpochMs < 280) {
      _lastDirTapEpochMs = nowMs;
      widget.onOpenDir();
      return;
    }
    _lastDirTapEpochMs = nowMs;
    widget.onOpenDir();
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final disableAnimations = MediaQuery.disableAnimationsOf(context);
    final entry = widget.entry;
    final visual = _resolveFileVisual(entry);
    final animMs = disableAnimations
        ? 0
        : (220 + math.min<int>(widget.index * 35, 210));

    // Keep transfer actions directly clickable without hover.
    final transferOpacity = !widget.canTransfer
        ? 0.45
        : (_hovered ? 1.0 : 0.85);
    final transferScale = (_hovered && widget.canTransfer) ? 1.04 : 1.0;

    final tile = MouseRegion(
      onEnter: (_) {
        if (!_hovered) setState(() => _hovered = true);
      },
      onExit: (_) {
        if (_hovered) setState(() => _hovered = false);
      },
      child: Material(
        color: _hovered ? p.cardHoverBg : p.cardBg,
        child: InkWell(
          onTap: entry.isDir ? _handleFolderActivate : null,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 6),
            child: Row(
              children: [
                Icon(visual.icon, size: 18, color: p.textSecondary),
                const SizedBox(width: 10),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        entry.name,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          color: p.textPrimary,
                          fontSize: 13.5,
                          fontWeight: FontWeight.w500,
                        ),
                      ),
                      if (!widget.columns) ...[
                        const SizedBox(height: 2),
                        Text(
                          entry.isDir
                              ? '文件夹 · 点击或双击进入'
                              : [
                                  visual.kindTag,
                                  _formatBytes(entry.size),
                                  if (entry.modifiedMs > 0)
                                    _formatModified(entry.modifiedMs),
                                ].join(' · '),
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(color: p.textMuted, fontSize: 11.5),
                        ),
                      ],
                    ],
                  ),
                ),
                if (widget.columns)
                  _fileMetadata(
                    p,
                    _formatModified(entry.modifiedMs),
                    entry.isDir ? '—' : _formatBytes(entry.size),
                  ),
                SizedBox(
                  width: widget.columns ? 88 : null,
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    mainAxisAlignment: MainAxisAlignment.end,
                    children: [
                      const SizedBox(width: 6),
                      AnimatedOpacity(
                        duration: const Duration(milliseconds: 140),
                        opacity: transferOpacity,
                        child: AnimatedScale(
                          duration: const Duration(milliseconds: 150),
                          curve: Curves.easeOutBack,
                          scale: transferScale,
                          child: entry.isDir
                              ? _MiniIconButton(
                                  key: Key('file_entry_transfer_${entry.name}'),
                                  icon: widget.isRemote
                                      ? Icons.download_rounded
                                      : Icons.upload_rounded,
                                  tooltip: widget.isRemote
                                      ? '下载整个文件夹'
                                      : '发送整个文件夹',
                                  active: _hovered && widget.canTransfer,
                                  onPressed: widget.canTransfer
                                      ? widget.onTransferFile
                                      : null,
                                )
                              : FilledButton.tonalIcon(
                                  key: Key('file_entry_transfer_${entry.name}'),
                                  style: FilledButton.styleFrom(
                                    backgroundColor: _hovered
                                        ? YqTheme.actionFill
                                        : p.cardSubtleBg,
                                    foregroundColor: _hovered
                                        ? Colors.white
                                        : p.navActiveFg,
                                    disabledBackgroundColor: p.cardSubtleBg,
                                    disabledForegroundColor: p.textMuted,
                                    side: BorderSide(
                                      color: _hovered
                                          ? YqTheme.actionFill
                                          : p.border,
                                    ),
                                    padding: const EdgeInsets.symmetric(
                                      horizontal: 10,
                                      vertical: 4,
                                    ),
                                    visualDensity: VisualDensity.standard,
                                    minimumSize: const Size(0, 30),
                                    tapTargetSize:
                                        MaterialTapTargetSize.shrinkWrap,
                                  ),
                                  onPressed: widget.canTransfer
                                      ? widget.onTransferFile
                                      : null,
                                  icon: Icon(
                                    widget.isRemote
                                        ? Icons.download_rounded
                                        : Icons.upload_rounded,
                                    size: 14,
                                  ),
                                  label: Text(
                                    widget.isRemote ? '下载' : '上传',
                                    style: const TextStyle(
                                      fontSize: 11.5,
                                      fontWeight: FontWeight.w700,
                                    ),
                                  ),
                                ),
                        ),
                      ),
                      if (entry.isDir) ...[
                        const SizedBox(width: 3),
                        Icon(
                          Icons.chevron_right_rounded,
                          size: 18,
                          color: _hovered ? p.navActiveFg : p.textMuted,
                        ),
                      ],
                    ],
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );

    if (disableAnimations) return tile;

    return TweenAnimationBuilder<double>(
      key: ValueKey<String>(entry.path),
      tween: Tween<double>(begin: 0.0, end: 1.0),
      duration: Duration(milliseconds: animMs),
      curve: Curves.easeOutCubic,
      builder: (context, t, child) {
        final clamped = t.clamp(0.0, 1.0);
        return Opacity(
          opacity: clamped,
          child: Transform.translate(
            offset: Offset(0, (1.0 - clamped) * 10.0),
            child: child,
          ),
        );
      },
      child: tile,
    );
  }
}

class _TransferItemCard extends StatelessWidget {
  const _TransferItemCard({
    required this.item,
    required this.dragHandle,
    required this.onCancel,
    required this.onOpenFolder,
    this.onPause,
    this.onResume,
    this.onRetry,
  });

  final YqTransferItem item;
  final Widget? dragHandle;
  final VoidCallback onCancel;
  final VoidCallback onOpenFolder;
  final VoidCallback? onPause;
  final VoidCallback? onResume;
  final VoidCallback? onRetry;

  Color _stateColor(YqPalette p) {
    switch (item.state) {
      case YqTransferState.done:
        return p.okFg;
      case YqTransferState.failed:
        return p.errorFg;
      case YqTransferState.transferring:
        return p.infoFg;
      case YqTransferState.paused:
        return p.warnFg;
      case YqTransferState.waiting:
        return p.textSecondary;
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final disableAnimations = MediaQuery.disableAnimationsOf(context);
    final badgeColor = _stateColor(p);
    final targetProgress = item.progress.clamp(0.0, 1.0);
    final pct = (targetProgress * 100).round().clamp(0, 100);

    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
      decoration: BoxDecoration(
        color: p.cardBg,
        borderRadius: BorderRadius.circular(11),
        border: Border.all(
          color: item.state == YqTransferState.failed
              ? p.errorBorder
              : p.border,
        ),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(
                item.direction == YqTransferDirection.send
                    ? Icons.north_east_rounded
                    : Icons.south_west_rounded,
                size: 15,
                color: badgeColor,
              ),
              if (item.isFolder) ...[
                const SizedBox(width: 4),
                Icon(
                  Icons.folder_outlined,
                  key: Key('transfer_folder_icon_${item.id}'),
                  size: 15,
                  color: p.textSecondary,
                ),
              ],
              const SizedBox(width: 6),
              Expanded(
                child: Tooltip(
                  message: item.name,
                  child: Text(
                    item.name,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      color: p.textPrimary,
                      fontSize: 12.5,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ),
              ),
              const SizedBox(width: 6),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
                decoration: BoxDecoration(
                  color: badgeColor.withAlpha(16),
                  borderRadius: BorderRadius.circular(6),
                  border: Border.all(color: badgeColor.withAlpha(72)),
                ),
                child: Text(
                  item.displayStateLabel,
                  style: TextStyle(
                    color: badgeColor,
                    fontSize: 10.5,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
              if (item.canPause) ...[
                const SizedBox(width: 3),
                Tooltip(
                  message: '暂停传输',
                  child: InkWell(
                    key: Key('transfer_pause_${item.id}'),
                    borderRadius: BorderRadius.circular(6),
                    onTap: onPause,
                    child: Padding(
                      padding: const EdgeInsets.all(10),
                      child: Icon(
                        Icons.pause_rounded,
                        size: 18,
                        color: p.warnFg,
                      ),
                    ),
                  ),
                ),
              ],
              if (item.canResume) ...[
                const SizedBox(width: 3),
                Tooltip(
                  message: '继续传输',
                  child: InkWell(
                    key: Key('transfer_resume_${item.id}'),
                    borderRadius: BorderRadius.circular(6),
                    onTap: onResume,
                    child: Padding(
                      padding: const EdgeInsets.all(10),
                      child: Icon(
                        Icons.play_arrow_rounded,
                        size: 18,
                        color: p.okFg,
                      ),
                    ),
                  ),
                ),
              ],
              if (item.canRetry) ...[
                const SizedBox(width: 3),
                Tooltip(
                  message: '断点重试',
                  child: InkWell(
                    key: Key('transfer_retry_${item.id}'),
                    borderRadius: BorderRadius.circular(6),
                    onTap: onRetry,
                    child: Padding(
                      padding: const EdgeInsets.all(10),
                      child: Icon(
                        Icons.refresh_rounded,
                        size: 18,
                        color: p.navActiveFg,
                      ),
                    ),
                  ),
                ),
              ],
              if (item.canCancel) ...[
                const SizedBox(width: 3),
                Tooltip(
                  message: '取消传输',
                  child: InkWell(
                    borderRadius: BorderRadius.circular(6),
                    onTap: onCancel,
                    child: Padding(
                      padding: const EdgeInsets.all(10),
                      child: Icon(
                        Icons.close_rounded,
                        size: 18,
                        color: p.errorFg,
                      ),
                    ),
                  ),
                ),
              ],
              ?dragHandle,
              if (item.canOpenFolder) ...[
                const SizedBox(width: 3),
                Tooltip(
                  message: '打开所在文件夹',
                  child: InkWell(
                    borderRadius: BorderRadius.circular(6),
                    onTap: onOpenFolder,
                    child: Padding(
                      padding: const EdgeInsets.all(10),
                      child: Icon(
                        Icons.folder_open_rounded,
                        size: 18,
                        color: p.navActiveFg,
                      ),
                    ),
                  ),
                ),
              ],
            ],
          ),
          const SizedBox(height: 6),
          Row(
            children: [
              Expanded(
                child: ClipRRect(
                  borderRadius: BorderRadius.circular(6),
                  child: TweenAnimationBuilder<double>(
                    tween: Tween<double>(begin: 0.0, end: targetProgress),
                    duration: disableAnimations
                        ? Duration.zero
                        : const Duration(milliseconds: 240),
                    curve: Curves.easeOutCubic,
                    builder: (context, animatedValue, _) {
                      return LinearProgressIndicator(
                        minHeight: 5,
                        value: animatedValue.clamp(0.0, 1.0),
                        backgroundColor: p.cardSubtleBg,
                        valueColor: AlwaysStoppedAnimation<Color>(badgeColor),
                      );
                    },
                  ),
                ),
              ),
              const SizedBox(width: 8),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
                decoration: BoxDecoration(
                  color: p.cardSubtleBg,
                  borderRadius: BorderRadius.circular(6),
                  border: Border.all(color: p.border),
                ),
                child: Text(
                  item.size > 0
                      ? '${_formatBytes(item.doneBytes)} / ${_formatBytes(item.size)} ($pct%)'
                      : '$pct%',
                  style: YqTheme.monoStyle(
                    color: p.textSecondary,
                    fontSize: 10.5,
                    fontWeight: FontWeight.w600,
                  ),
                ),
              ),
            ],
          ),
          if (item.error.isNotEmpty) ...[
            const SizedBox(height: 4),
            Text(
              item.error,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: TextStyle(
                color: p.errorFg,
                fontSize: 11,
                fontWeight: FontWeight.w600,
              ),
            ),
          ],
        ],
      ),
    );
  }
}

String _formatBytes(int bytes) => formatYqBytes(bytes);

String _formatModified(int modifiedMs) {
  if (modifiedMs <= 0) return '—';
  final dt = DateTime.fromMillisecondsSinceEpoch(modifiedMs);
  final mm = dt.month.toString().padLeft(2, '0');
  final dd = dt.day.toString().padLeft(2, '0');
  final hh = dt.hour.toString().padLeft(2, '0');
  final min = dt.minute.toString().padLeft(2, '0');
  return '${dt.year}-$mm-$dd $hh:$min';
}
