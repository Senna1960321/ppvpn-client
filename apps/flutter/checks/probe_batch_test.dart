import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart' show PrototypeApp;
import 'package:ppvpn_flutter/phone/phone.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';

class ProbeApi implements RustLibApi {
  ProbeApi(this.nodes);

  final List<UiNode> nodes;
  final batches = <Completer<void>>[];
  final ids = <int>[];
  Completer<UiEvents>? events;

  @override
  List<UiNode> crateApiNodes() => nodes;

  @override
  Future<List<UiLocalProxy>> crateApiLocalProxies({required int generation}) async => [];

  @override
  Future<UiEvents> crateApiNextEvents() {
    events = Completer<UiEvents>();
    return events!.future;
  }

  final signOut = Completer<void>();

  @override
  Future<void> crateApiSignOut() => signOut.future;

  int _batch = 0;

  @override
  int crateApiBeginProbe() => ++_batch;

  @override
  Future<void> crateApiProbeAll({required UiProbeMethod method, required int batch}) {
    ids.add(batch);
    final request = Completer<void>();
    batches.add(request);
    return request.future;
  }

  @override
  void crateApiShutdown() => events?.complete(const UiEvents(probes: []));

  Future<void> result(UiProbe probe) async {
    events!.complete(UiEvents(probes: [probe]));
    await Future<void>.delayed(Duration.zero);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  late ProbeApi api;
  late AppState app;

  setUp(() {
    final sample = sampleState();
    api = ProbeApi(sample.nodes.value.take(2).toList());
    RustLib.initMock(api: api);
    app = AppState(sample.snapshot.value);
  });

  tearDown(() async {
    app.stop();
    await Future<void>.delayed(Duration.zero);
    RustLib.dispose();
  });

  test('a rejected batch settles its pending nodes and reports the error', () async {
    final pending = app.testAll(UiProbeMethod.tcp);
    expect(app.latency.value.values.every((value) => value is LatencyTesting), isTrue);

    api.batches.single.completeError(StateError('standard core unavailable'));
    await pending;

    expect(app.actionError.value, contains('standard core unavailable'));
    expect(app.latency.value.keys, unorderedEquals(api.nodes.map((node) => node.id)));
    expect(app.latency.value.values.every((value) => value is LatencyFailed), isTrue);
  });

  test('failure preserves results already delivered by the event loop', () async {
    final pending = app.testAll(UiProbeMethod.tcp);
    final id = api.nodes.first.id;
    await api.result(UiProbe(batch: api.ids.last, nodeId: id, success: true, timedOut: false, latencyMs: 23));
    api.batches.single.completeError(StateError('connection ended'));
    await pending;

    expect((app.latency.value[id] as LatencyMs).ms, 23);
    expect(app.latency.value[api.nodes.last.id], isA<LatencyFailed>());
  });

  test('an older failure leaves a newer batch pending until its results arrive', () async {
    final first = app.testAll(UiProbeMethod.tcp);
    final second = app.testAll(UiProbeMethod.connect);
    api.batches.first.completeError(StateError('old request failed'));
    await first;
    expect(app.actionError.value, isNull);
    expect(app.latency.value.values.every((value) => value is LatencyTesting), isTrue);

    for (final node in api.nodes) {
      await api.result(UiProbe(batch: api.ids.last, nodeId: node.id, success: true, timedOut: false, latencyMs: 42));
    }
    api.batches.last.complete();
    await second;
    expect(app.latency.value.values.every((value) => value is LatencyMs), isTrue);
  });

  test('failure of the newer batch cannot leave the older pending state behind', () async {
    final first = app.testAll(UiProbeMethod.tcp);
    final second = app.testAll(UiProbeMethod.connect);
    api.batches.last.completeError(StateError('new request failed'));
    await second;
    expect(app.latency.value.values.every((value) => value is LatencyFailed), isTrue);
    api.batches.first.completeError(StateError('old request failed'));
    await first;
    expect(app.latency.value.values.every((value) => value is LatencyFailed), isTrue);
  });

  test('a late failure does not restore removed entries or overwrite other results', () async {
    final pending = app.testAll(UiProbeMethod.tcp);
    app.latency.value = {'replacement': const LatencyMs(18)};
    api.batches.single.completeError(StateError('old request failed'));
    await pending;

    expect(app.latency.value.keys, ['replacement']);
    expect((app.latency.value['replacement'] as LatencyMs).ms, 18);
  });

  test('success leaves pending nodes for asynchronous results and preserves their types', () async {
    final pending = app.testAll(UiProbeMethod.tcp);
    api.batches.single.complete();
    await pending;
    expect(app.latency.value.values.every((value) => value is LatencyTesting), isTrue);
    expect(app.actionError.value, isNull);

    await api.result(UiProbe(batch: api.ids.last, nodeId: api.nodes.first.id, success: false, timedOut: true));
    await api.result(UiProbe(batch: api.ids.last, nodeId: api.nodes.last.id, success: false, timedOut: false));
    expect(app.latency.value[api.nodes.first.id], isA<LatencyTimeout>());
    expect(app.latency.value[api.nodes.last.id], isA<LatencyFailed>());
  });

  testWidgets('two phone Test All activations before a frame start one batch', (tester) async {
    tester.view.physicalSize = const Size(430, 932);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final originalPage = samplePage;
    samplePage = 'nodes';
    addTearDown(() => samplePage = originalPage);
    await tester.pumpWidget(PrototypeApp(notice: PhoneShell(app: app)));
    final testAll = find.byKey(const ValueKey('test-all'));

    await tester.tap(testAll);
    await tester.tap(testAll);
    expect(api.batches, hasLength(1));
    await tester.pump(const Duration(milliseconds: 100));
    await tester.tap(testAll);
    expect(api.batches, hasLength(1));

    api.batches.first.complete();
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));
    await tester.tap(testAll);
    expect(api.batches, hasLength(2));
    api.batches.last.complete();
    await tester.pump(const Duration(milliseconds: 100));
    await tester.pumpWidget(const SizedBox());
  });

  testWidgets('reopening Nodes cannot hand a late result to the next test', (tester) async {
    tester.view.physicalSize = const Size(430, 932);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final originalPage = samplePage;
    samplePage = 'nodes';
    addTearDown(() => samplePage = originalPage);
    await tester.pumpWidget(PrototypeApp(notice: PhoneShell(app: app)));
    await tester.pump(const Duration(milliseconds: 500));

    Future<void> tap(String key) async {
      await tester.tap(find.byKey(ValueKey(key)));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 550));
    }

    await tap('test-all');
    await tap('tab-me');
    await tap('tab-nodes');
    await tap('test-all');
    expect(api.batches, hasLength(2));
    final id = api.nodes.first.id;
    Future<void> finish(int index, int ms) async {
      // The event pump was started outside the widget test's fake clock.
      await tester.runAsync(
        () => api.result(UiProbe(batch: api.ids[index], nodeId: id, success: true, timedOut: false, latencyMs: ms)),
      );
      api.batches[index].complete();
      await tester.pump();
    }

    await finish(1, 18);
    expect((app.latency.value[id] as LatencyMs).ms, 18);
    await finish(0, 456);
    expect((app.latency.value[id] as LatencyMs).ms, 18);
  });

  test('a late timeout cannot replace a newer pending result or failure', () async {
    final first = app.testAll(UiProbeMethod.icmp);
    final second = app.testAll(UiProbeMethod.tcp);
    final id = api.nodes.first.id;
    final old = UiProbe(batch: api.ids.first, nodeId: id, success: false, timedOut: true);
    await api.result(old);
    expect(app.latency.value[id], isA<LatencyTesting>());
    api.batches.last.completeError(StateError('new request failed'));
    await second;
    await api.result(old);
    api.batches.first.complete();
    await first;
    expect(app.latency.value[id], isA<LatencyFailed>());
    expect(app.actionError.value, contains('new request failed'));
  });

  test('sign-out retires the batch before the signed-out snapshot arrives', () async {
    final pending = app.testAll(UiProbeMethod.tcp);
    final old = UiProbe(
      batch: api.ids.single,
      nodeId: api.nodes.first.id,
      success: true,
      timedOut: false,
      latencyMs: 11,
    );
    await api.result(old);
    final signOut = app.signOut();
    expect(app.latency.value, isEmpty);
    await api.result(old);
    api.batches.single.completeError(StateError('request retired'));
    await pending;
    expect(app.latency.value, isEmpty);
    expect(app.actionError.value, isNull);
    api.signOut.complete();
    await signOut;
  });

  for (final restart in [false, true]) {
    test('a ${restart ? "core restart" : "new revision"} invalidates queued probes even for the same IDs', () async {
      final pending = app.testAll(UiProbeMethod.tcp);
      final node = api.nodes.first;
      final old = UiProbe(batch: api.ids.single, nodeId: node.id, success: true, timedOut: false, latencyMs: 22);
      await api.result(old);
      final initial = app.snapshot.value;
      api.events!.complete(UiEvents(snapshot: initial, probes: const []));
      await Future<void>.delayed(Duration.zero);
      expect((app.latency.value[node.id] as LatencyMs).ms, 22);

      final changed = UiSnapshot(
        auth: initial.auth,
        teamId: initial.teamId,
        accountName: initial.accountName,
        profile: initial.profile,
        profilePrevious: initial.profilePrevious,
        profileRevision: restart ? initial.profileRevision : 'next',
        localProxyGeneration: restart ? 2 : initial.localProxyGeneration,
        phase: initial.phase,
        standardReady: true,
        unread: 0,
        routingMode: initial.routingMode,
        connectionMode: initial.connectionMode,
        serviceInstalled: false,
        canTakeOver: false,
        suggestCompatible: false,
        apiUnreachable: false,
      );
      api.events!.complete(UiEvents(snapshot: changed, probes: [old]));
      await Future<void>.delayed(Duration.zero);
      expect(app.latency.value, isEmpty);
      await api.result(old);
      api.batches.single.completeError(StateError('retired'));
      await pending;
      expect(app.latency.value, isEmpty);
      expect(app.actionError.value, isNull);
    });
  }
}
