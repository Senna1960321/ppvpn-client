import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/desktop_visibility.dart';

void main() {
  test('starts in background when launched hidden in the tray', () {
    final events = <bool>[];
    final visibility = DesktopVisibility(
      initialVisible: false,
      onForeground: events.add,
    );

    expect(visibility.foreground, isFalse);
    expect(events, [false]);

    // OS lifecycle resume while still hidden in the tray must not flip foreground on.
    visibility.setAppActive(false);
    visibility.setAppActive(true);
    expect(visibility.foreground, isFalse);
    expect(events, [false]);

    // Showing the window from the tray flips foreground on once.
    visibility.setWindowShown();
    expect(visibility.foreground, isTrue);
    expect(events, [false, true]);
  });

  test('close-to-tray, minimize, restore, and app lifecycle transitions deduplicate cleanly', () {
    final events = <bool>[];
    final visibility = DesktopVisibility(
      initialVisible: true,
      onForeground: events.add,
    );

    expect(events, [true]);

    // Minimize stops streaming; focus while minimized restores it.
    visibility.onWindowMinimize();
    expect(visibility.foreground, isFalse);
    expect(events, [true, false]);

    visibility.onWindowRestore();
    expect(visibility.foreground, isTrue);
    expect(events, [true, false, true]);

    // Close hides to tray -> false; duplicate hide is ignored.
    visibility.setWindowHidden();
    visibility.setWindowHidden();
    expect(visibility.foreground, isFalse);
    expect(events, [true, false, true, false]);

    // Window focus while hidden in tray cannot re-enable foreground.
    visibility.onWindowFocus();
    expect(visibility.foreground, isFalse);
    expect(events, [true, false, true, false]);

    // Re-open window -> true, then macOS lifecycle pause -> false, resume -> true.
    visibility.setWindowShown();
    visibility.setAppActive(false);
    visibility.setAppActive(true);
    expect(events, [true, false, true, false, true, false, true]);
  });
}
