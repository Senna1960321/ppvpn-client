import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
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

  for (final removed in [true, false]) {
    testWidgets('held footer copy across refresh (removed: $removed)', (
      tester,
    ) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(1100, 800);
      addTearDown(tester.view.reset);
      final app = sampleState();
      final nodes = app.nodes.value;
      final writes = <String>[];
      final messenger = tester.binding.defaultBinaryMessenger;
      messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
        if (call.method == 'Clipboard.setData') {
          writes.add(call.arguments['text'] as String);
        }
        return null;
      });
      addTearDown(
        () => messenger.setMockMethodCallHandler(SystemChannels.platform, null),
      );
      await tester.pumpWidget(PrototypeApp(notice: NodesPage(app: app)));
      await tester.tap(
        find.byWidgetPredicate(
          (w) => w is Pressable && w.label == nodeTitle(nodes[1]),
        ),
      );
      await tester.pump(const Duration(milliseconds: 400));
      await tester.pumpAndSettle();
      final copy = find.text(S.current('copyHttpShort'));
      String target() =>
          tester.widget<CopyButton>(find.byType(CopyButton).first).text;
      final before = target();
      final gesture = await tester.startGesture(tester.getCenter(copy));
      await tester.pump(const Duration(milliseconds: 100));
      app.nodes.value = removed ? [nodes.first] : nodes.reversed.toList();
      await tester.pump();
      final after = target();
      expect(before != after, removed);
      await gesture.up();
      await tester.pumpAndSettle();
      if (removed) {
        expect(writes, isEmpty);
        await tester.tap(copy);
        await tester.pumpAndSettle();
      }
      expect(writes, [after]);
      await tester.pump(const Duration(seconds: 2));
    });
  }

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
