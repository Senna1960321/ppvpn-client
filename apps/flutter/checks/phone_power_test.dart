import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';

UiSnapshot _state(UiPhase phase, {String team = 'home', int unread = 0}) =>
    UiSnapshot(
      auth: UiAuth.signedIn,
      accountName: 'Member',
      teamId: team,
      profile: UiProfile.ready,
      profilePrevious: false,
      phase: phase,
      standardReady: true,
      unread: unread,
      routingMode: UiRoutingMode.rules,
      serviceInstalled: false,
      connectionMode: UiConnectionMode.compatible,
      canTakeOver: false,
      suggestCompatible: false,
      apiUnreachable: false,
    );

class _App extends AppState {
  _App() : super.fixed(_state(UiPhase.connected));

  @override
  final ValueNotifier<int> teamSession = ValueNotifier(0);

  final actions = <String>[];

  @override
  Future<void> connect() async => actions.add('connect');

  @override
  Future<void> disconnect() async => actions.add('disconnect');
}

void main() {
  testWidgets(
    'a session-only reset retires the gesture and allows a new press',
    (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(430, 844);
      addTearDown(tester.view.reset);
      final app = _App()..nodes.value = sampleState().nodes.value;
      await tester.pumpWidget(PrototypeApp(app: app));
      final power = find.byKey(const ValueKey('connect'));
      final press = await tester.startGesture(tester.getCenter(power));
      await tester.pump(const Duration(milliseconds: 110));
      // Coalesced sign-out and sign-in can keep an identical snapshot.
      app.teamSession.value++;
      await tester.pump();
      await press.up();
      await tester.pump();
      expect(app.actions, isEmpty);
      await tester.tap(power);
      await tester.pump(const Duration(milliseconds: 110));
      expect(app.actions, ['disconnect']);
      await tester.pumpWidget(const SizedBox());
    },
  );

  for (final (event, next, expected) in [
    ('disconnect', _state(UiPhase.off), 'connect'),
    ('team change', _state(UiPhase.connected, team: 'work'), 'disconnect'),
    ('unread count', _state(UiPhase.connected, unread: 1), 'disconnect'),
  ]) {
    for (final rebuilt in [false, true]) {
      testWidgets('held Disconnect across $event (rebuilt: $rebuilt)', (
        tester,
      ) async {
        tester.view.devicePixelRatio = 1;
        tester.view.physicalSize = const Size(430, 844);
        addTearDown(tester.view.reset);
        final app = _App()..nodes.value = sampleState().nodes.value;
        await tester.pumpWidget(PrototypeApp(app: app));
        final power = find.byKey(const ValueKey('connect'));
        final tap = await tester.startGesture(tester.getCenter(power));
        await tester.pump(const Duration(milliseconds: 110));
        app.snapshot.value = next;
        if (rebuilt) await tester.pump();
        await tap.up();
        await tester.pump();
        expect(app.actions, [if (event == 'unread count') 'disconnect']);
        app.actions.clear();

        await tester.tap(power);
        await tester.pump(const Duration(milliseconds: 110));
        expect(app.actions, [expected]);
        await tester.pumpWidget(const SizedBox());
      });
    }
  }
}
