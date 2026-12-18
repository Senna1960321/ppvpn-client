import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart' as rust;
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';

class _WaitingApp extends AppState {
  _WaitingApp()
    : super.fixed(
        const rust.UiSnapshot(
          auth: rust.UiAuth.awaitingBrowser,
          deviceCode: rust.UiDeviceCode(
            userCode: 'ABCD-EFGH',
            verificationUrl: 'https://example.com/device',
            expiresInSecs: 300,
            browserOpened: true,
          ),
          profile: rust.UiProfile.ready,
          profilePrevious: false,
          phase: rust.UiPhase.off,
          standardReady: false,
          unread: 0,
          routingMode: rust.UiRoutingMode.rules,
          serviceInstalled: false,
          connectionMode: rust.UiConnectionMode.enhanced,
          canTakeOver: false,
          suggestCompatible: false,
          apiUnreachable: false,
        ),
      );

  int cancellations = 0;
  @override
  void cancelSignIn() => cancellations++;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    await (FontLoader(Tokens.sans)..addFont(
          rootBundle.load('packages/forui/assets/fonts/inter/Inter.ttf'),
        ))
        .load();
  });

  for (final scale in [1.0, Tokens.phoneTextMax]) {
    testWidgets(
      'phone authorization stays readable and cancellable at $scale',
      (tester) async {
        tester.view.devicePixelRatio = 1;
        tester.view.physicalSize = const Size(320, 568);
        addTearDown(tester.view.reset);
        tester.platformDispatcher.textScaleFactorTestValue = scale;
        addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
        final language = Settings.language.value;
        addTearDown(() => Settings.language.value = language);
        Settings.language.value = rust.UiLanguage.english;

        final app = _WaitingApp();
        await tester.pumpWidget(PrototypeApp(app: app));
        final reopen = find.text(S.current('reopenAuth'));
        await tester.scrollUntilVisible(reopen, 150);
        await tester.pump();
        expect(tester.takeException(), isNull);
        final status = find.text('${S.current('st_authorizing')}…');
        final button = find.byKey(const ValueKey('sign-in'));
        expect(
          tester.getRect(status).right,
          lessThanOrEqualTo(320 - Tokens.phonePadding),
        );
        expect(tester.getSize(button).height, greaterThanOrEqualTo(50));
        expect(button.hitTestable(), findsOneWidget);
        // A fixed-height button can silently clip the next line even when
        // Flutter reports no overflow.
        final label = tester.renderObject<RenderParagraph>(reopen);
        expect(
          label.size.height,
          greaterThanOrEqualTo(label.getMaxIntrinsicHeight(label.size.width)),
        );

        final cancel = find.text(S.current('cancel'));
        await tester.ensureVisible(cancel);
        await tester.pump();
        await tester.tap(cancel);
        await tester.pump(const Duration(milliseconds: 100));
        expect(app.cancellations, 1);
        await tester.pumpWidget(const SizedBox());
      },
    );
  }
}
