// The Flutter desktop prototype (#387): one window (see shell.dart) with the
// overview, nodes and settings pages, plus the menu bar / tray icon, on the client
// (crates/desktop) through flutter_rust_bridge. Closing the window hides
// it; the app stays in the tray until "Quit". `--background` (the login
// entry on Windows, rust/src/autostart.rs) starts it in the tray
// with no window. One instance runs: another launch, or a click on a
// notification, shows its window (activation.dart); the Windows installer
// has it quit as the tray's Quit does. Updates: updates.dart. On Android
// and iOS (#448) the app is its one screen: no window, tray or updater.

import 'dart:async';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart';
import 'package:forui/forui.dart';
import 'package:window_manager/window_manager.dart';

import 'activation.dart';
import 'app_state.dart';
import 'desktop_visibility.dart';
import 'mobile.dart';
import 'mobile_push.dart';
import 'phone/phone.dart';
import 'src/rust/api.dart' as rust;
import 'sample.dart';
import 'settings.dart';
import 'shell.dart';
import 'strings.dart';
import 'src/rust/frb_generated.dart';
import 'theme.dart';
import 'tray.dart';
import 'update_notices.dart';
import 'updates.dart';
import 'phone/native_chrome.dart';

/// The native side's answers on Android and iOS (runner/android
/// MainActivity): the app's own directory, where the tunnel's socket also
/// lives (#448).
const _app = MethodChannel('com.peakpassvpn.ppvpn/app');

