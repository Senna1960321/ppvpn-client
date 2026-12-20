import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/phone/native_chrome.dart';

void main() {
  testWidgets(
    'returning to the first tab while the next update is pending restores the native selection',
    (tester) async {
      debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
      addTearDown(() => debugDefaultTargetPlatformOverride = null);
      final pending = Completer<void>();
      final updates = <int>[];
      final messenger = tester.binding.defaultBinaryMessenger;
      late MethodChannel channel;
      messenger.setMockMethodCallHandler(SystemChannels.platform_views, (
        call,
      ) async {
        if (call.method == 'create') {
          final id = (call.arguments as Map)['id'];
          channel = MethodChannel('com.peakpassvpn.ppvpn/native-chrome/$id');
          messenger.setMockMethodCallHandler(channel, (call) async {
            if (call.method == 'update') {
              final selected = (call.arguments as Map)['selected'] as int;
              updates.add(selected);
              if (selected == 1) await pending.future;
            }
            return null;
          });
        }
        return null;
      });
      addTearDown(() {
        messenger.setMockMethodCallHandler(SystemChannels.platform_views, null);
        messenger.setMockMethodCallHandler(channel, null);
      });

      Widget tabs(int selected) => Directionality(
        textDirection: TextDirection.ltr,
        child: NativeChromeView(
          kind: 'tabs',
          configuration: {'selected': selected},
          onAction: (_) {},
        ),
      );
      await tester.pumpWidget(tabs(0));
      await tester.pumpAndSettle();
      await tester.pumpWidget(tabs(1));
      await tester.pumpWidget(tabs(0));
      pending.complete();
      await tester.pumpAndSettle();
      expect(updates, [0, 1, 0]);
      await tester.pumpWidget(tabs(0));
      expect(updates, [0, 1, 0]);
      await tester.pumpWidget(const SizedBox());
      debugDefaultTargetPlatformOverride = null;
    },
  );
}
