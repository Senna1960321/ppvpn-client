import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/phone/me.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';

class _Browser implements RustLibApi {
  _Browser(this.failure);
  String? failure;
  final attempts = <String>[];

  @override
  String crateApiSiteUrl({required String path}) {
    if (failure == 'resolve') throw StateError('fixture site error');
    return 'https://example.test$path';
  }

  @override
  bool crateApiOpenUrl({required String url}) {
    attempts.add(url);
    if (failure == 'throw') throw StateError('fixture launch error');
    return failure == null;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  for (final (failure, label, path) in [
    ('false', 'helpWeb', '/dashboard/tickets'),
    ('throw', 'deleteAccountWeb', '/account/delete'),
    ('resolve', 'helpWeb', '/dashboard/tickets'),
  ]) {
    testWidgets('phone web row reports $failure and accepts retry', (
      tester,
    ) async {
      final api = _Browser(failure);
      RustLib.initMock(api: api);
      addTearDown(() => RustLib.dispose());
      final previous = Settings.language.value;
      Settings.language.value = UiLanguage.english;
      addTearDown(() => Settings.language.value = previous);
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(360, 760);
      addTearDown(tester.view.reset);
      await tester.pumpWidget(
        PrototypeApp(notice: PhoneMe(app: sampleState())),
      );
      final entry = find.text(S.current(label));
      final hint = find.text('Could not open page. Tap to retry.');
      await tester.scrollUntilVisible(entry, 140);
      await tester.tap(entry);
      await tester.pumpAndSettle();
      expect(hint, findsOneWidget);
      expect(find.textContaining('fixture'), findsNothing);
      expect(tester.takeException(), isNull);

      api.failure = null;
      await tester.ensureVisible(entry);
      await tester.tap(entry);
      await tester.pumpAndSettle();
      expect(hint, findsNothing);
      expect(api.attempts, [
        if (failure != 'resolve') 'https://example.test$path',
        'https://example.test$path',
      ]);
    });
  }
}
