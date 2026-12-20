import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/app_state.dart';
import 'package:ppvpn_flutter/main.dart';
import 'package:ppvpn_flutter/pages/diagnostics.dart';
import 'package:ppvpn_flutter/pages/overview.dart';
import 'package:ppvpn_flutter/pages/settings.dart';
import 'package:ppvpn_flutter/sample.dart';
import 'package:ppvpn_flutter/src/rust/api.dart' as rust;
import 'package:ppvpn_flutter/src/rust/frb_generated.dart';
import 'package:ppvpn_flutter/strings.dart';

class _Diagnostics implements RustLibApi {
  late Completer<String> report;

  @override
  Future<String> crateApiDiagnoseReachability() => report.future;

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Connections extends AppState {
  _Connections() : super.fixed(sampleState().snapshot.value);
  int connections = 0;
  @override
  Future<void> connectIn(rust.UiConnectionMode mode) async {
    connections++;
  }
}

void relogin(AppState app) {
  final previous = app.snapshot.value;
  app.snapshot.value = const rust.UiSnapshot(
    auth: rust.UiAuth.signedOut,
    profile: rust.UiProfile.loading,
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
  );
  app.snapshot.value = previous;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Diagnostics();
  RustLib.initMock(api: api);

  for (final tapStale in [true, false]) {
    testWidgets(
      'enhanced prompt expires across sign in (stale tap=$tapStale)',
      (tester) async {
        final app = _Connections();
        await tester.pumpWidget(
          PrototypeApp(
            notice: Builder(
              builder: (context) => GestureDetector(
                onTap: () => turnOnEnhanced(context, app),
                child: const Text('Enhanced'),
              ),
            ),
          ),
        );
        await tester.tap(find.text('Enhanced'));
        await tester.pumpAndSettle();
        final action = find.text(S.current('installGo'));
        expect(action, findsOneWidget);
        relogin(app);
        // The old button is still hit-testable until the next frame.
        if (tapStale) await tester.tap(action);
        await tester.pumpAndSettle();
        expect(action, findsNothing);
        expect(app.connections, 0);

        await tester.tap(find.text('Enhanced'));
        await tester.pumpAndSettle();
        await tester.tap(action);
        await tester.pumpAndSettle();
        expect(app.connections, 1);
      },
    );
  }

  for (final pending in [false, true]) {
    testWidgets('settings retires diagnostics on logout (pending=$pending)', (
      tester,
    ) async {
      final app = sampleState();
      api.report = Completer<String>();
      await tester.pumpWidget(PrototypeApp(notice: SettingsPage(app: app)));
      final entry = find.text(S.current('diagnosticsRun'));
      final dialog = find.byType(DiagnosticsView);
      await tester.ensureVisible(entry);
      await tester.pumpAndSettle();
      await tester.tap(entry);
      await tester.pumpAndSettle();
      await tester.tap(find.descendant(of: dialog, matching: entry));
      await tester.pump();
      if (!pending) {
        api.report.complete('Previous report');
        await tester.pumpAndSettle();
        expect(find.text('Previous report'), findsOneWidget);
      }
      relogin(app);
      await tester.pump();
      if (pending) api.report.complete('Previous report');
      await tester.pumpAndSettle();
      expect(dialog, findsNothing);
      expect(find.text('Previous report'), findsNothing);

      await tester.tap(entry);
      await tester.pumpAndSettle();
      expect(dialog, findsOneWidget);
      expect(find.text('Previous report'), findsNothing);
    });
  }
}
