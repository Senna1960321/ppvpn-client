import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';

class _Account extends AppState {
  _Account() : super.fixed(sampleState().snapshot.value);

  final switches = <String>[];
  @override
  Future<bool> switchTeam(String id) async {
    switches.add(id);
    return true;
  }
}

void main() {
  const work = UiTeam(id: 'work', name: 'Work', active: true, personal: false);
  const inactive = UiTeam(
    id: 'work',
    name: 'Work',
    active: false,
    personal: false,
  );
  const other = UiTeam(
    id: 'other',
    name: 'Other',
    active: true,
    personal: false,
  );
  for (final refresh in [
    'disabled',
    'removed',
    'active',
    'account',
    'repainted account',
    'current',
  ]) {
    testWidgets('desktop team menu activation after $refresh', (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(1100, 800);
      addTearDown(tester.view.reset);
      final app = _Account();
      app.nodes.value = sampleState().nodes.value;
      app.teams.value = [work, other];
      samplePage = 'nodes';
      addTearDown(() => samplePage = null);
      await tester.pumpWidget(PrototypeApp(app: app));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey('account')));
      await tester.pumpAndSettle();
      final gesture = await tester.startGesture(
        tester.getCenter(find.text('Work')),
      );
      await tester.pump(const Duration(milliseconds: 45));
      if (refresh.endsWith('account') || refresh == 'current') {
        app.snapshot.value = UiSnapshot(
          auth: UiAuth.signedIn,
          accountName: refresh.endsWith('account')
              ? 'Second'
              : app.snapshot.value.accountName,
          teamId: refresh == 'current' ? work.id : app.snapshot.value.teamId,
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
      }
      app.teams.value = [
        if (refresh != 'removed') refresh == 'disabled' ? inactive : work,
        other,
      ];
      if (refresh == 'repainted account') await tester.pump();
      await gesture.up();
      await tester.pumpAndSettle();
      expect(app.switches, refresh == 'active' ? [work.id] : isEmpty);
      if (refresh != 'active') {
        if (find.text('Other').hitTestable().evaluate().isEmpty) {
          await tester.tap(find.byKey(const ValueKey('account')));
          await tester.pumpAndSettle();
        }
        await tester.tap(find.text('Other'));
        await tester.pumpAndSettle();
        expect(app.switches, [other.id]);
      }
    });
  }
}
