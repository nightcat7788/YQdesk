import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' show ImageFilter;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/yq_state.dart';
import '../theme/yq_theme.dart';

class _BreadcrumbSegment {
  const _BreadcrumbSegment({
    required this.label,
    required this.prefixPath,
  });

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

class _FileVisualSpec {
  const _FileVisualSpec({
    required this.icon,
    required this.fg,
    required this.bg,
    required this.border,
    required this.kindTag,
  });

  final IconData icon;
  final Color fg;
  final Color bg;
  final Color border;
  final String kindTag;
}

/// Semantic file type icon & color resolver (strictly zero purple/indigo).
_FileVisualSpec _resolveFileVisual(
  YqFileEntry entry, {
  required bool isDark,
  required YqPalette palette,
}) {
  if (entry.isDir) {
    final fg = isDark ? const Color(0xFFFBBF24) : const Color(0xFFD97706);
    return _FileVisualSpec(
      icon: Icons.folder_rounded,
      fg: fg,
      bg: fg.withAlpha(isDark ? 34 : 26),
      border: fg.withAlpha(isDark ? 82 : 68),
      kindTag: '文件夹',
    );
  }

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

  if (codeExts.contains(ext)) {
    final fg = isDark ? const Color(0xFFF97316) : const Color(0xFFEA580C);
    return _FileVisualSpec(
      icon: Icons.code_rounded,
      fg: fg,
      bg: fg.withAlpha(isDark ? 34 : 24),
      border: fg.withAlpha(isDark ? 80 : 64),
      kindTag: '代码',
    );
  }
  if (imageExts.contains(ext)) {
    final fg = isDark ? const Color(0xFF34D399) : const Color(0xFF059669);
    return _FileVisualSpec(
      icon: Icons.image_outlined,
      fg: fg,
      bg: fg.withAlpha(isDark ? 34 : 24),
      border: fg.withAlpha(isDark ? 80 : 64),
      kindTag: '图片',
    );
  }
  if (mediaExts.contains(ext)) {
    final fg = isDark ? const Color(0xFF34D399) : const Color(0xFF059669);
    return _FileVisualSpec(
      icon: Icons.movie_outlined,
      fg: fg,
      bg: fg.withAlpha(isDark ? 34 : 24),
      border: fg.withAlpha(isDark ? 80 : 64),
      kindTag: '媒体',
    );
  }
  if (archiveExts.contains(ext)) {
    final fg = isDark ? const Color(0xFFF59E0B) : const Color(0xFFD97706);
    return _FileVisualSpec(
      icon: Icons.folder_zip_outlined,
      fg: fg,
      bg: fg.withAlpha(isDark ? 34 : 24),
      border: fg.withAlpha(isDark ? 80 : 64),
      kindTag: '压缩包',
    );
  }
  if (docExts.contains(ext)) {
    final fg = isDark ? const Color(0xFFFDBA74) : const Color(0xFFC2410C);
    return _FileVisualSpec(
      icon: Icons.description_outlined,
      fg: fg,
      bg: fg.withAlpha(isDark ? 32 : 22),
      border: fg.withAlpha(isDark ? 76 : 60),
      kindTag: '文档',
    );
  }
  if (execExts.contains(ext)) {
    final fg = isDark ? const Color(0xFF10B981) : const Color(0xFF047857);
    return _FileVisualSpec(
      icon: Icons.terminal_rounded,
      fg: fg,
      bg: fg.withAlpha(isDark ? 34 : 24),
      border: fg.withAlpha(isDark ? 80 : 64),
      kindTag: '程序',
    );
  }

  final fg = palette.textSecondary;
  return _FileVisualSpec(
    icon: Icons.insert_drive_file_outlined,
    fg: fg,
    bg: palette.cardSubtleBg,
    border: palette.border,
    kindTag: '文件',
  );
}

/// Responsive bidirectional file manager & transfer queue component reused across
/// BOTH modes:
/// - `fullScreen: false`: 460px right-hand liquid-glass drawer on desktop
///   (`>= 600px`) and bottom sheet on narrow viewports (`< 600px`).
/// - `fullScreen: true`: standalone headless background file workbench
///   (`session.headlessFiles`) with side-by-side dual panes on wide viewports
///   (`>= 820px`) and compact single-pane tabs on narrow viewports (`< 820px`).
class YqFileTransferDrawer extends StatefulWidget {
  const YqFileTransferDrawer({
    super.key,
    this.fullScreen = false,
    required this.session,
    required this.onClose,
    required this.onPickAndSendFiles,
    required this.onOpenLocation,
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
  final VoidCallback onClose;
  final VoidCallback onPickAndSendFiles;
  final ValueChanged<String> onOpenLocation;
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

  bool _localPathCopied = false;
  bool _remotePathCopied = false;
  Timer? _localCopyTimer;
  Timer? _remoteCopyTimer;

  bool get _canTransfer =>
      widget.session.fileSupported && !widget.session.readOnly;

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
    final ft = widget.session.fileTransfer;
    if (widget.fullScreen) {
      return _buildFullScreenWorkbench(context, ft);
    }

    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final screenSize = MediaQuery.sizeOf(context);
    final isDesktop = screenSize.width >= 600;
    final radius = isDesktop
        ? const BorderRadius.horizontal(left: Radius.circular(18))
        : const BorderRadius.vertical(top: Radius.circular(18));
    final specular = YqTheme.glassSpecularHighlight(isDark);
    final surfaceFill = isDark
        ? const Color(0xF017181B)
        : const Color(0xF5FCFBF9);

    final innerKey = widget.key == const Key('file_transfer_drawer')
        ? null
        : const Key('file_transfer_drawer');

    final panel = ClipRRect(
      borderRadius: radius,
      child: BackdropFilter(
        filter: ImageFilter.blur(sigmaX: 18, sigmaY: 18),
        child: Material(
          key: innerKey,
          color: surfaceFill,
          elevation: 18,
          shadowColor: p.cardShadow,
          child: DecoratedBox(
            decoration: BoxDecoration(
              borderRadius: radius,
              border: Border(
                left: isDesktop
                    ? BorderSide(color: p.borderStrong, width: 1.0)
                    : BorderSide.none,
                top: isDesktop
                    ? BorderSide.none
                    : BorderSide(color: p.borderStrong, width: 1.0),
              ),
            ),
            child: LayoutBuilder(
              builder: (context, constraints) {
                final queueHeight = isDesktop
                    ? math.min(206.0, constraints.maxHeight * 0.30)
                    : math.min(180.0, constraints.maxHeight * 0.27);
                return Stack(
                  children: [
                    Column(
                      children: [
                        _buildHeader(context, ft, p, isDark),
                        if (!_canTransfer) _buildCapabilityBanner(p),
                        _buildTabAndToolbar(context, ft, p, isDark),
                        if (_isRemoteTab && _showMkdirBar && _canTransfer)
                          _buildMkdirBar(p, isDark),
                        Divider(height: 1, thickness: 1, color: p.border),
                        Expanded(
                          flex: 6,
                          child: _buildDirectoryBrowser(context, ft),
                        ),
                        Divider(height: 1, thickness: 1, color: p.border),
                        SizedBox(
                          height: queueHeight,
                          child: _buildTransferQueue(context, ft, p, isDark),
                        ),
                      ],
                    ),
                    Positioned(
                      top: 0,
                      left: 0,
                      right: 0,
                      child: IgnorePointer(
                        child: Container(
                          height: 1,
                          decoration: BoxDecoration(
                            gradient: LinearGradient(
                              colors: [
                                specular.withAlpha(0),
                                specular,
                                specular,
                                specular.withAlpha(0),
                              ],
                              stops: const [0.0, 0.08, 0.92, 1.0],
                            ),
                          ),
                        ),
                      ),
                    ),
                  ],
                );
              },
            ),
          ),
        ),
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
    final isDark = Theme.of(context).brightness == Brightness.dark;

    return ColoredBox(
      key: const Key('headless_files_workbench'),
      color: p.canvasBg,
      child: SafeArea(
        child: LayoutBuilder(
          builder: (context, constraints) {
            final isDualPane = constraints.maxWidth >= 820.0;
            final queueHeight = isDualPane
                ? math.min(195.0, constraints.maxHeight * 0.28)
                : math.min(162.0, constraints.maxHeight * 0.24);

            return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                _buildFullScreenHeader(context, ft, p, isDark),
                if (!_canTransfer) _buildCapabilityBanner(p),
                Divider(height: 1, thickness: 1, color: p.border),
                if (isDualPane)
                  Expanded(
                    child: Row(
                      key: const Key('headless_files_dual_pane'),
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        Expanded(
                          child: _buildDualPaneColumn(
                            context: context,
                            ft: ft,
                            isRemote: false,
                            p: p,
                            isDark: isDark,
                          ),
                        ),
                        VerticalDivider(
                          width: 1,
                          thickness: 1,
                          color: p.border,
                        ),
                        Expanded(
                          child: _buildDualPaneColumn(
                            context: context,
                            ft: ft,
                            isRemote: true,
                            p: p,
                            isDark: isDark,
                          ),
                        ),
                      ],
                    ),
                  )
                else ...[
                  _buildTabAndToolbar(context, ft, p, isDark),
                  if (_isRemoteTab && _showMkdirBar && _canTransfer)
                    _buildMkdirBar(p, isDark),
                  Divider(height: 1, thickness: 1, color: p.border),
                  Expanded(child: _buildDirectoryBrowser(context, ft)),
                ],
                Divider(height: 1, thickness: 1, color: p.border),
                SizedBox(
                  height: queueHeight,
                  child: _buildTransferQueue(context, ft, p, isDark),
                ),
              ],
            );
          },
        ),
      ),
    );
  }

