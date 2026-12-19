import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';

class _Teams implements RustLibApi {
  final requests = <Completer<List<UiTeam>>>[];
  final events = Completer<UiEvents>();
  @override
  Future<UiEvents> crateApiNextEvents() => events.future;
  @override
  void crateApiShutdown() => events.complete(const UiEvents(probes: []));
  @override
  Future<List<UiTeam>> crateApiTeams() {
    final c = Completer<List<UiTeam>>();
    requests.add(c);
    return c.future;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    await (FontLoader(Tokens.sans)..addFont(
          rootBundle.load('packages/forui/assets/fonts/inter/Inter.ttf'),
        ))
        .load();
  });

  UiSnapshot account(String name) => UiSnapshot(
    auth: UiAuth.signedIn,
    accountName: name,
    profile: UiProfile.teamDisabled,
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
  const work = UiTeam(
    id: 'work',
    name: 'Studio',
    personal: false,
    active: true,
  );
  for (final outcome in ['failed', 'empty', 'cached', 'account change']) {
    testWidgets('desktop team menu after $outcome response', (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = Tokens.windowMinSize;
      addTearDown(tester.view.reset);
      final prev = samplePage;
      final language = Settings.language.value;
      samplePage = 'nodes';
      Settings.language.value = outcome == 'empty'
          ? UiLanguage.chinese
          : UiLanguage.english;
      final api = _Teams();
      RustLib.initMock(api: api);
      final app = AppState(account('Current'));
      addTearDown(() {
        app.stop();
        RustLib.dispose();
        samplePage = prev;
        Settings.language.value = language;
      });
      if (outcome == 'cached') app.teams.value = [work];
      await tester.pumpWidget(PrototypeApp(app: app));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey('account')));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      expect(api.requests, hasLength(1));
      final s = S.current;
      expect(find.text(s('signOut')), findsOneWidget);
      if (outcome != 'cached') {
        expect(find.text(s('loadingMore')), findsOneWidget);
        expect(find.text(s('retry')), findsNothing);
      }
      if (outcome == 'empty') {
        api.requests.single.complete([]);
      } else {
        api.requests.single.completeError(StateError('fixture team error'));
      }
      await tester.pumpAndSettle();
      expect(find.text(s('signOut')), findsOneWidget);
      if (outcome == 'cached') {
        expect(find.text(work.name), findsOneWidget);
        expect(find.text(s('retry')), findsNothing);
        return;
      }
      final message = s(outcome == 'empty' ? 'teamsEmpty' : 'teamsFailed');
      expect(
        tester.getSemantics(find.text(message)),
        isSemantics(label: message, isLiveRegion: true),
      );
      final retry = find.text(s('retry'));
      if (outcome == 'account change') {
        final press = await tester.startGesture(tester.getCenter(retry));
        app.snapshot.value = account('Other');
        await press.up();
        await tester.pumpAndSettle();
        expect(api.requests, hasLength(1));
        return;
      }
      if (outcome == 'empty') {
        Focus.of(tester.element(retry)).requestFocus();
        await tester.pumpAndSettle();
        await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      } else {
        // A rapid second click before the loading state repaints.
        await tester.tap(retry);
        await tester.tap(retry);
      }
      await tester.pump();
      expect(api.requests, hasLength(2));
      expect(find.text(s('loadingMore')), findsOneWidget);
      expect(retry, findsNothing);
      api.requests.last.complete([work]);
      await tester.pumpAndSettle();
      expect(find.text(work.name), findsOneWidget);
    });
  }
}
