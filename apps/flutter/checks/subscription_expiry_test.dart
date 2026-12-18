import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/pages/overview.dart';
import 'package:ppvpn_flutter/pages/settings.dart';
import 'package:ppvpn_flutter/phone/me.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart' as rust;
import 'package:ppvpn_flutter/strings.dart';

AppState account(
  String? date, {
  rust.UiProfile profile = rust.UiProfile.subscriptionExpired,
}) => AppState.fixed(
  rust.UiSnapshot(
    auth: rust.UiAuth.signedIn,
    profile: profile,
    profilePrevious: false,
    expiresAt: date,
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

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  tearDown(() => Settings.language.value = rust.UiLanguage.system);

  for (final language in [rust.UiLanguage.english, rust.UiLanguage.chinese]) {
    testWidgets(
      'expired subscription uses the local date in overview and settings ($language)',
      (tester) async {
        tester.view.devicePixelRatio = 1;
        tester.view.physicalSize = const Size(1080, 800);
        addTearDown(tester.view.reset);
        Settings.language.value = language;
        final app = account(
          DateTime(2026, 9, 1, 0, 5).toUtc().toIso8601String(),
        );
        await tester.pumpWidget(PrototypeApp(notice: OverviewPage(app: app)));
        expect(
          find.text(S.current('expiredD', {'d': '2026-09-01'})),
          findsOneWidget,
        );
        await tester.pumpWidget(PrototypeApp(notice: SettingsPage(app: app)));
        expect(find.text('2026-09-01'), findsOneWidget);
      },
    );
    test(
      'expired subscription does not invent a date when it is absent ($language)',
      () {
        Settings.language.value = language;
        for (final date in [null, 'not-a-date']) {
          final card = LimitedAccess.of(account(date).snapshot.value)!;
          expect(
            card.description,
            language == rust.UiLanguage.english
                ? 'Your subscription has expired. Renew to reconnect.'
                : '你的订阅已到期，续费后即可恢复连接。',
          );
        }
      },
    );
  }

  testWidgets('phone account does not advertise remaining time after expiry', (
    tester,
  ) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(375, 812);
    addTearDown(tester.view.reset);
    Settings.language.value = rust.UiLanguage.english;
    final expired = DateTime.now().subtract(const Duration(minutes: 30));
    final app = account(expired.toUtc().toIso8601String());
    await tester.pumpWidget(PrototypeApp(notice: PhoneMe(app: app)));
    expect(find.text('0 days left'), findsNothing);
    expect(
      find.text('Expired on ${expired.toIso8601String().split('T').first}'),
      findsOneWidget,
    );
  });

  testWidgets('phone account keeps the active subscription countdown', (
    tester,
  ) async {
    Settings.language.value = rust.UiLanguage.english;
    final until = DateTime.now().add(const Duration(hours: 60));
    final app = account(
      until.toUtc().toIso8601String(),
      profile: rust.UiProfile.ready,
    );
    await tester.pumpWidget(PrototypeApp(notice: PhoneMe(app: app)));
    expect(find.text('2 days left'), findsOneWidget);
    expect(
      find.text('Valid until ${until.toIso8601String().split('T').first}'),
      findsOneWidget,
    );
  });

  testWidgets('phone account shows expired status without a known date', (
    tester,
  ) async {
    Settings.language.value = rust.UiLanguage.chinese;
    await tester.pumpWidget(PrototypeApp(notice: PhoneMe(app: account(null))));
    expect(find.text('订阅已过期'), findsOneWidget);
    expect(find.textContaining('有效期至'), findsNothing);
  });

  testWidgets('phone stops counting down if the profile has just elapsed', (
    tester,
  ) async {
    Settings.language.value = rust.UiLanguage.english;
    final until = DateTime.now().subtract(const Duration(minutes: 30));
    final app = account(
      until.toUtc().toIso8601String(),
      profile: rust.UiProfile.ready,
    );
    await tester.pumpWidget(PrototypeApp(notice: PhoneMe(app: app)));
    expect(find.textContaining('days left'), findsNothing);
  });
}
