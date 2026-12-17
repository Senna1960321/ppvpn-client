import 'package:flutter/material.dart' show SelectableText;
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/phone/phone.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';
import 'package:ppvpn_flutter/widgets.dart' show Pressable;

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    final inter = FontLoader('packages/forui/Inter')
      ..addFont(rootBundle.load('packages/forui/assets/fonts/inter/Inter.ttf'));
    await inter.load();
  });
  for (final scale in [1.0, 3.2]) {
    testWidgets(
      'phone detail actions fit without shrinking the message at $scale',
      (tester) async {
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
        final view = app.messages.view;
        view.value = view.value.copyWith(
          loaded: true,
          total: 1,
          items: const [
            UiMessage(
              id: 42,
              title: 'Status',
              content: 'Hello',
              category: UiMessageCategory.other,
              severity: UiMessageSeverity.normal,
              read: true,
              createdAt: '2026-12-10T00:00:00Z',
              deepLink: 'https://example.org/details',
            ),
          ],
        );
        await tester.pumpWidget(PrototypeApp(app: app));
        await tester.pumpAndSettle();
        await tester.tap(find.byType(PhoneBell));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Status'));
        await tester.pumpAndSettle();
        final body = tester.element(find.byType(SelectableText));
        expect(
          MediaQuery.textScalerOf(body).scale(10),
          closeTo(scale * 10, 0.01),
        );
        for (final action in ['viewDetails', 'markUnread']) {
          final label = find.text(S.current(action));
          await tester.ensureVisible(label);
          await tester.pumpAndSettle();
          final target = find
              .ancestor(of: label, matching: find.byType(Pressable))
              .first;
          expect(
            tester.getSize(target).height,
            greaterThanOrEqualTo(Tokens.phoneControl),
          );
          expect(label.hitTestable(), findsOneWidget);
          expect(tester.getRect(label).right, lessThanOrEqualTo(300));
          expect(tester.getRect(label).left, greaterThanOrEqualTo(20));
        }
        await tester.tap(find.text(S.current('markUnread')));
        await tester.pumpAndSettle();
        expect(view.value.items.single.read, isFalse);
      },
    );
  }
}
