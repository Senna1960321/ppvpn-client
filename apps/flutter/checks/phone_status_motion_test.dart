import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/phone/overview.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';

void main() {
  for (final disconnect in [true, false]) {
    final action = disconnect ? 'disconnect' : 'reduce motion';
    testWidgets('phone status dot stops ticking after $action', (tester) async {
      final app = sampleState();
      final connected = app.snapshot.value;
      final overview = PhoneOverview(
        app: app,
        bell: const SizedBox(),
        onNodes: () {},
      );
      Future<void> show({bool reduced = false}) async {
        await tester.pumpWidget(
          PrototypeApp(
            notice: MediaQuery(
              data: MediaQueryData(disableAnimations: reduced),
              child: overview,
            ),
          ),
        );
        for (var i = 0; i < 12; i++) {
          await tester.pump(const Duration(milliseconds: 100));
        }
      }

      await show();
      expect(tester.binding.hasScheduledFrame, isTrue);

      if (disconnect) {
        app.snapshot.value = const UiSnapshot(
          auth: UiAuth.signedIn,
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
      await show(reduced: !disconnect);
      expect(tester.binding.hasScheduledFrame, isFalse);

      app.snapshot.value = connected;
      await show();
      expect(tester.binding.hasScheduledFrame, isTrue);
    });
  }
}
