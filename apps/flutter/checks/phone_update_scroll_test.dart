import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/pages/settings.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';
import 'package:ppvpn_flutter/updates.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    final icons = FontLoader('PPVPN Material')
      ..addFont(rootBundle.load('assets/fonts/MaterialSymbols.ttf'));
    final sans = FontLoader(Tokens.sans)
      ..addFont(rootBundle.load('packages/forui/assets/fonts/inter/Inter.ttf'));
    final mono = FontLoader(Tokens.mono)
      ..addFont(rootBundle.load('assets/fonts/JetBrainsMono-Regular.ttf'));
    await Future.wait([icons.load(), sans.load(), mono.load()]);
  });
  for (final signedIn in [true, false]) {
    testWidgets(
      'APK update is reachable on a short screen (signed in: $signedIn)',
      (tester) async {
        tester.view.devicePixelRatio = 1;
        tester.view.physicalSize = const Size(390, 844);
        addTearDown(tester.view.reset);
        tester.platformDispatcher.textScaleFactorTestValue = 1.6;
        addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
        samplePage = signedIn ? 'settings' : null;
        Settings.language.value = UiLanguage.english;
        Settings.version = '0.7.10 (100)';
        Updates.installs = true;
        addTearDown(() {
          samplePage = null;
          Settings.language.value = UiLanguage.system;
          Settings.version = '';
          Updates.installs = false;
          Updates.notice.value = null;
        });
        final app = signedIn
            ? sampleState()
            : AppState.fixed(
                const UiSnapshot(
                  auth: UiAuth.signedOut,
                  profile: UiProfile.loading,
                  profilePrevious: false,
                  phase: UiPhase.off,
                  standardReady: false,
                  unread: 0,
                  routingMode: UiRoutingMode.rules,
                  serviceInstalled: false,
                  connectionMode: UiConnectionMode.compatible,
                  canTakeOver: false,
                  suggestCompatible: false,
                  apiUnreachable: false,
                ),
              );
        await tester.pumpWidget(PrototypeApp(app: app));
        final s = S.current;
        final entry = find.text(s('checkUpdates'));
        await tester.scrollUntilVisible(
          entry,
          160,
          scrollable: find.byType(Scrollable).first,
        );
        await tester.pumpAndSettle();
        await tester.tap(entry);
        await tester.pumpAndSettle();
        expect(find.byType(VersionSettings), findsOneWidget);
        Updates.notice.value = const UpdateNotice(
          version: '0.7.11 (101)',
          command: null,
        );

        tester.view.physicalSize = const Size(320, 568);
        tester.view.padding = const FakeViewPadding(top: 24, bottom: 20);
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        final version = find.text(s('updAvailT', {'v': '0.7.11 (101)'}));
        await tester.ensureVisible(version);
        await tester.pumpAndSettle();
        expect(tester.getBottomLeft(version).dy, lessThanOrEqualTo(548));
        final install = find.text(s('apkInstall'));
        await tester.ensureVisible(install);
        await tester.pumpAndSettle();
        expect(install.hitTestable(), findsOneWidget);

        // The same page must scroll if the window gets shorter.
        tester.view.physicalSize = const Size(360, 260);
        await tester.pumpAndSettle();
        expect(tester.takeException(), isNull);
        await tester.ensureVisible(install);
        await tester.pumpAndSettle();
        expect(install.hitTestable(), findsOneWidget);
        expect(tester.getBottomLeft(install).dy, lessThanOrEqualTo(240));
      },
    );
  }
}
