import 'dart:async';
import 'dart:ui' show PointerDeviceKind;

import 'package:flutter/widgets.dart' show FocusManager, FocusHighlightStrategy;
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/messages_state.dart';
import 'package:ppvpn_flutter/pages/messages.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';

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

  @override
  Future<void> crateApiMarkNotificationRead({required int id}) async =>
      marked.add(id);
}

void main() {
  for (final delay in [null, 0, 20, 400]) {
    final when = delay == null ? 'active' : '${delay}ms after leaving Messages';
    testWidgets('desktop lookup completing $when', (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = Tokens.windowSize;
      addTearDown(tester.view.reset);
      final api = _Inbox();
      RustLib.initMock(api: api);
      final app = AppState(_signedIn);
      final previous = samplePage;
      samplePage = 'messages';
      addTearDown(() {
        samplePage = previous;
        app.stop();
        RustLib.dispose();
      });
      app.messages.view.value = MessagesView(
        items: [_item(1), _item(2)],
        total: 2,
        loaded: true,
      );
      await tester.pumpWidget(PrototypeApp(app: app));
      await tester.pump(const Duration(milliseconds: 400));
      app.messages.requestOpen((messageId: 2, push: null));
      if (delay != null) {
        app.showPage(WindowPage.settings);
        if (delay > 0) {
          await tester.pump();
          await tester.pump(Duration(milliseconds: delay));
        }
      }
      api.page.complete(UiMessagePage(items: [_item(1), _item(2)], total: 2));
      await tester.pumpAndSettle();
      expect(api.marked, delay == null ? [2] : isEmpty);
      expect(app.messages.view.value.items.last.read, delay == null);
      if (delay != null) {
        app.messages.requestOpen((messageId: 1, push: null));
        app.showPage(WindowPage.messages);
        await tester.pumpAndSettle();
        expect(api.marked, [1]);
      }
    });
  }

  for (final action in ['open', 'mark read', 'link']) {
    for (final timing in ['same row', 'before rebuild', 'after rebuild']) {
      final replace = timing != 'same row';
      testWidgets('$action during a desktop inbox reload, $timing', (
        tester,
      ) async {
        final api = _Inbox();
        RustLib.initMock(api: api);
        final app = AppState(_signedIn);
        addTearDown(() {
          app.stop();
          RustLib.dispose();
        });
        app.messages.view.value = MessagesView(
          items: [_item(1), _item(2)],
          loaded: true,
          total: 2,
        );
        await tester.pumpWidget(PrototypeApp(notice: MessagesPage(app: app)));
        await tester.pump();
        expect(app.messages.view.value.loading, isTrue);
        final focus = FocusManager.instance;
        final previous = focus.highlightStrategy;
        focus.highlightStrategy = FocusHighlightStrategy.alwaysTraditional;
        addTearDown(() => focus.highlightStrategy = previous);
        final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
        await mouse.addPointer();
        await mouse.moveTo(tester.getCenter(find.text('Announcement 1')));
        addTearDown(mouse.removePointer);
        await tester.pump();
        final target = switch (action) {
          'open' => find.text('Announcement 1'),
          'mark read' => find.text(S.current('markRead')),
          _ => find.text("${S.current('viewDetails')} ↗").first,
        };
        final location = tester.getCenter(target);
        await mouse.moveTo(location);
        await tester.pump();
        await mouse.down(location);
        await tester.pump(const Duration(milliseconds: 120));
        api.page.complete(
          UiMessagePage(
            items: replace ? [_item(2), _item(1)] : [_item(1), _item(2)],
            total: 2,
          ),
        );
        if (timing == 'before rebuild') {
          await tester.idle();
        } else {
          await tester.pump();
        }
        expect(app.messages.view.value.loading, isFalse);
        await mouse.up();
        await tester.pumpAndSettle();
        expect(api.marked, replace ? isEmpty : [1]);
        expect(
          api.links,
          !replace && action == 'link' ? [_item(1).deepLink] : isEmpty,
        );
        if (replace) {
          expect(
            app.messages.view.value.items.every((item) => !item.read),
            isTrue,
          );
          await tester.tap(find.text('Announcement 2'));
          await tester.pumpAndSettle();
          expect(api.marked, [2]);
        }
      });
    }
  }
}
