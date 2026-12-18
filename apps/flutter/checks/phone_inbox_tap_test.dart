import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/phone/messages.dart';
import 'package:ppvpn_flutter/phone/phone.dart';

void main() {
  testWidgets(
    'a refreshed inbox cannot transfer a tap to a different message',
    (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(375, 812);
      addTearDown(tester.view.reset);
      final previous = Settings.language.value;
      Settings.language.value = UiLanguage.english;
      samplePage = 'settings';
      addTearDown(() {
        Settings.language.value = previous;
        samplePage = null;
      });
      final app = sampleState();
      await tester.pumpWidget(PrototypeApp(app: app));
      await tester.pumpAndSettle();
      await tester.tap(find.byType(PhoneBell));
      await tester.pumpAndSettle();
      final view = app.messages.view;
      final first = view.value.items[0];
      final second = view.value.items[1];
      expect(second.read, isFalse);
      view.value = view.value.copyWith(loading: true);
      await tester.pump();
      final tap = await tester.startGesture(
        tester.getCenter(find.text(first.title)),
      );
      await tester.pump(const Duration(milliseconds: 110));
      view.value = view.value.copyWith(
        loading: false,
        items: [second, first, ...view.value.items.skip(2)],
      );
      await tester.pump();
      await tap.up();
      await tester.pumpAndSettle();
      expect(view.value.items.first.read, isFalse);
      expect(find.byType(PhoneMessagesPage), findsOneWidget);
      expect(find.text(first.title), findsOneWidget);
      await tester.tap(find.text(second.title));
      await tester.pumpAndSettle();
      expect(view.value.items.first.read, isTrue);
      expect(find.byType(PhoneMessagesPage), findsNothing);
      expect(find.text(second.title), findsOneWidget);
    },
  );
}
