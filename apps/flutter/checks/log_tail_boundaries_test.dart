import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/pages/logs.dart';

void main() {
  late File file;
  late LogTail tail;

  setUp(() async {
    final dir = await Directory.systemTemp.createTemp('log-boundary-');
    addTearDown(() => dir.delete(recursive: true));
    file = File('${dir.path}/sample.log');
    tail = LogTail(file.path);
  });

  test('an oversized pending line never becomes several log entries', () async {
    await file.writeAsString('x' * (LogTail.maxCarry + 1));
    final records = [...(await tail.poll()).lines];
    await file.writeAsString('still pending', mode: FileMode.append);
    records.addAll((await tail.poll()).lines);
    await file.writeAsString('end\r\nnext\n', mode: FileMode.append);
    records.addAll((await tail.poll()).lines);
    expect(records.length, 2);
    expect(records.first, '${'x' * LogTail.maxLine}…');
    expect(records.last, 'next');
  });

  test(
    'a skipped partial line stays skipped until a newline arrives',
    () async {
      await file.writeAsString('x' * (LogTail.maxRead + 50));
      expect((await tail.poll()).lines, isEmpty);
      await file.writeAsString('tail\nnext\n', mode: FileMode.append);
      expect((await tail.poll()).lines, ['next']);
    },
  );

  test('keep the first complete line exactly at the read boundary', () async {
    await file.writeAsString('prefix\nfirst\n${'x' * (LogTail.maxRead - 7)}\n');
    final lines = (await tail.poll()).lines;
    expect(lines.first, 'first');
    expect(lines.length, 2);
  });

  test('truncation clears a skipped partial line', () async {
    await file.writeAsString('x' * (LogTail.maxRead + 10));
    await tail.poll();
    await file.writeAsString('fresh\n');
    final batch = await tail.poll();
    expect(batch.reset, isTrue);
    expect(batch.lines, ['fresh']);
  });
}