/// The bridge library ci.yml puts next to the app: beside the executable
/// (Windows), in the bundle's lib/ (Linux), in Contents/Frameworks (macOS),
/// in the APK's jniLibs (Android, loaded by name). PPVPN_FLUTTER_LIB overrides it (the end-to-end test's debug build runs
/// with the release library ci-build.sh built).
String _libraryPath() {
  final override = Platform.environment['PPVPN_FLUTTER_LIB'];
  if (override != null && override.isNotEmpty) return override;
  if (Platform.isAndroid) return 'libppvpn_flutter.so';
  final dir = File(Platform.resolvedExecutable).parent.path;
  if (Platform.isWindows) return '$dir\\ppvpn_flutter.dll';
  if (Platform.isMacOS) return '$dir/../Frameworks/libppvpn_flutter.dylib';
  return '$dir/lib/libppvpn_flutter.so';
}

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await loadSampleSettings();
  await NativeChrome.initialize();
  final AppState app;
  var background = false;
  if (samplePage != null) {
    app = sampleState();
  } else {
    // iOS: linked into the app itself (scripts/ci-build.sh).
    await RustLib.init(
      externalLibrary: Platform.isIOS
          ? ExternalLibrary.process(iKnowHowToUseIt: true)
          : ExternalLibrary.open(_libraryPath()),
    );
    // Before anything reads the app's files.
    if (mobile) rust.setAppDir(path: (await _app.invokeMethod<String>('filesDir'))!);
    // Another instance runs (Windows): it took this launch's
    // arguments and shows its window. Before the window and the client.
    if (!rust.claimInstance()) exit(0);
    // Before the client: it reads the API override when it starts.
    Settings.load();
    // In the tray also when the service opened the app again after an
    // idle silent update (#548).
    background = rust.startedInBackground() || (!mobile && rust.startHidden());
    rust.refreshLaunchAtLogin();
    // A silent update downloaded earlier goes to the service before the
    // client starts (#548); the app quits once it is accepted.
    if (!mobile && rust.launchInstallPending() && await _installAtLaunch(background)) exit(0);
    app = AppState(rust.start());
    // Sync hidden tray startup before session restore opens an unread SSE stream.
    if (!mobile && background) rust.setNotificationForeground(foreground: false);
  }

  // A phone or tablet: no window manager or tray. Website Android builds
  // still initialize their updater before the settings page reads it.
  if (mobile) {
    if (samplePage == null && Platform.isAndroid) {
      await Updates.start(idle: () async => false, quit: () async {});
    }
    runApp(PrototypeApp(app: app));
    if (samplePage == null) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        final push = MobilePush(
          onToken: (token, bundleId, {environment}) => rust.setPushToken(
            token: token,
            bundleId: bundleId,
            environment: environment,
          ),
          onOpen: app.openMobileMessage,
          onForeground: (foreground) => rust.setNotificationForeground(foreground: foreground),
        );
        unawaited(push.start());
        void signedIn() {
          if (app.snapshot.value.auth == rust.UiAuth.signedIn) unawaited(push.requestPermission());
        }
        app.snapshot.addListener(signedIn);
        signedIn();
      });
    }
    return;
  }

  // Decide before _readyWindow: its callback itself can Show/Focus.
  final installing = samplePage == null && await Updates.installingNow();
  final updateRelaunch = samplePage == null && await Updates.takeUpdateRelaunch();
  final deferUpdateWindow = _updateWindowWasDeferred || ((installing || updateRelaunch) && await Updates.promptDeferred());
  final startHidden = background || deferUpdateWindow;
  final visibility = DesktopVisibility(
    initialVisible: !startHidden,
    onForeground: samplePage == null
        ? (foreground) => rust.setNotificationForeground(foreground: foreground)
        : (_) {},
  );
  await _readyWindow(startHidden, updateNotice: installing || updateRelaunch || _updateWindowWasDeferred);
  await windowManager.setPreventClose(true);
  windowManager.addListener(visibility);

  // An update is being installed (#548): the app says so, connects
  // nothing and quits.
  if (installing) {
    void done() {
      app.stop();
      exit(0);
    }

    runApp(PrototypeApp(app: app, notice: InstallingNotice(onDone: done)));
    // Its close button quits too, as does the Windows installer's quit.
    windowManager.addListener(_QuitOnClose(done));
    listenForActivations(onShow: () {}, onPush: (_) {}, onMessages: () {}, onQuit: done, onUserQuit: done, onUpdate: () {});
    if (!await Updates.promptDeferred()) {
      await windowManager.show(inactive: true);
      // Recheck after the asynchronous native show request before focus.
      if (!await Updates.promptDeferred()) await windowManager.focus();
    }
    return;
  }
  if (samplePage == null) {
    // The service opened the app again after the user had quit it: in the
    // tray (startHidden), and quits now. After installingNow, so that a
    // launch during the install still says so; the marks stay for the
    // service's own launch afterwards.
    if (rust.quitAfterRelaunch()) {
      app.stop();
      exit(0);
    }
    // Not installing: the mark for the tray has done its part.
    rust.clearStartHidden();
  }

  Tray? tray;
  // With [update], a silent update that is ready goes to the service once
  // the window and the tray are gone and the cores stopped (#548); not
  // when an installer asks the app to quit.
  Future<void> quit({bool update = true}) async {
    // Out of sight at once: what follows may take a minute.
    visibility.setWindowHidden();
    tray?.dispose();
    await windowManager.hide();
    // An idle install the service accepted meanwhile stands: nothing to send.
    final accepted = await Updates.quitting();
    final install = update && !accepted && Updates.readyAtQuit;
    app.stop();
    if (install) await Updates.installAtQuit();
    await windowManager.setPreventClose(false);
    await windowManager.destroy();
  }

  Future<void> open() async {
    await windowManager.show();
    await windowManager.focus();
    visibility.setWindowShown();
  }

  // Before the tray, whose menu offers a check where the app installs updates.
  if (samplePage == null) {
    await Updates.start(
      // Nothing connected and no window: only the tray. A minimised
      // window counts as open.
      idle: () async =>
          _notConnected(app.snapshot.value) && !await windowManager.isVisible() && !await windowManager.isMinimized(),
      quit: () => quit(update: false),
    );
  }
  final shown = Tray(
    app: app,
    onOpen: () => unawaited(open()),
    onQuit: quit,
    onCheckForUpdates: Updates.installs ? () => unawaited(Updates.check()) : null,
  );
  tray = shown;
  windowManager.addListener(_HideOnClose(onHide: visibility.setWindowHidden));
  runApp(PrototypeApp(app: app, tray: shown));
  if ((deferUpdateWindow || _updateWindowWasDeferred) && !background) {
    unawaited(_showDeferredUpdateWindow(onShown: visibility.setWindowShown));
  }
  if (samplePage == null) {
    if (Platform.isMacOS) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        final push = MobilePush(
          onToken: (token, bundleId, {environment}) => rust.setPushToken(
            token: token,
            bundleId: bundleId,
            environment: environment,
          ),
          onOpen: (messageId, {deliveryId}) async {
            await app.openMobileMessage(messageId, deliveryId: deliveryId);
            if (!Updates.ignoreShows) await open();
          },
          onForeground: visibility.setAppActive,
        );
        unawaited(push.start());
        void signedIn() {
          if (app.snapshot.value.auth == rust.UiAuth.signedIn) unawaited(push.requestPermission());
        }
        app.snapshot.addListener(signedIn);
        signedIn();
      });
    }
    listenForActivations(
      // Not while the service may be opening the app again (#548).
      onShow: () {
        if (!Updates.ignoreShows) unawaited(open());
      },
      onPush: (pushId) => unawaited(() async {
        if (await app.openPush(pushId)) await open();
      }()),
      onMessages: () => unawaited(() async {
        if (await app.openPushInbox()) await open();
      }()),
      // The installer is about to replace the app's files.
      onQuit: () => unawaited(quit(update: false)),
      // The application menu's Quit (macOS).
      onUserQuit: () => unawaited(quit()),
      // The update's installer runs: out of sight until it asks the app to quit.
      onUpdate: () => unawaited(() async {
        visibility.setWindowHidden();
        shown.dispose();
        await windowManager.hide();
      }()),
    );
  }
}

