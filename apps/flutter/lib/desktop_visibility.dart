// Desktop window visibility coordinator (macOS / Windows): drives
// `setNotificationForeground` from tray-hide, minimize, restore/show, and
// optional OS lifecycle state so unread SSE streams run only while the
// window is visible in the foreground.

import 'package:window_manager/window_manager.dart';

class DesktopVisibility with WindowListener {
  DesktopVisibility({
    required bool initialVisible,
    bool initialAppActive = true,
    required this.onForeground,
  }) : _windowVisible = initialVisible,
       _minimized = false,
       _appActive = initialAppActive {
    _emit(force: true);
  }

  final void Function(bool foreground) onForeground;
  bool _windowVisible;
  bool _minimized;
  bool _appActive;
  bool? _lastEmitted;

  /// True only when the desktop window is visible, not minimized, and active.
  bool get foreground => _windowVisible && !_minimized && _appActive;

  /// Marks the window hidden in the tray (launch hidden, close-to-tray, or update hide).
  void setWindowHidden() {
    _windowVisible = false;
    _emit();
  }

  /// Marks the window shown to the user (open from tray, reactivation, or deferred show).
  void setWindowShown() {
    _windowVisible = true;
    _minimized = false;
    _emit();
  }

  /// Combines OS app-lifecycle state (macOS) with window visibility so a lifecycle
  /// resume cannot flip a tray-hidden window back to foreground.
  void setAppActive(bool active) {
    _appActive = active;
    _emit();
  }

  @override
  void onWindowMinimize() {
    _minimized = true;
    _emit();
  }

  @override
  void onWindowRestore() {
    _windowVisible = true;
    _minimized = false;
    _emit();
  }

  @override
  void onWindowFocus() {
    if (_windowVisible && _minimized) {
      _minimized = false;
      _emit();
    }
  }

  void _emit({bool force = false}) {
    final next = foreground;
    if (!force && _lastEmitted == next) return;
    _lastEmitted = next;
    onForeground(next);
  }
}
