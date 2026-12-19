import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/phone/phone.dart' show PhoneBack;
import 'package:ppvpn_flutter/phone/sign_in.dart' show PhoneSignIn;
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/widgets.dart' show Pressable;

class _Teams implements RustLibApi {
  final switches = <Completer<void>>[];
  final events = Completer<UiEvents>();
  @override
  Future<UiEvents> crateApiNextEvents() => events.future;
  @override
  void crateApiShutdown() => events.complete(const UiEvents(probes: []));
  @override
  Future<void> crateApiSignOut() async {}
  @override
  Future<List<UiTeam>> crateApiTeams() async => const [
    UiTeam(id: 'home', name: 'Home', personal: true, active: true),
    UiTeam(id: 'work', name: 'Work', personal: false, active: true),
    UiTeam(id: 'old', name: 'Archived', personal: false, active: false),
  ];
  @override
  Future<void> crateApiSwitchTeam({required String teamId}) {
    expect(teamId, 'work');
    final call = Completer<void>();
    switches.add(call);
    return call.future;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

UiSnapshot snapshot(
  String? id,
  String? name, {
  String? account = 'Alex',
  UiAuth auth = UiAuth.signedIn,
}) => UiSnapshot(
  auth: auth,
  accountName: account,
  teamId: id,
  teamName: name,
  profile: UiProfile.loading,
  profilePrevious: false,
  phase: UiPhase.off,
  standardReady: false,
  unread: 0,
  routingMode: UiRoutingMode.rules,
  serviceInstalled: false,
  connectionMode: UiConnectionMode.compatible,
  canTakeOver: false,
  suggestCompatible: false,
  apiUnreachable: false,
);

// Deliver the recorded result and the independent snapshot in either order.
class _DeferredSwitch extends AppState {
  _DeferredSwitch(super.initial);
  final result = Completer<bool>();

  @override
  Future<bool> switchTeam(String id) => result.future;
}

void main() {
  late _Teams api;
  late AppState app;
  setUp(() {
    api = _Teams();
    RustLib.initMock(api: api);
    Settings.language.value = UiLanguage.english;
    samplePage = 'settings';
  });
  tearDown(() {
    Settings.language.value = UiLanguage.system;
    samplePage = null;
    app.stop();
    RustLib.dispose();
  });
  final work = find.byKey(const ValueKey('team-work'));
  Future<void> showMe(WidgetTester tester, {AppState? state}) async {
    app = state ?? AppState(snapshot('home', 'Home'));
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(390, 844);
    addTearDown(tester.view.reset);
    await tester.pumpWidget(PrototypeApp(app: app));
  }

  Future<void> open(WidgetTester tester, {AppState? state}) async {
    await showMe(tester, state: state);
    await tester.tap(find.byKey(const ValueKey('account')));
    await tester.pumpAndSettle();
    expect(work, findsOneWidget);
  }

  testWidgets(
    'only one switch is sent, and Back stays available while it runs',
    (tester) async {
      await open(tester);
      await tester.tap(find.byKey(const ValueKey('team-home')));
      await tester.tap(find.byKey(const ValueKey('team-old')));
      expect(api.switches, isEmpty);
      await tester.tap(work);
      await tester.pump();
      await tester.tap(work);
      expect(api.switches, hasLength(1));

      await tester.tap(find.byType(PhoneBack));
      await tester.pumpAndSettle();
      await tester.tap(find.text(S.current('language')));
      await tester.pumpAndSettle();
      expect(find.text('中文'), findsOneWidget);
      api.switches.single.complete();
      await tester.pumpAndSettle();
      expect(find.text('中文'), findsOneWidget);
    },
  );

  testWidgets(
    'a published switch followed by a failed profile load returns to Me',
    (tester) async {
      await open(tester);
      await tester.tap(work);
      app.snapshot.value = snapshot('work', 'Work');
      api.switches.single.completeError(StateError('profile unavailable'));
      await tester.pumpAndSettle();
      expect(work, findsNothing);
      expect(find.text(S.current('teamSwitchFailed')), findsNothing);
      expect(find.text('Work'), findsOneWidget);
    },
  );

  testWidgets(
    'a late switch snapshot clears the rejection and disables retry',
    (tester) async {
      await open(tester);
      await tester.tap(work);
      api.switches.single.completeError(StateError('profile unavailable'));
      await tester.pumpAndSettle();
      expect(find.text(S.current('teamSwitchFailed')), findsOneWidget);

      app.snapshot.value = snapshot('work', 'Work');
      await tester.pumpAndSettle();
      expect(find.text(S.current('teamSwitchFailed')), findsNothing);
      expect(tester.widget<Pressable>(work).selected, isTrue);
      expect(tester.widget<Pressable>(work).onPress, isNull);
      final home = find.byKey(const ValueKey('team-home'));
      expect(tester.widget<Pressable>(home).onPress, isNotNull);
      await tester.tap(work);
      expect(api.switches, hasLength(1));
    },
  );

  testWidgets('a delayed failure cannot mark the selected team as rejected', (
    tester,
  ) async {
    final state = _DeferredSwitch(snapshot('home', 'Home'));
    await open(tester, state: state);
    await tester.tap(work);
    state.result.complete(false);
    app.snapshot.value = snapshot('work', 'Work');
    await tester.pumpAndSettle();

    expect(tester.widget<Pressable>(work).selected, isTrue);
    expect(tester.widget<Pressable>(work).onPress, isNull);
    expect(find.text(S.current('teamSwitchFailed')), findsNothing);
  });

  testWidgets('a reopened picker follows a switch started before Back', (
    tester,
  ) async {
    await open(tester);
    await tester.tap(work);
    await tester.pump();
    await tester.tap(find.byType(PhoneBack));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const ValueKey('account')));
    // The reopened picker still shows the pending spinner.
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 600));
    expect(tester.widget<Pressable>(work).selected, isFalse);
    await tester.tap(work);
    expect(api.switches, hasLength(1));
    expect(tester.widget<Pressable>(work).onPress, isNull);

