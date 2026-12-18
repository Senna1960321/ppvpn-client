import 'dart:io';

import 'package:flutter/rendering.dart' show RenderParagraph;
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/node_identity.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';
import 'package:ppvpn_flutter/widgets.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    final inter = FontLoader('packages/forui/Inter')
      ..addFont(rootBundle.load('packages/forui/assets/fonts/inter/Inter.ttf'));
    final mono = FontLoader('JetBrains Mono')
      ..addFont(rootBundle.load('assets/fonts/JetBrainsMono-Regular.ttf'));
    final cjk = FontLoader('PingFang SC')
      ..addFont(
        File(Platform.environment['PPVPN_UI_TEST_CJK_FONT']!)
            .readAsBytes()
            .then(ByteData.sublistView),
      );
    await Future.wait([inter.load(), mono.load(), cjk.load()]);
  });
  for (final language in [UiLanguage.english, UiLanguage.chinese]) {
    for (final scale in [1.5, 2.0]) {
      testWidgets(
        'resizing keeps scaled node names visible ($language, $scale)',
        (tester) async {
          tester.view.devicePixelRatio = 1;
          addTearDown(tester.view.reset);
          tester.platformDispatcher.textScaleFactorTestValue = scale;
          addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
          samplePage = 'nodes';
          Settings.language.value = language;
          addTearDown(() {
            samplePage = null;
            Settings.language.value = UiLanguage.system;
          });
          final app = sampleState();
          final name = nodeDisplayName(app.nodes.value[1]);
          tester.view.physicalSize = const Size(940, 720);
          await tester.pumpWidget(PrototypeApp(app: app));
          for (final width in [940, 960, 980, 1000, 1100, 1150, 900, 760]) {
            tester.view.physicalSize = Size(width.toDouble(), 540);
            await tester.pumpAndSettle();
            expect(tester.takeException(), isNull, reason: 'width=$width');
            final label = tester.renderObject<RenderParagraph>(find.text(name));
            expect(label.didExceedMaxLines, isFalse, reason: 'width=$width');
            expect(find.text('46 ms').hitTestable(), findsOneWidget);
          }
        },
      );
    }
    for (final scale in [1.0, 1.25]) {
      testWidgets(
        'desktop nodes remain usable at the minimum window size ($language, $scale)',
        (tester) async {
          tester.view.devicePixelRatio = 1;
          tester.view.physicalSize = Tokens.windowMinSize;
          addTearDown(tester.view.reset);
          tester.platformDispatcher.textScaleFactorTestValue = scale;
          addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
          samplePage = 'nodes';
          Settings.language.value = language;
          addTearDown(() {
            samplePage = null;
            Settings.language.value = UiLanguage.system;
          });
          final app = sampleState();
          final node = app.nodes.value[1];
          final name = nodeDisplayName(node);
          await tester.pumpWidget(PrototypeApp(app: app));
          await tester.pump();
          expect(tester.takeException(), isNull);
          expect(find.text(name).hitTestable(), findsOneWidget);
          final label = tester.renderObject<RenderParagraph>(find.text(name));
          expect(label.didExceedMaxLines, isFalse);
          expect(find.text(linesText(node)).hitTestable(), findsOneWidget);
          expect(find.text(node.exitRegion!).hitTestable(), findsWidgets);
          expect(find.text('46 ms').hitTestable(), findsOneWidget);
          await tester.tap(find.text(name));
          await tester.pump(const Duration(milliseconds: 400));
          await tester.pump();
          expect(
            find.text(S.current('nodeProxyT', {'n': nodeTitle(node)})),
            findsOneWidget,
          );
          tester.view.physicalSize = const Size(1150, 720);
          await tester.pumpAndSettle();
          expect(tester.takeException(), isNull);
          expect(find.text(S.current('colRegion')), findsOneWidget);
          expect(find.text(S.current('colRoutes')), findsOneWidget);
          expect(
            find.text(S.current('nodeProxyT', {'n': nodeTitle(node)})),
            findsOneWidget,
          );
        },
      );
    }
  }
}
