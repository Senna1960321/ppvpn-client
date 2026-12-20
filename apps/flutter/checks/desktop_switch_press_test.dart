import 'package:flutter/gestures.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/widgets.dart';

void main() {
  for (final initial in [SwitchState.off, SwitchState.on]) {
    for (final kind in [PointerDeviceKind.mouse, PointerDeviceKind.touch]) {
      testWidgets('$kind press cannot reverse a new $initial state', (
        tester,
      ) async {
        final changes = <bool>[];
        final current = ValueNotifier(initial);
        addTearDown(current.dispose);
        await tester.pumpWidget(
          PrototypeApp(
            notice: Center(
              child: ValueListenableBuilder(
                valueListenable: current,
                builder: (context, state, _) => TriSwitch(
                  label: 'System proxy',
                  state: state,
                  onChanged: changes.add,
                ),
              ),
            ),
          ),
        );
        final control = find.byType(TriSwitch);
        final thumb = tester.state(find.byType(AnimatedAlign));
        final down = await tester.startGesture(
          tester.getCenter(control),
          kind: kind,
        );
        current.value = initial == SwitchState.on
            ? SwitchState.off
            : SwitchState.on;
        await tester.pumpAndSettle();
        await down.up();
        await tester.pumpAndSettle();
        expect(changes, isEmpty);
        expect(tester.state(find.byType(AnimatedAlign)), same(thumb));

        await tester.tap(control, kind: kind);
        expect(changes, [initial == SwitchState.on]);
      });
    }
  }
}