Future<void>? _window;

/// The window, on screen or (a launch into the tray) hidden; set up once,
/// by the launch's install or after the client starts.
Future<void> _readyWindow(bool background, {bool updateNotice = false}) =>
    _window ??= _setUpWindow(background, updateNotice: updateNotice);

Future<void> _setUpWindow(bool background, {required bool updateNotice}) async {
  await windowManager.ensureInitialized();
  await windowManager.waitUntilReadyToShow(
    const WindowOptions(
      size: Tokens.windowSize,
      minimumSize: Tokens.windowMinSize,
      center: true,
      title: 'PPVPN',
      // The sidebar runs to the top; macOS keeps its traffic lights over it.
      titleBarStyle: TitleBarStyle.hidden,
    ),
    () async {
      // The runners leave the window hidden (ci-build.sh); macOS shows its
      // own at launch.
      if (background || (updateNotice && await Updates.promptDeferred())) {
        if (!background && updateNotice) _updateWindowWasDeferred = true;
        await windowManager.hide();
        return;
      }
      await windowManager.show(inactive: updateNotice);
      if (!updateNotice || !await Updates.promptDeferred()) await windowManager.focus();
    },
  );
}

/// The launch's install (#548, docs/host-integration.md section 16.1),
/// UpdatingNotice meanwhile unless the launch is into the tray; true when
/// the service accepted it. Otherwise the launch carries on (closing the
/// window meanwhile hides it, as later).
bool _updateWindowWasDeferred = false;

Future<bool> _installAtLaunch(bool background) async {
  final defer = await Updates.promptDeferred();
  if (!background && defer) _updateWindowWasDeferred = true;
  await _readyWindow(background || defer, updateNotice: true);
  final close = _HideOnClose();
  if (!background) {
    await windowManager.setPreventClose(true);
    windowManager.addListener(close);
    runApp(const PrototypeApp(notice: UpdatingNotice()));
  }
  final accepted = await rust.silentUpdateInstallAtLaunch(hidden: background);
  windowManager.removeListener(close);
  return accepted;
}

/// Only for an update-origin relaunch whose initial window was deferred.
/// Ordinary user opens continue through the existing activation handlers.
Future<void> _showDeferredUpdateWindow({void Function()? onShown}) async {
  while (await Updates.promptDeferred()) {
    await Future<void>.delayed(const Duration(seconds: 1));
    if (await windowManager.isVisible()) return;
  }
  if (!await windowManager.isVisible() && !await Updates.promptDeferred()) {
    await windowManager.show(inactive: true);
    if (!await Updates.promptDeferred()) await windowManager.focus();
    onShown?.call();
  }
}

