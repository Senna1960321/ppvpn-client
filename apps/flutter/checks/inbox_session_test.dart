import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/phone/messages.dart';
import 'package:ppvpn_flutter/phone/phone.dart';
import 'package:ppvpn_flutter/phone/sign_in.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';

class _InboxApi implements RustLibApi {
  final logout = Completer<void>();
  final single = Completer<void>();
  final all = Completer<void>();
  final marked = <int>[];

  @override
  Future<void> crateApiMarkNotificationRead({required int id}) async => marked.add(id);

  @override
  Future<void> crateApiSignOut() => logout.future;
  @override
  Future<void> crateApiMarkNotificationUnread({required int id}) => single.future;
  @override
  Future<void> crateApiMarkAllNotificationsRead() => all.future;

  final _events = Completer<UiEvents>();
  final replies = <Completer<UiMessagePage>>[];

  @override
  Future<UiEvents> crateApiNextEvents() => _events.future;

  @override
  void crateApiShutdown() => _events.complete(const UiEvents(probes: []));

  @override
  Future<UiMessagePage> crateApiNotifications({required int page, required int pageSize}) {
    final reply = Completer<UiMessagePage>();
    replies.add(reply);
    return reply.future;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

UiSnapshot _snapshot(String? account, {bool restoringName = false, String? team}) => UiSnapshot(
  teamId: team,
  auth: account == null && !restoringName ? UiAuth.signedOut : UiAuth.signedIn,
  accountName: account,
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

UiMessagePage _inbox(String title) => UiMessagePage(
  items: [
    UiMessage(
      id: 42,
      title: title,
      content: 'Body of $title',
      category: UiMessageCategory.other,
      severity: UiMessageSeverity.normal,
      read: true,
      createdAt: '2026-11-08T00:00:00Z',
    ),
  ],
  total: 1,
);

void main() {
  late _InboxApi api;
  late AppState app;

  Future<void> openPhone(WidgetTester tester) async {
    await tester.tap(find.byType(PhoneBell));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.byType(PhoneMessagesPage), findsOneWidget);
  }

  void start(UiSnapshot snapshot) {
    api = _InboxApi();
    RustLib.initMock(api: api);
    app = AppState(snapshot);
    addTearDown(() {
      app.stop();
      RustLib.dispose();
    });
  }

  Future<void> load(UiMessagePage page) async {
    final request = app.messages.reload();
    api.replies.last.complete(page);
    await request;
  }

  test('initial metadata and team selection keep the pending inbox and tap', () async {
    start(_snapshot(null, restoringName: true));
    final first = _inbox('Restored');
    final pending = app.messages.reload();
    app.messages.requestOpen((messageId: 42, push: first.items.single));
    app.snapshot.value = _snapshot('First', team: 'one');
    app.snapshot.value = _snapshot('First', team: 'two');
    api.replies.single.complete(first);
    await pending;
    expect(app.messages.view.value.items.single.title, 'Restored');
    expect(app.messages.takeOpen()?.messageId, 42);
  });

  test('explicit logout discards pending taps before a same-name login', () async {
    start(_snapshot('First'));
    final first = _inbox('First inbox');
    await load(first);
    app.messages.requestOpen((messageId: 42, push: first.items.single));
    app.showPage(WindowPage.messages);
    final pending = app.messages.reload();
    final logout = app.signOut();
    expect(app.messages.view.value.items, isEmpty);
    expect(app.messages.takeOpen(), isNull);
    expect(app.pageRequests.value, isNull);
    api.logout.complete();
    await logout;
    // No intervening snapshot when the pump coalesces the two events.
    await load(_inbox('New inbox'));
    api.replies[1].complete(first);
    await pending;
    expect(app.messages.view.value.items.single.title, 'New inbox');
  });

  test('new rows and errors are independent of late page and read results', () async {
    start(_snapshot('First'));
    await load(UiMessagePage(items: _inbox('First inbox').items, total: 2));
    final more = app.messages.loadMore();
    final single = app.messages.setRead(app.messages.view.value.items.single, false);
    final all = app.messages.markAllRead();
    app.snapshot.value = _snapshot('Second');
    await load(_inbox('New inbox'));
    api.replies[1].completeError(StateError('old page'));
    api.single.completeError(StateError('old message'));
    api.all.completeError(StateError('old bulk'));
    await Future.wait([more, single, all]);
    final view = app.messages.view.value;
    expect(view.items.single.title, 'New inbox');
    expect(view.items.single.read, isTrue);
    expect(view.loadingMore || view.failed || view.hasMore, isFalse);
    expect(app.actionError.value, isNull);
  });

  test('a lookup stops instead of searching the new session for a reused ID', () async {
    start(_snapshot('First'));
    final index = app.messages.locate(42);
    app.snapshot.value = _snapshot('Second');
    await load(_inbox('New inbox'));
    api.replies.first.complete(_inbox('First inbox'));
    expect(await index, isNull);
  });

  Future<void> launch(WidgetTester tester, {bool desktop = false}) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = desktop ? const Size(1080, 800) : const Size(375, 812);
    addTearDown(tester.view.reset);
    start(_snapshot('First'));
    await tester.pumpWidget(PrototypeApp(app: app));
    await tester.pumpAndSettle();
    if (desktop) {
      app.showPage(WindowPage.messages);
      await tester.pump();
    } else {
      await openPhone(tester);
    }
    api.replies.single.complete(_inbox('First inbox'));
    await tester.pumpAndSettle();
    expect(find.text('First inbox'), findsOneWidget);
  }

  testWidgets('a notification during account replacement opens the new inbox', (tester) async {
    await launch(tester);
    app.snapshot.value = _snapshot('Second');
    // The expired route is still active until its deferred removal.
    await app.openMobileMessage(42);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 600));
    expect(api.replies, hasLength(2));
    api.replies.last.complete(_inbox('Second inbox'));
    await tester.pumpAndSettle();
    expect(find.text('First inbox', skipOffstage: false), findsNothing);
    expect(find.text('Second inbox'), findsOneWidget);
    expect(find.byType(PhoneMessagesPage), findsNothing);
    await tester.tap(find.byType(PhoneBack));
    await tester.pumpAndSettle();
    expect(find.byType(PhoneMessagesPage), findsOneWidget);
    expect(find.text('Second inbox'), findsOneWidget);
  }, variant: TargetPlatformVariant({TargetPlatform.android, TargetPlatform.iOS}));

  testWidgets('a deferred phone notification expires with its session', (tester) async {
    await launch(tester);
    app.snapshot.value = _snapshot('Second');
    await app.openMobileMessage(42);
    app.snapshot.value = _snapshot(null);
    await tester.pumpAndSettle();
    expect(api.replies, hasLength(1));
    expect(find.byType(PhoneMessagesPage, skipOffstage: false), findsNothing);
    expect(find.byType(PhoneSignIn), findsOneWidget);
  });

  testWidgets('a new phone login starts with its own inbox request', (tester) async {
    await launch(tester);
    await tester.tap(find.byType(PhoneBack));
    await tester.pumpAndSettle();
    app.snapshot.value = _snapshot(null);
    await tester.pumpAndSettle();
    app.snapshot.value = _snapshot('Second');
    await tester.pumpAndSettle();
    await openPhone(tester);
    expect(find.text('First inbox'), findsNothing);
    expect(api.replies, hasLength(2));
    api.replies.last.complete(_inbox('Second inbox'));
    await tester.pumpAndSettle();
    expect(find.text('Second inbox'), findsOneWidget);
  });

  for (final detail in [false, true]) {
    testWidgets('sign-out dismisses the pushed phone ${detail ? "detail" : "list"}', (tester) async {
      await launch(tester);
      if (detail) {
        await tester.tap(find.text('First inbox'));
        await tester.pumpAndSettle();
        expect(find.byType(PhoneMessagesPage), findsNothing);
        expect(find.text('First inbox'), findsOneWidget);
      }
      app.snapshot.value = _snapshot(null);
      await tester.pumpAndSettle();
      expect(find.text('First inbox'), findsNothing);
      expect(find.byType(PhoneSignIn), findsOneWidget);
      app.snapshot.value = _snapshot('Second');
      await tester.pumpAndSettle();
      expect(find.byType(PhoneBell), findsOneWidget);
      await openPhone(tester);
      api.replies.last.complete(_inbox('Second inbox'));
      await tester.pumpAndSettle();
      expect(find.text('Second inbox'), findsOneWidget);
    }, variant: TargetPlatformVariant({TargetPlatform.android, TargetPlatform.iOS}));
  }

  testWidgets('a failed desktop reload cannot restore another login’s rows', (tester) async {
    await launch(tester, desktop: true);
    app.snapshot.value = _snapshot(null);
    await tester.pumpAndSettle();
    app.snapshot.value = _snapshot('Second');
    await tester.pump();
    expect(api.replies, hasLength(2));
    api.replies.last.completeError(StateError('offline'));
    await tester.pumpAndSettle();
    expect(find.text('First inbox'), findsNothing);
  });

  for (final desktop in [false, true]) {
    testWidgets('direct replacement retires the visible ${desktop ? 'desktop fallback' : 'phone'} detail', (
      tester,
    ) async {
      await launch(tester, desktop: desktop);
      if (desktop) {
        app.messages.requestOpen((messageId: null, push: _inbox('First detail').items.single));
        await tester.pumpAndSettle();
      } else {
        await tester.tap(find.text('First inbox'));
        await tester.pumpAndSettle();
      }
      final label = desktop ? 'First detail' : 'First inbox';
      expect(find.text(label), findsOneWidget);
      app.snapshot.value = _snapshot('Second');
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 600));
      if (desktop) {
        expect(api.replies, hasLength(2));
        api.replies.last.complete(_inbox('Second inbox'));
      }
      await tester.pumpAndSettle();
      expect(find.text(label, skipOffstage: false), findsNothing);
    });
    testWidgets('a lookup completed just after sign-out cannot open its old fallback (desktop=$desktop)', (
      tester,
    ) async {
      await launch(tester, desktop: desktop);
      app.messages.requestOpen((messageId: 87, push: _inbox('Previous fallback').items.single));
      expect(api.replies, hasLength(2));
      app.snapshot.value = _snapshot(null);
      api.replies.last.complete(const UiMessagePage(items: [], total: 0));
      await tester.pumpAndSettle();
      expect(find.text('Previous fallback', skipOffstage: false), findsNothing);
      if (!desktop) expect(find.byType(PhoneSignIn), findsOneWidget);
    });
  }

  for (final (action, target) in [
    ('new notification', 2),
    ('list notification', null),
    ('choose row', 2),
    ('back', null),
    ('back and reopen', 2),
    ('no interaction', 1),
  ]) {
    testWidgets('pending phone notification lookup: $action', (tester) async {
      await launch(tester);
      final page = UiMessagePage(
        items: [
          for (final id in [1, 2])
            UiMessage(
              id: id,
              title: 'Announcement $id',
              content: 'Body $id',
              category: UiMessageCategory.other,
              severity: UiMessageSeverity.normal,
              read: false,
              createdAt: '2026-11-08T00:00:00Z',
            ),
        ],
        total: 2,
      );
      await load(page);
      await tester.pumpAndSettle();
      await app.openMobileMessage(1);
      await tester.pump();
      expect(app.messages.view.value.loading, isTrue);
      switch (action) {
        case 'new notification':
          await app.openMobileMessage(2);
        case 'list notification':
          await app.openMobileMessage(null);
        case 'choose row':
          await tester.tap(find.text('Announcement 2'));
        case 'back' || 'back and reopen':
          await tester.tap(find.byType(PhoneBack));
          await tester.pump();
          if (action == 'back and reopen') await app.openMobileMessage(2);
      }
      await tester.pump();
      api.replies.last.complete(page);
      await tester.pumpAndSettle();
      expect(api.marked, [if (target != null) target]);
      if (target != null) {
        expect(find.text('Announcement $target'), findsOneWidget);
        await tester.tap(find.byType(PhoneBack));
        await tester.pumpAndSettle();
      }
      if (action == 'back') {
        expect(find.byType(PhoneBell), findsOneWidget);
      } else {
        expect(find.byType(PhoneMessagesPage), findsOneWidget);
        expect(find.text('Announcement 1'), findsOneWidget);
        expect(find.text('Announcement 2'), findsOneWidget);
      }
    });
  }

  testWidgets('a locate returning after leaving the inbox cannot reopen its detail', (tester) async {
    await launch(tester);
    app.messages.requestOpen((messageId: 87, push: _inbox('Late fallback').items.single));
    expect(api.replies, hasLength(2));
    await tester.tap(find.byType(PhoneBack));
    await tester.pumpAndSettle();
    expect(find.byType(PhoneMessagesPage), findsNothing);
    api.replies.last.complete(const UiMessagePage(items: [], total: 0));
    await tester.pumpAndSettle();
    expect(tester.takeException(), isNull);
    expect(find.text('Late fallback', skipOffstage: false), findsNothing);
    expect(find.byType(PhoneBell), findsOneWidget);
  });

  for (final cancel in [true, false]) {
    testWidgets(
      'account change during a swipe hides the detail and releases the navigator (cancel=$cancel)',
      (tester) async {
        await launch(tester);
        await tester.tap(find.text('First inbox'));
        await tester.pumpAndSettle();
        final nav = Navigator.of(tester.element(find.text('First inbox')));
        final swipe = await tester.startGesture(const Offset(1, 231));
        await swipe.moveBy(const Offset(28, 0));
        await tester.pump(const Duration(milliseconds: 120));
        await swipe.moveBy(Offset(cancel ? 64 : 236, 0));
        await tester.pump(const Duration(milliseconds: 270));
        await swipe.up();
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 18));
        expect(nav.userGestureInProgress, isTrue);
        app.snapshot.value = _snapshot('Second');
        await tester.pump();
        expect(find.text('First inbox', skipOffstage: false), findsNothing);
        await tester.pumpAndSettle();
        expect(nav.userGestureInProgress, isFalse);
        expect(nav.canPop(), isFalse);
        await openPhone(tester);
        api.replies.last.complete(_inbox('Second inbox'));
        await tester.pumpAndSettle();
        expect(find.text('Second inbox'), findsOneWidget);
      },
      variant: TargetPlatformVariant.only(TargetPlatform.iOS),
    );
  }

  testWidgets('releasing the bell after sign-out cannot open another list', (tester) async {
    await launch(tester);
    await tester.tap(find.byType(PhoneBack));
    await tester.pumpAndSettle();
    final down = await tester.startGesture(tester.getCenter(find.byType(PhoneBell)));
    await tester.pump(const Duration(milliseconds: 60));
    app.snapshot.value = _snapshot(null);
    await down.up();
    await tester.pumpAndSettle();
    expect(api.replies, hasLength(1));
    expect(find.byType(PhoneSignIn), findsOneWidget);
  });

  testWidgets('unrelated pushed pages stay open when the inbox is retired', (tester) async {
    await launch(tester);
    final context = tester.element(find.text('First inbox'));
    final nav = Navigator.of(context);
    unawaited(pushPhonePage<void>(context, const Center(child: Text('Other page'))));
    await tester.pumpAndSettle();
    app.snapshot.value = _snapshot('Second');
    await tester.pumpAndSettle();
    expect(find.text('Other page'), findsOneWidget);
    expect(find.text('First inbox', skipOffstage: false), findsNothing);
    nav.pop();
    await tester.pumpAndSettle();
    expect(nav.canPop(), isFalse);
  });
}
