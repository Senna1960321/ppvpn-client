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
  entryLabel: id == 'one' ? 'Plus' : null,
  udp: true,
  lines: const [],
);

void main() {
  testWidgets('search matches the displayed name as well as the raw title', (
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
      _node('one', 'Kyoto Native IP 03'),
      _node('two', 'Kyoto 04', region: 'West'),
    ];
    await tester.pumpWidget(PrototypeApp(app: app));
    await tester.pumpAndSettle();
    expect(find.text('Kyoto 03'), findsOneWidget);
    final result = find.byKey(const ValueKey('node-one'));
    final other = find.byKey(const ValueKey('node-two'));
    for (final query in [
      'Kyoto 03',
      '  kYOTO 03 ',
      'Native IP',
      'Plus',
      'Japan',
      'Kyoto Native IP 03',
    ]) {
      await tester.enterText(find.byType(EditableText), query);
      await tester.pumpAndSettle();
      expect(result, findsOneWidget, reason: query);
      expect(other, findsNothing, reason: query);
    }
  });
}
