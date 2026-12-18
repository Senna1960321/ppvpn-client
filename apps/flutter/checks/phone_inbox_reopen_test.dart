import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/phone/messages.dart';
import 'package:ppvpn_flutter/phone/phone.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/widgets.dart' show Button, Spinner;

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

UiSnapshot _snapshot(int unread) => UiSnapshot(
  auth: UiAuth.signedIn,
  profile: UiProfile.noSubscription,
  profilePrevious: false,
  phase: UiPhase.off,
  standardReady: false,
  unread: unread,
  routingMode: UiRoutingMode.rules,
  serviceInstalled: false,
  connectionMode: UiConnectionMode.compatible,
  canTakeOver: false,
  suggestCompatible: false,
  apiUnreachable: false,
);

const _empty = UiMessagePage(items: [], total: 0);
const _inbox = UiMessagePage(
  items: [
    UiMessage(
      id: 42,
      title: 'New announcement',
      content: 'Details',
      category: UiMessageCategory.other,
      severity: UiMessageSeverity.normal,
      read: false,
      createdAt: '2026-11-08T00:00:00Z',
    ),
  ],
  total: 1,
);

void main() {
  late _InboxApi api;
  late AppState app;

  Future<void> launch(WidgetTester tester, {int unread = 0}) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(375, 812);
    addTearDown(tester.view.reset);
    Settings.language.value = UiLanguage.english;
    api = _InboxApi();
    RustLib.initMock(api: api);
    app = AppState(_snapshot(unread));
    addTearDown(() {
      app.stop();
      RustLib.dispose();
      Settings.language.value = UiLanguage.system;
    });
    await tester.pumpWidget(PrototypeApp(app: app));
    await tester.pumpAndSettle();
  }

  Future<void> open(WidgetTester tester) async {
    await tester.tap(find.byType(PhoneBell));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.byType(PhoneMessagesPage), findsOneWidget);
  }

  Future<void> close(WidgetTester tester) async {
    await tester.tap(find.byType(PhoneBack));
    await tester.pumpAndSettle();
    expect(find.byType(PhoneMessagesPage), findsNothing);
  }

  testWidgets('reopening before the pop animation ends defers the reload', (
    tester,
  ) async {
    await launch(tester);
    await open(tester);
    api.replies.single.complete(_inbox);
    await tester.pumpAndSettle();
    final outgoing = tester.element(find.byType(PhoneMessagesPage));
    Navigator.of(outgoing).pop();
    await tester.pump();
    expect(outgoing.mounted, isTrue);

    app.showPage(WindowPage.messages);
    await tester.pump();
    expect(tester.takeException(), isNull);
    expect(api.pages, [1, 1]);
    api.replies.last.complete(_empty);
    await tester.pumpAndSettle();
    expect(find.byType(PhoneMessagesPage), findsOneWidget);
    expect(find.text('New announcement'), findsNothing);
  });

  testWidgets(
    'reopening the bell loads messages received since an empty inbox',
    (tester) async {
      await launch(tester);
      await open(tester);
      api.replies.single.complete(_empty);
      await tester.pumpAndSettle();
      await close(tester);

      app.snapshot.value = _snapshot(1);
      await tester.pump();
      expect(tester.widget<PhoneBell>(find.byType(PhoneBell)).unread, 1);
      await open(tester);
      expect(find.text('1 unread'), findsOneWidget);
      expect(find.text('All read'), findsNothing);
      expect(find.byType(Spinner), findsOneWidget);
      final markAll = find.widgetWithText(Button, 'Mark All as Read');
      expect(tester.widget<Button>(markAll).onPress, isNull);
      expect(api.pages, [1, 1]);
      api.replies.last.complete(_inbox);
      await tester.pumpAndSettle();
      expect(find.text('New announcement'), findsOneWidget);
      expect(find.text('All read'), findsNothing);
      expect(tester.widget<Button>(markAll).onPress, isNotNull);
    },
  );

  testWidgets('a failed reopen preserves cached rows and can be retried', (
    tester,
  ) async {
    await launch(tester, unread: 1);
    await open(tester);
    api.replies.single.complete(_inbox);
    await tester.pumpAndSettle();
    await close(tester);

    await open(tester);
    expect(find.text('New announcement'), findsOneWidget);
    expect(api.pages, [1, 1]);
    api.replies.last.completeError(StateError('unavailable'));
    await tester.pumpAndSettle();
    expect(find.text('New announcement'), findsOneWidget);
    await tester.tap(find.text('Retry'));
    await tester.pump();
    expect(api.pages, [1, 1, 1]);
    app.snapshot.value = _snapshot(0);
    api.replies.last.complete(_empty);
    await tester.pumpAndSettle();
    expect(find.text('New announcement'), findsNothing);
  });

  testWidgets('a stale shared page cannot hide the new unread badge', (
    tester,
  ) async {
    await launch(tester);
    await open(tester);
    await close(tester);
    app.snapshot.value = _snapshot(1);
    await tester.pump();
    await open(tester);
    expect(api.pages, [1]);
    api.replies.single.complete(_empty);
    await tester.pump();
    expect(api.pages, [1, 1]);
    api.replies.last.complete(_inbox);
    await tester.pumpAndSettle();
    expect(find.text('New announcement'), findsOneWidget);
    expect(api.pages, [1, 1]);
  });

  testWidgets('a persistently stale bell cannot cause a refresh loop', (
    tester,
  ) async {
    await launch(tester, unread: 1);
    await open(tester);
    await close(tester);
    await open(tester);
    api.replies.single.complete(_empty);
    await tester.pump();
    expect(api.pages, [1, 1]);
    api.replies.last.complete(_empty);
    await tester.pump();
    expect(api.pages, [1, 1]);
    expect(app.messages.view.value.loading, isFalse);
  });

  testWidgets('leaving the inbox cancels any follow-up on the shared load', (
    tester,
  ) async {
    await launch(tester, unread: 1);
    await open(tester);
    await close(tester);
    await open(tester);
    await close(tester);
    api.replies.single.complete(_empty);
    await tester.pumpAndSettle();
    expect(api.pages, [1]);
    expect(tester.takeException(), isNull);
  });

  testWidgets('reopening during a first-page load shares the pending request', (
    tester,
  ) async {
    await launch(tester);
    await open(tester);
    await close(tester);
    await open(tester);
    expect(api.pages, [1]);
    api.replies.single.complete(_inbox);
    await tester.pumpAndSettle();
    expect(find.text('New announcement'), findsOneWidget);
  });
}
