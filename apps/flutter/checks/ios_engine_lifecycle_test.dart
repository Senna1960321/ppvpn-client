import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/ios_engine_lifecycle.dart';

void main() {
  final binding = TestWidgetsFlutterBinding.ensureInitialized();
  const channel = MethodChannel('com.peakpassvpn.ppvpn/app');
  final events = <String>[];
  late IosEngineLifecycle lifecycle;
  late Future<int?> Function(int id) begin;
  late Future<void> Function(bool active) engine;
  late int tasks;
  late bool failEnd;

  void attach() {
    lifecycle = IosEngineLifecycle(({required bool active}) async {
      events.add(active ? 'resume' : 'suspend');
      await engine(active);
    });
  }

  void pause() {
    binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    binding.handleAppLifecycleStateChanged(AppLifecycleState.paused);
  }

  void resume() {
    binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
  }

  setUp(() {
    events.clear();
    tasks = 0;
    failEnd = false;
    begin = (id) async => id;
    engine = (_) async {};
    binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (call) async {
      switch (call.method) {
        case 'beginBackgroundTask':
          final id = ++tasks;
          events.add('begin $id');
          return begin(id);
        case 'endBackgroundTask':
          events.add('end ${call.arguments}');
          if (failEnd) throw PlatformException(code: 'expired');
          return null;
        default:
          throw UnsupportedError(call.method);
      }
    });
  });

  tearDown(() {
    lifecycle.dispose();
    binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, null);
  });

  testWidgets('registration during a pause suspends once and then resumes', (tester) async {
    pause();
    attach();
    await tester.pump();
    expect(events, ['begin 1', 'suspend', 'end 1']);
    resume();
    await tester.pump();
    expect(events, ['begin 1', 'suspend', 'end 1', 'resume']);
  });

  testWidgets('foreground startup and transient inactivity leave the engine running', (
    tester,
  ) async {
    attach();
    binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    await tester.pump();
    expect(events, isEmpty);
    binding.handleAppLifecycleStateChanged(AppLifecycleState.paused);
    await tester.pump();
    expect(events, ['begin 1', 'suspend', 'end 1']);
  });

  testWidgets('each pause takes a task immediately while Rust work stays ordered', (tester) async {
    final stopping = Completer<void>();
    engine = (active) async {
      if (!active) await stopping.future;
    };
    pause();
    attach();
    await tester.pump();
    resume();
    pause();
    await tester.pump();
    expect(events, ['begin 1', 'suspend', 'begin 2']);
    stopping.complete();
    await tester.pump();
    expect(events, ['begin 1', 'suspend', 'begin 2', 'end 1', 'resume', 'suspend', 'end 2']);
  });

  testWidgets('failure to acquire a task still requests suspension', (tester) async {
    begin = (_) async => throw PlatformException(code: 'unavailable');
    attach();
    pause();
    resume();
    await tester.pump();
    expect(events, ['begin 1', 'suspend', 'resume']);
  });

  testWidgets('an engine error ends the task and does not block resume', (tester) async {
    engine = (active) async {
      if (!active) throw StateError('stop failed');
    };
    attach();
    pause();
    resume();
    await tester.pump();
    expect(events, ['begin 1', 'suspend', 'end 1', 'resume']);
  });

  testWidgets('failure ending a task leaves the queue usable', (tester) async {
    failEnd = true;
    attach();
    pause();
    resume();
    await tester.pump();
    expect(events, ['begin 1', 'suspend', 'end 1', 'resume']);
  });

  testWidgets('a denied task has no identifier to end', (tester) async {
    begin = (_) async => null;
    pause();
    attach();
    await tester.pump();
    expect(events, ['begin 1', 'suspend']);
  });

  testWidgets('dispose while acquiring ends the task without restarting the client', (
    tester,
  ) async {
    final pending = Completer<int?>();
    begin = (_) => pending.future;
    attach();
    pause();
    resume();
    await tester.pump();
    expect(events, ['begin 1']);
    lifecycle.dispose();
    pending.complete(7);
    await tester.pump();
    expect(events, ['begin 1', 'end 7']);
  });
}
