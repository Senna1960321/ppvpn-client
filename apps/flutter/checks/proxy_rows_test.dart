import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/pages/overview.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart' as rust;
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';
import 'package:ppvpn_flutter/widgets.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  setUpAll(() async {
    final icons = FontLoader('PPVPN Material')
      ..addFont(rootBundle.load('assets/fonts/MaterialSymbols.ttf'));
    final sans = FontLoader(Tokens.sans)
      ..addFont(rootBundle.load('packages/forui/assets/fonts/inter/Inter.ttf'));
    final mono = FontLoader(Tokens.mono)
      ..addFont(rootBundle.load('assets/fonts/JetBrainsMono-Regular.ttf'));
    await Future.wait([icons.load(), sans.load(), mono.load()]);
  });

  tearDown(() {
    Settings.language.value = rust.UiLanguage.system;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(SystemChannels.platform, null);
  });

  const sampleProxy = rust.UiLocalProxy(
    nodeId: 'node-1',
    host: '127.0.0.1',
    port: 7890,
    username: 'proxy-user@team',
    password: 's3cr3t:pass/word',
  );

  Future<void> pumpProxyRows(
    WidgetTester tester, {
    required rust.UiLanguage language,
    double width = 340,
  }) async {
    Settings.language.value = language;
    await tester.pumpWidget(
      Directionality(
        textDirection: TextDirection.ltr,
        child: MediaQuery(
          data: MediaQueryData(size: Size(width, 400)),
          child: DefaultTextStyle(
            style: Tokens.light.body,
            child: Align(
              alignment: Alignment.topLeft,
              child: SizedBox(
                width: width,
                child: const ProxyRows(proxy: sampleProxy),
              ),
            ),
          ),
        ),
      ),
    );
  }

  for (final language in [rust.UiLanguage.chinese, rust.UiLanguage.english]) {
    testWidgets(
      'ProxyRows renders four aligned rows without overflow ($language)',
      (tester) async {
        await pumpProxyRows(tester, language: language, width: 300);
        expect(tester.takeException(), isNull);

        final s = S.current;
        expect(find.text('HTTP'), findsOneWidget);
        expect(find.text('SOCKS5'), findsOneWidget);
        expect(find.text(s('authUser')), findsOneWidget);
        expect(find.text(s('authPass')), findsOneWidget);
        expect(find.text('http://127.0.0.1:7890'), findsOneWidget);
        expect(find.text('socks5://127.0.0.1:7890'), findsOneWidget);
        expect(find.text(sampleProxy.username), findsOneWidget);
        expect(find.text('••••••'), findsOneWidget);
        expect(find.text(sampleProxy.password), findsNothing);
        expect(find.byType(CopyButton), findsNWidgets(4));

        // All four value columns share the same horizontal start.
        final httpX = tester
            .getTopLeft(find.text('http://127.0.0.1:7890'))
            .dx;
        final socksX = tester
            .getTopLeft(find.text('socks5://127.0.0.1:7890'))
            .dx;
        final userX = tester.getTopLeft(find.text(sampleProxy.username)).dx;
        final passX = tester.getTopLeft(find.text('••••••')).dx;
        expect(socksX, httpX);
        expect(userX, httpX);
        expect(passX, httpX);
      },
    );
  }

  testWidgets(
    'ProxyRows copy buttons write HTTP, SOCKS5, username and password to clipboard',
    (tester) async {
      final copied = <String>[];
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(SystemChannels.platform, (call) async {
            if (call.method == 'Clipboard.setData') {
              final args = call.arguments as Map<dynamic, dynamic>;
              copied.add(args['text'] as String);
            }
            return null;
          });

      await pumpProxyRows(tester, language: rust.UiLanguage.chinese);
      final s = S.current;
      final buttons = find.byType(CopyButton);
      expect(buttons, findsNWidgets(4));

      final expected = [
        ProxyRows.url(sampleProxy, 'http'),
        ProxyRows.url(sampleProxy, 'socks5h'),
        sampleProxy.username,
        sampleProxy.password,
      ];

      for (var i = 0; i < expected.length; i++) {
        await tester.tap(buttons.at(i));
        await tester.pump();
        expect(copied.last, expected[i]);
        expect(find.text('✓ ${s('copied')}'), findsOneWidget);
        // Let the 1.6 s copied feedback timer settle before tapping the next row.
        await tester.pump(const Duration(milliseconds: 1700));
        expect(find.text('✓ ${s('copied')}'), findsNothing);
      }

      expect(copied, expected);
    },
  );
}
