// The UI's view of the client. The state lives in Rust; this only holds the
// latest copies it pushed (ValueNotifier per kind) and forwards actions. On
// a phone it also starts and stops the system VPN around the client's
// connection (vpn.dart).

import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/widgets.dart';
import 'package:flutter/services.dart';

import 'links.dart';
import 'haptics.dart';
import 'messages_state.dart';
import 'mobile.dart';
import 'src/rust/api.dart' as rust;
import 'vpn.dart';
import 'traffic_history.dart';

/// A speed-test result as the nodes page shows it.
sealed class Latency {
  const Latency();
}

class LatencyTesting extends Latency {
  const LatencyTesting();
}

class LatencyMs extends Latency {
  const LatencyMs(this.ms);
  final int ms;
}

class LatencyTimeout extends Latency {
  const LatencyTimeout();
}

class LatencyFailed extends Latency {
  const LatencyFailed();
}

/// The window's pages the tray opens.
enum WindowPage { messages, settings }

enum TeamRefresh { idle, loading, failed }

class AppState with WidgetsBindingObserver {
  AppState(rust.UiSnapshot initial, {bool? useSystemVpn})
    : fixed = false,
      _useSystemVpn = useSystemVpn ?? mobile,
      snapshot = ValueNotifier(initial) {
    _listenForAccountChanges();
    _refreshNodes(initial);
    if (Platform.isIOS) {
      WidgetsBinding.instance.addObserver(this);
      _observingLifecycle = true;
      _network = const EventChannel('com.peakpassvpn.ppvpn/network-state')
          .receiveBroadcastStream()
          .listen(
            (event) {
              if (event is! String) return;
              _networkUpdates = _networkUpdates
                  .then((_) => rust.setMobileNetwork(json: event))
                  .catchError((Object error) {
                    debugPrint('mobile network: $error');
                  });
            },
            onError: (Object error) {
              debugPrint('mobile network stream: $error');
            },
          );
    }
    if (_useSystemVpn) SystemVpn.listen();
    unawaited(_pump());
  }

  /// Fixed state with no client behind it (sample.dart, for CI
  /// screenshots): nothing is read from Rust, actions fail quietly.
  AppState.fixed(rust.UiSnapshot initial, {bool? useSystemVpn})
    : fixed = true,
      _useSystemVpn = useSystemVpn ?? mobile,
      snapshot = ValueNotifier(initial) {
    _stopped = true;
    _listenForAccountChanges();
  }

  /// Made by [AppState.fixed]: sample data, no client.
  final bool fixed;

  /// Native VPN actions; injectable so their ordering can be tested on a host.
  final bool _useSystemVpn;

  final ValueNotifier<rust.UiSnapshot> snapshot;
  final ValueNotifier<List<rust.UiNode>> nodes = ValueNotifier(const []);
  static const _idleTraffic = rust.UiTraffic(up: 0, down: 0);
  final ValueNotifier<rust.UiTraffic> traffic = ValueNotifier(_idleTraffic);

  /// Visible traffic plus offscreen neighbours for stable curve tangents.
  final ValueNotifier<List<rust.UiTraffic>> history = ValueNotifier(
    List.filled(historyLength, _idleTraffic),
  );
  final _historyClock = Stopwatch()..start();
  final _historySampler = TrafficHistory();
  int _pendingSignOuts = 0;
  static const historyVisibleLength = 4;
  // Two older samples feed the causal filter; an offscreen segment keeps
  // the left edge covered while a new point slides into view.
  static const historyLength = historyVisibleLength + 3;

  /// When the connection last came on; null while it is not on. The
  /// connection card's 「本次连接」 timer counts from it.
  DateTime? connectedSince;
  final ValueNotifier<Map<String, Latency>> latency = ValueNotifier(const {});
  final ValueNotifier<Map<String, rust.UiLocalProxy>> proxies = ValueNotifier(
    const {},
  );

  /// The latest failed action, for the one-time error dialog.
  final ValueNotifier<String?> actionError = ValueNotifier(null);

  /// Teams the account can switch between: read when the account menu
  /// opens ([refreshTeams]).
  final ValueNotifier<List<rust.UiTeam>> teams = ValueNotifier(const []);

