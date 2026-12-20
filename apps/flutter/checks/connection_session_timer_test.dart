import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/pages/overview.dart';
import 'package:ppvpn_flutter/phone/overview.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';

UiSnapshot _state({UiPhase phase = UiPhase.connected, String name = 'First'}) =>
    UiSnapshot(
      auth: UiAuth.signedIn,
      accountName: name,
      profile: UiProfile.ready,
      profilePrevious: false,
      phase: phase,
      standardReady: false,
      unread: 0,
      routingMode: UiRoutingMode.rules,
      serviceInstalled: false,
      connectionMode: UiConnectionMode.compatible,
      canTakeOver: false,
      suggestCompatible: false,
      apiUnreachable: false,
    );

class _Events implements RustLibApi {
  late Completer<UiEvents> _pending;

  @override
  Future<UiEvents> crateApiNextEvents() => (_pending = Completer()).future;
  @override
  void crateApiShutdown() => _pending.complete(const UiEvents(probes: []));

  void publish(UiSnapshot snapshot, {bool reset = false}) => _pending.complete(
    UiEvents(snapshot: snapshot, probes: const [], resetTraffic: reset),
  );

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Events();
  RustLib.initMock(api: api);
  AppState connected() {
    final app = AppState(_state());
    addTearDown(app.stop);
    return app;
  }

  test('the first connected snapshot starts the timer', () {
    expect(connected().connectedSince, isNotNull);
  });

  test(
    'a reconnect preserves the time but a replacement account starts fresh',
    () async {
      final app = connected();
      final start = DateTime.now().subtract(const Duration(hours: 4));
      app.connectedSince = start;
      api.publish(_state(phase: UiPhase.reconnecting));
      await Future<void>.delayed(Duration.zero);
      api.publish(_state());
      await Future<void>.delayed(Duration.zero);
      expect(app.connectedSince, start);
      api.publish(_state(name: 'Second'));
      await Future<void>.delayed(Duration.zero);
      expect(app.connectedSince, isNot(start));
      expect(app.connectedSince, isNotNull);
    },
  );

  for (final phone in [false, true]) {
    testWidgets(
      'an identical snapshot after logout restarts the visible timer (phone=$phone)',
      (tester) async {
        tester.view.physicalSize = phone
            ? const Size(390, 844)
            : const Size(1100, 760);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);
        final app = connected();
        app.connectedSince = DateTime.now().subtract(const Duration(hours: 4));
        await tester.pumpWidget(
          PrototypeApp(
            notice: phone
                ? PhoneOverview(
                    app: app,
                    bell: const SizedBox(),
                    onNodes: () {},
                  )
                : OverviewPage(app: app),
          ),
        );
        expect(find.textContaining(RegExp(r'^04:00:')), findsOneWidget);
        api.publish(app.snapshot.value, reset: true);
        await tester.pump();
        await tester.pump(const Duration(seconds: 1));
        expect(find.textContaining(RegExp(r'^00:00:')), findsOneWidget);
        await tester.pumpWidget(const SizedBox());
      },
    );
  }
}
