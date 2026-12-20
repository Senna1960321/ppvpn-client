import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/pages/sign_in.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';

class _Browser implements RustLibApi {
  bool opens = false;
  int calls = 0;

  @override
  String crateApiSiteUrl({required String path}) => 'https://example.com/';
  @override
  bool crateApiOpenUrl({required String url}) {
    calls++;
    return opens;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

UiSnapshot waiting(bool opened, String code) => UiSnapshot(
  auth: UiAuth.awaitingBrowser,
  deviceCode: UiDeviceCode(
    userCode: code,
    verificationUrl:
        'https://example.com/dashboard/device/authorize?user_code=$code',
    expiresInSecs: 300,
    browserOpened: opened,
  ),
  profile: UiProfile.ready,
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
);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final browser = _Browser();
  RustLib.initMock(api: browser);
  for (final lang in [UiLanguage.chinese, UiLanguage.english]) {
    for (final opened in [true, false]) {
      testWidgets(
        'desktop shows initial and retry browser results ($lang opened=$opened)',
        (tester) async {
          final original = Settings.language.value;
          addTearDown(() => Settings.language.value = original);
          Settings.language.value = lang;
          browser.calls = 0;
          browser.opens = false;
          final app = AppState.fixed(waiting(opened, 'ABCD-EFGH'));
          await tester.pumpWidget(PrototypeApp(notice: SignInPage(app: app)));

          void checkStatus(bool success) {
            expect(
              find.text(S.current('waitSub')),
              success ? findsOneWidget : findsNothing,
            );
            expect(
              find.text(S.current('waitBrowserFailed')),
              success ? findsNothing : findsOneWidget,
            );
          }

          checkStatus(opened);
          final retry = find.text(S.current('reopen'));
          await tester.ensureVisible(retry);
          await tester.tap(retry);
          await tester.pump(const Duration(milliseconds: 150));
          expect(browser.calls, 1);
          checkStatus(false);

          browser.opens = true;
          await tester.ensureVisible(retry);
          await tester.tap(retry);
          await tester.pump(const Duration(milliseconds: 150));
          expect(browser.calls, 2);
          checkStatus(true);

          app.snapshot.value = waiting(false, 'IJKL-MNOP');
          await tester.pump();
          checkStatus(false);
          expect(browser.calls, 2);
          await tester.pumpWidget(const SizedBox());
        },
      );
    }
  }
}
