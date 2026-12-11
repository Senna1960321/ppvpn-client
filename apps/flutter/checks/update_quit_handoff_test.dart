import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/updates.dart';

class UpdateApi implements RustLibApi {
  final installs = <bool>[];
  int userQuits = 0;

  @override
  UiUpdater crateApiStartUpdater() => const UiUpdater(
    installs: true,
    autoCheck: true,
    build: '1',
    upgradeCommand: '',
  );
  @override
  bool? crateApiAutoUpdate() => true;
  @override
  bool crateApiSetAutoUpdate({required bool enabled}) => true;
  @override
  void crateApiSetAutoCheckUpdates({required bool enabled}) {}
  @override
  Future<UiSilentUpdate> crateApiSilentUpdateState() async =>
      const UiSilentUpdate(available: true, installing: false);
  @override
  Future<UiSilentPrepared> crateApiSilentUpdatePrepare() async =>
      UiSilentPrepared.ready;
  @override
  Future<bool> crateApiSilentUpdateInstall({required bool relaunch}) async {
    installs.add(relaunch);
    return true;
  }

  @override
  void crateApiMarkUserQuit() {
    userQuits++;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  testWidgets(
    'manual quit owns an accepted idle install while visibility is being rechecked',
    (tester) async {
      final api = UpdateApi();
      RustLib.initMock(api: api);
      addTearDown(RustLib.dispose);
      const channel = MethodChannel('ppvpn/update');
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      messenger.setMockMethodCallHandler(
        channel,
        (call) async => call.method == 'state'
            ? {'available': true, 'autoCheck': true}
            : null,
      );
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));

      var automaticQuits = 0;
      final checks = <Completer<bool>>[];
      await Updates.start(
        idle: () {
          final check = Completer<bool>();
          checks.add(check);
          return check.future;
        },
        quit: () async {
          automaticQuits++;
        },
      );
      // Disable updates while the first idle check is pending.
      await Updates.setAutoUpdate(true);
      await tester.pump(const Duration(minutes: 1));
      expect(checks, hasLength(1));
      await Updates.setAutoUpdate(false);
      checks.first.complete(true);
      await tester.pump();
      expect(api.installs, isEmpty);

      // Enable again, let the service accept, then quit during the recheck.
      await Updates.setAutoUpdate(true);
      await tester.pump(const Duration(minutes: 1));
      expect(checks, hasLength(2));
      checks[1].complete(true);
      await tester.pump();
      expect(checks, hasLength(3));
      expect(api.installs, [true]);

      final accepted = await Updates.quitting();
      if (!accepted && Updates.readyAtQuit) await Updates.installAtQuit();
      checks.last.complete(true);
      await tester.pump();
      expect(api.installs, [true]);
      expect(api.userQuits, 1);
      expect(automaticQuits, 0);
    },
  );
}
