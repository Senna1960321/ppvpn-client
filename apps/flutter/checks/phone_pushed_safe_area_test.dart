import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/phone/phone.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/strings.dart';

void main() {
  for (final inset in [0.0, 48.0]) {
    testWidgets(
      'pushed settings keep back and rows inside side insets ($inset)',
      (tester) async {
        tester.view.devicePixelRatio = 1;
        tester.view.physicalSize = const Size(812, 375);
        addTearDown(tester.view.reset);
        final previous = Settings.language.value;
        Settings.language.value = UiLanguage.english;
        samplePage = 'settings';
        addTearDown(() {
          Settings.language.value = previous;
          samplePage = null;
        });
        final app = sampleState();

        tester.view.padding = FakeViewPadding(
          left: inset,
          right: inset,
          bottom: 16,
        );
        await tester.pumpWidget(PrototypeApp(notice: PhoneShell(app: app)));
        await tester.pumpAndSettle();
        final language = find.text(S.current('language'));
        await tester.scrollUntilVisible(language, 150);
        await tester.pumpAndSettle();
        await tester.tap(language);
        await tester.pumpAndSettle();
        final back = find.byType(PhoneBack);
        expect(tester.getRect(back).left, greaterThanOrEqualTo(inset));
        final rows = tester.getRect(find.byType(PhoneCard));
        expect(rows.left, greaterThanOrEqualTo(inset));
        expect(rows.right, lessThanOrEqualTo(812 - inset));
        tester.view.padding = const FakeViewPadding(bottom: 16);
        await tester.pumpAndSettle();
        expect(tester.getRect(back).left, 4);
        expect(
          tester.getRect(find.byType(PhoneCard)).width,
          closeTo(rows.width + 2 * inset, 0.1),
        );
        await tester.tap(back);
        await tester.pumpAndSettle();
        expect(language, findsOneWidget);
      },
    );
  }
}
