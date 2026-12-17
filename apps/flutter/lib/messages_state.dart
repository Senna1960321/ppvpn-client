// The message center's list (#401): pages of [MessagesState.pageSize]
// from the client, newest first. Kept while the app runs, so the page
// reopens on what it showed and a failed reload keeps the list. A read
// state change shows at once and goes back if the call fails. The unread
// count is the snapshot's (the server's total), not counted here. A
// notification click asks the page to open its message ([requestOpen]).

import 'dart:async';

import 'package:flutter/foundation.dart';

import 'links.dart';
import 'src/rust/api.dart' as rust;

/// What the message center shows.
class MessagesView {
  const MessagesView({
    this.items = const [],
    this.total = 0,
    this.loaded = false,
    this.loading = false,
    this.loadingMore = false,
    this.failed = false,
  });

  /// Loaded so far, newest first.
  final List<rust.UiMessage> items;

  /// All messages of the account.
  final int total;

  /// A page arrived at least once: until then the skeleton shows.
  final bool loaded;

  /// The first page is being (re)loaded.
  final bool loading;
  final bool loadingMore;

  /// The latest load failed: the error banner shows.
  final bool failed;

  bool get hasMore => items.length < total;

  MessagesView copyWith({
    List<rust.UiMessage>? items,
    int? total,
    bool? loaded,
    bool? loading,
    bool? loadingMore,
    bool? failed,
  }) => MessagesView(
    items: items ?? this.items,
    total: total ?? this.total,
    loaded: loaded ?? this.loaded,
    loading: loading ?? this.loading,
    loadingMore: loadingMore ?? this.loadingMore,
    failed: failed ?? this.failed,
  );
}

/// What a notification click opens: inbox message [messageId], else (or
/// when the inbox does not have it) the push itself, read-only.
typedef OpenRequest = ({int? messageId, rust.UiMessage push});

class _ReadChanges {
  _ReadChanges(this.confirmed);

  bool confirmed;
  int confirmedOperation = 0;
  final pending = <({int operation, bool read})>[];

  bool finish(int operation, bool succeeded) {
    final index = pending.indexWhere((change) => change.operation == operation);
    if (index < 0) return false;
    if (succeeded) {
      // A later successful user action supersedes earlier actions even
      // when their requests complete afterwards. Later pending actions
      // still win; if they fail, this becomes their rollback baseline.
      confirmed = pending[index].read;
      confirmedOperation = operation;
      pending.removeRange(0, index + 1);
    } else {
      pending.removeAt(index);
    }
    return true;
  }
}

class MessagesState {
  MessagesState({required this.fixed, required this.onError});

  static const pageSize = 20;

  /// The most pages [locate] reads (as the native apps).
  static const searchPages = 10;

  /// Sample data with no client behind it (sample.dart): nothing is
  /// loaded, read changes stay local, links do not open.
  final bool fixed;

  /// A read change failed (the message went back).
  final void Function(String error) onError;

  final ValueNotifier<MessagesView> view = ValueNotifier(const MessagesView());

  int _pages = 0;

  // A reload replaces pages within a session. Ending the session must
  // also retire pushed routes, read callbacks and notification lookups.
  final _session = ValueNotifier(0);
  ValueListenable<int> get session => _session;

  void reset() {
    _generation++;
    _pages = 0;
    _failedMore = false;
    _reloading = null;
    _loadingMore = null;
    _openRequest = null;
    _incomingReads.clear();
    _readChanges = Expando<_ReadChanges>();
    _session.value++;
    view.value = const MessagesView();
  }

  /// Bumped by [reload]: answers to an older load are dropped.
  int _generation = 0;

  // Follow the visible message objects, not just their IDs: a refreshed
  // message (or another account's inbox) must not inherit old rollbacks.
  // Expando does not retain messages after the list is cleared/replaced.
  var _readChanges = Expando<_ReadChanges>();
  int _readOperation = 0;

  // An external click may target a row that has no object yet. Only
  // the page already in flight can predate such a write.
  final _incomingReads = <int, _ReadChanges>{};

  /// The failed load was a further page (retry loads it again).
  bool _failedMore = false;

  /// The loads in flight, for [locate] to wait on.
  Future<void>? _reloading;
  Future<void>? _loadingMore;

  OpenRequest? _openRequest;

