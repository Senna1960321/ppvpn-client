import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/widgets.dart' show Pressable;

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    final inter = FontLoader('packages/forui/Inter')
      ..addFont(rootBundle.load('packages/forui/assets/fonts/inter/Inter.ttf'));
    await inter.load();
  });
  for (final scale in [1.0, 1.6]) {
    testWidgets('phone setting names and values stay readable at $scale', (
      tester,
    ) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(320, 568);
      addTearDown(tester.view.reset);
      final previous = Settings.language.value;
      Settings.language.value = UiLanguage.english;
      samplePage = 'settings';
      addTearDown(() {
        Settings.language.value = previous;
        samplePage = null;
      });
      final app = sampleState();

      tester.platformDispatcher.textScaleFactorTestValue = scale;
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      final before = Settings.appearance.value;
      Settings.appearance.value = UiAppearance.system;
      addTearDown(() => Settings.appearance.value = before);
      await tester.pumpWidget(PrototypeApp(app: app));
      await tester.pumpAndSettle();
      final clipped = <String>[];
      for (final (title, value) in [
        (S.current('appearance'), S.current('sys')),
        (S.current('language'), 'English'),
        (S.current('routing'), S.current('rules')),
      ]) {
        final label = find.text(title);
        final row = find
            .ancestor(of: label, matching: find.byType(Pressable))
            .first;
        await tester.ensureVisible(row);
        await tester.pumpAndSettle();
        final setting = find.descendant(of: row, matching: find.text(value));
        if (scale == 1.0) {
          expect(tester.getCenter(label).dy, tester.getCenter(setting).dy);
        }
        final paragraph = tester.renderObject<RenderParagraph>(label);
        if (paragraph.didExceedMaxLines) clipped.add(title);
        expect(
          tester.getRect(label).overlaps(tester.getRect(setting)),
          isFalse,
        );
        expect(tester.getRect(row).contains(tester.getCenter(setting)), isTrue);
      }
      final deletion = find.text(S.current('deleteAccountWeb'));
      await tester.scrollUntilVisible(deletion, 145);
      await tester.pumpAndSettle();
      if (tester.renderObject<RenderParagraph>(deletion).didExceedMaxLines) {
        clipped.add(S.current('deleteAccountWeb'));
      }
      expect(clipped, isEmpty);
      final language = find.text(S.current('language'));
      await tester.scrollUntilVisible(language, -145);
      await tester.pumpAndSettle();
      await tester.tap(language);
      await tester.pumpAndSettle();
      expect(find.text('中文'), findsOneWidget);
    });
  }
}
