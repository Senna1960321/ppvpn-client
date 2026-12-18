import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';
import 'package:ppvpn_flutter/widgets.dart';

void main() {
  for (final delay in [20, 400]) {
    testWidgets(
      'a desktop broadcast opens once when returning to Messages after ${delay}ms',
      (tester) async {
        tester.view.devicePixelRatio = 1;
        tester.view.physicalSize = Tokens.windowSize;
        addTearDown(tester.view.reset);
        final previous = samplePage;
        addTearDown(() => samplePage = previous);
        samplePage = 'messages';
        final app = sampleState();
        await tester.pumpWidget(PrototypeApp(app: app));
        const settled = Duration(milliseconds: 400);
        await tester.pump(settled);
        final broadcast = app.messages.view.value.items.first;
        final back = find.byWidgetPredicate(
          (widget) =>
              widget is Pressable && widget.label == S.current('backToList'),
        );
        app.showPage(WindowPage.settings);
        await tester.pump();
        await tester.pump(Duration(milliseconds: delay));
        // A read-only click has no inbox lookup. The window can still have
        // its previous message page mounted while it fades out.
        app.messages.requestOpen((messageId: null, push: broadcast));
        app.showPage(WindowPage.messages);
        await tester.pump();
        await tester.pump(settled);
        expect(back, findsOneWidget);
        expect(app.messages.takeOpen(), isNull);
        app.showPage(WindowPage.settings);
        await tester.pump();
        await tester.pump(settled);
        app.showPage(WindowPage.messages);
        await tester.pump();
        await tester.pump(settled);
        expect(back, findsNothing);
        await tester.pumpWidget(const SizedBox());
      },
    );
  }
}