  /// Counts the notification clicks' requests; the page takes the latest
  /// with [takeOpen].
  final ValueNotifier<int> openRequests = ValueNotifier(0);

  void requestOpen(OpenRequest request) {
    _openRequest = request;
    openRequests.value++;
  }

  /// The latest request, once.
  OpenRequest? takeOpen() {
    final request = _openRequest;
    _openRequest = null;
    return request;
  }

  /// Inbox message [id]'s index in the list: the first page loaded again
  /// (or the load in flight), then further pages, at most [searchPages].
  /// Null when it is not there or a load fails.
  Future<int?> locate(int id) async {
    if (fixed) return null;
    final account = session.value;
    final reloading = _reloading;
    await (view.value.loading && reloading != null ? reloading : reload());
    for (var pages = 1; ; pages++) {
      if (account != session.value) return null;
      final current = view.value;
      final index = current.items.indexWhere((message) => message.id == id);
      if (index >= 0) return index;
      if (current.failed || !current.hasMore || pages >= searchPages) return null;
      await loadMore();
    }
  }

  /// Loads the first page again; the list stays while it loads.
  Future<void> reload() => _reloading = _reload();

  Future<void> _reload() async {
    if (fixed) return;
    final generation = ++_generation;
    _incomingReads.clear();
    final operationAtStart = _readOperation;
    view.value = view.value.copyWith(loading: true, loadingMore: false, failed: false);
    try {
      final page = await rust.notifications(page: 1, pageSize: pageSize);
      if (generation != _generation) return;
      _pages = 1;
      final items = _refreshedItems(page.items, operationAtStart);
      _incomingReads.clear();
      view.value = MessagesView(items: items, total: page.total, loaded: true);
    } catch (error) {
      if (generation != _generation) return;
      debugPrint('notifications: $error');
      _incomingReads.clear();
      _failedMore = false;
      view.value = view.value.copyWith(loading: false, failed: true);
    }
  }

  // The old rows stay interactive during a refresh. A page supersedes
  // earlier writes, but not choices made after its request started.
  List<rust.UiMessage> _refreshedItems(List<rust.UiMessage> items, int operationAtStart) {
    final previous = _readChanges;
    _readChanges = Expando<_ReadChanges>();
    if (operationAtStart == _readOperation) return items;

    // Match only within this accepted reload. Keep the new row's content
    // and use its read flag for rollback unless a newer write succeeded.
    final byId = {
      for (final row in view.value.items)
        if (previous[row] case final changes?) row.id: changes,
    };
    return items.map((row) {
      final old = byId[row.id];
      if (old == null) return _incomingRow(row);
      final baseline = old.confirmedOperation > operationAtStart ? old.confirmed : row.read;
      final changes = _ReadChanges(baseline)
        ..pending.addAll(old.pending.where((change) => change.operation > operationAtStart));
      return _applyRead(row, changes);
    }).toList();
  }

  rust.UiMessage _incomingRow(rust.UiMessage row) {
    final changes = _incomingReads[row.id];
    if (changes == null) return row;
    if (changes.confirmedOperation == 0) changes.confirmed = row.read;
    return _applyRead(row, changes);
  }

  /// The next page, when there is one and nothing else loads (the one
  /// loading, when that is the next page). Not after a failure (the list's
  /// end would ask again at once): [retry] does.
  Future<void> loadMore() {
    final current = view.value;
    if (current.loadingMore) return _loadingMore ?? Future.value();
    if (fixed || !current.loaded || current.loading || current.failed || !current.hasMore) {
      return Future.value();
    }
    return _loadingMore = _loadMore(current);
  }

  Future<void> _loadMore(MessagesView current) async {
    final generation = _generation;
    view.value = current.copyWith(loadingMore: true);
    try {
      final page = await rust.notifications(page: _pages + 1, pageSize: pageSize);
      if (generation != _generation) return;
      _pages++;
      // New messages shift the pages: skip what is already shown.
      final shown = {for (final message in view.value.items) message.id};
      final items = [
        ...view.value.items,
        for (final row in page.items)
          if (!shown.contains(row.id)) _incomingRow(row),
      ];
      _incomingReads.clear();
      view.value = view.value.copyWith(
        items: items,
        // An empty page: the total was stale, stop asking.
        total: page.items.isEmpty ? items.length : page.total,
        loadingMore: false,
      );
    } catch (error) {
      if (generation != _generation) return;
      debugPrint('notifications: $error');
      _incomingReads.clear();
      _failedMore = true;
      view.value = view.value.copyWith(loadingMore: false, failed: true);
    }
  }