  Widget _buildFullScreenHeader(
    BuildContext context,
    YqFileTransferState ft,
    YqPalette p,
    bool isDark,
  ) {
    final session = widget.session;
    final activeCount = ft.activeTransferCount;
    final peerTitle = session.peerLabel.isNotEmpty
        ? session.peerLabel
        : '远程后台文件';
    final specular = YqTheme.glassSpecularHighlight(isDark);

    return ClipRect(
      child: BackdropFilter(
        filter: ImageFilter.blur(sigmaX: 16, sigmaY: 16),
        child: Container(
          decoration: BoxDecoration(
            gradient: YqTheme.uuHeroGradient(isDark),
            border: Border(
              top: BorderSide(color: specular, width: 1.0),
            ),
          ),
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
                  Container(
                    width: 30,
                    height: 30,
                    decoration: BoxDecoration(
                      gradient: const LinearGradient(
                        colors: [Color(0xFFF97316), Color(0xFFEA580C)],
                      ),
                      borderRadius: BorderRadius.circular(8),
                      border: Border.all(
                        color: isDark
                            ? const Color(0x66FDBA74)
                            : const Color(0x33EA580C),
                      ),
                    ),
                    child: const Icon(
                      Icons.folder_copy_rounded,
                      size: 16,
                      color: Colors.white,
                    ),
                  ),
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
                    padding: const EdgeInsets.symmetric(
                      horizontal: 8,
                      vertical: 2,
                    ),
                    decoration: BoxDecoration(
                      color: p.okBg,
                      borderRadius: BorderRadius.circular(999),
                      border: Border.all(color: p.okBorder.withAlpha(160)),
                    ),
                    child: Text(
                      '免画面后台文件',
                      style: TextStyle(
                        color: p.okFg,
                        fontSize: 11,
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
                        borderRadius: BorderRadius.circular(999),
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
                        color: const Color(0xFFEA580C),
                        borderRadius: BorderRadius.circular(999),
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
                  OutlinedButton.icon(
                    key: const Key('file_drawer_pick_upload_btn'),
                    style: OutlinedButton.styleFrom(
                      foregroundColor: p.navActiveFg,
                      backgroundColor: p.navActiveBg.withAlpha(
                        isDark ? 150 : 210,
                      ),
                      side: BorderSide(color: p.navActiveBorder),
                      padding: const EdgeInsets.symmetric(
                        horizontal: 10,
                        vertical: 7,
                      ),
                      minimumSize: Size.zero,
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    ),
                    onPressed: _canTransfer ? widget.onPickAndSendFiles : null,
                    icon: const Icon(Icons.upload_file_rounded, size: 15),
                    label: const Text(
                      '选择文件上传',
                      style: TextStyle(
                        fontSize: 12,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                  OutlinedButton.icon(
                    key: const Key('file_drawer_open_recv_btn'),
                    style: OutlinedButton.styleFrom(
                      foregroundColor: p.textPrimary,
                      backgroundColor: p.cardSubtleBg,
                      side: BorderSide(color: p.border),
                      padding: const EdgeInsets.symmetric(
                        horizontal: 10,
                        vertical: 7,
                      ),
                      minimumSize: Size.zero,
                      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                    ),
                    onPressed: () => widget.onOpenLocation(''),
                    icon: const Icon(Icons.folder_open_rounded, size: 15),
                    label: const Text(
                      '打开接收目录',
                      style: TextStyle(
                        fontSize: 12,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                  ),
                  if (widget.onSwitchToDesktop != null)
                    FilledButton.icon(
                      key: const Key('headless_files_switch_desktop_btn'),
                      style: FilledButton.styleFrom(
                        backgroundColor: const Color(0xFFEA580C),
                        foregroundColor: Colors.white,
                        padding: const EdgeInsets.symmetric(
                          horizontal: 11,
                          vertical: 7,
                        ),
                        minimumSize: Size.zero,
                        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                      ),
                      onPressed: widget.onSwitchToDesktop,
                      icon: const Icon(Icons.desktop_windows_rounded, size: 15),
                      label: const Text(
                        '切换到远程桌面',
                        style: TextStyle(
                          fontSize: 12,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                  if (widget.onRequestDisconnect != null)
                    FilledButton.icon(
                      key: const Key('headless_files_disconnect_btn'),
                      style: FilledButton.styleFrom(
                        backgroundColor: const Color(0xFFDC2626),
                        foregroundColor: Colors.white,
                        padding: const EdgeInsets.symmetric(
                          horizontal: 11,
                          vertical: 7,
                        ),
                        minimumSize: Size.zero,
                        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                      ),
                      onPressed: widget.onRequestDisconnect,
                      icon: const Icon(Icons.call_end_rounded, size: 14),
                      label: const Text(
                        '断开连接',
                        style: TextStyle(
                          fontSize: 12,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                ],
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildDualPaneColumn({
    required BuildContext context,
    required YqFileTransferState ft,
    required bool isRemote,
    required YqPalette p,
    required bool isDark,
  }) {
    final canBack = isRemote ? ft.remoteCanBack : ft.localCanBack;
    final currentPath = isRemote ? ft.remotePath : ft.localPath;
    final paneKey = isRemote
        ? const Key('headless_files_remote_pane')
        : const Key('headless_files_local_pane');

    return ColoredBox(
      key: paneKey,
      color: isRemote ? p.canvasBg : p.cardBg,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Container(
            padding: const EdgeInsets.fromLTRB(12, 9, 12, 8),
            color: p.sidebarBg,
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(
                  children: [
                    Icon(
                      isRemote
                          ? Icons.cloud_queue_rounded
                          : Icons.laptop_windows_rounded,
                      size: 15,
                      color: isRemote
                          ? (isDark
                                ? const Color(0xFFF97316)
                                : const Color(0xFFEA580C))
                          : p.navActiveFg,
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
                                  ? '点击或双击进入文件夹 · 右侧胶囊整夹拉取'
                                  : '点击或双击进入文件夹 · 右侧胶囊整夹发送'),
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
                _buildFilterInputRow(
                  isRemote: isRemote,
                  p: p,
                  isDark: isDark,
                ),
              ],
            ),
          ),
          if (isRemote && _showMkdirBar && _canTransfer)
            ColoredBox(
              color: p.sidebarBg,
              child: _buildMkdirBar(p, isDark),
            ),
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

  Widget _buildHeader(
    BuildContext context,
    YqFileTransferState ft,
    YqPalette p,
    bool isDark,
  ) {
    final activeCount = ft.activeTransferCount;
    return ClipRect(
      child: BackdropFilter(
        filter: ImageFilter.blur(sigmaX: 14, sigmaY: 14),
        child: Container(
          padding: const EdgeInsets.fromLTRB(16, 13, 12, 11),
          decoration: BoxDecoration(
            gradient: YqTheme.uuHeroGradient(isDark),
            border: Border(bottom: BorderSide(color: p.border, width: 1.0)),
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Row(
                children: [
                  Container(
                    width: 32,
                    height: 32,
                    decoration: BoxDecoration(
                      gradient: const LinearGradient(
                        colors: [Color(0xFFF97316), Color(0xFFEA580C)],
                      ),
                      borderRadius: BorderRadius.circular(9),
                      border: Border.all(
                        color: isDark
                            ? const Color(0x66FDBA74)
                            : const Color(0x33EA580C),
                      ),
                      boxShadow: [
                        BoxShadow(
                          color: const Color(0xFFEA580C)
                              .withAlpha(isDark ? 64 : 36),
                          blurRadius: 10,
                        ),
                      ],
                    ),
                    child: const Icon(
                      Icons.swap_horiz_rounded,
                      size: 18,
                      color: Colors.white,
                    ),
                  ),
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
                                  color: YqTheme.primary,
                                  borderRadius: BorderRadius.circular(999),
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
                            style: TextStyle(
                              color: p.textSecondary,
                              fontSize: 11,
                            ),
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
                          backgroundColor: const Color(0xFFEA580C),
                          foregroundColor: Colors.white,
                          disabledBackgroundColor: p.cardSubtleBg,
                          disabledForegroundColor: p.textMuted,
                          padding: const EdgeInsets.symmetric(
                            horizontal: 12,
                            vertical: 9,
                          ),
                        ),
                        onPressed: _canTransfer
                            ? widget.onPickAndSendFiles
                            : null,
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
                      style: TextStyle(
                        fontSize: 12.5,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                  ),
                ],
              ),
            ],
          ),
        ),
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
          Icon(Icons.info_outline_rounded, size: 15, color: p.warnBorder),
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
    bool isDark,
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
                    icon: Icons.laptop_windows_rounded,
                    selected: !_isRemoteTab,
                    onTap: () => _switchTab(false),
                  ),
                ),
                const SizedBox(width: 4),
                Expanded(
                  child: _SegmentTab(
                    key: const Key('file_tab_remote'),
                    label: '远端文件',
                    icon: Icons.cloud_queue_rounded,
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
                  _copyDirectoryPath(
                    isRemote: _isRemoteTab,
                    path: currentPath,
                  ),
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
          _buildFilterInputRow(
            isRemote: _isRemoteTab,
            p: p,
            isDark: isDark,
          ),
        ],
      ),
    );
  }

  Widget _buildFilterInputRow({
    required bool isRemote,
    required YqPalette p,
    required bool isDark,
  }) {
    final controller = isRemote
        ? _remoteFilterController
        : _localFilterController;
    final focusNode = isRemote
        ? _remoteFilterFocusNode
        : _localFilterFocusNode;
    final query = isRemote ? _remoteFilterQuery : _localFilterQuery;
    final brand = isDark ? const Color(0xFFF97316) : const Color(0xFFEA580C);

    return SizedBox(
      height: 31,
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
          fillColor: p.cardSubtleBg,
          hintText: isRemote ? '即时过滤远端文件或文件夹...' : '即时过滤本机文件或文件夹...',
          hintStyle: TextStyle(color: p.textMuted, fontSize: 11.5),
          prefixIcon: Icon(
            Icons.search_rounded,
            size: 15,
            color: p.textMuted,
          ),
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
            borderSide: BorderSide(color: brand, width: 1.4),
          ),
        ),
      ),
    );
  }

  Widget _buildMkdirBar(YqPalette p, bool isDark) {
    final brand = isDark ? const Color(0xFFF97316) : const Color(0xFFEA580C);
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
                fillColor: p.cardSubtleBg,
                hintText: '输入远端新建文件夹名称',
                hintStyle: TextStyle(color: p.textMuted, fontSize: 12),
                enabledBorder: OutlineInputBorder(
                  borderRadius: const BorderRadius.all(Radius.circular(8)),
                  borderSide: BorderSide(color: p.border),
                ),
                focusedBorder: OutlineInputBorder(
                  borderRadius: const BorderRadius.all(Radius.circular(8)),
                  borderSide: BorderSide(color: brand, width: 1.4),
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
              backgroundColor: const Color(0xFFEA580C),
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
    final isDark = Theme.of(context).brightness == Brightness.dark;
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
                color: isDark
                    ? const Color(0xFFF97316)
                    : const Color(0xFFEA580C),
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
                Icon(
                  Icons.error_outline_rounded,
                  color: p.errorBorder,
                  size: 30,
                ),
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
            Icon(
              Icons.folder_off_outlined,
              size: 34,
              color: p.textMuted,
            ),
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
              Icon(
                Icons.filter_alt_off_outlined,
                size: 30,
                color: p.textMuted,
              ),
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

    // 4. Normal directory entries list
    return ListView.separated(
      key: Key('${keyPrefix}_list'),
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
      itemCount: filteredEntries.length,
      separatorBuilder: (_, _) => const SizedBox(height: 5),
      itemBuilder: (context, index) {
        final entry = filteredEntries[index];
        return _FileEntryTile(
          index: index,
          entry: entry,
          isRemote: isRemote,
          canTransfer: _canTransfer,
          onOpenDir: () => _navigateToDirectory(
            isRemote: isRemote,
            path: entry.path,
          ),
          onTransferFile: () {
            if (isRemote) {
              widget.onPullFiles([entry.path]);
            } else {
              widget.onSendFiles([entry.path]);
            }
          },
        );
      },
    );
  }

  Widget _buildTransferQueue(
    BuildContext context,
    YqFileTransferState ft,
    YqPalette p,
    bool isDark,
  ) {
    return Container(
      decoration: BoxDecoration(
        color: p.sidebarBg,
      ),
      padding: const EdgeInsets.fromLTRB(12, 8, 12, 8),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(
                Icons.sync_alt_rounded,
                size: 15,
                color: p.navActiveFg,
              ),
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
                  borderRadius: BorderRadius.circular(999),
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
              const Spacer(),
              Flexible(
                child: Text(
                  '支持拖拽文件到画面直传',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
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
                      '暂无传输任务，可直接拖拽文件到远控画面快速发送',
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
        color: p.cardSubtleBg,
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
                style: YqTheme.monoStyle(
                  color: p.textMuted,
                  fontSize: 11.5,
                ),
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
                color: widget.isCurrent
                    ? p.navActiveBg
                    : (_hovered ? p.cardHoverBg : Colors.transparent),
                borderRadius: BorderRadius.circular(6),
                border: Border.all(
                  color: widget.isCurrent
                      ? p.navActiveBorder.withAlpha(140)
                      : (_hovered ? p.border : Colors.transparent),
                ),
              ),
              child: Text(
                widget.label,
                style: YqTheme.monoStyle(
                  color: widget.isCurrent ? p.navActiveFg : p.textSecondary,
                  fontSize: 11.5,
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
        color: copied ? p.okBg : p.cardSubtleBg,
        borderRadius: BorderRadius.circular(8),
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: enabled ? onTap : null,
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 160),
            width: 32,
            height: 32,
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(8),
              border: Border.all(
                color: copied ? p.okBorder : p.border,
              ),
            ),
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
    final isDark = Theme.of(context).brightness == Brightness.dark;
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
            gradient: selected
                ? const LinearGradient(
                    colors: [Color(0xFFF97316), Color(0xFFEA580C)],
                  )
                : null,
            borderRadius: BorderRadius.circular(8),
            boxShadow: selected
                ? [
                    BoxShadow(
                      color: const Color(0xFFEA580C)
                          .withAlpha(isDark ? 64 : 40),
                      blurRadius: 8,
                      offset: const Offset(0, 2),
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
                color: selected ? Colors.white : p.textSecondary,
              ),
              const SizedBox(width: 6),
              Text(
                label,
                style: TextStyle(
                  color: selected ? Colors.white : p.textPrimary,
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
        color: active ? p.navActiveBg : p.cardSubtleBg,
        borderRadius: BorderRadius.circular(8),
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: onPressed,
          child: Container(
            width: 32,
            height: 32,
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(8),
              border: Border.all(
                color: active ? p.navActiveBorder : p.border,
              ),
            ),
            child: Icon(
              icon,
              size: 16,
              color: enabled
                  ? (active ? p.navActiveFg : p.textPrimary)
                  : p.textMuted.withAlpha(120),
            ),
          ),
        ),
      ),
    );
  }
}

class _FileEntryTile extends StatefulWidget {
  const _FileEntryTile({
    required this.index,
    required this.entry,
    required this.isRemote,
    required this.canTransfer,
    required this.onOpenDir,
    required this.onTransferFile,
  });

  final int index;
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
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final disableAnimations = MediaQuery.disableAnimationsOf(context);
    final entry = widget.entry;
    final visual = _resolveFileVisual(entry, isDark: isDark, palette: p);
    final animMs = disableAnimations
        ? 0
        : (220 + math.min<int>(widget.index * 35, 210));

    // Action pill MUST ALWAYS remain mounted & directly clickable even without
    // hover (resting opacity 0.85 -> hover 1.0 + subtle spring lift).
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
        borderRadius: BorderRadius.circular(11),
        child: InkWell(
          borderRadius: BorderRadius.circular(11),
          onTap: entry.isDir ? _handleFolderActivate : null,
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 140),
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(11),
              border: Border.all(
                color: _hovered
                    ? p.navActiveBorder.withAlpha(isDark ? 155 : 130)
                    : p.border,
              ),
            ),
            child: Row(
              children: [
                Container(
                  width: 32,
                  height: 32,
                  decoration: BoxDecoration(
                    color: visual.bg,
                    borderRadius: BorderRadius.circular(8),
                    border: Border.all(color: visual.border),
                  ),
                  child: Icon(visual.icon, size: 17, color: visual.fg),
                ),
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
                          fontSize: 13,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      const SizedBox(height: 2),
                      Text(
                        entry.isDir
                            ? '文件夹 · 点击或双击进入'
                            : '${visual.kindTag} · ${_formatFileMeta(entry.size, entry.modifiedMs)}',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: entry.isDir
                            ? TextStyle(color: p.textMuted, fontSize: 11)
                            : YqTheme.monoStyle(
                                color: p.textMuted,
                                fontSize: 11,
                                fontWeight: FontWeight.w500,
                              ),
                      ),
                    ],
                  ),
                ),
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
                            tooltip: widget.isRemote ? '下载整个文件夹' : '发送整个文件夹',
                            active: _hovered && widget.canTransfer,
                            onPressed: widget.canTransfer
                                ? widget.onTransferFile
                                : null,
                          )
                        : FilledButton.tonalIcon(
                            key: Key('file_entry_transfer_${entry.name}'),
                            style: FilledButton.styleFrom(
                              backgroundColor: _hovered
                                  ? const Color(0xFFEA580C)
                                  : (isDark
                                        ? const Color(0xFF2B190E)
                                        : const Color(0xFFFFF3EB)),
                              foregroundColor: _hovered
                                  ? Colors.white
                                  : (isDark
                                        ? const Color(0xFFFDBA74)
                                        : const Color(0xFFC2410C)),
                              disabledBackgroundColor: p.cardSubtleBg,
                              disabledForegroundColor: p.textMuted,
                              side: BorderSide(
                                color: _hovered
                                    ? const Color(0xFFEA580C)
                                    : const Color(0xFFEA580C).withAlpha(120),
                              ),
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 4,
                              ),
                              minimumSize: const Size(0, 30),
                              tapTargetSize: MaterialTapTargetSize.shrinkWrap,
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
    required this.onCancel,
    required this.onOpenFolder,
    this.onPause,
    this.onResume,
    this.onRetry,
  });

  final YqTransferItem item;
  final VoidCallback onCancel;
  final VoidCallback onOpenFolder;
  final VoidCallback? onPause;
  final VoidCallback? onResume;
  final VoidCallback? onRetry;

  Color _stateColor(bool isDark) {
    switch (item.state) {
      case YqTransferState.done:
        return isDark ? const Color(0xFF34D399) : const Color(0xFF059669);
      case YqTransferState.failed:
        return isDark ? const Color(0xFFF87171) : const Color(0xFFDC2626);
      case YqTransferState.transferring:
        return isDark ? const Color(0xFFF97316) : const Color(0xFFEA580C);
      case YqTransferState.paused:
        return isDark ? const Color(0xFFFBBF24) : const Color(0xFFD97706);
      case YqTransferState.waiting:
        return isDark ? const Color(0xFFA1A1AA) : const Color(0xFF71717A);
    }
  }

  @override
  Widget build(BuildContext context) {
    final p = YqTheme.paletteOf(context);
    final isDark = Theme.of(context).brightness == Brightness.dark;
    final disableAnimations = MediaQuery.disableAnimationsOf(context);
    final badgeColor = _stateColor(isDark);
    final targetProgress = item.progress.clamp(0.0, 1.0);
    final pct = (targetProgress * 100).round().clamp(0, 100);

    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
      decoration: BoxDecoration(
        gradient: YqTheme.glassCardGradient(isDark),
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
                  Icons.folder_rounded,
                  key: Key('transfer_folder_icon_${item.id}'),
                  size: 15,
                  color: isDark
                      ? const Color(0xFFFBBF24)
                      : const Color(0xFFD97706),
                ),
              ],
              const SizedBox(width: 6),
              Expanded(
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
              const SizedBox(width: 6),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
                decoration: BoxDecoration(
                  color: badgeColor.withAlpha(isDark ? 36 : 24),
                  borderRadius: BorderRadius.circular(999),
                  border: Border.all(color: badgeColor.withAlpha(140)),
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
                      padding: const EdgeInsets.all(3),
                      child: Icon(
                        Icons.pause_rounded,
                        size: 15,
                        color: isDark
                            ? const Color(0xFFFBBF24)
                            : const Color(0xFFD97706),
                      ),
                    ),
                  ),
                ),
              ],
              if (item.canResume) ...[
                const SizedBox(width: 3),
                Tooltip(
                  message: '继续续传',
                  child: InkWell(
                    key: Key('transfer_resume_${item.id}'),
                    borderRadius: BorderRadius.circular(6),
                    onTap: onResume,
                    child: Padding(
                      padding: const EdgeInsets.all(3),
                      child: Icon(
                        Icons.play_arrow_rounded,
                        size: 15,
                        color: isDark
                            ? const Color(0xFF34D399)
                            : const Color(0xFF059669),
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
                      padding: const EdgeInsets.all(3),
                      child: Icon(
                        Icons.refresh_rounded,
                        size: 15,
                        color: isDark
                            ? const Color(0xFFF97316)
                            : const Color(0xFFEA580C),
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
                      padding: const EdgeInsets.all(3),
                      child: Icon(
                        Icons.close_rounded,
                        size: 15,
                        color: p.errorBorder,
                      ),
                    ),
                  ),
                ),
              ],
              if (item.canOpenFolder) ...[
                const SizedBox(width: 3),
                Tooltip(
                  message: '打开所在文件夹',
                  child: InkWell(
                    borderRadius: BorderRadius.circular(6),
                    onTap: onOpenFolder,
                    child: Padding(
                      padding: const EdgeInsets.all(3),
                      child: Icon(
                        Icons.folder_open_rounded,
                        size: 15,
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
                  borderRadius: BorderRadius.circular(999),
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
                  borderRadius: BorderRadius.circular(999),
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

String _formatFileMeta(int size, int modifiedMs) {
  final sizeLabel = _formatBytes(size);
  if (modifiedMs <= 0) return sizeLabel;
  final dt = DateTime.fromMillisecondsSinceEpoch(modifiedMs);
  final mm = dt.month.toString().padLeft(2, '0');
  final dd = dt.day.toString().padLeft(2, '0');
  final hh = dt.hour.toString().padLeft(2, '0');
  final min = dt.minute.toString().padLeft(2, '0');
  return '$sizeLabel · $mm-$dd $hh:$min';
}
