import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart' as rust;
import 'package:ppvpn_flutter/theme.dart';
import 'package:ppvpn_flutter/widgets.dart';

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
  for (final scale in [1.0, 1.25, 1.5, 2.0]) {
    testWidgets(
      'desktop settings labels stay inside their rows at text scale $scale',
      (tester) async {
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
        samplePage = 'settings';
        Settings.language.value = rust.UiLanguage.english;
        await tester.pumpWidget(PrototypeApp(app: sampleState()));
        await tester.pump(const Duration(milliseconds: 400));
        final rows = find.byType(SettingRow);
        expect(rows, findsWidgets);
        for (final row in rows.evaluate()) {
          final widget = row.widget as SettingRow;
          final title = find.descendant(
            of: find.byWidget(widget),
            matching: find.text(widget.title),
          );
          final bounds = tester.getRect(find.byWidget(widget));
          final label = tester.getRect(title);
          expect(
            label.top,
            greaterThanOrEqualTo(bounds.top),
            reason: widget.title,
          );
          expect(
            label.bottom,
            lessThanOrEqualTo(bounds.bottom),
            reason: widget.title,
          );
          expect(
            label.overlaps(tester.getRect(find.byWidget(widget.trailing))),
            isFalse,
            reason: widget.title,
          );
        }
        await tester.pumpWidget(const SizedBox());
      },
    );
  }
}
