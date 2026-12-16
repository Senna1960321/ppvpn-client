import 'package:flutter/material.dart' show SelectableText;
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/phone/phone.dart';
import 'package:ppvpn_flutter/strings.dart';

UiMessage _message(String text, {String? link}) => UiMessage(
  id: 42,
  title: text,
  content: 'Body $text',
  category: UiMessageCategory.other,
  severity: UiMessageSeverity.normal,
  read: true,
  createdAt: '2026-12-10T00:00:00Z',
  deepLink: link,
);

void main() {
  for (final readOnly in [false, true]) {
    testWidgets(
      'phone details follow inbox content only for inbox messages (push: $readOnly)',
      (tester) async {
        tester.view.devicePixelRatio = 1;
        tester.view.physicalSize = const Size(390, 844);
        addTearDown(tester.view.reset);
        final previous = Settings.language.value;
        Settings.language.value = UiLanguage.english;
        samplePage = 'settings';
        addTearDown(() {
          Settings.language.value = previous;
          samplePage = null;
        });
        final app = sampleState();

        final view = app.messages.view;
        final original = _message('Original', link: 'https://example.org/old');
        view.value = view.value.copyWith(
          items: [original],
          loaded: true,
          loading: true,
          total: 1,
        );
        await tester.pumpWidget(PrototypeApp(app: app));
        await tester.pumpAndSettle();
        await tester.tap(find.byType(PhoneBell));
        await tester.pumpAndSettle();
        if (readOnly) {
          app.messages.requestOpen((messageId: null, push: original));
        } else {
          await tester.tap(find.text('Original'));
        }
        await tester.pumpAndSettle();
        String? content() =>
            tester.widget<SelectableText>(find.byType(SelectableText)).data;
        final details = find.text(S.current('viewDetails'));
        expect(content(), 'Body Original');
        expect(details, findsOneWidget);

        view.value = view.value.copyWith(
          items: [_message('Revised')],
          loading: false,
        );
        await tester.pumpAndSettle();
        expect(content(), readOnly ? 'Body Original' : 'Body Revised');
        expect(find.text(readOnly ? 'Original' : 'Revised'), findsOneWidget);
        expect(details, readOnly ? findsOneWidget : findsNothing);

        // A subsequent refresh can put this message outside the first page.
        view.value = view.value.copyWith(items: const []);
        await tester.pumpAndSettle();
        expect(content(), readOnly ? 'Body Original' : 'Body Revised');
        expect(details, readOnly ? findsOneWidget : findsNothing);
        expect(find.text(S.current('markUnread')), findsNothing);

        final restored = _message('Restored', link: 'https://example.org/new');
        view.value = view.value.copyWith(items: [restored]);
        await tester.pumpAndSettle();
        expect(content(), readOnly ? 'Body Original' : 'Body Restored');
        expect(details, findsOneWidget);
        expect(
          find.text(S.current('markUnread')),
          readOnly ? findsNothing : findsOneWidget,
        );

        view.value = view.value.copyWith(items: const []);
        await tester.pumpAndSettle();
        expect(content(), readOnly ? 'Body Original' : 'Body Restored');
        expect(details, readOnly ? findsOneWidget : findsNothing);
      },
    );
  }
}
