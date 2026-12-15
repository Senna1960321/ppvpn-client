import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

/// Suspend only the UI engine. The system tunnel runs independently.
class IosEngineLifecycle with WidgetsBindingObserver {
  IosEngineLifecycle(this._setAppForeground) {
    final binding = WidgetsBinding.instance;
    binding.addObserver(this);
    // Startup awaits platform and Rust initialization. A pause during that
    // interval is still in lifecycleState but addObserver does not replay it.
    if (binding.lifecycleState == AppLifecycleState.paused) {
      didChangeAppLifecycleState(AppLifecycleState.paused);
    }
  }

  final Future<void> Function({required bool active}) _setAppForeground;
  static const _native = MethodChannel('com.peakpassvpn.ppvpn/app');
  Future<void> _lifecycle = Future.value();
  bool _disposed = false;

  Future<int?> _beginBackgroundTask() async {
    try {
      return await _native.invokeMethod<int>('beginBackgroundTask');
    } catch (error) {
      // Try to release the file lock even without extra background time.
      debugPrint('begin background task: $error');
      return null;
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state != AppLifecycleState.paused && state != AppLifecycleState.resumed) {
      return;
    }
    final active = state == AppLifecycleState.resumed;
    // Acquire immediately even if a previous transition is still running.
    final task = active ? Future<int?>.value() : _beginBackgroundTask();
    _lifecycle = _lifecycle
        .then((_) async {
          final id = await task;
          try {
            if (!_disposed) await _setAppForeground(active: active);
          } finally {
            if (id != null) {
              await _native.invokeMethod<void>('endBackgroundTask', id);
            }
          }
        })
        .catchError((Object error) {
          debugPrint('app lifecycle: $error');
        });
  }

  void dispose() {
    _disposed = true;
    WidgetsBinding.instance.removeObserver(this);
  }
}
