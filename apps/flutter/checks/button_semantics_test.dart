import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/icons.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/widgets.dart';

void main() {
  for (final language in [UiLanguage.english, UiLanguage.chinese]) {
    testWidgets('sign-in offers one accessible name in ${language.name}', (
      tester,
    ) async {
      final previous = Settings.language.value;
      addTearDown(() => Settings.language.value = previous);
      Settings.language.value = language;
      final app = AppState.fixed(
        const UiSnapshot(
          auth: UiAuth.signedOut,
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
        ),
      );
      await tester.pumpWidget(PrototypeApp(app: app));
      await tester.pumpAndSettle();
      for (final key in ['loginBtn', 'diagnostics']) {
        final label = S.current(key);
        expect(
          tester.getSemantics(find.text(label)),
          isSemantics(
            label: label,
            isButton: true,
            isEnabled: true,
            hasTapAction: true,
          ),
        );
      }
    });
  }

  testWidgets('short captions defer to the full name when disabled', (
    tester,
  ) async {
    await tester.pumpWidget(
      const PrototypeApp(
        notice: Center(
          child: Button(
            kind: ButtonKind.secondary,
            label: 'Uninstall…',
            semanticsLabel: 'Uninstall System Service',
            onPress: null,
          ),
        ),
      ),
    );
    expect(
      tester.getSemantics(find.text('Uninstall…')),
      isSemantics(
        label: 'Uninstall System Service',
        isButton: true,
        isEnabled: false,
        hasTapAction: false,
      ),
    );
  });

  testWidgets('busy status, tooltip, keyboard and accessibility activation', (
    tester,
  ) async {
    var taps = 0;
    Future<void> show({required bool busy}) async {
      await tester.pumpWidget(
        PrototypeApp(
          notice: Center(
            child: Semantics(
              tooltip: 'Update the list',
              child: Button(
                kind: ButtonKind.text,
                label: busy ? 'Refreshing…' : 'Refresh',
                icon: AppIcons.check,
                onPress: busy ? null : () => taps++,
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
    }

    await show(busy: true);
    expect(
      tester.getSemantics(find.text('Refreshing…')),
      isSemantics(
        label: 'Refreshing…',
        tooltip: 'Update the list',
        isEnabled: false,
        hasTapAction: false,
      ),
    );
    await show(busy: false);
    tester.semantics.tap(find.semantics.byLabel('Refresh'));
    expect(taps, 1);
    Focus.of(tester.element(find.text('Refresh'))).requestFocus();
    await tester.pumpAndSettle();
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    expect(taps, 2);
  });

  testWidgets('icon-only actions keep their explicit name and action', (
    tester,
  ) async {
    var taps = 0;
    await tester.pumpWidget(
      PrototypeApp(
        notice: Center(
          child: Button(
            kind: ButtonKind.icon,
            icon: AppIcons.settings,
            semanticsLabel: 'Settings',
            onPress: () => taps++,
          ),
        ),
      ),
    );
    tester.semantics.tap(find.semantics.byLabel('Settings'));
    await tester.pumpAndSettle();
    expect(taps, 1);
  });
}
