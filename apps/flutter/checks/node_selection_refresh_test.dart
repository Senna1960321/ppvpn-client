import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/node_identity.dart';
import 'package:ppvpn_flutter/pages/nodes.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/strings.dart';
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

  testWidgets(
    'a removed desktop row releases its selection and proxy actions',
    (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(1100, 800);
      addTearDown(tester.view.reset);
      final app = sampleState();
      final nodes = app.nodes.value;
      final active = nodes.first;
      final picked = nodes[1];
      String footer(String title) => S.current('nodeProxyT', {'n': title});
      Finder row(String title) =>
          find.byWidgetPredicate((w) => w is Pressable && w.label == title);

      await tester.pumpWidget(PrototypeApp(notice: NodesPage(app: app)));
      await tester.tap(row(nodeTitle(picked)));
      await tester.pump(const Duration(milliseconds: 400));
      await tester.pump();
      expect(find.text(footer(nodeTitle(picked))), findsOneWidget);

      app.nodes.value = nodes.reversed.toList();
      await tester.pump();
      expect(find.text(footer(nodeTitle(picked))), findsOneWidget);

      app.nodes.value = [active];
      await tester.pump();
      expect(find.text(footer(nodeTitle(active))), findsOneWidget);
      expect(find.text(S.current('copyHttpShort')), findsOneWidget);
      expect(tester.widget<Pressable>(row(nodeTitle(active))).selected, isTrue);

      app.nodes.value = nodes;
      await tester.pump();
      expect(find.text(footer(nodeTitle(active))), findsOneWidget);
    },
  );
}
