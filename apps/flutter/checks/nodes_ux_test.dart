import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/node_identity.dart';
import 'package:ppvpn_flutter/pages/nodes.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart' as rust;
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';

class _NodesUxApi implements RustLibApi {
  int refreshCalls = 0;
  Completer<void>? pendingRefresh;
  final probeMethods = <rust.UiProbeMethod>[];
  Completer<void>? pendingProbe;

  @override
  Future<void> crateApiRefreshNodes() async {
    refreshCalls++;
    final pending = pendingRefresh;
    if (pending != null) await pending.future;
  }

  int _batch = 0;

  @override
  int crateApiBeginProbe() => ++_batch;

  @override
  Future<void> crateApiProbeAll({
    required rust.UiProbeMethod method,
    required int batch,
  }) async {
    probeMethods.add(method);
    final pending = pendingProbe;
    if (pending != null) await pending.future;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

rust.UiSnapshot _readySnapshot() => const rust.UiSnapshot(
  auth: rust.UiAuth.signedIn,
  profile: rust.UiProfile.ready,
  profilePrevious: false,
  phase: rust.UiPhase.off,
  standardReady: true,
  unread: 0,
  routingMode: rust.UiRoutingMode.rules,
  serviceInstalled: false,
  connectionMode: rust.UiConnectionMode.compatible,
  canTakeOver: false,
  suggestCompatible: false,
  apiUnreachable: false,
);

List<rust.UiNode> _sampleNodes() => const [
  rust.UiNode(
    id: 'node-jp',
    name: 'Tokyo 01',
    entryKey: 'cn-optimized',
    entryLabel: 'Optimized',
    exitCountryCode: 'JP',
    exitRegion: 'Tokyo',
    udp: true,
    lines: [],
  ),
  rust.UiNode(
    id: 'node-us',
    name: 'Los Angeles 01',
    entryKey: 'standard',
    entryLabel: 'Standard',
    exitCountryCode: 'US',
    exitRegion: 'Los Angeles',
    udp: true,
    lines: [],
  ),
];

AppState _makeApp() {
  final app = AppState.fixed(_readySnapshot());
  app.nodes.value = _sampleNodes();
  return app;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    await (FontLoader(
      'PPVPN Material',
    )..addFont(rootBundle.load('assets/fonts/MaterialSymbols.ttf'))).load();
    await (FontLoader('PPVPN Material Filled')
          ..addFont(rootBundle.load('assets/fonts/MaterialSymbolsFilled.ttf')))
        .load();
    final inter = FontLoader(Tokens.sans)
      ..addFont(rootBundle.load('packages/forui/assets/fonts/inter/Inter.ttf'));
    final mono = FontLoader(Tokens.mono)
      ..addFont(rootBundle.load('assets/fonts/JetBrainsMono-Regular.ttf'));
    final icons = FontLoader('packages/forui_lucide/ForuiLucideIcons')
      ..addFont(rootBundle.load('packages/forui_lucide/assets/lucide.ttf'));
    final path = Platform.environment['PPVPN_UI_TEST_CJK_FONT'];
    if (path == null || !File(path).existsSync()) {
      throw StateError('PPVPN_UI_TEST_CJK_FONT must point to a real CJK font.');
    }
    final cjk = FontLoader('PingFang SC')
      ..addFont(File(path).readAsBytes().then(ByteData.sublistView));
    await Future.wait([inter.load(), mono.load(), icons.load(), cjk.load()]);
  });
  late _NodesUxApi api;

  setUp(() {
    api = _NodesUxApi();
    RustLib.initMock(api: api);
    Settings.language.value = rust.UiLanguage.chinese;
  });

  tearDown(() {
    RustLib.dispose();
  });

