import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/messages_state.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';

UiMessage message(int id, {bool read = false, String title = 'original'}) =>
    UiMessage(
      id: id,
      title: title,
      content: 'message $id',
      category: UiMessageCategory.other,
      severity: UiMessageSeverity.normal,
      deepLink: 'https://example.com/details',
      read: read,
      createdAt: '2026-11-08T00:00:00Z',
    );

class FakeApi implements RustLibApi {
  final links = <String>[];
  final all = <Completer<void>>[];
  final single = <({int id, bool read, Completer<void> response})>[];
  final pages = <int>[];
  Completer<UiMessagePage>? delayed;
  bool failLoad = false;
  bool refreshed = false;

  @override
  bool crateApiOpenUrl({required String url}) {
    links.add(url);
    return true;
  }

  @override
  Future<UiMessagePage> crateApiNotifications({
    required int page,
    required int pageSize,
  }) async {
    pages.add(page);
    if (delayed case final reply?) {
      delayed = null;
      return reply.future;
    }
    if (failLoad) throw StateError('load failed');
    return UiMessagePage(
      items: page > 2
          ? []
          : List.generate(
              20,
              (index) => message(
                (page - 1) * 20 + index + 1,
                read: refreshed,
                title: refreshed ? 'refreshed' : 'original',
              ),
            ),
      total: 40,
    );
  }

  @override
  Future<void> crateApiMarkAllNotificationsRead() {
    final response = Completer<void>();
    all.add(response);
    return response.future;
  }

  Future<void> _single(int id, bool read) {
    final response = Completer<void>();
    single.add((id: id, read: read, response: response));
    return response.future;
  }

  @override
  Future<void> crateApiMarkNotificationRead({required int id}) =>
      _single(id, true);

