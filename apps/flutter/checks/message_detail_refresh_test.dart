import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:ppvpn_flutter/widgets.dart' show Button;
import 'package:flutter_test/flutter_test.dart';
import 'package:forui/forui.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/messages_state.dart';
import 'package:ppvpn_flutter/pages/messages.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';

class InboxApp extends AppState {
  InboxApp(this.messages) : super.fixed(sampleState().snapshot.value);

  @override
  final MessagesState messages;
}

class InboxApi implements RustLibApi {
  var page = Completer<UiMessagePage>();
  final unread = <int>[];

  @override
  Future<UiMessagePage> crateApiNotifications({
    required int page,
    required int pageSize,
  }) => this.page.future;

  @override
  Future<void> crateApiMarkNotificationUnread({required int id}) async =>
      unread.add(id);

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

UiMessage message(int id, {String? content}) => UiMessage(
  id: id,
  title: 'Title $id',
  content: content ?? 'Body $id',
  category: UiMessageCategory.other,
  severity: UiMessageSeverity.normal,
  read: true,
  createdAt: '2026-12-10T00:00:00Z',
);

Future<(InboxApi, MessagesState)> openInbox(
  WidgetTester tester,
  List<UiMessage> cached,
) async {
  final api = InboxApi();
  RustLib.initMock(api: api);
  addTearDown(RustLib.dispose);
  final inbox = MessagesState(fixed: false, onError: fail);

  inbox.view.value = MessagesView(
    items: cached,
    loaded: true,
    total: cached.length,
  );
  await tester.pumpWidget(
    WidgetsApp(
      color: Tokens.light.bg,
      home: FTheme(
        data: Tokens.light.forui,
        child: MessagesPage(app: InboxApp(inbox)),
      ),
      pageRouteBuilder: <T>(settings, builder) => PageRouteBuilder<T>(
        settings: settings,
        pageBuilder: (context, _, _) => builder(context),
      ),
    ),
  );
  return (api, inbox);
}

void main() {
  testWidgets('keyboard focus survives consecutive Next actions', (
    tester,
  ) async {
    await openInbox(tester, [message(1), message(2), message(3)]);
    await tester.tap(find.text('Title 1'));
    await tester.pumpAndSettle();
    final button = find.byWidgetPredicate(
      (w) => w is Button && w.semanticsLabel == S.current('nextMsg'),
    );
    final detector = find.descendant(
      of: button,
      matching: find.byType(GestureDetector),
    );
    Focus.of(tester.element(detector.first)).requestFocus();
    await tester.pumpAndSettle();
    for (final id in [2, 3]) {
      await tester.sendKeyEvent(LogicalKeyboardKey.enter);
      await tester.pumpAndSettle();
      expect(find.text('Body $id'), findsOneWidget);
    }
  });

  testWidgets(
    'desktop detail follows its message through reloads and closes when removed',
    (tester) async {
      final cached = [message(1), message(2)];
      final (api, inbox) = await openInbox(tester, cached);
      await tester.tap(find.text('Title 2'));
      await tester.pump();
      expect(find.textContaining(RegExp(r'^\d+ / \d+$')), findsOneWidget);

      api.page.complete(
        UiMessagePage(
          items: [
            message(3),
            message(1),
            message(2, content: 'Refreshed detail'),
          ],
          total: 3,
        ),
      );
      await tester.pump();
      expect(find.text('Refreshed detail'), findsOneWidget);
      expect(find.text('3 / 3'), findsOneWidget);
      await tester.tap(find.text(S.current('markUnread')));
      await tester.pump();
      expect(api.unread, [2]);

      api.page = Completer<UiMessagePage>();
      final removed = inbox.reload();
      api.page.complete(
        UiMessagePage(items: [message(3), message(1)], total: 2),
      );
      await removed;
      await tester.pump();
      expect(find.textContaining(RegExp(r'^\d+ / \d+$')), findsNothing);
      expect(find.text('Title 3'), findsOneWidget);

      api.page = Completer<UiMessagePage>();
      final restored = inbox.reload();
      api.page.complete(UiMessagePage(items: cached, total: 2));
      await restored;
      await tester.pump();
      expect(find.textContaining(RegExp(r'^\d+ / \d+$')), findsNothing);
      expect(find.text('Title 2'), findsOneWidget);
      await tester.pumpAndSettle();
      await tester.pump(const Duration(milliseconds: 100));
    },
  );
  for (final step in ['nextMsg', 'prevMsg']) {
    for (final rebuild in [false, true]) {
      testWidgets('a $step press keeps its destination (rebuilt=$rebuild)', (
        tester,
      ) async {
        final (api, _) = await openInbox(tester, [message(1), message(2)]);
        final source = step == 'nextMsg' ? 1 : 2;
        await tester.tap(find.text('Title $source'));
        await tester.pumpAndSettle();
        final button = find.bySemanticsLabel(S.current(step));
        final press = await tester.startGesture(tester.getCenter(button));
        await tester.pump();
        api.page.complete(
          UiMessagePage(items: [message(1), message(3), message(2)], total: 3),
        );
        await tester.idle();
        if (rebuild) await tester.pump();
        await press.up();
        await tester.pumpAndSettle();
        expect(find.text('Body $source'), findsOneWidget);
        await tester.tap(button);
        await tester.pumpAndSettle();
        expect(find.text('Body 3'), findsOneWidget);
      });
    }
  }
}
