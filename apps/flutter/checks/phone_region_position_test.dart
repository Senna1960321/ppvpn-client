import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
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
  Future<AppState> open(WidgetTester tester) async {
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
    return app;
  }

  final list = find.byType(CustomScrollView);
  double offset(WidgetTester tester) {
    final scrollable = find.descendant(
      of: list,
      matching: find.byType(Scrollable),
    );
    return tester.state<ScrollableState>(scrollable).position.pixels;
  }

  testWidgets('switching regions starts the new set at its first match', (
    tester,
  ) async {
    final app = await open(tester);
    await tester.tap(find.text('Japan').first);
    await tester.pumpAndSettle();
    await tester.drag(list, const Offset(0, -820));
    await tester.pumpAndSettle();
    expect(find.text('Kyoto 0').hitTestable(), findsNothing);
    final before = offset(tester);
    expect(before, greaterThan(600));
    app.nodes.value = List.of(app.nodes.value);
    await tester.pumpAndSettle();
    expect(offset(tester), before);
    await tester.tap(find.text('France').first);
    await tester.pumpAndSettle();
    expect(offset(tester), 0);
    expect(find.text('Paris 0').hitTestable(), findsOneWidget);
  });

  for (final (start, query, first) in [
    ('', 'Paris', 'Paris 0'),
    ('Paris', 'Kyoto', 'Kyoto 0'),
    ('Paris', '', 'Kyoto 0'),
  ]) {
    testWidgets(
      "changing search '$start' to '$query' starts at the first match",
      (tester) async {
        final app = await open(tester);
        final search = find.byType(EditableText);
        await tester.enterText(search, start);
        await tester.pumpAndSettle();
        await tester.drag(list, const Offset(0, -820));
        await tester.pumpAndSettle();
        final before = offset(tester);
        expect(before, greaterThan(600));
        await tester.enterText(search, '  ${start.toUpperCase()} ');
        await tester.pumpAndSettle();
        expect(offset(tester), before);
        app.nodes.value = List.of(app.nodes.value);
        await tester.pumpAndSettle();
        expect(offset(tester), before);

        await tester.enterText(search, query);
        await tester.pumpAndSettle();
        expect(offset(tester), 0);
        expect(find.text(first).hitTestable(), findsOneWidget);
        expect(tester.testTextInput.isVisible, isTrue);
      },
    );
  }
}
