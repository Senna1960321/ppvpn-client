import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';
import 'package:ppvpn_flutter/theme.dart';

class _Routing implements RustLibApi {
  final writes = <Completer<void>>[];
  final events = Completer<UiEvents>();
  @override
  Future<UiEvents> crateApiNextEvents() => events.future;
  @override
  void crateApiShutdown() => events.complete(const UiEvents(probes: []));

  @override
  Future<void> crateApiSetRoutingMode({required UiRoutingMode mode}) {
    expect(mode, UiRoutingMode.global);
    final result = Completer<void>();
    writes.add(result);
    return result.future;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

UiSnapshot _account(String name, {UiRoutingMode mode = UiRoutingMode.rules}) =>
    UiSnapshot(
      auth: UiAuth.signedIn,
      accountName: name,
      profile: UiProfile.ready,
      profilePrevious: false,
      phase: UiPhase.off,
      standardReady: true,
      unread: 0,
      routingMode: mode,
      connectionMode: UiConnectionMode.compatible,
      serviceInstalled: false,
      canTakeOver: false,
      suggestCompatible: false,
      apiUnreachable: false,
    );

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() async {
    await (FontLoader(Tokens.sans)..addFont(
          rootBundle.load('packages/forui/assets/fonts/inter/Inter.ttf'),
        ))
        .load();
  });

  for (final entry in [
    'desktop settings',
    'phone settings',
    'phone overview',
    'phone overview then settings',
  ]) {
    testWidgets('routing failure and retry via $entry', (tester) async {
      final previous = samplePage;
      final language = Settings.language.value;
      final chinese = entry == 'phone settings';
      Settings.language.value = chinese
          ? UiLanguage.chinese
          : UiLanguage.english;
      final failed = chinese
          ? '分流模式切换失败，请重试。'
          : 'Could not change routing. Please try again.';
      final api = _Routing();
      RustLib.initMock(api: api);
      samplePage = entry.contains('overview') ? 'overview' : 'settings';
      final phone = entry.startsWith('phone');
      final app = AppState(_account('A'));
      app.nodes.value = sampleState().nodes.value;
      addTearDown(() {
        samplePage = previous;
        Settings.language.value = language;
        app.stop();
        RustLib.dispose();
      });
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = phone
          ? const Size(390, 844)
          : Tokens.windowSize;
      addTearDown(tester.view.reset);
      Future<void> settle() async {
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 500));
        await tester.pump();
      }

      await tester.pumpWidget(PrototypeApp(app: app));
      await settle();

      Future<void> attempt() async {
        if (phone) {
          final row = find.text(S.current('routing'));
          await tester.ensureVisible(row);
          await tester.tap(row);
          await settle();
        }
        await tester.tap(find.text(S.current('global')));
        await settle();
      }

      await attempt();
      expect(api.writes, hasLength(1));
      if (entry.endsWith('then settings')) {
        await tester.tap(find.byKey(const ValueKey('tab-me')));
        await settle();
      }
      api.writes.single.completeError(
        StateError('fixture routing write error'),
      );
      await settle();
      expect(app.snapshot.value.routingMode, UiRoutingMode.rules);
      expect(find.textContaining('fixture routing write error'), findsNothing);
      expect(
        tester.getSemantics(find.text(failed)),
        isSemantics(label: failed, isLiveRegion: true),
      );
      await attempt();
      expect(api.writes, hasLength(2));
      app.snapshot.value = _account('A', mode: UiRoutingMode.global);
      api.writes.last.complete();
      await settle();
      expect(find.text(failed), findsNothing);
      expect(find.text(S.current('global')), findsOneWidget);
    });
  }

  test('a superseded routing failure cannot replace newer feedback', () async {
    final api = _Routing();
    RustLib.initMock(api: api);
    final app = AppState(_account('A'));
    addTearDown(() {
      app.stop();
      RustLib.dispose();
    });

    Future<void> change() => app.setRoutingMode(UiRoutingMode.global);
    final first = change();
    final next = change();
    api.writes.last.complete();
    await next;
    api.writes.first.completeError(StateError('late'));
    await first;
    expect(app.routingChangeFailed.value, isFalse);

    final failed = change();
    api.writes.last.completeError(StateError('rejected'));
    await failed;
    expect(app.routingChangeFailed.value, isTrue);
    app.snapshot.value = _account('B');
    expect(app.routingChangeFailed.value, isFalse);

    final pending = change();
    app.snapshot.value = _account('C');
    api.writes.last.completeError(StateError('stale account'));
    await pending;
    expect(app.routingChangeFailed.value, isFalse);
  });
}