class _HideOnClose with WindowListener {
  _HideOnClose({this.onHide});

  final void Function()? onHide;

  @override
  void onWindowClose() {
    onHide?.call();
    unawaited(windowManager.hide());
  }
}

class _QuitOnClose with WindowListener {
  _QuitOnClose(this.quit);

  final void Function() quit;

  @override
  void onWindowClose() => quit();
}

/// Nothing connected: an idle silent update may go ahead. An error or a
/// contended path counts only in enhanced mode, where the service refuses
/// while its core runs; in compatible mode the standard core may still
/// serve the system proxy or its port after an error.
bool _notConnected(rust.UiSnapshot snapshot) => switch (snapshot.phase) {
  rust.UiPhase.off => true,
  rust.UiPhase.error || rust.UiPhase.contended => snapshot.connectionMode == rust.UiConnectionMode.enhanced,
  _ => false,
};

class PrototypeApp extends StatefulWidget {
  const PrototypeApp({super.key, this.app, this.tray, this.notice});

  /// None only with a [notice].
  final AppState? app;

  /// Held for the app's life; none on Android and iOS.
  final Tray? tray;

  /// A silent update's whole-window notice (InstallingNotice,
  /// UpdatingNotice) in place of the pages.
  final Widget? notice;

  @override
  State<PrototypeApp> createState() => _PrototypeAppState();
}

/// The appearance reaches every widget through [AppearanceScope]
/// (Tokens.of). The language has no such dependency (S.current takes no
/// context): a change rebuilds every element once, keeping their state
/// (the page, the scroll position).
class _PrototypeAppState extends State<PrototypeApp> {
  @override
  void initState() {
    super.initState();
    Settings.language.addListener(_relabel);
  }

  @override
  void dispose() {
    Settings.language.removeListener(_relabel);
    super.dispose();
  }

  void _relabel() {
    setState(() {});
    void rebuild(Element element) {
      element.markNeedsBuild();
      element.visitChildren(rebuild);
    }

    (context as Element).visitChildren(rebuild);
  }

  @override
  Widget build(BuildContext context) => AppearanceScope(
    notifier: Settings.appearance,
    child: WidgetsApp(
      title: 'PPVPN',
      color: Tokens.light.accent,
      debugShowCheckedModeBanner: false,
      // Follows the language setting; the system's while it follows that.
      locale: Settings.language.value == rust.UiLanguage.system ? null : S.current.locale,
      localizationsDelegates: FLocalizations.localizationsDelegates,
      supportedLocales: FLocalizations.supportedLocales,
      pageRouteBuilder: <T>(RouteSettings settings, WidgetBuilder builder) =>
          PageRouteBuilder<T>(settings: settings, pageBuilder: (context, _, _) => builder(context)),
      home: Builder(
        builder: (context) {
          final t = Tokens.of(context);
          return FTheme(
            data: t.forui,
            child: DefaultTextStyle(
              style: t.body,
              // Phones and tablets get the phone layout, on a tablet centred
              // at Tokens.phoneMaxWidth until the iPad boards are built
              // (#535); elsewhere below 600 wide too (#448), else the
              // desktop's.
              child: ColoredBox(
                color: t.bg,
                child: LayoutBuilder(
                  builder: (context, box) => widget.notice != null
                      ? widget.notice!
                      : mobile
                      ? Center(
                          child: ConstrainedBox(
                            constraints: const BoxConstraints(maxWidth: Tokens.phoneMaxWidth),
                            child: PhoneShell(app: widget.app!),
                          ),
                        )
                      : box.maxWidth < Tokens.phoneBreakpoint
                      ? PhoneShell(app: widget.app!)
                      : Shell(app: widget.app!),
                ),
              ),
            ),
          );
        },
      ),
    ),
  );
}
