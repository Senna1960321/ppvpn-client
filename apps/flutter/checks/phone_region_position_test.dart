import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';

UiNode _node(String id, String name, {String region = 'Japan'}) => UiNode(
  id: id,
  name: name,
  exitRegion: region,
  exitCountryCode: 'JP',
  entryKey: 'standard',
  udp: true,
  lines: const [],
);

void main() {
  testWidgets('switching regions starts the new set at its first match', (
    tester,
  ) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(375, 812);
    addTearDown(tester.view.reset);
    final previous = Settings.language.value;
    Settings.language.value = UiLanguage.english;
    samplePage = 'nodes';
    addTearDown(() {
      Settings.language.value = previous;
      samplePage = null;
    });
    final app = sampleState();
    app.nodes.value = [
      for (var i = 0; i < 30; i++) _node('jp$i', 'Kyoto $i'),
      for (var i = 0; i < 30; i++) _node('fr$i', 'Paris $i', region: 'France'),
    ];
    await tester.pumpWidget(PrototypeApp(app: app));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Japan').first);
    await tester.pumpAndSettle();
    await tester.drag(find.byType(CustomScrollView), const Offset(0, -820));
    await tester.pumpAndSettle();
    expect(find.text('Kyoto 0').hitTestable(), findsNothing);
    final list = find.byType(CustomScrollView);
    final scrollable = find.descendant(
      of: list,
      matching: find.byType(Scrollable),
    );
    double offset() =>
        tester.state<ScrollableState>(scrollable).position.pixels;
    final before = offset();
    expect(before, greaterThan(600));
    app.nodes.value = List.of(app.nodes.value);
    await tester.pumpAndSettle();
    expect(offset(), before);
    await tester.tap(find.text('France').first);
    await tester.pumpAndSettle();
    expect(offset(), 0);
    expect(find.text('Paris 0').hitTestable(), findsOneWidget);
  });
}
