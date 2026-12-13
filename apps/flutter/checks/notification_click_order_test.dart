import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/pages/messages.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';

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
      final app = AppState(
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
}