  /// An empty list alone cannot distinguish a pending read from an empty
  /// response or a failed first load.
  final teamRefresh = ValueNotifier(TeamRefresh.idle);

  // Team choices belong to the signed-in account. Invalidate both the cached
  // list and pending reads before listeners can open another account's picker.
  int _teamsRequest = 0;

  // A refresh supersedes the previous read, but the picker and any pending
  // switch still belong to this account until its choices are invalidated.
  final _teamSession = ValueNotifier(0);
  ValueListenable<int> get teamSession => _teamSession;

  void _clearTeams() {
    _teamsRequest++;
    _teamSession.value++;
    teams.value = const [];
    teamRefresh.value = TeamRefresh.idle;
  }

  void _clearTraffic() {
    _historySampler.reset();
    traffic.value = _idleTraffic;
    history.value = List.filled(historyLength, _idleTraffic);
  }

  // Initial account metadata and switching teams keep the same session.
  bool _accountChanged(rust.UiSnapshot before, rust.UiSnapshot next) =>
      before.auth != next.auth || (before.accountName != null && before.accountName != next.accountName);

  void _listenForAccountChanges() {
    var previous = snapshot.value;
    snapshot.addListener(() {
      final before = previous;
      final next = snapshot.value;
      previous = next;
      if (_accountChanged(before, next)) {
        _clearTraffic();
        _clearTeams();
        if (before.auth == rust.UiAuth.signedIn) _clearInbox();
      }
    });
  }

  void _clearInbox() {
    if (pageRequests.value?.page == WindowPage.messages) pageRequests.value = null;
    messages.reset();
  }

  /// The message center's list.
  late final MessagesState messages = MessagesState(
    fixed: fixed,
    onError: (error) => actionError.value = error,
  );
  /// Bumped when the tray turns enhanced mode on before the service is
  /// installed: the window shows the install explanation first (shell.dart).
  final ValueNotifier<int> enhancedRequests = ValueNotifier(0);

  /// The tray's latest ask for a page in the window (shell.dart); `request`
  /// counts up, so asking for the same page again still notifies.
  final ValueNotifier<({WindowPage page, int request})?> pageRequests =
      ValueNotifier(null);

  void showPage(WindowPage page) => pageRequests.value = (
    page: page,
    request: (pageRequests.value?.request ?? 0) + 1,
  );

  /// A notification click (activation.dart), handled as the native apps
  /// do. The push behind it opens its http(s) link in the browser (and
  /// marks its message read); else the message center opens on its inbox
  /// message, or on the push itself, read-only. An unknown or old push
  /// opens the message center. Signed out the window shows the sign-in.
  /// False when the window need not show (the link opened).
  Future<bool> openPush(int pushId) async {
    if (fixed) return true;
    final session = messages.session.value;
    await _restored();
    if (session != messages.session.value) return true;
    rust.UiPush? push;
    try {
      push = rust.shownPush(pushId: pushId);
    } catch (error) {
      debugPrint('shown_push: $error');
    }
    final signedIn = snapshot.value.auth == rust.UiAuth.signedIn;
    final messageId = push?.messageId;
    final link = push?.message.deepLink;
    if (link != null && canOpenUrl(link)) {
      unawaited(openUrl(link));
      if (messageId != null && signedIn) {
        try {
          await messages.markLinkedPushRead(messageId);
        } catch (error) {
          debugPrint('mark_notification_read: $error');
        }
      }
      return false;
    }
    if (signedIn) {
      if (push != null) {
        messages.requestOpen((messageId: messageId, push: push.message));
      } else {
        unawaited(messages.reload());
      }
      showPage(WindowPage.messages);
    }
    return true;
  }

  /// A notification click that carries a validated non-numeric reference
  /// (`ppvpn://push/<ref>`): open the message center and refresh the
  /// authenticated inbox without trusting any payload fields.
  Future<bool> openPushInbox() async {
    if (fixed) return true;
    final session = messages.session.value;
    await _restored();
    if (session != messages.session.value) return true;
    if (snapshot.value.auth == rust.UiAuth.signedIn) {
      unawaited(messages.reload());
      showPage(WindowPage.messages);
    }
    return true;
  }

