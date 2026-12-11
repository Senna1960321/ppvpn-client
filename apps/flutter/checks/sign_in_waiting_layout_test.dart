import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/shell.dart';
import 'package:ppvpn_flutter/src/rust/api.dart' as rust;
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    await (FontLoader('packages/forui/Inter')..addFont(
          rootBundle.load('packages/forui/assets/fonts/inter/Inter.ttf'),
        ))
        .load();
    await (FontLoader('JetBrains Mono')
          ..addFont(rootBundle.load('assets/fonts/JetBrainsMono-Regular.ttf')))
        .load();
  });

  testWidgets(
    'desktop device sign-in fits its minimum window with enlarged English text',
    (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = Tokens.windowMinSize;
      addTearDown(tester.view.reset);
      Settings.language.value = rust.UiLanguage.english;
      final app = AppState.fixed(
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
          connectionMode: rust.UiConnectionMode.compatible,
          canTakeOver: false,
          suggestCompatible: false,
          apiUnreachable: false,
        ),
      );
      await tester.pumpWidget(
        PrototypeApp(
          notice: Builder(
            builder: (context) => MediaQuery(
              data: MediaQuery.of(context)
                  .copyWith(textScaler: TextScaler.linear(1.6)),
              child: Shell(app: app),
            ),
          ),
        ),
      );
      expect(tester.takeException(), isNull);
      for (final key in ['step1', 'step2', 'step3', 'cancel', 'reopen']) {
        final label = find.text(S.current(key));
        await tester.ensureVisible(label);
        await tester.pump();
        final rect = tester.getRect(label);
        expect(rect.left, greaterThanOrEqualTo(Tokens.signInBrandWidth));
        expect(rect.right, lessThanOrEqualTo(Tokens.windowMinSize.width));
      }
      double buttonTop(String key) =>
          tester.getTopLeft(find.text(S.current(key))).dy;
      expect(buttonTop('cancel'), lessThan(buttonTop('reopen')));
      tester.view.physicalSize = const Size(1100, 760);
      await tester.pump();
      expect(tester.takeException(), isNull);
      expect(buttonTop('cancel'), buttonTop('reopen'));
      await tester.pumpWidget(const SizedBox());
    },
  );
}