  @override
  Future<void> crateApiMarkNotificationUnread({required int id}) =>
      _single(id, false);

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

Future<void> fail(Completer<void> response, Future<void> operation) async {
  response.completeError(StateError('mark failed'));
  await operation;
}

Future<void> succeed(Completer<void> response, Future<void> operation) async {
  response.complete();
  await operation;
}

UiMessagePage pageOf(
  Iterable<int> ids, {
  required int total,
  bool read = false,
  String title = 'updated',
}) => UiMessagePage(
  items: [for (final id in ids) message(id, read: read, title: title)],
  total: total,
);

void main() {
  late FakeApi api;
  late MessagesState messages;
  late List<String> errors;

  setUp(() {
    api = FakeApi();
    RustLib.initMock(api: api);
    errors = [];
    messages = MessagesState(fixed: false, onError: errors.add);
  });

  tearDown(RustLib.dispose);

  test(
    'failed mark-all preserves new pages and their pagination position',
    () async {
      await messages.reload();
      final marking = messages.markAllRead();
      await messages.loadMore();
      expect(messages.view.value.items, hasLength(40));
      await fail(api.all.single, marking);
      expect(
        messages.view.value.items.map((item) => item.id),
        List.generate(40, (i) => i + 1),
      );
      expect(messages.view.value.items.every((item) => !item.read), isTrue);
      await messages.loadMore();
      expect(api.pages, [1, 2]);
      expect(messages.view.value.total, 40);
      expect(messages.view.value.hasMore, isFalse);
      expect(errors, hasLength(1));
    },
  );

  test(
    'a reload with the same IDs supersedes an older mark-all rollback',
    () async {
      await messages.reload();
      final marking = messages.markAllRead();
      api.refreshed = true;
      await messages.reload();
      await fail(api.all.single, marking);
      expect(
        messages.view.value.items.every(
          (item) => item.title == 'refreshed' && item.read,
        ),
        isTrue,
      );
    },
  );

  test('a failed reload still lets a pending read change roll back', () async {
    await messages.reload();
    final marking = messages.markAllRead();
    api.failLoad = true;
    await messages.reload();
    await fail(api.all.single, marking);
    expect(messages.view.value.failed, isTrue);
    expect(messages.view.value.items.every((item) => !item.read), isTrue);
  });

  test(
    'a later successful mark-all survives an older failed mark-all',
    () async {
      await messages.reload();
      final first = messages.markAllRead();
      final second = messages.markAllRead();
      await succeed(api.all[1], second);
      await fail(api.all[0], first);
      expect(messages.view.value.items.every((item) => item.read), isTrue);
    },
  );

  for (final firstFailsFirst in [true, false]) {
    test(
      'two failed mark-all calls restore the baseline, first failure first=$firstFailsFirst',
      () async {
        await messages.reload();
        final first = messages.markAllRead();
        final second = messages.markAllRead();
        if (firstFailsFirst) {
          await fail(api.all[0], first);
          expect(messages.view.value.items.every((item) => item.read), isTrue);
          await fail(api.all[1], second);
        } else {
          await fail(api.all[1], second);
          expect(messages.view.value.items.every((item) => item.read), isTrue);
          await fail(api.all[0], first);
        }
        expect(messages.view.value.items.every((item) => !item.read), isTrue);
      },
    );
  }

  test('failed single and bulk changes restore the baseline in user operation order', () async {
    await messages.reload();
    final bulk = messages.markAllRead();
    final single = messages.setRead(messages.view.value.items.first, false);
    await fail(api.all.single, bulk);
    expect(messages.view.value.items.first.read, isFalse);
    await fail(api.single.single.response, single);
    expect(messages.view.value.items.first.read, isFalse);
  });

  test(
    'later successful single changes survive an earlier bulk rollback',
    () async {
      await messages.reload();
      final bulk = messages.markAllRead();
      final unread = messages.setRead(messages.view.value.items.first, false);
      await succeed(api.single[0].response, unread);
      final read = messages.setRead(messages.view.value.items.first, true);
      await succeed(api.single[1].response, read);
      await fail(api.all.single, bulk);
      expect(messages.view.value.items.first.read, isTrue);
      expect(
        messages.view.value.items.skip(1).every((item) => !item.read),
        isTrue,
      );
    },
  );

  test(
    'a successful earlier change is the baseline for a later failed change',
    () async {
      await messages.reload();
      final bulk = messages.markAllRead();
      final single = messages.setRead(messages.view.value.items.first, false);
      await succeed(api.all.single, bulk);
      expect(messages.view.value.items.first.read, isFalse);
      await fail(api.single.single.response, single);
      expect(messages.view.value.items.every((item) => item.read), isTrue);
    },
  );

  test('old completions do not replace changes made after a reload', () async {
    await messages.reload();
    final old = messages.markAllRead();
    api.refreshed = true;
    await messages.reload();
    final current = messages.setRead(messages.view.value.items.first, false);
    await fail(api.all.single, old);
    expect(messages.view.value.items.first.title, 'refreshed');
    expect(messages.view.value.items.first.read, isFalse);
    await fail(api.single.single.response, current);
    expect(messages.view.value.items.first.read, isTrue);
  });

  test('successful mark-all keeps later pages and a subsequent rollback uses its result', () async {
    await messages.reload();
    final bulk = messages.markAllRead();
    await messages.loadMore();
    await succeed(api.all.single, bulk);
    expect(messages.view.value.items, hasLength(40));
    final single = messages.setRead(messages.view.value.items.first, false);
    await fail(api.single.single.response, single);
    expect(messages.view.value.items.first.read, isTrue);
    expect(messages.view.value.items.last.read, isFalse);
  });

  test(
    'a notification outside the loaded list still sends its read action',
    () async {
      final marking = messages.setRead(message(99), true);
      expect(api.single.single.id, 99);
      expect(api.single.single.read, isTrue);
      await succeed(api.single.single.response, marking);
      expect(messages.view.value.items, isEmpty);
    },
  );

  test(
    'opening a link after reading the message sends no duplicate read',
    () async {
      await messages.reload();
      final original = messages.view.value.items.first;
      final reading = messages.setRead(original, true);
      await succeed(api.single.single.response, reading);
      messages.openLink(original);
      expect(api.links, [original.deepLink]);
      expect(api.single, hasLength(1));
    },
  );

  test('fixed sample read changes stay local', () async {
    final sample = MessagesState(fixed: true, onError: errors.add);
    sample.view.value = MessagesView(
      items: [message(1)],
      total: 1,
      loaded: true,
    );
    await sample.markAllRead();
    await sample.setRead(sample.view.value.items.single, false);
    expect(sample.view.value.items.single.read, isFalse);
    expect(api.all, isEmpty);
    expect(api.single, isEmpty);
  });

  Future<void> load(UiMessagePage page, {bool more = false}) async {
    api.delayed = Completer<UiMessagePage>()..complete(page);
    await (more ? messages.loadMore() : messages.reload());
  }

  for (final action in ['read', 'unread', 'all']) {
    for (final writeFirst in [true, false]) {
      test(
        'a prior refresh keeps a later $action action, write finishes first=$writeFirst',
        () async {
          final original = action == 'unread';
          await load(pageOf([1], total: 1, read: original, title: 'old'));
          final replyPage = api.delayed = Completer<UiMessagePage>();
          final refresh = messages.reload();
          final write = action == 'all'
              ? messages.markAllRead()
              : messages.setRead(messages.view.value.items.single, !original);
          final reply = action == 'all'
              ? api.all.single
              : api.single.single.response;
          if (writeFirst) await succeed(reply, write);
          // Another row arrived. It was not part of this user action.
          replyPage.complete(pageOf([2, 1], total: 2, read: original));
          await refresh;
          if (!writeFirst) await succeed(reply, write);
          final items = messages.view.value.items;
          expect(items.map((m) => m.id), [2, 1]);
          expect(items.last.title, 'updated');
          expect(items.first.read, original);
          expect(items.last.read, !original);
          expect(errors, isEmpty);
        },
      );
    }
  }

  test('mark-all during refresh covers a previously paged row now on page one, not newly loaded pages', () async {
    final ids = List.generate(40, (i) => 40 - i);
    await load(pageOf(ids.take(20), total: 40));
    await load(pageOf(ids.skip(20), total: 40), more: true);
    final replyPage = api.delayed = Completer<UiMessagePage>();
    final refresh = messages.reload();
    final write = messages.markAllRead();
    await succeed(api.all.single, write);
    // A row was removed, so the last row of the refreshed page is now 20.
    replyPage.complete(pageOf(ids.skip(1).take(20), total: 39));
    await refresh;
    final pageOne = messages.view.value;
    await load(pageOf(ids.skip(21), total: 39), more: true);
    expect(api.pages, [1, 2, 1, 2]);
    expect(messages.view.value.hasMore, isFalse);
    expect(messages.view.value.items.map((m) => m.id), ids.skip(1));
    expect(messages.view.value.items.last.read, isFalse);
    expect(pageOne.items.last.id, 20);
    expect(pageOne.items.where((m) => !m.read), isEmpty);
  });

  test('a failed newer write falls back to refreshed read state', () async {
    await load(pageOf([1], total: 1, title: 'old'));
    final replyPage = api.delayed = Completer<UiMessagePage>();
    final refresh = messages.reload();
    final write = messages.setRead(messages.view.value.items.single, true);
    replyPage.complete(pageOf([1], total: 1, read: true));
    await refresh;
    await fail(api.single.single.response, write);
    expect(messages.view.value.items.single.read, isTrue);
    expect(messages.view.value.items.single.title, 'updated');
    expect(errors, hasLength(1));
  });

  test('an older response cannot discard the rollback baseline of a later pending unread', () async {
    await load(pageOf([1], total: 1));
    final replyPage = api.delayed = Completer<UiMessagePage>();
    final refresh = messages.reload();
    final all = messages.markAllRead();
    await succeed(api.all.single, all);
    final unread = messages.setRead(messages.view.value.items.single, false);
    replyPage.complete(pageOf([1], total: 1));
    await refresh;
    expect(messages.view.value.items.single.read, isFalse);
    await fail(api.single.single.response, unread);
    expect(messages.view.value.items.single.read, isTrue);
    expect(errors, hasLength(1));
  });

  test(
    'only actions begun after the refresh override its rollback state',
    () async {
      await load(pageOf([1], total: 1));
      final old = messages.markAllRead();
      final replyPage = api.delayed = Completer<UiMessagePage>();
      final refresh = messages.reload();
      final later = messages.setRead(messages.view.value.items.single, false);
      await succeed(api.all.single, old);
      replyPage.complete(pageOf([1], total: 1));
      await refresh;
      await fail(api.single.single.response, later);
      expect(messages.view.value.items.single.read, isFalse);
      expect(errors, hasLength(1));
    },
  );

  test('a subsequent refresh remains authoritative after a write', () async {
    await load(pageOf([1], total: 1));
    final replyPage = api.delayed = Completer<UiMessagePage>();
    final refresh = messages.reload();
    final mark = messages.markAllRead();
    await succeed(api.all.single, mark);
    replyPage.complete(pageOf([1], total: 1));
    await refresh;
    await load(pageOf([1], total: 1, title: 'newest'));
    expect(messages.view.value.items.single.read, isFalse);
    expect(messages.view.value.items.single.title, 'newest');
  });

  for (final more in [false, true]) {
    for (final writeFirst in [false, true]) {
      test(
        'a push read survives an older uncached page (more=$more, writeFirst=$writeFirst)',
        () async {
          if (more) await messages.reload();
          final reply = api.delayed = Completer<UiMessagePage>();
          final fetching = more ? messages.loadMore() : messages.reload();
          final marking = messages.markLinkedPushRead(21);
          final response = api.single.single.response;
          if (writeFirst) await succeed(response, marking);
          reply.complete(pageOf([21, 22], total: 22));
          await fetching;
          expect(
            messages.view.value.items.where((m) => m.read).map((m) => m.id),
            [21],
          );
          if (!writeFirst) await succeed(response, marking);
          expect(
            messages.view.value.items.firstWhere((m) => m.id == 21).read,
            isTrue,
          );
          await load(pageOf([21], total: 1));
          expect(messages.view.value.items.single.read, isFalse);
        },
      );
    }
  }

  for (final wasRead in [false, true]) {
    test(
      'a failed push restores the incoming flag (wasRead=$wasRead)',
      () async {
        final reply = api.delayed = Completer<UiMessagePage>();
        final fetching = messages.reload();
        final marking = messages.markLinkedPushRead(21);
        reply.complete(pageOf([21], total: 1, read: wasRead));
        await fetching;
        expect(messages.view.value.items.single.read, isTrue);
        final failed = expectLater(marking, throwsStateError);
        api.single.single.response.completeError(StateError('offline'));
        await failed;
        expect(messages.view.value.items.single.read, wasRead);
      },
    );
  }

  test(
    'an uncached push read cannot follow the same ID to another session',
    () async {
      final reply = api.delayed = Completer<UiMessagePage>();
      final fetching = messages.reload();
      final marking = messages.markLinkedPushRead(21);
      messages.reset();
      await load(pageOf([21], total: 1));
      await succeed(api.single.single.response, marking);
      reply.complete(pageOf([21], total: 1, read: true));
      await fetching;
      expect(messages.view.value.items.single.read, isFalse);
    },
  );
}
