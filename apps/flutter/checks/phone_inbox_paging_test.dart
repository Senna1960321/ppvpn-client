import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/messages_state.dart';
import 'package:ppvpn_flutter/phone/messages.dart';
import 'package:ppvpn_flutter/phone/phone.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';

class _InboxApi implements RustLibApi {
  final events = Completer<UiEvents>();
  final pages = <int>[];
  final replies = <Completer<UiMessagePage>>[];

  @override
  Future<UiEvents> crateApiNextEvents() => events.future;

  @override
  void crateApiShutdown() => events.complete(const UiEvents(probes: []));

  @override
  Future<UiMessagePage> crateApiNotifications({
    required int page,
    required int pageSize,
  }) {
    pages.add(page);
    final reply = Completer<UiMessagePage>();
    replies.add(reply);
    return reply.future;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

const _snapshot = UiSnapshot(
  auth: UiAuth.signedIn,
  profile: UiProfile.noSubscription,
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

UiMessage _message(int id) => UiMessage(
  id: id,
  title: 'Announcement $id',
  content: 'Details',
  category: UiMessageCategory.other,
  severity: UiMessageSeverity.normal,
  read: true,
  createdAt: '2026-11-08T00:00:00Z',
);

void main() {
  testWidgets('a page-two failure offers retry at the end of the inbox', (
    tester,
  ) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(375, 812);
    addTearDown(tester.view.reset);
    Settings.language.value = UiLanguage.english;
    final api = _InboxApi();
    RustLib.initMock(api: api);
    final app = AppState(_snapshot);
    addTearDown(() {
      app.stop();
      RustLib.dispose();
      Settings.language.value = UiLanguage.system;
    });
    await tester.pumpWidget(PrototypeApp(app: app));
    await tester.pumpAndSettle();
    await tester.tap(find.byType(PhoneBell));
    await tester.pump();
    const size = MessagesState.pageSize;
    api.replies.single.complete(
      UiMessagePage(items: List.generate(size, _message), total: size + 1),
    );
    await tester.pumpAndSettle();

    final inbox = find.byType(PhoneMessagesPage);
    final scrollable = find.descendant(
      of: inbox,
      matching: find.byType(Scrollable),
    );
    final position = tester.state<ScrollableState>(scrollable).position;
    position.jumpTo(position.maxScrollExtent);
    await tester.pump();
    expect(api.pages, [1, 2]);
    api.replies.last.completeError(StateError('page unavailable'));
    await tester.pumpAndSettle();
    position.jumpTo(position.maxScrollExtent);
    await tester.pumpAndSettle();
    expect(find.text('Announcement 0'), findsNothing);
    expect(find.text('Couldn’t load messages').hitTestable(), findsOneWidget);
    final retry = find.text('Retry').hitTestable();
    expect(retry, findsOneWidget);
    await tester.tap(retry);
    await tester.pump();
    expect(api.pages, [1, 2, 2]);
    api.replies.last.complete(
      UiMessagePage(items: [_message(size)], total: size + 1),
    );
    await tester.pumpAndSettle();
    expect(find.text('Announcement $size'), findsOneWidget);
    expect(find.text('Retry'), findsNothing);
    expect(app.messages.view.value.items, hasLength(size + 1));
  });
}
