import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

import '../lib/main.dart' show PrototypeApp;
import '../lib/pages/settings.dart';
import '../lib/src/rust/frb_generated.dart';
import '../lib/strings.dart';
import '../lib/updates.dart';

class _Preferences implements RustLibApi {
  bool saved = false;
  final values = <bool>[];
  @override
  bool crateApiSetAutoUpdate({required bool enabled}) {
    values.add(enabled);
    return saved;
  }

  @override
  void crateApiSetAutoCheckUpdates({required bool enabled}) {}
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  for (final enabled in [false, true]) {
    testWidgets(
      'an unsaved auto update switch offers retry (enabled=$enabled)',
      (tester) async {
        final api = _Preferences();
        RustLib.initMock(api: api);
        addTearDown(RustLib.dispose);
        final messenger = tester.binding.defaultBinaryMessenger;
        const channel = MethodChannel('ppvpn/update');
        messenger.setMockMethodCallHandler(channel, (_) async => null);
        addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
        Updates.autoUpdate.value = !enabled;
        await tester.pumpWidget(
          PrototypeApp(
            notice: const SingleChildScrollView(
              child: SizedBox(width: 320, child: VersionSettings()),
            ),
          ),
        );
        final s = S.current;
        expect(find.text(s('preferencesSaveFailed')), findsNothing);
        await Updates.setAutoUpdate(enabled);
        await tester.pumpAndSettle();
        expect(find.text(s('preferencesSaveFailed')), findsOneWidget);
        expect(Updates.autoUpdate.value, enabled);
        await tester.tap(find.text(s('retry')));
        await tester.pumpAndSettle();
        expect(find.text(s('preferencesSaveFailed')), findsOneWidget);
        api.saved = true;
        await tester.tap(find.text(s('retry')));
        await tester.pumpAndSettle();
        expect(api.values, [enabled, enabled, enabled]);
        expect(find.text(s('preferencesSaveFailed')), findsNothing);
        expect(Updates.autoUpdate.value, enabled);
      },
    );
  }
}
