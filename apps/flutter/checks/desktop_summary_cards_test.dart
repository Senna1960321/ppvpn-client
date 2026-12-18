import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/pages/overview.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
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
  for (final scale in [1.0, 1.75, 2.0]) {
    testWidgets(
      'desktop summary cards at minimum width and text scale $scale',
      (tester) async {
        tester.view.devicePixelRatio = 1;
        tester.view.physicalSize = Tokens.windowMinSize;
        tester.platformDispatcher.textScaleFactorTestValue = scale;
        addTearDown(tester.view.reset);
        addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
        final before = Settings.language.value;
        addTearDown(() => Settings.language.value = before);
        Settings.language.value = rust.UiLanguage.english;
        final app = sampleState();
        await tester.pumpWidget(
          PrototypeApp(
            notice: Padding(
              padding: const EdgeInsets.only(left: Tokens.sidebarWidth),
              child: SingleChildScrollView(
                padding: Tokens.pagePadding,
                child: DesktopSummaryCards(
                  app: app,
                  nodeId: app.snapshot.value.selectedNodeId,
                ),
              ),
            ),
          ),
        );
        await tester.pump(const Duration(milliseconds: 400));
        final card = tester.getRect(find.byType(TrafficCard));
        final download = tester.getRect(find.text(S.current('download')));
        final next = tester.getRect(find.text(S.current('localProxy')));
        expect(download.right, lessThanOrEqualTo(card.right));
        if (scale == 1.0) {
          expect(next.left, greaterThan(card.right));
        } else {
          expect(next.top, greaterThan(card.bottom));
        }
        await tester.pumpWidget(const SizedBox());
      },
    );
  }
}
