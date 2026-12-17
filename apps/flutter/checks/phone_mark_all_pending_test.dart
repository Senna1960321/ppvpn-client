import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/phone/phone.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/widgets.dart' show Button;

class _Inbox implements RustLibApi {
  final events = Completer<UiEvents>();
  final calls = <Completer<void>>[];
  @override
  Future<UiEvents> crateApiNextEvents() => events.future;
  @override
  void crateApiShutdown() => events.complete(const UiEvents(probes: []));
  @override
  Future<UiMessagePage> crateApiNotifications({
    required int page,
    required int pageSize,
  }) async => const UiMessagePage(
    items: [
      UiMessage(
        id: 42,
        title: 'Status',
        content: 'Hello',
        category: UiMessageCategory.other,
        severity: UiMessageSeverity.normal,
        read: false,
        createdAt: '2026-12-10T00:00:00Z',
      ),
    ],
    total: 1,
  );
  @override
  Future<void> crateApiMarkAllNotificationsRead() {
    final call = Completer<void>();
    calls.add(call);
    return call.future;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

UiSnapshot _snapshot(String name) => UiSnapshot(
  auth: UiAuth.signedIn,
  accountName: name,
  profile: UiProfile.ready,
  profilePrevious: false,
  phase: UiPhase.off,
  standardReady: true,
  unread: 1,
  routingMode: UiRoutingMode.rules,
  serviceInstalled: false,
  connectionMode: UiConnectionMode.compatible,
  canTakeOver: false,
  suggestCompatible: false,
  apiUnreachable: false,
);

void main() {
  late Finder all;
  late AppState app;
  late _Inbox api;

  Future<void> open(WidgetTester tester) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(390, 844);
    addTearDown(tester.view.reset);
    final previous = Settings.language.value;
    Settings.language.value = UiLanguage.english;
    all = find.text(S.current('markAllRead'));
    samplePage = 'settings';
    addTearDown(() {
      Settings.language.value = previous;
      samplePage = null;
    });

    api = _Inbox();
    RustLib.initMock(api: api);
    addTearDown(RustLib.dispose);
    app = AppState(_snapshot('First'));
    addTearDown(app.stop);
    await tester.pumpWidget(PrototypeApp(app: app));
    await tester.pumpAndSettle();
    await tester.tap(find.byType(PhoneBell));
    await tester.pumpAndSettle();
  }

  testWidgets(
    'a pending bulk action blocks repeat taps and permits retry on failure',
    (tester) async {
      await open(tester);
      await tester.tap(all);
      await tester.tap(all);
      await tester.pumpAndSettle();
      expect(app.messages.view.value.items.single.read, isTrue);
      expect(app.snapshot.value.unread, 1);
      await tester.tap(all, warnIfMissed: false);
      await tester.pumpAndSettle();
      expect(api.calls, hasLength(1));
      final action = find.ancestor(of: all, matching: find.byType(Button));
      expect(tester.widget<Button>(action).onPress, isNull);
      api.calls.single.completeError(StateError('not saved'));
      await tester.pumpAndSettle();
      expect(app.messages.view.value.items.single.read, isFalse);
      await tester.tap(all);
      await tester.pumpAndSettle();
      expect(api.calls, hasLength(2));
      await tester.tap(find.byType(PhoneBack));
      await tester.pumpAndSettle();
      api.calls.last.complete();
      await tester.pumpAndSettle();
      expect(app.messages.view.value.items.single.read, isTrue);
    },
  );

  testWidgets(
    'a pending write follows a reopened inbox but not a new account',
    (tester) async {
      await open(tester);
      await tester.tap(all);
      await tester.pumpAndSettle();
      await tester.tap(find.byType(PhoneBack));
      await tester.pumpAndSettle();
      await tester.tap(find.byType(PhoneBell));
      await tester.pumpAndSettle();
      await tester.tap(all, warnIfMissed: false);
      expect(api.calls, hasLength(1));
      app.snapshot.value = _snapshot('Second');
      await tester.pumpAndSettle();
      await tester.tap(find.byType(PhoneBell));
      await tester.pumpAndSettle();
      await tester.tap(all);
      await tester.pumpAndSettle();
      expect(api.calls, hasLength(2));
      api.calls.first.complete();
      await tester.pumpAndSettle();
      await tester.tap(all, warnIfMissed: false);
      expect(api.calls, hasLength(2));
      api.calls.last.complete();
      await tester.pumpAndSettle();
    },
  );
}
