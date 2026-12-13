import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/messages_state.dart';
import 'package:ppvpn_flutter/pages/messages.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/widgets.dart';

UiMessage article(int id) => UiMessage(
  id: id,
  title: 'Announcement $id',
  content: List.generate(100, (i) => 'Part $i of announcement $id').join('\n'),
  category: UiMessageCategory.other,
  severity: UiMessageSeverity.normal,
  read: true,
  createdAt: '2026-12-01T12:00:00Z',
);

void main() {
  testWidgets(
    'desktop next and previous open at the start of each long message',
    (tester) async {
      final app = sampleState();
      final items = [article(1), article(2)];
      app.messages.view.value = MessagesView(
        items: items,
        total: items.length,
        loaded: true,
      );
      await tester.pumpWidget(PrototypeApp(notice: MessagesPage(app: app)));
      await tester.tap(find.text(items.first.title));
      await tester.pumpAndSettle();
      final body = find.byType(SingleChildScrollView);
      final scroll = find.descendant(
        of: body,
        matching: find.byType(Scrollable),
      );
      double offset() => tester.state<ScrollableState>(scroll).position.pixels;
      Future<void> switchArticle(String direction, int destination) async {
        await tester.drag(body, const Offset(0, -420));
        await tester.pumpAndSettle();
        expect(offset(), greaterThan(200));
        final readingPosition = offset();
        app.messages.view.value = app.messages.view.value.copyWith(
          items: [article(1), article(2)],
        );
        await tester.pump();
        expect(offset(), readingPosition);
        final button = find.byWidgetPredicate(
          (w) => w is Button && w.semanticsLabel == S.current(direction),
        );
        await tester.tap(button);
        await tester.pumpAndSettle();
        expect(find.text('$destination / 2'), findsOneWidget);
        expect(offset(), 0);
        expect(
          find.text(items[destination - 1].title).hitTestable(),
          findsOneWidget,
        );
      }

      await switchArticle('nextMsg', 2);
      await switchArticle('prevMsg', 1);
    },
  );

  testWidgets('returning to the inbox keeps its own scroll offset', (
    tester,
  ) async {
    final app = sampleState();
    final items = List.generate(12, article);
    app.messages.view.value = MessagesView(
      items: items,
      total: items.length,
      loaded: true,
    );
    await tester.pumpWidget(PrototypeApp(notice: MessagesPage(app: app)));
    final list = find.byType(ListView);
    await tester.drag(list, const Offset(0, -300));
    await tester.pumpAndSettle();
    double offset() => tester.widget<ListView>(list).controller!.offset;
    final before = offset();
    expect(before, greaterThan(200));
    await tester.tap(find.textContaining('Announcement ').hitTestable().first);
    await tester.pumpAndSettle();
    await tester.tap(
      find.byWidgetPredicate(
        (w) => w is Pressable && w.label == S.current('backToList'),
      ),
    );
    await tester.pumpAndSettle();
    expect(offset(), before);
  });
}
