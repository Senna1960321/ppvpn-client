import 'package:flutter/gestures.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/node_identity.dart';
import 'package:ppvpn_flutter/pages/nodes.dart';
import 'package:ppvpn_flutter/pages/overview.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/widgets.dart';

class _SelectionApi implements RustLibApi {
  final requests = <String>[];

  @override
  Future<void> crateApiSelectNode({required String nodeId}) async {
    requests.add(nodeId);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

enum _Refresh { reorder, remove, sameIds }

void main() {
  late _SelectionApi api;
  late AppState app;
  late UiNode active, target, neighbor;

  setUp(() {
    api = _SelectionApi();
    RustLib.initMock(api: api);
    app = sampleState();
    app.latency.value = const {};
    [active, target, neighbor] = app.nodes.value.take(3).toList();
    app.nodes.value = [active, target, neighbor];
  });
  tearDown(() => RustLib.dispose());

  Finder row(UiNode node) => find.byWidgetPredicate(
    (w) => w is Pressable && w.label == nodeTitle(node),
  );
  Finder item(UiNode node) => find.byWidgetPredicate(
    (w) => w is NodeInlineName && w.node.id == node.id,
  );

  Future<void> show(WidgetTester tester, {bool picker = false}) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(1100, 800);
    addTearDown(tester.view.reset);
    final page = picker
        ? Center(
            child: NodePicker(app: app, selectedId: active.id),
          )
        : NodesPage(app: app);
    await tester.pumpWidget(PrototypeApp(notice: page));
    if (picker) await tester.tap(find.byKey(const ValueKey('node-picker')));
    await tester.pumpAndSettle();
  }

  testWidgets(
    'refresh cancels pending inspection and keeps the last confirmed footer',
    (tester) async {
      await show(tester);
      Future<void> click(UiNode node) =>
          tester.tap(row(node), kind: PointerDeviceKind.mouse);
      void expectFooter(UiNode node) {
        final proxy = app.proxies.value[node.id]!;
        final actions = tester.widgetList<CopyButton>(find.byType(CopyButton));
        expect(actions.map((button) => button.text), [
          ProxyRows.url(proxy, 'http'),
          ProxyRows.url(proxy, 'socks5h'),
        ]);
      }

      await click(neighbor);
      await tester.pump(const Duration(milliseconds: 400));
      await tester.pumpAndSettle();
      expectFooter(neighbor);
      await click(target);
      await tester.pump(const Duration(milliseconds: 80));
      // Flutter has not yet ruled out a double click.
      app.nodes.value = [target, active, neighbor];
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      await tester.pumpAndSettle();
      expectFooter(neighbor);
      expect(api.requests, isEmpty);
    },
  );

  testWidgets(
    'two clicks on different nodes at one position cannot switch nodes',
    (tester) async {
      await show(tester);
      final pos = tester.getCenter(row(target));
      await tester.tapAt(pos, kind: PointerDeviceKind.mouse);
      await tester.pump(const Duration(milliseconds: 80));
      app.nodes.value = [active, neighbor, target];
      await tester.pump();
      expect(tester.getCenter(row(neighbor)), pos);
      await tester.tapAt(pos, kind: PointerDeviceKind.mouse);
      await tester.pump(const Duration(milliseconds: 400));
      await tester.pumpAndSettle();
      expect(api.requests, isEmpty);
    },
  );

  for (final picker in [false, true]) {
    final action = picker ? 'Overview press' : 'Nodes double click';
    for (final change in _Refresh.values) {
      testWidgets('$action during refresh (${change.name})', (tester) async {
        await show(tester, picker: picker);
        Future<TestGesture> press(UiNode node) async {
          final pos = tester.getCenter(picker ? item(node) : row(node));
          if (!picker) {
            await tester.tapAt(pos, kind: PointerDeviceKind.mouse);
            await tester.pump(const Duration(milliseconds: 80));
          }
          return tester.startGesture(pos, kind: PointerDeviceKind.mouse);
        }

        final gesture = await press(target);
        await tester.pump(const Duration(milliseconds: 48));
        app.nodes.value = switch (change) {
          _Refresh.reorder => [active, neighbor, target],
          _Refresh.remove => [active, neighbor],
          _Refresh.sameIds => sampleState().nodes.value.take(3).toList(),
        };
        await tester.pump();
        await gesture.up();
        await tester.pumpAndSettle();
        if (change == _Refresh.sameIds) {
          expect(api.requests, [target.id]);
        } else {
          expect(api.requests, isEmpty);
          final next = await press(neighbor);
          await next.up();
          await tester.pumpAndSettle();
          expect(api.requests, [neighbor.id]);
        }
      });
    }
  }

  void replace({bool account = false}) {
    app.snapshot.value = UiSnapshot(
      auth: UiAuth.signedIn,
      accountName: account ? 'Second' : app.snapshot.value.accountName,
      teamId: account ? app.snapshot.value.teamId : 'another',
      selectedNodeId: active.id,
      profile: UiProfile.ready,
      profilePrevious: false,
      phase: UiPhase.off,
      standardReady: true,
      unread: 0,
      routingMode: UiRoutingMode.rules,
      serviceInstalled: false,
      connectionMode: UiConnectionMode.compatible,
      canTakeOver: false,
      suggestCompatible: false,
      apiUnreachable: false,
    );
    app.nodes.value = sampleState().nodes.value.take(3).toList();
  }

  for (final account in [false, true]) {
    testWidgets(
      'desktop inspection resets on ${account ? "account" : "team"} replacement',
      (tester) async {
        await show(tester);
        await tester.tap(row(target), kind: PointerDeviceKind.mouse);
        await tester.pump(const Duration(milliseconds: 400));
        await tester.pumpAndSettle();
        expect(tester.widget<Pressable>(row(target)).selected, isTrue);
        replace(account: account);
        await tester.pumpAndSettle();
        expect(tester.widget<Pressable>(row(active)).selected, isTrue);
        expect(tester.widget<Pressable>(row(target)).selected, isFalse);
      },
    );
  }

  testWidgets('an inspection waiting for a double-click cannot cross teams', (
    tester,
  ) async {
    await show(tester);
    await tester.tap(row(target), kind: PointerDeviceKind.mouse);
    await tester.pump(const Duration(milliseconds: 80));
    replace();
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pumpAndSettle();
    expect(tester.widget<Pressable>(row(active)).selected, isTrue);
    expect(api.requests, isEmpty);

    await tester.tap(row(target), kind: PointerDeviceKind.mouse);
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pumpAndSettle();
    expect(tester.widget<Pressable>(row(target)).selected, isTrue);
  });

  for (final picker in [false, true]) {
    for (final change in [
      'account',
      'team',
      'repaint',
      'removed',
      'retained',
    ]) {
      testWidgets('desktop node activation after $change (picker=$picker)', (
        tester,
      ) async {
        await show(tester, picker: picker);
        final pos = tester.getCenter(picker ? item(target) : row(target));
        if (!picker) {
          await tester.tapAt(pos, kind: PointerDeviceKind.mouse);
          await tester.pump(const Duration(milliseconds: 80));
        }
        final press = await tester.startGesture(
          pos,
          kind: PointerDeviceKind.mouse,
        );
        await tester.pump(const Duration(milliseconds: 48));
        if (change == 'removed') {
          app.nodes.value = [active, neighbor];
        } else if (change == 'retained') {
          app.nodes.value = List.of(app.nodes.value);
        } else {
          replace(account: change == 'account');
        }
        if (change == 'repaint') await tester.pump();
        await press.up();
        await tester.pumpAndSettle();
        expect(api.requests, change == 'retained' ? [target.id] : isEmpty);
      });
    }
  }
}