  /// APNs / FCM taps resolve through the current signed-in account's inbox:
  /// Apple taps exchange `deliveryId` via `GET /messages/deliveries/{id}`
  /// (never falling back to untrusted payload fields on 404), while Android
  /// taps locate `messageId` in the current account's inbox (#539).
  Future<void> openMobileMessage(int? messageId, {String? deliveryId}) async {
    if (fixed) return;
    if (snapshot.value.auth == rust.UiAuth.restoring) {
      await _restored();
    }
    if (snapshot.value.auth != rust.UiAuth.signedIn) return;
    final session = messages.session.value;
    if (deliveryId != null) {
      rust.UiMessage? resolved;
      try {
        resolved = await rust.notificationByDelivery(deliveryId: deliveryId);
      } catch (error) {
        debugPrint('notification_by_delivery: $error');
      }
      if (snapshot.value.auth != rust.UiAuth.signedIn || messages.session.value != session) {
        return;
      }
      messages.requestOpen((messageId: resolved?.id, push: resolved));
      showPage(WindowPage.messages);
      return;
    }
    messages.requestOpen((messageId: messageId, push: null));
    showPage(WindowPage.messages);
  }

  /// Until the saved sign-in has been read: a click can start the app.
  Future<void> _restored() async {
    while (snapshot.value.auth == rust.UiAuth.restoring) {
      final changed = Completer<void>();
      void done() {
        if (!changed.isCompleted) changed.complete();
      }

      snapshot.addListener(done);
      await changed.future;
      snapshot.removeListener(done);
    }
  }

