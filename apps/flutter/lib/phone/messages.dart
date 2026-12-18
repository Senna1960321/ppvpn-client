// Phone inbox: touch-sized rows, pull to refresh, native pushed details.
import 'dart:async';

import 'package:flutter/cupertino.dart' show CupertinoSliverRefreshControl;
import 'package:flutter/widgets.dart';
import 'package:flutter/material.dart' show SelectableText;

import '../app_state.dart';
import '../icons.dart';
import '../links.dart';
import '../messages_state.dart';
import '../pages/messages.dart' show relativeTime, absoluteTime;
import '../src/rust/api.dart' as rust;
import '../strings.dart';
import '../theme.dart';
import '../widgets.dart';
import 'phone.dart';

class PhoneMessagesPage extends StatefulWidget {
  const PhoneMessagesPage({super.key, required this.app});
  final AppState app;
  @override
  State<PhoneMessagesPage> createState() => _PhoneMessagesPageState();
}

class _PhoneMessagesPageState extends State<PhoneMessagesPage> {
  MessagesState get messages => widget.app.messages;
  late final int _session;

  @override
  void initState() {
    super.initState();
    _session = messages.session.value;
    messages.openRequests.addListener(_requested);
    // The outgoing inbox can still be listening during its pop animation.
    // Reloading synchronously here would dirty that route during build.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || _session != messages.session.value) return;
      if (messages.view.value.loading) {
        messages.view.addListener(_checkSharedPage);
      } else {
        unawaited(messages.reload());
      }
      _requested();
    });
  }

  @override
  void dispose() {
    messages.view.removeListener(_checkSharedPage);
    messages.openRequests.removeListener(_requested);
    super.dispose();
  }

  void _checkSharedPage() {
    final view = messages.view.value;
    if (view.loading) return;
    messages.view.removeListener(_checkSharedPage);
    // A shared request can predate a new bell count. Recheck only once,
    // and only if the entire returned list cannot account for the badge.
    if (!view.loaded || view.failed || view.hasMore) return;
    final unread = widget.app.snapshot.value.unread;
    if (unread > view.items.where((message) => !message.read).length) {
      unawaited(messages.reload());
    }
  }

  void _requested() => unawaited(_openRequested());
  Future<void> _openRequested() async {
    if (!mounted || _session != messages.session.value) return;
    final request = messages.takeOpen();
    if (request == null) return;
    final index = request.messageId == null
        ? null
        : await messages.locate(request.messageId!);
    if (!mounted || _session != messages.session.value) return;
    final target = index == null ? request.push : messages.view.value.items[index];
    if (target == null) return;
    _open(target, readOnly: index == null);
  }

  void _open(rust.UiMessage message, {bool readOnly = false}) {
    if (!mounted || _session != messages.session.value) return;
    if (!readOnly) unawaited(messages.setRead(message, true));
    unawaited(
      pushPhonePage<void>(
        context,
        _MessageDetail(
          message: message,
          messages: messages,
          readOnly: readOnly,
        ),
        session: messages.session,
      ),
    );
  }

  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: messages.view,
    builder: (context, view, _) {
      final t = Tokens.of(context);
      final s = S.current;
      final waitingForRows = view.items.isEmpty && view.loading;
      return NotificationListener<ScrollNotification>(
        onNotification: (event) {
          if (event.metrics.extentAfter < 240) unawaited(messages.loadMore());
          return false;
        },
        child: CustomScrollView(
          physics: const AlwaysScrollableScrollPhysics(
            parent: BouncingScrollPhysics(),
          ),
          slivers: [
            CupertinoSliverRefreshControl(onRefresh: messages.reload),
            SliverPadding(
              padding: const EdgeInsets.fromLTRB(16, 8, 16, 12),
              sliver: _inboxHeader(
                ValueListenableBuilder(
                  valueListenable: widget.app.snapshot,
                  builder: (context, snapshot, _) {
                    final unread = widget.app.fixed
                        ? view.items.where((m) => !m.read).length
                        : snapshot.unread;
                    return Row(
                      children: [
                        Expanded(
                          child: Text(
                            unread > 0
                                ? s('unreadShort', {'n': '$unread'})
                                : s('allRead'),
                            style: t.phoneNote,
                          ),
                        ),
                        Button(
                          kind: ButtonKind.text,
                          height: 44,
                          label: s('markAllRead'),
                          onPress: unread > 0 && view.items.isNotEmpty
                              ? () => unawaited(messages.markAllRead())
                              : null,
                        ),
                      ],
                    );
                  },
                ),
              ),
            ),
            if (view.failed)
              SliverToBoxAdapter(
                child: Padding(
                  padding: const EdgeInsets.all(16),
                  child: Button(
                    kind: ButtonKind.secondary,
                    label: s('retry'),
                    onPress: () => unawaited(messages.retry()),
                  ),
                ),
              ),
            if ((!view.loaded || waitingForRows) && !view.failed)
              SliverFillRemaining(
                hasScrollBody: false,
                child: Center(child: Spinner(size: 24, color: t.accent)),
              )
            else if (view.items.isEmpty)
              SliverFillRemaining(
                hasScrollBody: false,
                child: Center(child: Text(s('allRead'), style: t.phoneNote)),
              )
            else
              SliverPadding(
                padding: const EdgeInsets.symmetric(horizontal: 16),
                sliver: SliverList.builder(
                  itemCount: view.items.length,
                  itemBuilder: (context, index) {
                    final message = view.items[index];
                    return Padding(
                      padding: const EdgeInsets.only(bottom: 8),
                      child: Pressable(
                        key: ValueKey(message.id),
                        label: message.title,
                        onPress: () => _open(message),
                        radius: Tokens.phoneCardRadius,
                        builder: (context, pressed) => Container(
                          decoration: t.phoneCardDecoration(
                            color: pressed ? t.sunk : t.card,
                          ),
                          padding: const EdgeInsets.all(14),
                          child: Row(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              Container(
                                width: 36,
                                height: 36,
                                decoration: BoxDecoration(
                                  color: t.accentSoft,
                                  borderRadius: BorderRadius.circular(11),
                                ),
                                child: Icon(
                                  message.category ==
                                          rust.UiMessageCategory.announcement
                                      ? AppIcons.megaphone
                                      : AppIcons.inbox,
                                  size: 20,
                                  color: t.accent,
                                ),
                              ),
                              const SizedBox(width: 12),
                              Expanded(
                                child: Column(
                                  crossAxisAlignment: CrossAxisAlignment.start,
                                  children: [
                                    Row(
                                      children: [
                                        Expanded(
                                          child: Text(
                                            message.title,
                                            maxLines: 2,
                                            overflow: TextOverflow.ellipsis,
                                            style: t.phoneBody.copyWith(
                                              fontWeight: message.read
                                                  ? FontWeight.w500
                                                  : FontWeight.w600,
                                            ),
                                          ),
                                        ),
                                        if (!message.read) ...[
                                          const SizedBox(width: 8),
                                          Container(
                                            width: 7,
                                            height: 7,
                                            decoration: BoxDecoration(
                                              color: t.accent,
                                              shape: BoxShape.circle,
                                            ),
                                          ),
                                        ],
                                      ],
                                    ),
                                    const SizedBox(height: 5),
                                    Text(
                                      message.content,
                                      maxLines: 2,
                                      overflow: TextOverflow.ellipsis,
                                      style: t.phoneNote,
                                    ),
                                    const SizedBox(height: 8),
                                    Text(
                                      relativeTime(
                                        DateTime.tryParse(message.createdAt)
                                            ?.toLocal(),
                                        DateTime.now(),
                                      ),
                                      style: t.note.copyWith(color: t.t3),
                                    ),
                                  ],
                                ),
                              ),
                              const SizedBox(width: 4),
                              Icon(
                                AppIcons.chevronRight,
                                size: 16,
                                color: t.t3,
                              ),
                            ],
                          ),
                        ),
                      ),
                    );
                  },
                ),
              ),
            if (view.loadingMore)
              SliverToBoxAdapter(
                child: Padding(
                  padding: EdgeInsets.all(20),
                  child: Center(child: Spinner(size: 20, color: t.accent)),
                ),
              ),
            const SliverToBoxAdapter(child: SizedBox(height: 32)),
          ],
        ),
      );
    },
  );
}

