import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';

class _Preferences implements RustLibApi {
  bool fail = true;
  int writes = 0;
  UiSettings saved = const UiSettings(
    appearance: UiAppearance.light,
    language: UiLanguage.english,
    apiOverride: '',
  );
  @override
  UiSettings crateApiLoadSettings() => saved;
  @override
  bool crateApiApiOverrideAllowed() => false;
  @override
  String crateApiAppVersion() => '0.7.10';
  @override
  void crateApiSaveSettings({required UiSettings settings}) {
    writes++;
    if (fail) throw StateError('fixture write failed');
    saved = settings;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  late _Preferences api;
  setUp(() {
    api = _Preferences();
    RustLib.initMock(api: api);
    Settings.load();
  });
  tearDown(() {
    samplePage = null;
    RustLib.dispose();
  });
  test('failed appearance and language writes keep the last saved choices', () {
    Settings.setAppearance(UiAppearance.dark);
    expect(Settings.appearance.value, api.saved.appearance);
    Settings.setLanguage(UiLanguage.chinese);
    expect(Settings.language.value, api.saved.language);
    api.fail = false;
    Settings.setLanguage(UiLanguage.chinese);
    expect(api.saved.language, UiLanguage.chinese);
    expect(api.saved.appearance, UiAppearance.light);
  });
  testWidgets('desktop keeps its language and reports an unsuccessful edit', (
    tester,
  ) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(1200, 900);
    addTearDown(tester.view.reset);
    samplePage = 'settings';
    await tester.pumpWidget(PrototypeApp(app: sampleState()));
    await tester.pumpAndSettle();
    final failure = S.current('preferencesSaveFailed');
    await tester.tap(find.text('中文'));
    await tester.pumpAndSettle();
    expect(Settings.language.value, UiLanguage.english);
    expect(find.text(failure), findsOneWidget);
    api.fail = false;
    await tester.tap(find.text('中文'));
    await tester.pumpAndSettle();
    expect(Settings.language.value, UiLanguage.chinese);
    expect(api.saved.language, UiLanguage.chinese);
    expect(find.text(failure), findsNothing);
    expect(find.text(S.current('preferencesSaveFailed')), findsNothing);
  });

  testWidgets('the phone reports a failed save and lets the user retry', (
    tester,
  ) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(390, 844);
    addTearDown(tester.view.reset);
    samplePage = 'settings';
    await tester.pumpWidget(PrototypeApp(app: sampleState()));
    final s = S.current;
    Future<void> chooseDark() async {
      await tester.tap(find.text(s('appearance')));
      await tester.pumpAndSettle();
      await tester.tap(find.text(s('dark')));
      await tester.pumpAndSettle();
    }

    await chooseDark();
    expect(Settings.appearance.value, UiAppearance.light);
    expect(find.text(s('preferencesSaveFailed')), findsOneWidget);
    expect(find.textContaining('fixture write failed'), findsNothing);
    api.fail = false;
    await chooseDark();
    expect(Settings.appearance.value, UiAppearance.dark);
    expect(api.saved.appearance, UiAppearance.dark);
    expect(find.text(s('preferencesSaveFailed')), findsNothing);
  });

  for (final action in [
    'done',
    'blur',
    'failure',
    'edit',
    'invalid',
    'normalized',
  ]) {
    testWidgets('debug override feedback on $action', (tester) async {
      Settings.apiOverrideAllowed = true;
      addTearDown(() => Settings.apiOverrideAllowed = false);
      api.fail = action == 'failure';
      samplePage = 'settings';
      await tester.pumpWidget(PrototypeApp(app: sampleState()));
      await tester.pumpAndSettle();
      final field = find.byType(EditableText);
      await tester.ensureVisible(field);
      await tester.enterText(field, switch (action) {
        'invalid' => 'invalid',
        'normalized' => 'https://example.test/',
        _ => 'https://example.test',
      });
      if (action == 'blur') {
        FocusManager.instance.primaryFocus?.unfocus();
      } else {
        await tester.testTextInput.receiveAction(TextInputAction.done);
      }
      await tester.pumpAndSettle();
      if (action == 'invalid') {
        expect(find.text(S.current('apiInvalid')), findsOneWidget);
        expect(api.writes, 0);
        return;
      }
      if (action == 'failure') {
        expect(find.text(S.current('preferencesSaveFailed')), findsOneWidget);
        expect(find.text(S.current('apiInvalid')), findsNothing);
        expect(Settings.apiOverride.value, isEmpty);
        expect(api.writes, 1);
        api.fail = false;
        await tester.showKeyboard(field);
        await tester.testTextInput.receiveAction(TextInputAction.done);
        await tester.pumpAndSettle();
        expect(find.text(S.current('apiSaved')), findsOneWidget);
        expect(Settings.apiOverride.value, 'https://example.test');
        expect(api.writes, 2);
        return;
      } else {
        expect(Settings.apiOverride.value, 'https://example.test');
        expect(find.text(S.current('apiSaved')), findsOneWidget);
        if (action == 'normalized') {
          // Revisit without editing. The field can retain the trailing slash.
          api.fail = true;
          await tester.showKeyboard(field);
          FocusManager.instance.primaryFocus?.unfocus();
          await tester.pumpAndSettle();
          expect(api.writes, 1);
          expect(find.text(S.current('preferencesSaveFailed')), findsNothing);
        }
        if (action == 'edit') {
          await tester.enterText(field, 'https://second.test');
          await tester.pumpAndSettle();
          expect(find.text(S.current('apiSaved')), findsNothing);
        }
      }
      expect(api.writes, 1);
    });
  }
}
