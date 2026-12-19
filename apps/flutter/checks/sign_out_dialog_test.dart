import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/pages/settings.dart';
import 'package:ppvpn_flutter/phone/me.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart' as rust;
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';

class _Account extends AppState {
  _Account() : super.fixed(sampleState().snapshot.value);
  int signOuts = 0;

  @override
  Future<void> signOut() async {
    signOuts++;
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    await (FontLoader(Tokens.sans)..addFont(
          rootBundle.load('packages/forui/assets/fonts/inter/Inter.ttf'),
        ))
        .load();
  });

  for (final (height, scale) in [(568.0, 1.0), (568.0, 1.6), (320.0, 2.0)]) {
    testWidgets('sign-out actions work at 320 × $height with $scale text', (
      tester,
    ) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = Size(320, height);
      addTearDown(tester.view.reset);
      tester.platformDispatcher.textScaleFactorTestValue = scale;
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      final language = Settings.language.value;
      addTearDown(() => Settings.language.value = language);
      Settings.language.value = rust.UiLanguage.english;
      final app = _Account();
      await tester.pumpWidget(PrototypeApp(notice: PhoneMe(app: app)));
      final entry = find.byKey(const ValueKey('sign-out'));
      await tester.scrollUntilVisible(entry, 150);
      await tester.pumpAndSettle();

      final dialog = find.byType(ConfirmContent);
      Finder action(String key) =>
          find.descendant(of: dialog, matching: find.text(S.current(key)));
      for (final key in ['cancel', 'signOut']) {
        await tester.tap(entry);
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        expect(action('signOutD'), findsOneWidget);
        if (scale == 1) {
          expect(
            tester.getCenter(action('cancel')).dy,
            tester.getCenter(action('signOut')).dy,
          );
        }
        final target = action(key);
        await tester.ensureVisible(target);
        await tester.pumpAndSettle();
        expect(target.hitTestable(), findsOneWidget);
        final label = tester.renderObject<RenderParagraph>(target);
        expect(
          label.size.height,
          greaterThanOrEqualTo(label.getMaxIntrinsicHeight(label.size.width)),
        );
        await tester.tap(target);
        await tester.pumpAndSettle();
        expect(dialog, findsNothing);
        expect(app.signOuts, key == 'cancel' ? 0 : 1);
      }
    });
  }
  for (final action in ['cancel', 'signOut', 'replace']) {
    testWidgets('desktop account menu confirms sign out ($action)', (
      tester,
    ) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(1100, 800);
      addTearDown(tester.view.reset);
      final app = _Account();
      app.nodes.value = sampleState().nodes.value;
      samplePage = 'nodes';
      addTearDown(() => samplePage = null);
      await tester.pumpWidget(PrototypeApp(app: app));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey('account')));
      await tester.pumpAndSettle();
      await tester.tap(find.text(S.current('signOut')));
      await tester.pumpAndSettle();
      expect(app.signOuts, 0);
      final dialog = find.byType(ConfirmContent);
      expect(dialog, findsOneWidget);
      expect(find.text(S.current('signOutD')), findsOneWidget);
      if (action == 'replace') {
        app.messages.reset();
      } else {
        await tester.tap(
          find.descendant(of: dialog, matching: find.text(S.current(action))),
        );
      }
      await tester.pumpAndSettle();
      expect(dialog, findsNothing);
      expect(app.signOuts, action == 'signOut' ? 1 : 0);
    });
  }

  for (final phone in [true, false]) {
    testWidgets(
      'expired confirmation cannot sign out a new account (phone=$phone)',
      (tester) async {
        final app = _Account();
        await tester.pumpWidget(
          PrototypeApp(
            notice: phone ? PhoneMe(app: app) : SettingsPage(app: app),
          ),
        );
        final entry = phone
            ? find.byKey(const ValueKey('sign-out'))
            : find.text(S.current('signOutBtn'));
        if (phone) {
          await tester.scrollUntilVisible(entry, 150);
        } else {
          await tester.ensureVisible(entry);
        }
        await tester.pumpAndSettle();
        await tester.tap(entry);
        await tester.pumpAndSettle();
        final dialog = find.byType(ConfirmContent);
        expect(dialog, findsOneWidget);
        final previous = app.snapshot.value;
        app.snapshot.value = const rust.UiSnapshot(
          auth: rust.UiAuth.signedOut,
          profile: rust.UiProfile.loading,
          profilePrevious: false,
          phase: rust.UiPhase.off,
          standardReady: false,
          unread: 0,
          routingMode: rust.UiRoutingMode.rules,
          serviceInstalled: false,
          connectionMode: rust.UiConnectionMode.compatible,
          canTakeOver: false,
          suggestCompatible: false,
          apiUnreachable: false,
        );
        app.snapshot.value = previous;
        await tester.pumpAndSettle();
        expect(dialog, findsNothing);
        expect(app.signOuts, 0);

        // A fresh confirmation still belongs to the new session.
        await tester.tap(entry);
        await tester.pumpAndSettle();
        await tester.tap(
          find.descendant(
            of: dialog,
            matching: find.text(S.current('signOut')),
          ),
        );
        await tester.pumpAndSettle();
        expect(app.signOuts, 1);
      },
    );
  }
}