  /// 「重试」 on the error banner.
  Future<void> retry() {
    if (_failedMore && view.value.loaded) {
      view.value = view.value.copyWith(failed: false);
      return loadMore();
    }
    return reload();
  }

  /// A linked system notification opens outside the app. Its inbox ID
  /// can be outside the loaded pages or differ from the push payload ID.
  /// Keep the usual rollback ordering but let the caller log failures quietly.
  Future<void> markLinkedPushRead(int id) async {
    if (fixed) return;
    final operation = _beginRead(true, id: id);
    var succeeded = false;
    try {
      await rust.markNotificationRead(id: id);
      succeeded = true;
    } finally {
      _finishRead(operation, succeeded: succeeded);
    }
  }

  Future<void> setRead(rust.UiMessage message, bool read) async {
    if (message.read == read) return;
    final account = session.value;
    final operation = _beginRead(read, id: message.id);
    try {
      if (!fixed) {
        if (read) {
          await rust.markNotificationRead(id: message.id);
        } else {
          await rust.markNotificationUnread(id: message.id);
        }
      }
      if (account == session.value) _finishRead(operation, succeeded: true);
    } catch (error) {
      if (account != session.value) return;
      _finishRead(operation, succeeded: false);
      onError('$error');
    }
  }

  Future<void> markAllRead() async {
    final account = session.value;
    final operation = _beginRead(true);
    try {
      if (!fixed) await rust.markAllNotificationsRead();
      if (account == session.value) _finishRead(operation, succeeded: true);
    } catch (error) {
      if (account != session.value) return;
      _finishRead(operation, succeeded: false);
      onError('$error');
    }
  }

  /// 「查看详情」 opens the displayed link. A pushed detail can outlive the
  /// original message's read state, so mark the current inbox item read.
  void openLink(rust.UiMessage message, {bool readOnly = false}) {
    final link = message.deepLink;
    if (link == null || !canOpenUrl(link)) return;
    if (!fixed) unawaited(openUrl(link));
    if (readOnly) return;
    final current = view.value.items.where((item) => item.id == message.id).firstOrNull;
    if (current != null) unawaited(setRead(current, true));
  }

  int _beginRead(bool read, {int? id}) {
    final operation = ++_readOperation;
    final current = view.value;
    if (id != null && (current.loading || current.loadingMore) && !current.items.any((item) => item.id == id)) {
      final changes = _incomingReads.putIfAbsent(id, () => _ReadChanges(false));
      changes.pending.add((operation: operation, read: read));
    }
    view.value = view.value.copyWith(
      items: [for (final message in view.value.items)
        if (id == null || message.id == id)
          _optimisticRead(message, operation, read)
        else
          message],
    );
    return operation;
  }

  rust.UiMessage _optimisticRead(rust.UiMessage message, int operation, bool read) {
    final changes = _readChanges[message] ?? _ReadChanges(message.read);
    changes.pending.add((operation: operation, read: read));
    return _applyRead(message, changes);
  }

  rust.UiMessage _applyRead(rust.UiMessage message, _ReadChanges changes, {bool keepConfirmed = false}) {
    final read = changes.pending.lastOrNull?.read ?? changes.confirmed;
    final updated = _withRead(message, read);
    if (changes.pending.isNotEmpty || keepConfirmed) _readChanges[updated] = changes;
    return updated;
  }

  void _finishRead(int operation, {required bool succeeded}) {
    for (final changes in _incomingReads.values) {
      changes.finish(operation, succeeded);
    }
    var changed = false;
    final items = view.value.items.map((message) {
      final changes = _readChanges[message];
      if (changes == null) return message;
      if (!changes.finish(operation, succeeded)) return message;
      changed = true;
      // A successful write can finish before the page that predates it.
      return _applyRead(message, changes, keepConfirmed: view.value.loading && changes.confirmedOperation != 0);
    }).toList();
    if (changed) view.value = view.value.copyWith(items: items);
  }

  static rust.UiMessage _withRead(rust.UiMessage message, bool read) => rust.UiMessage(
    id: message.id,
    title: message.title,
    content: message.content,
    category: message.category,
    severity: message.severity,
    deepLink: message.deepLink,
    read: read,
    createdAt: message.createdAt,
  );
}
