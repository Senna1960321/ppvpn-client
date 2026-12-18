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

  test('a repeated last record does not hide a new log header', () async {
    final dir = await Directory.systemTemp.createTemp('ppvpn-log-tail-');
    addTearDown(() => dir.delete(recursive: true));
    final file = File('${dir.path}/today.log');
    final tail = LogTail(file.path);
    final common = 'heartbeat ' * 9;
    await file.writeAsString('old\n$common\n');
    expect((await tail.poll()).lines, ['old', common]);
    await file.writeAsString('new\n$common\n');
    final result = await tail.poll();
    expect(result.reset, isTrue);
    expect(result.lines, ['new', common]);
    expect((await tail.poll()).reset, isFalse);
    await file.writeAsString('append\n', mode: FileMode.append);
    final append = await tail.poll();
    expect(append.reset, isFalse);
    expect(append.lines, ['append']);
  });

  test('growing past the sample size keeps checking the cursor as well', () async {
    final dir = await Directory.systemTemp.createTemp('ppvpn-log-tail-');
    addTearDown(() => dir.delete(recursive: true));
    final file = File('${dir.path}/today.log');
    final tail = LogTail(file.path);
    final header = 'h' * 64;
    await file.writeAsString(header);
    expect((await tail.poll()).lines, isEmpty);
    await file.writeAsString('\nold\n', mode: FileMode.append);
    final grown = await tail.poll();
    expect(grown.reset, isFalse);
    expect(grown.lines, [header, 'old']);
    await file.writeAsString('$header\nnew\n');
    final changed = await tail.poll();
    expect(changed.reset, isTrue);
    expect(changed.lines, [header, 'new']);
  });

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
