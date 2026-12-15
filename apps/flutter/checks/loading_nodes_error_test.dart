import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/pages/diagnostics.dart';
import 'package:ppvpn_flutter/pages/nodes.dart';
import 'package:ppvpn_flutter/pages/overview.dart';
import 'package:ppvpn_flutter/phone/nodes.dart';
import 'package:ppvpn_flutter/phone/overview.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart' as rust;
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/widgets.dart';

class _RefreshApi implements RustLibApi {
  int refreshCalls = 0;
  Completer<void>? pendingRefresh;

  @override
  Future<void> crateApiRefreshNodes() async {
    refreshCalls++;
    final pending = pendingRefresh;
    if (pending != null) await pending.future;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

rust.UiSnapshot _snapshot({
  rust.UiProfile profile = rust.UiProfile.loading,
  rust.UiError? error,
}) => rust.UiSnapshot(
  auth: rust.UiAuth.signedIn,
  profile: profile,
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
  error: error,
);

Widget _page(String name, AppState app) => switch (name) {
  'desktop-overview' => OverviewPage(app: app),
  'desktop-nodes' => NodesPage(app: app),
  'phone-overview' => PhoneOverview(
    app: app,
    bell: const SizedBox.shrink(),
    onNodes: () {},
  ),
  'phone-nodes' => PhoneNodes(app: app),
  _ => throw ArgumentError(name),
};

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _RefreshApi();
  RustLib.initMock(api: api);

  for (final target in [
    ('desktop-overview', const Size(1000, 760)),
    ('desktop-nodes', const Size(1000, 760)),
    ('phone-overview', const Size(320, 844)),
    ('phone-nodes', const Size(320, 844)),
  ]) {
    final (name, size) = target;

    testWidgets('$name shows spinner when loading without error', (
      tester,
    ) async {
      tester.view.physicalSize = size;
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      Settings.language.value = rust.UiLanguage.chinese;

      final app = AppState.fixed(_snapshot());
      await tester.pumpWidget(PrototypeApp(notice: _page(name, app)));
      await tester.pump();

      expect(find.byType(Spinner), findsOneWidget);
      expect(find.text(S.current('loadingT')), findsOneWidget);
      expect(find.byKey(const ValueKey('loading-nodes-retry')), findsNothing);
      expect(tester.takeException(), isNull);
    });

    testWidgets('$name surfaces error and retries when loading fails', (
      tester,
    ) async {
      tester.view.physicalSize = size;
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      Settings.language.value = rust.UiLanguage.chinese;
      api.refreshCalls = 0;
      api.pendingRefresh = Completer<void>();

      final app = AppState.fixed(
        _snapshot(
          error: const rust.UiError(
            code: 'NetworkUnreachable',
            detail: 'raw internal detail must not appear',
          ),
        ),
      );
      await tester.pumpWidget(PrototypeApp(notice: _page(name, app)));
      await tester.pumpAndSettle();

      expect(find.byType(Spinner), findsNothing);
      expect(find.text(S.current('errNetT')), findsOneWidget);
      expect(find.text(S.current('errNetD')), findsOneWidget);
      expect(find.textContaining('raw internal detail'), findsNothing);
      expect(find.byType(DiagnosticsButton), findsOneWidget);

      final retry = find.byKey(const ValueKey('loading-nodes-retry'));
      expect(retry, findsOneWidget);
      expect(find.text(S.current('retry')), findsOneWidget);

      await tester.tap(retry);
      await tester.pump();
      expect(api.refreshCalls, 1);
      expect(find.text(S.current('retrying')), findsOneWidget);

      // Tapping again while in flight does not trigger a duplicate call.
      await tester.tap(retry);
      await tester.pump();
      expect(api.refreshCalls, 1);

      api.pendingRefresh!.complete();
      await tester.pumpAndSettle();
      expect(find.text(S.current('retry')), findsOneWidget);
      expect(tester.takeException(), isNull);
    });
  }

  for (final language in [rust.UiLanguage.chinese, rust.UiLanguage.english]) {
    testWidgets('localized error copy for codes in $language', (tester) async {
      tester.view.physicalSize = const Size(320, 844);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      Settings.language.value = language;

      final cases = [
        ('ServerUnavailable', 'hidden', 'loadNodesErrT', 'loadNodesServerD', true),
        ('RateLimited', 'hidden', 'loadNodesErrT', 'loadNodesRateLimitD', false),
        (
          'RequestRejected',
          'GET /api/v1/me/teams -> HTTP 403 FORBIDDEN',
          'loadNodesErrT',
          'loadNodesForbiddenD',
          false,
        ),
        (
          'ProfileFetchFailed',
          'GET /api/v1/me/proxy-profile -> HTTP 403 FORBIDDEN',
          'loadNodesErrT',
          'loadNodesForbiddenD',
          false,
        ),
        (
          'ProfileFetchFailed',
          'GET /api/v1/me/proxy-profile -> HTTP 400 BAD',
          'loadNodesErrT',
          'loadNodesErrD',
          false,
        ),
      ];
      for (final (code, detail, titleKey, descKey, showDiagnostics) in cases) {
        final app = AppState.fixed(
          _snapshot(error: rust.UiError(code: code, detail: detail)),
        );
        await tester.pumpWidget(PrototypeApp(notice: OverviewPage(app: app)));
        await tester.pumpAndSettle();
        expect(find.text(S.current(titleKey)), findsOneWidget);
        expect(find.text(S.current(descKey)), findsOneWidget);
        expect(find.textContaining('HTTP 403'), findsNothing);
        expect(
          find.byType(DiagnosticsButton),
          showDiagnostics ? findsOneWidget : findsNothing,
        );
        expect(tester.takeException(), isNull);
      }
    });
  }

  for (final name in ['desktop-nodes', 'phone-nodes']) {
    testWidgets('$name shows server setup without a stale loading error', (
      tester,
    ) async {
      tester.view.physicalSize = name.startsWith('phone')
          ? const Size(320, 844)
          : const Size(1000, 760);
      tester.view.devicePixelRatio = 1;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      Settings.language.value = rust.UiLanguage.chinese;

      final app = AppState.fixed(
        _snapshot(
          profile: rust.UiProfile.nodesNotReady,
          error: const rust.UiError(
            code: 'NetworkUnreachable',
            detail: 'stale',
          ),
        ),
      );
      await tester.pumpWidget(PrototypeApp(notice: _page(name, app)));
      await tester.pump();

      expect(find.byType(Spinner), findsNothing);
      expect(find.text(S.current('nodesWaitingT')), findsOneWidget);
      expect(find.text(S.current('nodesWaitingD')), findsOneWidget);
      expect(find.text(S.current('refresh')), findsOneWidget);
      expect(find.text(S.current('errNetT')), findsNothing);
      expect(find.byKey(const ValueKey('loading-nodes-retry')), findsNothing);
      expect(tester.takeException(), isNull);
    });
  }
}
