import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/messages_state.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';

UiSnapshot _snapshot(String? account) => UiSnapshot(
  auth: account == null ? UiAuth.signedOut : UiAuth.signedIn,
  accountName: account,
  profile: UiProfile.loading,
  profilePrevious: false,
  phase: UiPhase.off,
  standardReady: false,
  unread: 0,
  routingMode: UiRoutingMode.rules,
  connectionMode: UiConnectionMode.compatible,
  serviceInstalled: false,
  canTakeOver: false,
  suggestCompatible: false,
  apiUnreachable: false,
);

class _Api implements RustLibApi {
  var events = Completer<UiEvents>();
  final logout = Completer<void>();
  final teams = Completer<List<UiTeam>>();
  @override
  Future<List<UiTeam>> crateApiTeams() => teams.future;
  @override
  Future<UiEvents> crateApiNextEvents() =>
      (events = Completer<UiEvents>()).future;
  @override
  Future<void> crateApiSignOut() => logout.future;
  @override
  void crateApiShutdown() => events.complete(const UiEvents(probes: []));
  Future<void> publish({
    UiSnapshot? state,
    UiTraffic? sample,
    bool reset = false,
  }) async {
    events.complete(
      UiEvents(
        snapshot: state,
        traffic: sample,
        resetTraffic: reset,
        probes: [],
      ),
    );
    await Future<void>.delayed(Duration.zero);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  late _Api api;
  late AppState app;
  const active = UiTraffic(up: 12000, down: 76000);
  const zero = UiTraffic(up: 0, down: 0);
  setUp(() async {
    api = _Api();
    RustLib.initMock(api: api);
    app = AppState(_snapshot('First'));
    await api.publish(sample: active);
    app.history.value = List.filled(AppState.historyLength, active);
    expect(app.traffic.value, active);
  });
  tearDown(() async {
    app.stop();
    await Future<void>.delayed(Duration.zero);
    RustLib.dispose();
  });
  void expectEmpty() {
    expect(app.traffic.value, zero);
    expect(app.history.value, List.filled(AppState.historyLength, zero));
  }

  test(
    'sign-out and a new sign-in start with an empty traffic chart',
    () async {
      await api.publish(state: _snapshot(null), sample: active);
      await api.publish(state: _snapshot('Second'));
      expectEmpty();
      await api.publish(sample: active);
      expect(app.traffic.value, active);
    },
  );
  test('a replaced account does not show the last rates or history', () async {
    await api.publish(state: _snapshot('Second'), sample: active);
    expectEmpty();
  });
  test('a coalesced logout resets an otherwise identical snapshot', () async {
    await api.publish(state: _snapshot('First'), sample: active, reset: true);
    expectEmpty();
    await api.publish(sample: active);
    expect(app.traffic.value, active);
  });
  test('same-account updates keep the traffic history', () async {
    await api.publish(state: _snapshot('First'));
    expect(app.traffic.value, active);
    expect(app.history.value.every((point) => point == active), isTrue);
  });
  test('sign out retires traffic before the async response', () async {
    final pending = app.signOut();
    expectEmpty();
    await api.publish(sample: active);
    expectEmpty();
    api.logout.complete();
    await pending;
    await api.publish(state: _snapshot('First'));
    expectEmpty();
  });
  test('a failed sign-out allows sampling to resume', () async {
    final pending = app.signOut();
    api.logout.completeError(StateError('cancelled'));
    await pending;
    expectEmpty();
    await api.publish(sample: active);
    expect(app.traffic.value, active);
  });
  test(
    'samples delivered while signed out stay out of the next session',
    () async {
      await api.publish(state: _snapshot(null));
      await api.publish(sample: active);
      await api.publish(state: _snapshot('Second'));
      expectEmpty();
    },
  );

  test('a team response cannot cross a coalesced logout', () async {
    final load = app.refreshTeams();
    expect(app.teamRefresh.value, TeamRefresh.loading);
    await api.publish(state: _snapshot('First'), reset: true);
    api.teams.complete(const [
      UiTeam(id: 'old', name: 'old', personal: false, active: true),
    ]);
    await load;
    expect(app.teams.value, isEmpty);
    expect(app.teamRefresh.value, TeamRefresh.idle);
  });

  for (final reset in [false, true]) {
    test(
      'identical snapshots retire account data only after logout (reset=$reset)',
      () async {
        const item = UiMessage(
          id: 1,
          title: 'old',
          content: 'previous',
          category: UiMessageCategory.other,
          severity: UiMessageSeverity.normal,
          read: false,
          createdAt: '2026-12-16T01:00:00Z',
        );
        app.messages.view.value = const MessagesView(
          items: [item],
          total: 1,
          loaded: true,
        );
        app.teams.value = const [
          UiTeam(id: 'old', name: 'old', personal: false, active: true),
        ];
        app.messages.requestOpen((messageId: 1, push: item));
        app.showPage(WindowPage.messages);
        final session = app.messages.session.value;
        await api.publish(state: _snapshot('First'), reset: reset);
        expect(app.messages.session.value, reset ? session + 1 : session);
        expect(app.messages.view.value.items.isEmpty, reset);
        expect(app.teams.value.isNotEmpty, !reset);
        expect(app.messages.takeOpen() == null, reset);
        expect(app.pageRequests.value == null, reset);
      },
    );
  }
}