  bool _observingLifecycle = false;
  StreamSubscription<dynamic>? _network;
  Future<void> _networkUpdates = Future.value();
  Future<void> _lifecycle = Future.value();
  static const _native = MethodChannel('com.peakpassvpn.ppvpn/app');

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (fixed || !Platform.isIOS) return;
    if (state != AppLifecycleState.paused && state != AppLifecycleState.resumed)
      return;
    final active = state == AppLifecycleState.resumed;
    // Begin the system background assertion immediately, before queuing Rust
    // work; release it only once the engine has dropped its file locks.
    final task = active
        ? Future<int?>.value()
        : _native.invokeMethod<int>('beginBackgroundTask');
    _lifecycle = _lifecycle
        .then((_) async {
          final id = await task;
          try {
            await rust.setAppForeground(active: active);
          } finally {
            if (id != null)
              await _native.invokeMethod<void>('endBackgroundTask', id);
          }
        })
        .catchError((Object error) {
          debugPrint('app lifecycle: $error');
        });
  }

  /// Set once [stop] runs: the event loop ends.
  bool _stopped = false;
  String? _revision;
  int? _proxyGeneration;
  int? _probeBatch;

  void _discardProbes() {
    _probeBatch = null;
    latency.value = const {};
  }

  Future<void> _pump() async {
    while (!_stopped) {
      final rust.UiEvents events;
      try {
        events = await rust.nextEvents();
      } catch (error) {
        debugPrint('next_events: $error');
        await Future<void>.delayed(const Duration(seconds: 1));
        continue;
      }
      if (_stopped) return;
      final next = events.snapshot;
      final changed = next != null && _accountChanged(snapshot.value, next);
      // A logout and login can coalesce into a single, even identical,
      // snapshot. In that case the account listener will not see the logout.
      if (events.resetTraffic && !changed) _clearTraffic();
      if (next != null) {
        _followVpn(snapshot.value.phase, next.phase);
        _followSignIn(snapshot.value, next);
        if (next.phase == rust.UiPhase.connected) {
          if (snapshot.value.phase != rust.UiPhase.connected)
            unawaited(AppHaptics.connected());
          connectedSince ??= DateTime.now();
        } else if (next.phase != rust.UiPhase.reconnecting) {
          connectedSince = null;
        }
        // A revision identifies a profile within a session and team. The
        // bridge can batch the intermediate signed-out or empty snapshot away.
        final resetCatalog = changed || events.resetTraffic || next.teamId != snapshot.value.teamId;
        snapshot.value = next;
        _refreshNodes(next, resetCatalog: resetCatalog);
      }
      final sample = events.traffic;
      // A rate in a transition batch can belong to the previous session.
      if (sample != null &&
          !events.resetTraffic &&
          !changed &&
          _pendingSignOuts == 0 &&
          snapshot.value.auth == rust.UiAuth.signedIn) {
        traffic.value = sample;
        final buckets = _historySampler.add(sample, _historyClock.elapsed);
        if (buckets.isNotEmpty) {
          final list = [...history.value, ...buckets];
          history.value = list.length > historyLength
              ? list.sublist(list.length - historyLength)
              : list;
        }
      }
      if (events.probes.isNotEmpty) {
        // Results may already have left the bridge when another test starts
        // or a coalesced snapshot replaces the profile in this very event.
        Map<String, Latency>? map;
        for (final probe in events.probes) {
          if (probe.batch != _probeBatch || !latency.value.containsKey(probe.nodeId)) continue;
          map ??= Map.of(latency.value);
          final ms = probe.latencyMs;
          map[probe.nodeId] = probe.success && ms != null
              ? LatencyMs(ms)
              : probe.timedOut
              ? const LatencyTimeout()
              : const LatencyFailed();
        }
        if (map != null) latency.value = map;
      }
    }
  }

  /// Phone: the client hands the sign-in's page to the app (rust/src/hooks.rs
  /// open_url), which opens each new one; the page goes once signed in.
  void _followSignIn(rust.UiSnapshot before, rust.UiSnapshot after) {
    if (!mobile) return;
    final url = after.deviceCode?.verificationUrl;
    if (url != null && url != before.deviceCode?.verificationUrl)
      unawaited(openAuthenticationUrl(url));
    if (before.auth == rust.UiAuth.awaitingBrowser &&
        after.auth != rust.UiAuth.awaitingBrowser) {
      unawaited(closeBrowser());
    }
  }

  /// Phone: the client's connection ended (off, or an error such as the
  /// host not coming up or stopping): the system VPN goes too, so that no
  /// tunnel is left up with no engine behind it. Retry starts it again.
  void _followVpn(rust.UiPhase before, rust.UiPhase after) {
    if (!_useSystemVpn || before == after) return;
    if (after == rust.UiPhase.off || after == rust.UiPhase.error)
      unawaited(_stopVpn());
  }

  /// Phone: permission, native start and client connection share one attempt,
  /// so early failures roll back even without a phase change.
  Future<void> _withVpn(Future<void> Function() connectClient) =>
      _useSystemVpn ? SystemVpn.connect(connectClient) : connectClient();

  Future<void> _stopVpn() async {
    try {
      await SystemVpn.stop();
    } catch (error) {
      debugPrint('vpn stop: $error');
    }
  }

  void _refreshNodes(rust.UiSnapshot next, {bool resetCatalog = false}) {
    final revision = next.auth == rust.UiAuth.signedIn ? next.profileRevision : null;
    final reload = resetCatalog || revision != _revision;
    if (reload || next.localProxyGeneration != _proxyGeneration) {
      _discardProbes();
    }
    if (reload) {
      try {
        nodes.value = revision == null ? const [] : rust.nodes();
        _revision = revision;
      } catch (error) {
        // Never display the previous catalog or cache a failed read.
        _revision = null;
        nodes.value = const [];
        debugPrint('nodes: $error');
      }
    }
    final generation = next.localProxyGeneration;
    if (generation != _proxyGeneration) {
      _proxyGeneration = generation;
      proxies.value = const {};
      if (generation != null) unawaited(_loadProxies(generation));
    }
  }

  Future<void> _loadProxies(int generation) async {
    try {
      final list = await rust.localProxies(generation: generation);
      if (_stopped || generation != _proxyGeneration) return;
      proxies.value = {for (final proxy in list) proxy.nodeId: proxy};
    } catch (error) {
      debugPrint('local_proxies: $error');
    }
  }

  rust.UiNode? nodeById(String? id) {
    for (final node in nodes.value) {
      if (node.id == id) return node;
    }
    return null;
  }

  Future<bool> _run(Future<void> Function() action) async {
    try {
      await action();
      return true;
    } catch (error) {
      actionError.value = '$error';
      return false;
    }
  }

  Future<void> signIn() => _run(rust.signIn);
  void cancelSignIn() => rust.cancelSignIn();
  Future<void> signOut() async {
    // The event pump can coalesce logout and a same-name login. Discard the old
    // account's choices synchronously, before waiting for Rust or the network.
    _pendingSignOuts++;
    try {
      _discardProbes();
      _clearTeams();
      _clearInbox();
      _clearTraffic();
      await _run(rust.signOut);
    } finally {
      _pendingSignOuts--;
    }
  }

  Future<void> connect() => _run(() => _withVpn(rust.connect));

  /// Phone: the client first (it stops the tunnel host), then the system VPN.
  Future<void> disconnect() => _run(() async {
    if (_useSystemVpn) SystemVpn.cancelPending();
    try {
      await rust.disconnect();
    } finally {
      if (_useSystemVpn) await _stopVpn();
    }
  });

  Future<void> retry() => _run(() => _withVpn(rust.retry));

  /// Turns the connection on in [mode] (the overview's switches, the tray,
  /// "use the system proxy"). From the other mode while it is not off, the
  /// client reconnects in [mode] itself; otherwise connect follows.
  Future<void> connectIn(rust.UiConnectionMode mode) => _run(() async {
    final before = snapshot.value;
    await rust.setConnectionMode(mode: mode);
    if (before.connectionMode == mode || before.phase == rust.UiPhase.off)
      await _withVpn(rust.connect);
  });

  /// "Use on this device" while enhanced mode is contended.
  Future<void> takeOver() => _run(rust.enhancedTakeOver);

  /// Installs the privileged service without connecting (the admin prompt).
  Future<void> installService() => _run(rust.serviceInstall);
  Future<bool> refreshNodes() => _run(rust.refreshNodes);
  Future<void> selectNode(String id) => _run(() => rust.selectNode(nodeId: id));
  Future<void> refreshTeams() async {
    if (fixed || _stopped || snapshot.value.auth != rust.UiAuth.signedIn)
      return;
    final request = ++_teamsRequest;
    teamRefresh.value = TeamRefresh.loading;
    try {
      final list = await rust.teams();
      if (_stopped || request != _teamsRequest) return;
      teams.value = list;
      teamRefresh.value = TeamRefresh.idle;
    } catch (error) {
      if (_stopped || request != _teamsRequest) return;
      teamRefresh.value = TeamRefresh.failed;
      actionError.value = '$error';
    }
  }

  /// The phone picker stays open on rejection. A profile refresh can
  /// fail after the switch itself has already been published.
  Future<bool> switchTeam(String id) async {
    final session = teamSession.value;
    try {
      await rust.switchTeam(teamId: id);
      return session == teamSession.value;
    } catch (error) {
      if (session != teamSession.value) return false;
      actionError.value = '$error';
      return snapshot.value.teamId == id;
    }
  }

  Future<void> setRoutingMode(rust.UiRoutingMode mode) =>
      _run(() => rust.setRoutingMode(mode: mode));

  final Map<String, String> _fixedPins = {};
  String? pinnedLine(String nodeId) =>
      fixed ? _fixedPins[nodeId] : rust.pinnedIngress(nodeId: nodeId);
  Future<void> pinLine(String nodeId, String? key) async {
    if (fixed) {
      if (key == null) {
        _fixedPins.remove(nodeId);
      } else {
        _fixedPins[nodeId] = key;
      }
      return;
    }
    await _run(() => rust.pinIngress(nodeId: nodeId, endpointKey: key));
  }

  Future<void> testAll(rust.UiProbeMethod method) async {
    // The final results may arrive in nextEvents after probeAll returns.
    await _run(() async {
      final batch = rust.beginProbe();
      _probeBatch = batch;
      final pending = LatencyTesting();
      latency.value = {for (final node in nodes.value) node.id: pending};
      try {
        await rust.probeAll(method: method, batch: batch);
      } catch (_) {
        if (batch != _probeBatch) return;
        latency.value = {
          for (final entry in latency.value.entries)
            entry.key: identical(entry.value, pending)
                ? const LatencyFailed()
                : entry.value,
        };
        rethrow;
      }
    });
  }

  /// Puts the system proxy back and stops the core; before the app quits.
  void stop() {
    if (_stopped) return;
    _stopped = true;
    _probeBatch = null;
    _proxyGeneration = null;
    proxies.value = const {};
    if (_observingLifecycle) {
      _observingLifecycle = false;
      WidgetsBinding.instance.removeObserver(this);
    }
    unawaited(_network?.cancel());
    rust.shutdown();
  }
}
