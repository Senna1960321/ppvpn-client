import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/pages/logs.dart';

void main() {
  test('removing and recreating a selected log discards the old lines and partial bytes', () async {
    final dir = await Directory.systemTemp.createTemp('ppvpn-log-tail-');
    addTearDown(() => dir.delete(recursive: true));
    final file = File('${dir.path}/today.log');
    final tail = LogTail(file.path);
    expect((await tail.poll()).reset, isFalse);
    await file.writeAsString('old\npart');
    expect((await tail.poll()).lines, ['old']);
    await file.delete();
    final missing = await tail.poll();
    expect(missing.reset, isTrue);
    expect(missing.lines, isEmpty);
    expect((await tail.poll()).reset, isFalse);

    await file.writeAsString('new first line\nnext\n');
    expect((await tail.poll()).lines, ['new first line', 'next']);
    await file.writeAsString('more\n', mode: FileMode.append);
    expect((await tail.poll()).lines, ['more']);
  });

  for (final replacement in ['new\n', 'new line\n']) {
    test(
      'replacement between polls discards the old partial (size=${replacement.length})',
      () async {
        final dir = await Directory.systemTemp.createTemp('ppvpn-log-tail-');
        addTearDown(() => dir.delete(recursive: true));
        final file = File('${dir.path}/today.log');
        final tail = LogTail(file.path);
        await file.writeAsString('old\npart');
        expect((await tail.poll()).lines, ['old']);
        await file.rename('${dir.path}/yesterday.log');
        await file.writeAsString('now\n$replacement');
        final changed = await tail.poll();
        expect(changed.reset, isTrue);
        expect(changed.lines, ['now', replacement.trim()]);
        expect((await tail.poll()).reset, isFalse);
        await file.writeAsString('more\n', mode: FileMode.append);
        expect((await tail.poll()).lines, ['more']);
      },
    );
  }

  test('a partial line survives a pause followed by a small append', () async {
    final dir = await Directory.systemTemp.createTemp('ppvpn-log-tail-');
    addTearDown(() => dir.delete(recursive: true));
    final file = File('${dir.path}/today.log');
    final tail = LogTail(file.path);
    await file.writeAsString('first\npar');
    expect((await tail.poll()).lines, ['first']);
    expect((await tail.poll()).reset, isFalse);
    await file.writeAsString('t\n', mode: FileMode.append);
    final appended = await tail.poll();
    expect(appended.reset, isFalse);
    expect(appended.lines, ['part']);
  });
}
