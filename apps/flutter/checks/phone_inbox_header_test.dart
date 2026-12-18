import 'package:flutter/services.dart' show FontLoader, rootBundle;
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/phone/phone.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';

void main() {
  setUpAll(() async {
    final inter = FontLoader('packages/forui/Inter')
      ..addFont(rootBundle.load('packages/forui/assets/fonts/inter/Inter.ttf'));
    await inter.load();
  });
  for (final scale in [1.0, 2.4, 3.2]) {
    testWidgets('phone inbox status and action fit at $scale× text', (
      tester,
    ) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(320, 568);
      addTearDown(tester.view.reset);
      final previous = Settings.language.value;
      Settings.language.value = UiLanguage.english;
      samplePage = 'settings';
      addTearDown(() {
        Settings.language.value = previous;
        samplePage = null;
      });
      final app = sampleState();
      tester.platformDispatcher.textScaleFactorTestValue = scale;
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      await tester.pumpWidget(PrototypeApp(app: app));
      await tester.pumpAndSettle();
      await tester.tap(find.byType(PhoneBell));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
      final button = find.text('Mark All as Read');
      expect(button.hitTestable(), findsOneWidget);
      expect(tester.getRect(button).right, lessThanOrEqualTo(320));
      final unread = app.messages.view.value.items.where((m) => !m.read).length;
      final status = find.text('$unread unread');
      expect(status.hitTestable(), findsOneWidget);
      expect(
        tester.getSize(status).height,
        lessThanOrEqualTo(2 * tester.getSize(button).height),
      );
      await tester.tap(button);
      await tester.pumpAndSettle();
      expect(app.messages.view.value.items.every((m) => m.read), isTrue);
    });
  }
}
