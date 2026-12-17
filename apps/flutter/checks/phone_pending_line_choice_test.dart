import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/settings.dart';
import 'package:ppvpn_flutter/src/rust/api.dart';

void main() {
  for (final update in ['replace account', 'remove line', 'reorder lines']) {
    testWidgets('a delayed line choice after $update', (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = const Size(390, 844);
      addTearDown(tester.view.reset);
      final previous = Settings.language.value;
      Settings.language.value = UiLanguage.english;
      samplePage = 'nodes';
      addTearDown(() {
        Settings.language.value = previous;
        samplePage = null;
      });
      final app = sampleState();

      const channel = MethodChannel('com.peakpassvpn.ppvpn/app');
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      final answer = Completer<int>();
      final requests = <List>[];
      messenger.setMockMethodCallHandler(channel, (call) async {
        if (call.method != 'chooseLine') return null;
        requests.add(call.arguments['options'] as List);
        return answer.future;
      });
      addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
      await tester.pumpWidget(PrototypeApp(app: app));
      await tester.pumpAndSettle();
      await tester.longPress(find.byKey(const ValueKey('node-hk1')));
      await tester.pump();
      expect(requests.single[2], 'HKG-B');
      if (update == 'replace account') {
        app.snapshot.value = const UiSnapshot(
          auth: UiAuth.signedIn,
          accountName: 'Second',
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
      } else {
        final node = app.nodeById('hk1')!;
        app.nodes.value = [
          UiNode(
            id: node.id,
            name: node.name,
            exitRegion: node.exitRegion,
            exitCountryCode: node.exitCountryCode,
            entryKey: node.entryKey,
            udp: node.udp,
            lines: [
              for (final line in node.lines.reversed)
                if (update != 'remove line' || line.key != 'HKG-B') line,
            ],
          ),
        ];
      }
      await tester.pumpAndSettle();
      answer.complete(2);
      await tester.pumpAndSettle();
      expect(app.pinnedLine('hk1'), update == 'reorder lines' ? 'HKG-B' : null);
    });
  }
}
