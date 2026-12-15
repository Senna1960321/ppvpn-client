import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter/material.dart' show SelectableText;
import 'package:flutter_test/flutter_test.dart';
import 'package:forui/forui.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/icons.dart';
import 'package:ppvpn_flutter/phone/sign_in.dart';
import 'package:ppvpn_flutter/node_identity.dart';
import 'package:ppvpn_flutter/pages/nodes.dart';
import 'package:ppvpn_flutter/pages/overview.dart';
import 'package:ppvpn_flutter/phone/overview.dart';
import 'package:ppvpn_flutter/phone/phone.dart';
import 'package:ppvpn_flutter/phone/nodes.dart';
import 'package:ppvpn_flutter/phone/messages.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart' as rust;
import 'package:ppvpn_flutter/theme.dart';
import 'package:ppvpn_flutter/widgets.dart' show Button, Pressable, lineNames;

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    for (final (family, path) in [
      ('PPVPN Material', 'assets/fonts/MaterialSymbols.ttf'),
      ('PPVPN Material Filled', 'assets/fonts/MaterialSymbolsFilled.ttf'),
      ('packages/forui/Inter', 'packages/forui/assets/fonts/inter/Inter.ttf'),
      ('JetBrains Mono', 'assets/fonts/JetBrainsMono-Regular.ttf'),
    ]) {
      await (FontLoader(family)..addFont(rootBundle.load(path))).load();
    }
    final font = File(Platform.environment['PPVPN_UI_TEST_CJK_FONT']!);
    await (FontLoader(
      'PingFang SC',
    )..addFont(font.readAsBytes().then(ByteData.sublistView))).load();
  });
  setUp(() {
    samplePage = null;
    Settings.language.value = rust.UiLanguage.chinese;
  });
  rust.UiNode node(String name) => rust.UiNode(
    id: 'n',
    name: name,
    entryKey: 'premium',
    entryLabel: 'Premium',
    udp: true,
    lines: const [],
  );
  test(
    'node identity separates valid IPv4 and IPv6 and preserves ordinary names',
    () {
      expect(nodeIdentity(node('Los Angeles Native IP 203.0.113.12')), (
        name: 'Los Angeles Native IP',
        address: '203.0.113.12',
      ));
      expect(nodeIdentity(node('Tokyo [2001:db8::1]')), (
        name: 'Tokyo',
        address: '2001:db8::1',
      ));
      expect(nodeIdentity(node('Hong Kong Route 2')).address, isNull);
      expect(nodeIdentity(node('Los Angeles Native IP 203.0.113.12 ①')), (
        name: 'Los Angeles Native IP ①',
        address: '203.0.113.12',
      ));
      expect(nodeIdentity(node('Tokyo [2001:db8::1] (21)')), (
        name: 'Tokyo (21)',
        address: '2001:db8::1',
      ));
    },
  );
  test('selected symbols keep the same glyph as the outline', () {
    for (final icon in [AppIcons.shield, AppIcons.globe, AppIcons.user]) {
      expect(filledIcon(icon).codePoint, icon.codePoint);
      expect(filledIcon(icon).fontFamily, 'PPVPN Material Filled');
    }
    expect(nodeKind(node('Los Angeles Native IP 203.0.113.12')), 'Native IP');
    expect(
      nodeDisplayName(node('Los Angeles Native IP 203.0.113.12')),
      'Los Angeles',
    );
    expect(
      nodeDisplayName(node('Los Angeles Dual ISP CN Optimized 203.0.113.7')),
      'Los Angeles CN Optimized',
    );
    expect(nodeDisplayName(node('🇺🇸洛杉矶 双 ISP 三网优化 203.0.113.7')), '洛杉矶 三网优化');
  });
  test(
    'route names preserve backend labels and never expose endpoint keys',
    () {
      final named = rust.UiNode(
        id: 'n',
        name: 'Test',
        entryKey: 'standard',
        udp: true,
        lines: const [
          rust.UiLine(key: 'internal-a', label: '广州移动'),
          rust.UiLine(key: 'internal-b'),
        ],
      );
      expect(lineNames(named), ['广州移动', '备用线路 1']);
      final unnamed = rust.UiNode(
        id: 'n',
        name: 'Test',
        entryKey: 'standard',
        udp: true,
        lines: const [
          rust.UiLine(key: 'internal-a'),
          rust.UiLine(key: 'internal-b'),
        ],
      );
      expect(lineNames(unnamed), ['首选线路', '备用线路 1']);
    },
  );
  test('traffic starts with a full zero-filled window', () {
    final app = AppState.fixed(sampleState().snapshot.value);
    expect(app.history.value.length, AppState.historyLength);
    expect(app.history.value.every((s) => s.up == 0 && s.down == 0), isTrue);
  });
  Widget host(Widget child) => WidgetsApp(
    localizationsDelegates: FLocalizations.localizationsDelegates,
    color: const Color(0xffffffff),
    pageRouteBuilder: <T>(settings, builder) => PageRouteBuilder<T>(
      settings: settings,
      pageBuilder: (context, _, _) => builder(context),
    ),
    home: FTheme(
      data: Tokens.light.forui,
      child: DefaultTextStyle(style: Tokens.light.body, child: child),
    ),
  );
  testWidgets(
    'nodes default to Ping and stay selected in their original group',
    (tester) async {
      tester.view.physicalSize = const Size(375, 812);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final app = sampleState();
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      const channel = MethodChannel('com.peakpassvpn.ppvpn/app');
      messenger.setMockMethodCallHandler(
        channel,
        (_) async => throw MissingPluginException(),
      );
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
      await tester.pumpWidget(host(PhoneNodes(app: app)));
      await tester.pump();
      expect(find.text('Ping'), findsOneWidget);
      expect(find.text('当前节点'), findsNothing);
      expect(find.text('Hong Kong 01'), findsOneWidget);
      expect(
        tester
            .widget<Pressable>(find.byKey(const ValueKey('node-hk1')))
            .selected,
        isTrue,
      );
      await tester.longPress(find.byKey(const ValueKey('node-hk1')));
      await tester.pumpAndSettle();
      expect(find.text('选择实际线路'), findsOneWidget);
      expect(find.text('自动选择（故障切换）'), findsOneWidget);
      await tester.tap(find.text('HKG-B'));
      await tester.pumpAndSettle();
      expect(app.pinnedLine('hk1'), 'HKG-B');
      await tester.longPress(find.byKey(const ValueKey('node-hk1')));
      await tester.pumpAndSettle();
      await tester.tap(find.text('自动选择（故障切换）'));
      await tester.pumpAndSettle();
      expect(app.pinnedLine('hk1'), isNull);
      expect(tester.takeException(), isNull);
      await tester.pumpWidget(const SizedBox());
    },
  );
  testWidgets('tap and long press have distinct mobile feedback', (
    tester,
  ) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    addTearDown(() => debugDefaultTargetPlatformOverride = null);
    final calls = <String>[];
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'HapticFeedback.vibrate')
        calls.add(call.arguments as String);
      return null;
    });
    addTearDown(
      () => messenger.setMockMethodCallHandler(SystemChannels.platform, null),
    );
    await tester.pumpWidget(
      host(
        Center(
          child: Pressable(
            onPress: () {},
            onLongPress: () {},
            builder: (_, _) =>
                const SizedBox(width: 120, height: 50, child: Text('touch')),
          ),
        ),
      ),
    );
    await tester.tap(find.text('touch'));
    await tester.pumpAndSettle();
    await tester.longPress(find.text('touch'));
    await tester.pumpAndSettle();
    expect(calls, [
      'HapticFeedbackType.selectionClick',
      'HapticFeedbackType.mediumImpact',
    ]);
    debugDefaultTargetPlatformOverride = null;
    await tester.pumpWidget(const SizedBox());
  });
  testWidgets(
    'native route popup applies selection and preserves pins on cancel',
    (tester) async {
      tester.view.physicalSize = const Size(375, 812);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);
      final app = sampleState();
      final channel = const MethodChannel('com.peakpassvpn.ppvpn/app');
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      final requests = <Map<dynamic, dynamic>>[];
      int? answer = 2;
      messenger.setMockMethodCallHandler(channel, (call) async {
        if (call.method == 'chooseLine') {
          requests.add(call.arguments as Map);
          return answer;
        }
        return null;
      });
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
      await tester.pumpWidget(host(PhoneNodes(app: app)));
      await tester.longPress(find.byKey(const ValueKey('node-hk1')));
      await tester.pumpAndSettle();
      expect(requests.single['options'], [
        '自动选择（故障切换）',
        'HKG-A',
        'HKG-B',
        'SZX-R',
      ]);
      expect(app.pinnedLine('hk1'), 'HKG-B');
      expect(find.text('选择实际线路'), findsNothing);
      answer = null;
      await tester.longPress(find.byKey(const ValueKey('node-hk1')));
      await tester.pumpAndSettle();
      expect(requests.last['selected'], 2);
      expect(app.pinnedLine('hk1'), 'HKG-B');
      await tester.pumpWidget(const SizedBox());
    },
  );
  for (final page in [
    'desktop overview',
    'desktop nodes',
    'phone overview',
    'phone nodes',
  ]) {
    testWidgets('$page waits for unpublished nodes and allows refresh', (
      tester,
    ) async {
      final phone = page.startsWith('phone');
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = phone
          ? const Size(375, 812)
          : Tokens.windowSize;
      addTearDown(tester.view.reset);
      if (phone) Settings.language.value = rust.UiLanguage.english;
      final title = phone ? 'Setting Up Servers' : '节点准备中';
      final app = _WaitingApp();
      final screen = switch (page) {
        'desktop overview' => OverviewPage(app: app),
        'desktop nodes' => NodesPage(app: app),
        'phone overview' => PhoneOverview(
          app: app,
          bell: const SizedBox(),
          onNodes: () {},
        ),
        _ => PhoneNodes(app: app),
      };
      await tester.pumpWidget(host(screen));
      expect(find.byKey(const ValueKey('connect')), findsNothing);
      expect(find.byKey(const ValueKey('switch-system-proxy')), findsNothing);
      expect(find.byType(LoadingNodes), findsNothing);
      expect(find.text(title), findsOneWidget);
      // The tray asks for the same restriction without a refresh callback.
      expect(LimitedAccess.of(app.snapshot.value)?.title, title);
      expect(
        find.textContaining(phone ? 'automatically' : '自动刷新'),
        findsOneWidget,
      );
      await tester.tap(find.text(phone ? 'Refresh' : '刷新'));
      await tester.pump();
      expect(app.refreshes, 1);

      final ready = sampleState();
      app.nodes.value = ready.nodes.value;
      app.snapshot.value = ready.snapshot.value;
      await tester.pump();
      await tester.pump(const Duration(seconds: 1));
      await tester.pump();
      expect(find.text(title), findsNothing);
      expect(find.byType(LimitedAccess), findsNothing);
      await tester.pumpWidget(const SizedBox());
    });
  }
  testWidgets('phone refresh stays above the tab bar at large text sizes', (
    tester,
  ) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(320, 568);
    tester.view.padding = const FakeViewPadding(top: 50, bottom: 34);
    addTearDown(tester.view.reset);
    Settings.language.value = rust.UiLanguage.english;
    final app = _WaitingApp();
    await tester.pumpWidget(
      host(
        Builder(
          builder: (context) => MediaQuery(
            data: MediaQuery.of(context)
                .copyWith(textScaler: TextScaler.linear(Tokens.phoneTextMax)),
            child: PhoneShell(app: app),
          ),
        ),
      ),
    );
    final refresh = find.text('Refresh');
    await tester.ensureVisible(refresh);
    await tester.pumpAndSettle();
    expect(
      tester.getBottomLeft(find.widgetWithText(Button, 'Refresh')).dy,
      lessThanOrEqualTo(568 - 34 - Tokens.phoneTabBar),
    );
    await tester.tap(refresh);
    await tester.pumpAndSettle();
    expect(app.refreshes, 1);
    await tester.pumpWidget(const SizedBox());
  });
  testWidgets('restoring a stored session never shows sign-in', (tester) async {
    final app = AppState.fixed(
      const rust.UiSnapshot(
        auth: rust.UiAuth.restoring,
        profile: rust.UiProfile.loading,
        profilePrevious: false,
        phase: rust.UiPhase.off,
        standardReady: false,
        unread: 0,
        routingMode: rust.UiRoutingMode.rules,
        serviceInstalled: false,
        connectionMode: rust.UiConnectionMode.enhanced,
        canTakeOver: false,
        suggestCompatible: false,
        apiUnreachable: false,
      ),
    );
    await tester.pumpWidget(host(PhoneShell(app: app)));
    expect(find.byKey(const ValueKey('restoring-session')), findsOneWidget);
    expect(find.byType(PhoneSignIn), findsNothing);
    await tester.pumpWidget(const SizedBox());
  });
  testWidgets('node details open by touch without selecting the row', (
    tester,
  ) async {
    var selections = 0;
    await tester.pumpWidget(
      host(
        Center(
          child: SizedBox(
            width: 250,
            child: Pressable(
              onPress: () => selections++,
              builder: (context, _) => NodeIdentity(
                node: node('Los Angeles 203.0.113.12'),
                phone: true,
                tag: true,
              ),
            ),
          ),
        ),
      ),
    );
    expect(find.text('Los Angeles'), findsOneWidget);
    expect(find.text('203.0.113.12'), findsOneWidget);
    final nameRect = tester.getRect(find.text('Los Angeles'));
    final tagRect = tester.getRect(find.text('Premium'));
    expect(tagRect.center.dy, closeTo(nameRect.center.dy, 1));
    expect(
      tester.getRect(find.text('203.0.113.12')).top,
      greaterThanOrEqualTo(nameRect.bottom),
    );

    await tester.tap(find.text('Premium'));
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.text('出口 IP: 203.0.113.12'), findsOneWidget);
    expect(selections, 0);
    expect(tester.takeException(), isNull);
    await tester.pumpWidget(const SizedBox());
  });
  testWidgets(
    'phone node rows and home current-node card show class and entry tags for same-IP nodes in Chinese and English',
    (tester) async {
      tester.view.physicalSize = const Size(390, 844);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.reset);

      for (final (
            lang,
            rawName,
            city,
            kind,
            optLabel,
            ecoLabel,
            fallbackRawName,
          )
          in [
            (
              rust.UiLanguage.chinese,
              '🇺🇸洛杉矶 双 ISP 203.0.113.7',
              '洛杉矶',
              '双 ISP',
              '三网优化',
              '经济',
              '🇯🇵东京 原生 IP 经济 198.51.100.9',
            ),
            (
              rust.UiLanguage.english,
              '🇺🇸Los Angeles Dual ISP 203.0.113.7',
              'Los Angeles',
              'Dual ISP',
              'CN Optimized',
              'Economy',
              '🇯🇵Tokyo Native IP Economy 198.51.100.9',
            ),
          ]) {
        Settings.language.value = lang;
        final app = sampleState();
        final optNode = rust.UiNode(
          id: 'same-ip-opt',
          name: rawName,
          exitRegion: 'US',
          exitCountryCode: 'US',
          entryKey: 'cn-optimized',
          entryLabel: optLabel,
          udp: true,
          lines: const [rust.UiLine(key: 'l1', label: 'LAX-OPT')],
        );
        final ecoNode = rust.UiNode(
          id: 'same-ip-eco',
          name: rawName,
          exitRegion: 'US',
          exitCountryCode: 'US',
          entryKey: 'lite',
          entryLabel: ecoLabel,
          udp: true,
          lines: const [rust.UiLine(key: 'l2', label: 'LAX-ECO')],
        );
        final fallbackNode = rust.UiNode(
          id: 'fallback-name',
          name: fallbackRawName,
          exitRegion: 'JP',
          exitCountryCode: 'JP',
          entryKey: 'standard',
          udp: true,
          lines: const [rust.UiLine(key: 'l3', label: 'TYO-ECO')],
        );
        app.nodes.value = [optNode, ecoNode, fallbackNode];
        app.snapshot.value = rust.UiSnapshot(
          auth: app.snapshot.value.auth,
          deviceCode: app.snapshot.value.deviceCode,
          accountName: app.snapshot.value.accountName,
          teamName: app.snapshot.value.teamName,
          teamId: app.snapshot.value.teamId,
          profile: app.snapshot.value.profile,
          profilePrevious: app.snapshot.value.profilePrevious,
          profileRevision: app.snapshot.value.profileRevision,
          expiresAt: app.snapshot.value.expiresAt,
          phase: app.snapshot.value.phase,
          lineKey: app.snapshot.value.lineKey,
          latencyMs: app.snapshot.value.latencyMs,
          standardReady: app.snapshot.value.standardReady,
          selectedNodeId: 'same-ip-opt',
          error: app.snapshot.value.error,
          unread: app.snapshot.value.unread,
          routingMode: app.snapshot.value.routingMode,
          connectionMode: app.snapshot.value.connectionMode,
          serviceInstalled: app.snapshot.value.serviceInstalled,
          canTakeOver: app.snapshot.value.canTakeOver,
          suggestCompatible: app.snapshot.value.suggestCompatible,
          apiUnreachable: app.snapshot.value.apiUnreachable,
        );

        expect(trayNodeTitle(optNode), isNot(trayNodeTitle(ecoNode)));
        expect(trayNodeTitle(optNode), contains(optLabel));
        expect(trayNodeTitle(ecoNode), contains(ecoLabel));

        // 1. Phone node list rows: both same-IP nodes show class + entry tags.
        samplePage = null;
        await tester.pumpWidget(host(PhoneNodes(app: app)));
        await tester.pump();
        final optRow = find.byKey(const ValueKey('node-same-ip-opt'));
        final ecoRow = find.byKey(const ValueKey('node-same-ip-eco'));
        final fbRow = find.byKey(const ValueKey('node-fallback-name'));
        expect(
          find.descendant(of: optRow, matching: find.text(city)),
          findsOneWidget,
        );
        expect(
          find.descendant(of: optRow, matching: find.text(kind)),
          findsOneWidget,
        );
        expect(
          find.descendant(of: optRow, matching: find.text(optLabel)),
          findsOneWidget,
        );
        expect(
          find.descendant(of: ecoRow, matching: find.text(kind)),
          findsOneWidget,
        );
        expect(
          find.descendant(of: ecoRow, matching: find.text(ecoLabel)),
          findsOneWidget,
        );
        // Fallback node without entry_label still extracts entry tag from name.
        expect(
          find.descendant(of: fbRow, matching: find.text(ecoLabel)),
          findsOneWidget,
        );
        expect(tester.takeException(), isNull);

        // 2. Home-screen current node card: shows both class + entry tags.
        samplePage = 'overview';
        await tester.pumpWidget(host(PhoneShell(app: app)));
        await tester.pump();
        final currentCard = find.byKey(const ValueKey('current-node'));
        expect(
          find.descendant(of: currentCard, matching: find.text(city)),
          findsOneWidget,
        );
        expect(
          find.descendant(of: currentCard, matching: find.text(kind)),
          findsOneWidget,
        );
        expect(
          find.descendant(of: currentCard, matching: find.text(optLabel)),
          findsOneWidget,
        );
        expect(tester.takeException(), isNull);
        await tester.pumpWidget(const SizedBox());
      }
    },
  );
  testWidgets(
    'a read-only push never mutates an inbox message with the same id',
    (tester) async {
      final app = sampleState();
      final message = app.messages.view.value.items.first;
      expect(message.read, isFalse);
      app.messages.requestOpen((messageId: null, push: message));
      await tester.pumpWidget(
        host(
          PhoneScaffold(
            title: '消息中心',
            child: PhoneMessagesPage(app: app),
          ),
        ),
      );
      await tester.pump(const Duration(milliseconds: 600));
      await tester.pump(const Duration(milliseconds: 600));
      expect(app.messages.view.value.items.first.read, isFalse);
      expect(find.text('标为已读'), findsNothing);
      expect(find.text('标为未读'), findsNothing);
      expect(tester.takeException(), isNull);
      await tester.pumpWidget(const SizedBox());
    },
  );
  for (final scale in [1.0, 1.6]) {
    testWidgets(
      'phone inbox pushes readable detail and marks read at scale $scale',
      (tester) async {
        tester.view.physicalSize = const Size(375, 812);
        tester.view.devicePixelRatio = 1;
        addTearDown(tester.view.reset);
        final app = sampleState();
        final message = app.messages.view.value.items.first;
        await tester.pumpWidget(
          WidgetsApp(
            localizationsDelegates: FLocalizations.localizationsDelegates,
            color: const Color(0xffffffff),
            pageRouteBuilder: <T>(settings, builder) => PageRouteBuilder<T>(
              settings: settings,
              pageBuilder: (context, _, _) => builder(context),
            ),
            home: FTheme(
              data: Tokens.light.forui,
              child: MediaQuery(
                data: MediaQueryData(
                  size: const Size(375, 812),
                  textScaler: TextScaler.linear(scale),
                ),
                child: DefaultTextStyle(
                  style: Tokens.light.body,
                  child: PhoneScaffold(
                    title: '消息中心',
                    child: PhoneMessagesPage(app: app),
                  ),
                ),
              ),
            ),
          ),
        );
        await tester.pump(const Duration(milliseconds: 100));
        await tester.tap(find.text(message.title).first);
        await tester.pump(const Duration(milliseconds: 500));
        expect(find.byType(SelectableText), findsWidgets);
        expect(app.messages.view.value.items.first.read, isTrue);
        expect(tester.takeException(), isNull);
        await tester.pumpWidget(const SizedBox());
      },
    );
  }
}

class _WaitingApp extends AppState {
  _WaitingApp()
    : super.fixed(
        const rust.UiSnapshot(
          auth: rust.UiAuth.signedIn,
          profile: rust.UiProfile.nodesNotReady,
          profilePrevious: false,
          phase: rust.UiPhase.off,
          standardReady: false,
          unread: 0,
          routingMode: rust.UiRoutingMode.rules,
          serviceInstalled: false,
          connectionMode: rust.UiConnectionMode.compatible,
          canTakeOver: false,
          suggestCompatible: false,
          apiUnreachable: false,
        ),
      );

  int refreshes = 0;

  @override
  Future<bool> refreshNodes() async {
    refreshes++;
    return true;
  }
}
