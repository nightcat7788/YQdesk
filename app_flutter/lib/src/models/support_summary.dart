import 'package:flutter/foundation.dart';

import 'yq_state.dart';

const clientVersion = '0.8.0';
const clientBuild = 46;

String directoryType(YqState state) {
  final server = state.serverUrl.trim();
  if (server.isEmpty) return '不使用目录';
  if (server == kYqBuiltinServerUrl) return '内置服务';
  return '团队自建';
}

/// Generate a small allow-listed report. Free-form status text can contain
/// hostnames, account details, IPs or paths, even after redacting passwords.
String buildSupportSummary(YqState state, {required bool native}) => [
  'YQdesk $clientVersion+$clientBuild',
  '系统  ${defaultTargetPlatform.name}',
  '引擎  ${native ? '原生' : '演示'}',
  '目录  ${directoryType(state)}',
  if (state.serverUrl.trim().isNotEmpty)
    '目录状态  ${native && state.footerOnline ? '在线' : '未连接'}',
  '接收远程访问  ${state.allowRemote ? '允许' : '关闭'}',
  '系统服务  ${state.service.running ? '运行中' : '未运行'}',
  '局域网发现  ${state.lanDiscovery ? '开启' : '关闭'}',
  '目录反馈  ${state.networkStatusKind.name}',
].join('\n');
