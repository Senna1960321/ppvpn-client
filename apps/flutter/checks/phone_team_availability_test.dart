import 'package:ppvpn_flutter/app_state.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/widgets.dart' show Pressable;

class _Choices extends AppState {
  _Choices() : super.fixed(sampleState().snapshot.value);
  final switches = <String>[];
  @override
  Future<bool> switchTeam(String id) async {
    switches.add(id);
    return true;
  }
}

void main() {
  const team = UiTeam(id: 'work', name: 'Work', active: true, personal: false);
  const disabled = UiTeam(
    id: 'work',
    name: 'Work',
    active: false,
    personal: false,
  );
  const other = UiTeam(id: 'home', name: 'Home', active: true, personal: false);
  for (final refresh in ['disabled', 'removed', 'active']) {
    testWidgets(
      'release a team press before the refreshed rows paint ($refresh)',
      (tester) async {
        tester.view.devicePixelRatio = 1;
        tester.view.physicalSize = const Size(390, 844);
        addTearDown(tester.view.reset);
        final previous = Settings.language.value;
        Settings.language.value = UiLanguage.english;
        samplePage = 'settings';
        addTearDown(() {
          Settings.language.value = previous;
          samplePage = null;
        });
        final app = _Choices();

        app.teams.value = [team, other];
        await tester.pumpWidget(PrototypeApp(app: app));
        await tester.pumpAndSettle();
        await tester.tap(find.byKey(const ValueKey('account')));
        await tester.pumpAndSettle();
        final work = find.byKey(const ValueKey('team-work'));
        final gesture = await tester.startGesture(tester.getCenter(work));
        await tester.pump(const Duration(milliseconds: 110));
        app.teams.value = [
          if (refresh != 'removed') refresh == 'disabled' ? disabled : team,
          other,
        ];
        await gesture.up();
        await tester.pumpAndSettle();
        if (refresh == 'active') {
          expect(app.switches, ['work']);
          return;
        }
        expect(app.switches, isEmpty);
        if (refresh == 'disabled')
          expect(tester.widget<Pressable>(work).onPress, isNull);
        await tester.tap(find.byKey(const ValueKey('team-home')));
        await tester.pumpAndSettle();
        expect(app.switches, ['home']);
      },
    );
  }
}
