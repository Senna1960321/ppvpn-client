import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';

UiSnapshot _ready(String name) => UiSnapshot(
  auth: UiAuth.signedIn,
  accountName: name,
  profile: UiProfile.ready,
  profilePrevious: false,
  phase: UiPhase.off,
  standardReady: true,
  unread: 0,
  routingMode: UiRoutingMode.rules,
  serviceInstalled: false,
  connectionMode: UiConnectionMode.compatible,
  canTakeOver: false,
  suggestCompatible: false,
  apiUnreachable: false,
);

void main() {
  testWidgets('phone node filters stay with the signed-in account', (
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

    final nodes = [app.nodeById('hk1')!, app.nodeById('jp1')!];
    app.nodes.value = nodes;
    await tester.pumpWidget(PrototypeApp(app: app));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Japan').first);
    await tester.pumpAndSettle();
    final search = find.byType(EditableText);
    await tester.enterText(search, 'Tokyo');
    await tester.pumpAndSettle();

    final hk = find.byKey(const ValueKey('node-hk1'));
    final jp = find.byKey(const ValueKey('node-jp1'));
    app.snapshot.value = _ready(app.snapshot.value.accountName!);
    app.nodes.value = List.of(nodes);
    await tester.pumpAndSettle();
    expect(tester.widget<EditableText>(search).controller.text, 'Tokyo');
    expect(hk, findsNothing);
    expect(jp, findsOneWidget);

    app.snapshot.value = _ready('Second');
    app.nodes.value = List.of(nodes);
    await tester.pumpAndSettle();
    expect(tester.widget<EditableText>(search).controller.text, isEmpty);
    expect(hk, findsOneWidget);
    expect(jp, findsOneWidget);
    await tester.enterText(search, 'Tokyo');
    await tester.pumpAndSettle();
    expect(hk, findsNothing);
    expect(jp, findsOneWidget);
  });
}
