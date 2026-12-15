import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';

const _signedIn = UiSnapshot(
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
);

UiMessage _item(int id) => UiMessage(
  id: id,
  title: 'Announcement $id',
  content: 'Text $id',
  category: UiMessageCategory.other,
  severity: UiMessageSeverity.normal,
  read: false,
  deepLink: 'https://example.invalid/news/$id',
  createdAt: '2026-12-10T00:00:00Z',
);

class _Inbox implements RustLibApi {
  final page = Completer<UiMessagePage>();
  final events = Completer<UiEvents>();
  final marked = <int>[];
  final links = <String>[];
  @override
  Future<UiEvents> crateApiNextEvents() => events.future;
  @override
  void crateApiShutdown() => events.complete(const UiEvents(probes: []));
  @override
  bool crateApiOpenUrl({required String url}) {
    links.add(url);
    return true;
  }

  @override
  Future<UiMessagePage> crateApiNotifications({
    required int page,
    required int pageSize,
  }) => this.page.future;
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);

  var write = Completer<void>();
  final unread = <int>[];
  @override
  UiPush crateApiShownPush({required int pushId}) => UiPush(
    messageId: pushId == 0 ? null : pushId,
    message: _item(100 + pushId),
  );
  @override
  Future<void> crateApiMarkNotificationRead({required int id}) {
    marked.add(id);
    return write.future;
  }

  @override
  Future<void> crateApiMarkNotificationUnread({required int id}) async =>
      unread.add(id);
}

void main() {
  late AppState app;
  late _Inbox api;
  setUp(() async {
    api = _Inbox();
    RustLib.initMock(api: api);
    app = AppState(_signedIn);
    api.page.complete(UiMessagePage(items: [_item(1), _item(2)], total: 2));
    await app.messages.reload();
  });
  tearDown(() async {
    app.stop();
    await Future<void>.delayed(Duration.zero);
    RustLib.dispose();
  });
  test('a notification link updates the corresponding inbox row', () async {
    api.write.complete();
    expect(await app.openPush(2), isFalse);
    expect(api.links, [_item(102).deepLink]);
    expect(api.marked, [2]);
    expect(app.pageRequests.value, isNull);
    expect(app.messages.view.value.items.map((m) => m.read), [false, true]);
  });
  test('a broadcast link without an inbox ID only opens the browser', () async {
    expect(await app.openPush(0), isFalse);
    expect(api.links, [_item(100).deepLink]);
    expect(api.marked, isEmpty);
    expect(app.messages.view.value.items.every((item) => !item.read), isTrue);
  });
  test('failure preserves a message that was already read', () async {
    final marking = app.openPush(1);
    await Future<void>.delayed(Duration.zero);
    api.write.complete();
    await marking;
    final second = api.write = Completer<void>();
    final retry = app.openPush(1);
    await Future<void>.delayed(Duration.zero);
    second.completeError(StateError('offline'));
    await retry;
    expect(app.messages.view.value.items.first.read, isTrue);
    expect(app.actionError.value, isNull);
  });
  test('marking an uncached notification still reaches the backend', () async {
    api.write.complete();
    expect(await app.openPush(3), isFalse);
    expect(api.marked, [3]);
    expect(app.messages.view.value.items.map((m) => m.read), [false, false]);
  });
  test('a failed push write restores unread without an in-app error', () async {
    final opening = app.openPush(1);
    await Future<void>.delayed(Duration.zero);
    expect(app.messages.view.value.items.first.read, isTrue);
    api.write.completeError(StateError('offline'));
    expect(await opening, isFalse);
    expect(app.messages.view.value.items.first.read, isFalse);
    expect(app.actionError.value, isNull);
  });
  test('a newer unread action wins over a late push acknowledgement', () async {
    final opening = app.openPush(1);
    await Future<void>.delayed(Duration.zero);
    await app.messages.setRead(app.messages.view.value.items.first, false);
    api.write.complete();
    await opening;
    expect(api.unread, [1]);
    expect(app.messages.view.value.items.first.read, isFalse);
  });
}
