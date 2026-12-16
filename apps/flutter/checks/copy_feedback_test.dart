import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/widgets.dart';

void main() {
  for (final action in [
    'leave',
    'replace',
    'after success',
    'unchanged',
    'failure',
  ]) {
    testWidgets('copy feedback: $action', (tester) async {
      final pending = Completer<void>();
      final writes = <String>[];
      final messenger = tester.binding.defaultBinaryMessenger;
      messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
        if (call.method == 'Clipboard.setData') {
          writes.add(call.arguments['text'] as String);
          if (action == 'failure' && writes.length == 1) {
            throw PlatformException(code: 'unavailable');
          }
          await pending.future;
        }
        return null;
      });
      addTearDown(
        () => messenger.setMockMethodCallHandler(SystemChannels.platform, null),
      );
      Future<void> show(String? value) => tester.pumpWidget(
        PrototypeApp(
          notice: Center(
            child: value == null ? const SizedBox() : CopyButton(text: value),
          ),
        ),
      );
      await show('first');
      await tester.tap(find.text(S.current('copy')));
      await tester.pump();
      expect(writes, ['first']);
      if (action == 'leave') await show(null);
      if (action == 'replace') await show('second');
      pending.complete();
      await tester.pump();
      await tester.pump();
      final copied = find.textContaining(S.current('copied'));
      if (action == 'after success') {
        expect(copied, findsOneWidget);
        await show('second');
      }
      expect(tester.takeException(), isNull);
      expect(copied, action == 'unchanged' ? findsOneWidget : findsNothing);
      if (action == 'failure') {
        final retry = find.text(S.current('failed'));
        expect(retry, findsOneWidget);
        await tester.tap(retry);
        await tester.pump();
        await tester.pump();
        expect(copied, findsOneWidget);
        expect(writes, ['first', 'first']);
      }
      await tester.pump(const Duration(seconds: 2));
      expect(copied, findsNothing);
      if (action != 'leave')
        expect(find.text(S.current('copy')), findsOneWidget);
    });
  }
}