    api.switches.single.complete();
    app.snapshot.value = snapshot('work', 'Work');
    await tester.pumpAndSettle();
    expect(tester.widget<Pressable>(work).selected, isTrue);
    expect(tester.widget<Pressable>(work).onPress, isNull);
    expect(api.switches, hasLength(1));
  });

  testWidgets('a late switch cannot unlock another account’s request', (
    tester,
  ) async {
    await open(tester);
    final previous = app.switchTeam('work');
    app.snapshot.value = snapshot('other', 'Other', account: 'Taylor');
    final next = app.switchTeam('work');
    expect(api.switches, hasLength(2));
    api.switches.first.complete();
    expect(await previous, isFalse);
    expect(app.switchingTeam.value, 'work');
    expect(await app.switchTeam('work'), isFalse);
    expect(api.switches, hasLength(2));
    api.switches.last.complete();
    expect(await next, isTrue);
    expect(app.switchingTeam.value, isNull);
    await tester.pumpAndSettle();
  });

  testWidgets('rejected switch keeps the team picker available for retry', (
    tester,
  ) async {
    await open(tester);
    await tester.tap(work);
    api.switches.single.completeError(StateError('sample rejection'));
    await tester.pumpAndSettle();
    expect(app.snapshot.value.teamId, 'home');
    expect(work, findsOneWidget);
    expect(find.text(S.current('teamSwitchFailed')), findsOneWidget);
    expect(find.textContaining('sample rejection'), findsNothing);
    await tester.tap(work);
    await tester.pump();
    expect(api.switches, hasLength(2));
    api.switches.last.complete();
    await tester.pumpAndSettle();
    expect(work, findsNothing);
  });

  testWidgets('sign-out while picking a team returns to sign-in', (
    tester,
  ) async {
    await open(tester);
    app.snapshot.value = snapshot(
      null,
      null,
      account: null,
      auth: UiAuth.signedOut,
    );
    await tester.pumpAndSettle();
    expect(find.byType(PhoneSignIn), findsOneWidget);
    expect(find.text(S.current('teamsEmpty')), findsNothing);
    expect(find.byType(PhoneBack), findsNothing);
  });

  testWidgets('a replacement account never inherits the previous team picker', (
    tester,
  ) async {
    await open(tester);
    app.snapshot.value = snapshot('other', 'Other', account: 'Taylor');
    await tester.pumpAndSettle();
    expect(find.text('Taylor'), findsOneWidget);
    expect(find.byType(PhoneBack), findsNothing);
    await tester.tap(find.byKey(const ValueKey('account')));
    await tester.pumpAndSettle();
    expect(work, findsOneWidget);
  });

  testWidgets('a switch failure from a previous account cannot surface later', (
    tester,
  ) async {
    await open(tester);
    await tester.tap(work);
    await tester.pump();
    expect(api.switches, hasLength(1));
    app.snapshot.value = snapshot('other', 'Other', account: 'Taylor');
    api.switches.single.completeError(StateError('old account'));
    await tester.pumpAndSettle();
    expect(app.actionError.value, isNull);
    expect(find.text(S.current('teamSwitchFailed')), findsNothing);
    expect(find.text('Taylor'), findsOneWidget);
  });

  for (final rebuilt in [false, true]) {
    testWidgets('an old account press is ignored (rebuilt: $rebuilt)', (
      tester,
    ) async {
      await showMe(tester);
      final card = find.byKey(const ValueKey('account'));
      final tap = await tester.startGesture(tester.getCenter(card));
      app.snapshot.value = snapshot('other', 'Other', account: 'Taylor');
      if (rebuilt) await tester.pump();
      await tap.up();
      await tester.pumpAndSettle();
      expect(work, findsNothing);
      expect(find.text('Taylor'), findsOneWidget);
    });
  }

  testWidgets('a team press released after an account change is ignored', (
    tester,
  ) async {
    await open(tester);
    final tap = await tester.startGesture(tester.getCenter(work));
    app.snapshot.value = snapshot('other', 'Other', account: 'Taylor');
    await tap.up();
    await tester.pumpAndSettle();
    expect(api.switches, isEmpty);
    expect(find.text('Taylor'), findsOneWidget);
  });

  testWidgets('refreshing choices keeps a same-account switch pending', (
    tester,
  ) async {
    await open(tester);
    await tester.tap(work);
    await app.refreshTeams();
    await tester.pump();
    expect(tester.widget<Pressable>(work).onPress, isNull);
    api.switches.single.complete();
    await tester.pumpAndSettle();
    expect(work, findsNothing);
    expect(find.text('Alex'), findsOneWidget);
  });

  testWidgets('the card remains usable after a coalesced logout and login', (
    tester,
  ) async {
    await open(tester);
    await app.signOut();
    // The event pump may never publish a distinct snapshot between sessions.
    app.snapshot.value = snapshot('home', 'Home');
    await tester.pumpAndSettle();
    expect(find.byType(PhoneBack), findsNothing);
    await tester.tap(find.byKey(const ValueKey('account')));
    await tester.pumpAndSettle();
    expect(work, findsOneWidget);
  });
}
