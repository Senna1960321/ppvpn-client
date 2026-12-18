import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';

void main() {
  for (final reorder in [true, false]) {
    testWidgets('a region press stays with its label (reorder: $reorder)', (
      tester,
    ) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(390, 844);
      addTearDown(tester.view.reset);
      final previous = Settings.language.value;
      Settings.language.value = UiLanguage.english;
      samplePage = 'nodes';
      addTearDown(() {
        Settings.language.value = previous;
        samplePage = null;
      });
      final app = sampleState();

      final first = app.nodeById('hk1')!;
      final second = app.nodeById('jp1')!;
      app.nodes.value = [first, second];
      await tester.pumpWidget(PrototypeApp(app: app));
      await tester.pumpAndSettle();
      final press = await tester.startGesture(
        tester.getCenter(find.text('Hong Kong').first),
      );
      await tester.pump(const Duration(milliseconds: 110));
      app.nodes.value = reorder ? [second, first] : [first, second];
      await tester.pump();
      await press.up();
      await tester.pumpAndSettle();
      final hk = find.byKey(const ValueKey('node-hk1'));
      final jp = find.byKey(const ValueKey('node-jp1'));
      expect(hk, findsOneWidget);
      expect(jp, reorder ? findsOneWidget : findsNothing);
      await tester.tap(find.text('Japan').first);
      await tester.pumpAndSettle();
      expect(hk, findsNothing);
      expect(jp, findsOneWidget);
    });
  }
}
