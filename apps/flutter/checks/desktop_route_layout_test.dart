import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart' as rust;
import 'package:ppvpn_flutter/theme.dart';
import 'package:ppvpn_flutter/pages/overview.dart';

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
  for (final scale in [1.0, 1.25, 1.5]) {
    testWidgets('desktop route fits the minimum window at text scale $scale', (
      tester,
    ) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = Tokens.windowMinSize;
      tester.platformDispatcher.textScaleFactorTestValue = scale;
      addTearDown(tester.view.reset);
      addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
      final before = Settings.language.value;
      final previous = samplePage;
      addTearDown(() {
        samplePage = previous;
        Settings.language.value = before;
      });
      samplePage = 'overview';
      Settings.language.value = rust.UiLanguage.english;
      await tester.pumpWidget(PrototypeApp(app: sampleState()));
      await tester.pump(const Duration(milliseconds: 400));
      final route = find.byType(RouteLine);
      final bounds = tester.getRect(route);
      for (final label in [
        'This device',
        'HKG-A',
        'HKG-B',
        'SZX-R',
        'Internet',
      ]) {
        final text = find.descendant(of: route, matching: find.text(label));
        expect(text, findsOneWidget);
        final rect = tester.getRect(text);
        expect(rect.left, greaterThanOrEqualTo(bounds.left));
        expect(rect.right, lessThanOrEqualTo(bounds.right));
      }
      await tester.pumpWidget(const SizedBox());
    });
  }
}
