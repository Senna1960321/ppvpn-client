import 'dart:async';
import 'dart:ui' show PointerDeviceKind;

import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/messages_state.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';
import 'package:ppvpn_flutter/widgets.dart' show Button;

class _Inbox implements RustLibApi {
  final events = Completer<UiEvents>();
  final pages = <Completer<UiMessagePage>>[];
  final writes = <Completer<void>>[];

  @override
  Future<UiEvents> crateApiNextEvents() => events.future;
  @override
  void crateApiShutdown() => events.complete(const UiEvents(probes: []));
  @override
  Future<UiMessagePage> crateApiNotifications({
    required int page,
    required int pageSize,
  }) {
    final response = Completer<UiMessagePage>();
    pages.add(response);
    return response.future;
  }

  @override
  Future<void> crateApiMarkAllNotificationsRead() {
    final response = Completer<void>();
    writes.add(response);
    return response.future;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  const row = UiMessage(
    id: 1,
    title: 'First',
    content: 'Body',
    category: UiMessageCategory.other,
    severity: UiMessageSeverity.normal,
    read: false,
    createdAt: '2026-12-10T00:00:00Z',
  );
  const page = UiMessagePage(items: [row], total: 1);
  const empty = UiMessagePage(items: [], total: 0);
  late AppState app;
  late _Inbox api;

  Future<void> open(WidgetTester tester, {int unread = 1}) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = Tokens.windowSize;
    addTearDown(tester.view.reset);
    final previous = samplePage;
    final language = Settings.language.value;
    Settings.language.value = UiLanguage.english;
    samplePage = 'messages';
    api = _Inbox();
    RustLib.initMock(api: api);
    app = AppState(
      UiSnapshot(
        auth: UiAuth.signedIn,
        accountName: 'First',
        profile: UiProfile.ready,
        profilePrevious: false,
        phase: UiPhase.off,
        standardReady: true,
        unread: unread,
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
      samplePage = previous;
      Settings.language.value = language;
    });
    await tester.pumpWidget(PrototypeApp(app: app));
    await tester.pump(const Duration(milliseconds: 400));
  }

  testWidgets('desktop first-load failure cannot announce All read', (
    tester,
  ) async {
    await open(tester, unread: 0);
    api.pages.single.completeError(StateError('fixture load error'));
    await tester.pumpAndSettle();
    final s = S.current;
    expect(find.text(s('msgErrT')), findsOneWidget);
    expect(find.text(s('allRead')), findsNothing);
    await tester.tap(find.text(s('retry')));
    await tester.pump();
    expect(find.text(s('allRead')), findsNothing);
    api.pages.last.complete(empty);
    await tester.pumpAndSettle();
    expect(find.text(s('msgEmptyT')), findsOneWidget);
    expect(find.text(s('msgErrT')), findsNothing);
  });

  Button bulk(WidgetTester tester) => tester.widget<Button>(
    find.ancestor(
      of: find.text(S.current('markAllRead')),
      matching: find.byType(Button),
    ),
  );

  testWidgets('desktop empty response cannot offer a bulk read for a badge', (
    tester,
  ) async {
    await open(tester);
    api.pages.single.complete(empty);
    await tester.pumpAndSettle();
    expect(bulk(tester).onPress, isNull);
  });

  testWidgets(
    'pending bulk read follows a reopened desktop inbox until failure',
    (tester) async {
      await open(tester);
      api.pages.single.complete(page);
      await tester.pumpAndSettle();
      final target = find.text(S.current('markAllRead'));
      await tester.tap(target);
      await tester.pumpAndSettle();
      expect(bulk(tester).onPress, isNull);

      app.showPage(WindowPage.settings);
      await tester.pumpAndSettle();
      app.showPage(WindowPage.messages);
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      expect(api.pages, hasLength(2));
      api.pages.last.complete(page);
      await tester.pumpAndSettle();
      expect(bulk(tester).onPress, isNull);

      api.writes.single.completeError(StateError('fixture write error'));
      await tester.pumpAndSettle();
      expect(bulk(tester).onPress, isNotNull);
      await tester.tap(target);
      expect(api.writes, hasLength(2));
      api.writes.last.complete();
      await tester.pumpAndSettle();
    },
  );

  for (final change in ['same', 'removed', 'account', 'repeat']) {
    testWidgets('desktop bulk press after $change', (tester) async {
      await open(tester);
      api.pages.single.complete(page);
      await tester.pumpAndSettle();
      final target = find.text(S.current('markAllRead'));
      final press = await tester.startGesture(
        tester.getCenter(target),
        kind: PointerDeviceKind.mouse,
      );
      await tester.pump(const Duration(milliseconds: 120));
      if (change == 'account') {
        app.messages.reset();
        app.messages.view.value = const MessagesView(
          items: [row],
          total: 1,
          loaded: true,
        );
      }
      if (change == 'removed') {
        final refresh = app.messages.reload();
        api.pages.last.complete(empty);
        await refresh;
      }
      await press.up();
      if (change == 'repeat') await tester.tap(target);
      final count = api.writes.length;
      for (final write in api.writes) {
        write.complete();
      }
      await tester.pumpAndSettle();
      expect(count, change == 'same' || change == 'repeat' ? 1 : 0);
    });
  }
}
