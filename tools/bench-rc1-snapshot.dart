// Compile with dart compile exe tools/bench-rc1-snapshot.dart.
// Run each mode in a fresh process. Measures JSON conversion only.
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

Uint8List directory() {
  return utf8.encode(
    jsonEncode({
      'files': List.generate(
        4096,
        (i) => {
          'name': '项目资料-$i-📁.txt',
          'size': 4000000 + i,
          'path': 'documents/interchange/$i/',
          'modified': 1700000000 + i,
          'directory': false,
        },
      ),
    }),
  );
}

void main(List<String> args) {
  final mode = args.single;
  final data = directory();
  final decode = switch (mode) {
    'string' => (List<int> b) => jsonDecode(utf8.decode(b)),
    'bytes' => utf8.decoder.fuse(json.decoder).convert,
    _ => throw ArgumentError(mode),
  };
  final times = <int>[];
  for (var i = -10; i < 100; i++) {
    final clock = Stopwatch()..start();
    final files = decode(data)['files'] as List;
    clock.stop();
    if (files.length != 4096 ||
        files.last['name'] != '项目资料-4095-📁.txt' ||
        files.first['size'] != 4000000) {
      throw StateError('Invalid listing');
    }
    if (i >= 0) times.add(clock.elapsedMicroseconds);
  }
  times.sort();
  print(
    jsonEncode({
      'mode': mode,
      'bytes': data.length,
      'samples': times.length,
      'p50_us': (times[49] + times[50]) / 2,
      'p95_us': times[94],
      'peak_rss': ProcessInfo.maxRss,
      'end_rss': ProcessInfo.currentRss,
    }),
  );
}
