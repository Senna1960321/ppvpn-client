import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/messages_state.dart';
import 'package:ppvpn_flutter/pages/messages.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';

UiMessage _item(int id) => UiMessage(
  id: id,
  title: 'Announcement $id',
  content: 'Full text $id',
  category: UiMessageCategory.other,
  severity: UiMessageSeverity.normal,
  read: false,
  createdAt: '2026-12-10T00:00:00Z',
);

class _Inbox implements RustLibApi {
  final page = Completer<UiMessagePage>();
  final events = Completer<UiEvents>();
  final marked = <int>[];
  @override
  Future<UiEvents> crateApiNextEvents() => events.future;
  @override
  void crateApiShutdown() => events.complete(const UiEvents(probes: []));
  @override
  UiPush crateApiShownPush({required int pushId}) =>
      UiPush(messageId: pushId == 3 ? null : pushId, message: _item(pushId));
  @override
  Future<UiMessagePage> crateApiNotifications({
    required int page,
    required int pageSize,
  }) => this.page.future;
  @override
  Future<void> crateApiMarkNotificationRead({required int id}) async =>
      marked.add(id);
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

AppState _signedIn() => AppState(
  const UiSnapshot(
    auth: UiAuth.signedIn,
    profile: UiProfile.ready,
    profilePrevious: false,
    phase: UiPhase.off,
    standardReady: false,
    unread: 2,
    routingMode: UiRoutingMode.rules,
    serviceInstalled: false,
    connectionMode: UiConnectionMode.compatible,
    canTakeOver: false,
    suggestCompatible: false,
    apiUnreachable: false,
  ),
);

void main() {
  for (final (latest, target) in [
    (2, 'inbox message'),
    (3, 'broadcast'),
    (4, 'message missing from the inbox'),
  ]) {
    testWidgets('pending inbox lookup yields to a newer $target click', (
      tester,
    ) async {
      final api = _Inbox();
      RustLib.initMock(api: api);
      final app = _signedIn();
      addTearDown(() {
        app.stop();
        RustLib.dispose();
      });
      await tester.pumpWidget(PrototypeApp(notice: MessagesPage(app: app)));
      await app.openPush(1);
      await tester.pump();
      await app.openPush(latest);
      await tester.pump();
      if (latest == 3) expect(find.text('Full text 3'), findsOneWidget);
      api.page.complete(UiMessagePage(items: [_item(1), _item(2)], total: 2));
      await tester.pumpAndSettle();
      expect(find.text('Full text $latest'), findsOneWidget);
      expect(api.marked, latest == 2 ? [2] : <int>[]);
      expect(app.messages.view.value.items.first.read, isFalse);
    });
  }

  for (final (action, start, end) in [
    ('select row', null, 2),
    ('return to list', 2, null),
    ('previous', 3, 2),
    ('next', 2, 3),
    ('no interaction', null, 1),
  ]) {
    testWidgets('notification lookup during refresh: $action', (tester) async {
      final api = _Inbox();
      RustLib.initMock(api: api);
      final app = _signedIn();
      addTearDown(() {
        app.stop();
        RustLib.dispose();
      });
      final items = [_item(1), _item(2), _item(3)];
      app.messages.view.value = MessagesView(
        items: items,
        total: items.length,
        loaded: true,
      );
      await tester.pumpWidget(PrototypeApp(notice: MessagesPage(app: app)));
      if (start != null) {
        await tester.tap(find.text('Announcement $start'));
        await tester.pumpAndSettle();
      }
      await app.openPush(1);
      await tester.pump();
      final control = switch (action) {
        'select row' => find.text('Announcement 2'),
        'return to list' => find.text(S.current('msgCenter')),
        'previous' => find.bySemanticsLabel(S.current('prevMsg')),
        'next' => find.bySemanticsLabel(S.current('nextMsg')),
        _ => null,
      };
      if (control != null) {
        await tester.tap(control);
        await tester.pumpAndSettle();
      }
      api.page.complete(UiMessagePage(items: items, total: items.length));
      await tester.pumpAndSettle();
      expect(api.marked, [if (start != null) start, if (end != null) end]);
      if (end == null) {
        expect(find.text('Announcement 1'), findsOneWidget);
        expect(find.text('Announcement 2'), findsOneWidget);
      } else {
        expect(find.text('Full text $end'), findsOneWidget);
      }
    });
  }
}
