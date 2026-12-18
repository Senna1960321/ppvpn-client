import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/pages/overview.dart' show RouteLine;
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';

import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/strings.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    for (final (family, path) in [
      ('packages/forui/Inter', 'packages/forui/assets/fonts/inter/Inter.ttf'),
      ('JetBrains Mono', 'assets/fonts/JetBrainsMono-Regular.ttf'),
    ]) {
      await (FontLoader(family)..addFont(rootBundle.load(path))).load();
    }
  });
  for (final label in ['HKG-A', 'Hong Kong Premium Express via Singapore']) {
    testWidgets('the phone overview keeps the selected route visible: $label', (
      tester,
    ) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(320, 635);
      addTearDown(tester.view.reset);
      final previous = Settings.language.value;
      Settings.language.value = UiLanguage.english;
      samplePage = 'overview';
      addTearDown(() {
        Settings.language.value = previous;
        samplePage = null;
      });
      final app = sampleState();

      final node = app.nodeById('hk1')!;
      app.nodes.value = [
        UiNode(
          id: node.id,
          name: node.name,
          exitRegion: node.exitRegion,
          exitCountryCode: node.exitCountryCode,
          entryKey: node.entryKey,
          udp: node.udp,
          lines: [UiLine(key: 'HKG-A', label: label)],
        ),
      ];
      await tester.pumpWidget(PrototypeApp(app: app));
      await tester.pump(const Duration(milliseconds: 360));
      final route = find.byType(RouteLine);
      final bounds = tester.getRect(route);
      for (final text in [
        S.current('thisDevice'),
        label,
        S.current('internet'),
      ]) {
        final hop = find.descendant(of: route, matching: find.text(text));
        expect(hop, findsOneWidget);
        final rect = tester.getRect(hop);
        expect(rect.left, greaterThanOrEqualTo(bounds.left));
        expect(rect.right, lessThanOrEqualTo(bounds.right));
        expect(rect.bottom, lessThanOrEqualTo(bounds.bottom));
      }
      if (label == 'HKG-A') expect(bounds.height, 24);
    });
  }
}