  for (final language in [rust.UiLanguage.chinese, rust.UiLanguage.english]) {
    testWidgets(
      'refresh button disables while refreshing, shows done feedback, and resets ($language)',
      (tester) async {
        tester.view.physicalSize = const Size(1000, 760);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        Settings.language.value = language;

        final refresh = Completer<void>();
        api.pendingRefresh = refresh;
        final app = _makeApp();

        await tester.pumpWidget(PrototypeApp(notice: NodesPage(app: app)));
        await tester.pump();

        expect(find.text(S.current('refreshNodes')), findsOneWidget);

        await tester.tap(find.text(S.current('refreshNodes')));
        await tester.pump();
        expect(api.refreshCalls, 1);
        expect(find.text(S.current('refreshingNodes')), findsOneWidget);

        // Disabled while in flight: a second tap must not start another request.
        await tester.tap(find.text(S.current('refreshingNodes')));
        await tester.pump();
        expect(api.refreshCalls, 1);

        refresh.complete();
        await tester.pump();
        await tester.pump();
        expect(find.text('✓ ${S.current('refreshedNodes')}'), findsOneWidget);

        await tester.pump(const Duration(milliseconds: 1700));
        expect(find.text(S.current('refreshNodes')), findsOneWidget);
        expect(tester.takeException(), isNull);
      },
    );

    testWidgets(
      'refresh failure surfaces feedback, records actionError, and allows retry ($language)',
      (tester) async {
        tester.view.physicalSize = const Size(1000, 760);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        Settings.language.value = language;

        final first = Completer<void>();
        api.pendingRefresh = first;
        final app = _makeApp();

        await tester.pumpWidget(PrototypeApp(notice: NodesPage(app: app)));
        await tester.pump();

        await tester.tap(find.text(S.current('refreshNodes')));
        await tester.pump();
        first.completeError(StateError('refresh failed'));
        await tester.pump();
        await tester.pump();

        expect(app.actionError.value, contains('refresh failed'));
        expect(find.text(S.current('refreshFailed')), findsOneWidget);

        // Retry works immediately without waiting for the reset timer.
        api.pendingRefresh = null;
        await tester.tap(find.text(S.current('refreshFailed')));
        await tester.pump();
        await tester.pump();
        expect(api.refreshCalls, 2);
        expect(find.text('✓ ${S.current('refreshedNodes')}'), findsOneWidget);

        await tester.pump(const Duration(milliseconds: 1700));
        expect(find.text(S.current('refreshNodes')), findsOneWidget);
        expect(tester.takeException(), isNull);
      },
    );

    testWidgets(
      'ICMP all-timeout hint shows only when every node times out and hides on switching to TCP or Connect ($language)',
      (tester) async {
        tester.view.physicalSize = const Size(1000, 760);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        Settings.language.value = language;

        final app = _makeApp();
        final nodes = app.nodes.value;

        await tester.pumpWidget(PrototypeApp(notice: NodesPage(app: app)));
        await tester.pump();

        expect(find.text(S.current('icmpAllTimeoutHint')), findsNothing);

        // Start Ping test; while results are still pending, hint stays hidden.
        await tester.tap(find.text(S.current('testAll')));
        await tester.pump(const Duration(milliseconds: 100));
        expect(api.probeMethods, [rust.UiProbeMethod.icmp]);
        expect(find.text(S.current('icmpAllTimeoutHint')), findsNothing);

        // Partial success must not show the all-timeout hint.
        app.latency.value = {
          nodes[0].id: const LatencyTimeout(),
          nodes[1].id: const LatencyMs(42),
        };
        await tester.pump();
        expect(find.text(S.current('icmpAllTimeoutHint')), findsNothing);

        // Every node timed out under Ping -> show hint.
        app.latency.value = {
          for (final node in nodes) node.id: const LatencyTimeout(),
        };
        await tester.pump();
        expect(find.text(S.current('icmpAllTimeoutHint')), findsOneWidget);

        // Switching to TCP dismisses the hint.
        await tester.tap(find.text('TCP'));
        await tester.pump(const Duration(milliseconds: 100));
        expect(find.text(S.current('icmpAllTimeoutHint')), findsNothing);

        // Switch back to Ping, test again, all timeout -> hint returns, then Connect dismisses it.
        await tester.tap(find.text('Ping'));
        await tester.pump(const Duration(milliseconds: 100));
        await tester.tap(find.text(S.current('testAll')));
        await tester.pump(const Duration(milliseconds: 100));
        app.latency.value = {
          for (final node in nodes) node.id: const LatencyTimeout(),
        };
        await tester.pump();
        expect(find.text(S.current('icmpAllTimeoutHint')), findsOneWidget);

        await tester.tap(find.text('Connect'));
        await tester.pump(const Duration(milliseconds: 100));
        expect(find.text(S.current('icmpAllTimeoutHint')), findsNothing);
        expect(tester.takeException(), isNull);
      },
    );
  }

  testWidgets(
    'single-node latency update refreshes only its cell without rebuilding row widgets',
    (tester) async {
      tester.view.physicalSize = const Size(1000, 760);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final app = _makeApp();
      final nodes = app.nodes.value;

      await tester.pumpWidget(PrototypeApp(notice: NodesPage(app: app)));
      await tester.pump();

      final identitiesBefore = tester
          .widgetList<NodeIdentity>(find.byType(NodeIdentity))
          .toList();
      expect(identitiesBefore.length, nodes.length);

      app.latency.value = {nodes.first.id: const LatencyMs(35)};
      await tester.pump();

      expect(find.text('35 ms'), findsOneWidget);
      final identitiesAfter = tester
          .widgetList<NodeIdentity>(find.byType(NodeIdentity))
          .toList();
      expect(identitiesAfter.length, identitiesBefore.length);
      for (var i = 0; i < identitiesBefore.length; i++) {
        expect(identical(identitiesAfter[i], identitiesBefore[i]), isTrue);
      }
      expect(tester.takeException(), isNull);
    },
  );

  test('Tokens.forui propagates CJK fontFamilyFallback for light and dark themes', () {
    for (final tokens in [Tokens.light, Tokens.dark]) {
      final theme = tokens.forui;
      expect(theme.typography.body.fontFamily, Tokens.sans);
      expect(theme.typography.body.fontFamilyFallback, Tokens.cjk);
      expect(theme.typography.body.sm.fontFamilyFallback, Tokens.cjk);
      expect(theme.typography.display.fontFamily, Tokens.sans);
      expect(theme.typography.display.fontFamilyFallback, Tokens.cjk);
      expect(theme.typography.display.md.fontFamilyFallback, Tokens.cjk);
    }
  });
}