// A pushed route sits outside the tab shell's text scaling limit. Apply
// the same limit to the fixed-height header controls only.
Widget _inboxHeader(Widget child) => SliverToBoxAdapter(
  child: MediaQuery.withClampedTextScaling(
    maxScaleFactor: Tokens.phoneTextMax,
    child: child,
  ),
);

class _MessageDetail extends StatefulWidget {
  const _MessageDetail({
    required this.message,
    required this.messages,
    this.readOnly = false,
  });
  final bool readOnly;
  final rust.UiMessage message;
  final MessagesState messages;

  @override
  State<_MessageDetail> createState() => _MessageDetailState();
}

class _MessageDetailState extends State<_MessageDetail> {
  late rust.UiMessage _latest = widget.message;
  bool _present = false;

  @override
  void initState() {
    super.initState();
    // A push may share an ID with an unrelated inbox item.
    if (widget.readOnly) return;
    _syncRow();
    widget.messages.view.addListener(_changed);
  }

  @override
  void dispose() {
    if (!widget.readOnly) widget.messages.view.removeListener(_changed);
    super.dispose();
  }

  void _changed() => setState(_syncRow);

  void _syncRow() {
    // A refresh may move this row off the first page. Retain the latest
    // text, but offer inbox actions only while the row is available.
    final items = widget.messages.view.value.items;
    final row = items.where((item) => item.id == widget.message.id).firstOrNull;
    _present = row != null;
    if (row != null) _latest = row;
  }

  @override
  Widget build(BuildContext context) {
    final message = _latest;
    final messages = widget.messages;
    final readOnly = widget.readOnly;
    final t = Tokens.of(context);
    final s = S.current;
    final date = DateTime.tryParse(message.createdAt)?.toLocal();
    return PhoneScaffold(
      title: s('msgCenter'),
      back: true,
      child: ListView(
        padding: EdgeInsets.fromLTRB(
          20,
          16,
          20,
          24 + MediaQuery.paddingOf(context).bottom,
        ),
        children: [
          Text(message.title, style: t.phoneTitle),
          if (date != null)
            Padding(
              padding: const EdgeInsets.only(top: 10),
              child: Text(absoluteTime(date), style: t.phoneNote),
            ),
          const SizedBox(height: 24),
          SelectableText(
            message.content,
            style: t.phoneBody.copyWith(height: 1.6),
          ),
          const SizedBox(height: 28),
          if ((readOnly || _present) &&
              message.deepLink != null &&
              canOpenUrl(message.deepLink!))
            Button(
              key: ValueKey(message.deepLink),
              kind: ButtonKind.primary,
              label: s('viewDetails'),
              onPress: () {
                if ((readOnly || _present) &&
                    message.deepLink == _latest.deepLink) {
                  messages.openLink(message, readOnly: readOnly);
                }
              },
            ),
          const SizedBox(height: 8),
          if (_present)
            Button(
              kind: ButtonKind.text,
              label: s(message.read ? 'markUnread' : 'markRead'),
              onPress: () {
                if (_present)
                  unawaited(messages.setRead(_latest, !message.read));
              },
            ),
        ],
      ),
    );
  }
}
