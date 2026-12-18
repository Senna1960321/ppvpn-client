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
  testWidgets('last search result can scroll above the phone keyboard', (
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
      for (var i = 0; i < 20; i++) _node('jp$i', 'Kyoto $i'),
      _node('other', 'Paris', region: 'France'),
    ];
    await tester.pumpWidget(PrototypeApp(app: app));
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(EditableText), 'Kyoto');
    tester.view.viewInsets = const FakeViewPadding(bottom: 312);
    await tester.pumpAndSettle();
    final list = find.byType(CustomScrollView);
    await tester.fling(list, const Offset(0, -1050), 2300);
    await tester.pumpAndSettle();
    expect(tester.testTextInput.isVisible, isTrue);
    final last = find.byKey(const ValueKey('node-jp19'));
    final keyboardTop =
        tester.view.physicalSize.height - tester.view.viewInsets.bottom;
    expect(tester.getBottomLeft(last).dy, lessThanOrEqualTo(keyboardTop));
    tester.testTextInput.hide();
    tester.view.resetViewInsets();
    await tester.pumpAndSettle();
    expect(tester.getBottomLeft(last).dy, greaterThan(keyboardTop));
  });
}
