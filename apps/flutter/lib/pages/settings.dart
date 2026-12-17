// Settings (handoff "6. 设置", #401 step 3): a page of the main window, in
// the overview's column, with three grouped cards. General: appearance,
// language, routing mode, launch at login (step 4, the system's state), the
// version with the update check and the automatic-check switch where the
// app installs updates (step 5, updates.dart). Account: user, team, service expiry,
// sign out with a confirmation. Advanced: the API override (next launch)
// and the system service's status (install and uninstall disabled:
// enhanced mode is step 2). Appearance, language and the override are the
// app's own (settings.dart); the routing mode is the client's.

import '../icons.dart';

import 'dart:async';
import 'dart:io';
import 'dart:math' show max;

import 'package:flutter/widgets.dart';
import 'package:forui/forui.dart';
import 'package:window_manager/window_manager.dart';

import '../app_state.dart';
import '../settings.dart';
import '../src/rust/api.dart' as rust;
import '../strings.dart';
import '../theme.dart';
import '../updates.dart';
import '../widgets.dart';
import 'diagnostics.dart';

class SettingsPage extends StatelessWidget {
  const SettingsPage({super.key, required this.app});

  final AppState app;

  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: app.snapshot,
    builder: (context, snapshot, _) => SingleChildScrollView(
      padding: Tokens.pagePadding,
      child: Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: Tokens.pageMaxWidth),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              _General(app: app, snapshot: snapshot),
              const SizedBox(height: Tokens.groupGap),
              _Account(app: app, snapshot: snapshot),
              const SizedBox(height: Tokens.groupGap),
              _Advanced(snapshot: snapshot),
            ],
          ),
        ),
      ),
    ),
  );
}

/// A group: its heading, then its rows in one card.
class _Group extends StatelessWidget {
  const _Group({required this.title, required this.children});

  final String title;
  final List<Widget> children;

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Padding(
          padding: Tokens.groupLabelPadding,
          child: Semantics(header: true, child: Text(title, style: t.sectionTitle.copyWith(color: t.t2))),
        ),
        CardBox(child: Column(children: children)),
      ],
    );
  }
}

/// A row's value: one line of secondary text.
class _Value extends StatelessWidget {
  const _Value(this.text, {this.mono = false});

  final String text;
  final bool mono;

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    return ConstrainedBox(
      constraints: const BoxConstraints(maxWidth: 320),
      child: Text(
        text,
        maxLines: 1,
        overflow: TextOverflow.ellipsis,
        style: mono ? t.monoText(13, color: t.t2) : t.sub,
      ),
    );
  }
}

class _General extends StatelessWidget {
  const _General({required this.app, required this.snapshot});

  final AppState app;
  final rust.UiSnapshot snapshot;

  @override
  Widget build(BuildContext context) {
    final s = S.current;
    return _Group(
      title: s('general'),
      children: [
        ValueListenableBuilder(
          valueListenable: Settings.appearance,
          builder: (context, appearance, _) => SettingRow(
            icon: AppIcons.sunMoon,
            title: s('appearance'),
            trailing: Segmented(
              label: s('appearance'),
              options: [
                (rust.UiAppearance.system, s('sys')),
                (rust.UiAppearance.light, s('light')),
                (rust.UiAppearance.dark, s('dark')),
              ],
              value: appearance,
              onChanged: Settings.setAppearance,
            ),
          ),
        ),
        ValueListenableBuilder(
          valueListenable: Settings.language,
          builder: (context, language, _) => SettingRow(
            icon: AppIcons.languages,
            title: s('language'),
            divider: true,
            trailing: Segmented(
              label: s('language'),
              // Each language in its own name.
              options: [
                (rust.UiLanguage.system, s('sys')),
                (rust.UiLanguage.chinese, '中文'),
                (rust.UiLanguage.english, 'English'),
              ],
              value: language,
              onChanged: Settings.setLanguage,
            ),
          ),
        ),
        const PreferenceSaveError(),
        SettingRow(
          icon: AppIcons.split,
          title: s('routing'),
          divider: true,
          trailing: Segmented(
            label: s('routing'),
            options: [(rust.UiRoutingMode.rules, s('rules')), (rust.UiRoutingMode.global, s('global'))],
            value: snapshot.routingMode,
            onChanged: app.setRoutingMode,
          ),
        ),
        const _LaunchAtLogin(),
        const VersionSettings(),
      ],
    );
  }
}

/// The same preference writer backs both the desktop and phone controls.
class PreferenceSaveError extends StatelessWidget {
  const PreferenceSaveError({super.key});

  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: Settings.preferenceSaveFailed,
    builder: (context, failed, _) {
      if (!failed) return const SizedBox.shrink();
      final t = Tokens.of(context);
      return Padding(
        padding: const EdgeInsets.fromLTRB(16, 0, 16, 12),
        child: Semantics(
          liveRegion: true,
          child: Text(S.current('preferencesSaveFailed'), style: t.note.copyWith(color: t.bad)),
        ),
      );
    },
  );
}

/// Launch at login: the switch, then, while the system holds the entry
/// back, the native apps' hint with the way to the system's settings (macOS
/// Login Items, Windows Startup apps), and the error when the system
/// refused a change. Read again when the page shows and when the window
/// gains focus: the user may have changed it in the system's settings.
class _LaunchAtLogin extends StatefulWidget {
  const _LaunchAtLogin();

  @override
  State<_LaunchAtLogin> createState() => _LaunchAtLoginState();
}

class _LaunchAtLoginState extends State<_LaunchAtLogin> with WindowListener {
  String? _error;

  @override
  void initState() {
    super.initState();
    windowManager.addListener(this);
    unawaited(_refresh());
  }

  @override
  void dispose() {
    windowManager.removeListener(this);
    super.dispose();
  }

  @override
  void onWindowFocus() => unawaited(_refresh());

  Future<void> _refresh() => _show(Settings.refreshLaunchAtLogin());

  Future<void> _set(bool enabled) => _show(Settings.setLaunchAtLogin(enabled));

  /// The call's error, once it ends, unless the page has closed.
  Future<void> _show(Future<String?> call) async {
    final error = await call;
    if (mounted) setState(() => _error = error);
  }

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    final s = S.current;
    return ValueListenableBuilder(
      valueListenable: Settings.launchAtLogin,
      builder: (context, state, _) => Column(
        children: [
          SettingRow(
            icon: AppIcons.power,
            title: s('launchAtLogin'),
            divider: true,
            trailing: TriSwitch(
              label: s('launchAtLogin'),
              state: state.enabled ? SwitchState.on : SwitchState.off,
              onChanged: (enabled) => unawaited(_set(enabled)),
            ),
          ),
          if (state.needsApproval)
            _SubRow(
              children: [
                Icon(AppIcons.circleAlert, size: 14, color: t.warn),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(s(Platform.isWindows ? 'winLaunchApprove' : 'launchApprove'), style: t.note),
                ),
                const SizedBox(width: 8),
                Button(
                  kind: ButtonKind.text,
                  height: Tokens.smallButtonHeight,
                  fontSize: 12,
                  label: s(Platform.isWindows ? 'openWinStartup' : 'openSysSettings'),
                  onPress: () => unawaited(_show(Settings.openLaunchAtLoginSettings())),
                ),
              ],
            ),
          if (_error case final error?)
            _SubRow(
              children: [
                Expanded(
                  child: Semantics(
                    liveRegion: true,
                    child: Text(error, style: t.note.copyWith(color: t.bad)),
                  ),
                ),
              ],
            ),
        ],
      ),
    );
  }
}

/// Both phone entry points push this as a full page, outside the tab's scroll view.
class PhoneVersionSettings extends StatelessWidget {
  const PhoneVersionSettings({super.key});

  @override
  Widget build(BuildContext context) => MediaQuery.withClampedTextScaling(
    maxScaleFactor: Tokens.phoneTextMax,
    child: const SafeArea(
      top: false,
      child: SingleChildScrollView(padding: EdgeInsets.all(16), child: VersionSettings()),
    ),
  );
}

/// The version row, with the update check action, the automatic-update
/// switch where the app installs updates (#548), and APK check status.
class VersionSettings extends StatelessWidget {
  const VersionSettings({super.key});

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    final s = S.current;
    return Column(
      children: [
        LayoutBuilder(
          builder: (context, constraints) {
            final narrow = constraints.maxWidth < 420;
            final canCheck = Updates.installs;
            final checkButton = ValueListenableBuilder(
              valueListenable: Updates.apkStatus,
              builder: (context, status, _) => Button(
                kind: ButtonKind.text,
                height: Tokens.smallButtonHeight,
                fontSize: 12,
                label: s(status == ApkStatus.checking ? 'checkingUpdates' : 'checkUpdates'),
                onPress: status?.busy == true ? null : () => unawaited(Updates.check()),
              ),
            );
            final version = _Value(Settings.version.isEmpty ? '—' : Settings.version, mono: true);
            if (narrow) {
              return Column(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  Wrap(
                    alignment: WrapAlignment.spaceBetween,
                    spacing: 12,
                    runSpacing: 6,
                    children: [Text(s('versionT'), style: t.rowTitle), version],
                  ),
                  if (canCheck) Align(alignment: Alignment.centerRight, child: checkButton),
                  const SizedBox(height: 12),
                ],
              );
            }
            return SettingRow(
              icon: AppIcons.info,
              title: s('versionT'),
              divider: true,
              trailing: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  version,
                  if (canCheck) ...[const SizedBox(width: 8), checkButton],
                ],
              ),
            );
          },
        ),
        ValueListenableBuilder(
          valueListenable: Updates.notice,
          builder: (context, notice, _) => notice == null
              ? ValueListenableBuilder(
                  valueListenable: Updates.checked,
                  builder: (context, checked, _) => switch (checked) {
                    CheckResult.upToDate => _SubRow(
                      children: [Expanded(child: Text(s('upToDate'), style: t.note))],
                    ),
                    CheckResult.failed => _SubRow(
                      children: [
                        Expanded(
                          child: Text(s('updCheckFailT'), style: t.note.copyWith(color: t.bad)),
                        ),
                      ],
                    ),
                    _ => const SizedBox.shrink(),
                  },
                )
              : _AvailableUpdate(
                  notice: notice,
                  actions: [
                    ValueListenableBuilder(
                      valueListenable: Updates.apkStatus,
                      builder: (context, status, _) => Button(
                        kind: ButtonKind.primary,
                        label: s(status == ApkStatus.downloading ? 'apkDownloading' : 'apkInstall'),
                        onPress: status?.busy == true ? null : () => unawaited(Updates.installApk()),
                      ),
                    ),
                  ],
                ),
        ),
        ValueListenableBuilder(
          valueListenable: Updates.apkStatus,
          builder: (context, status, _) => switch (status) {
            ApkStatus.permissionRequired => _SubRow(
              children: [Expanded(child: Text(s('apkPermission'), style: t.note))],
            ),
            ApkStatus.installFailed => _SubRow(
              children: [
                Expanded(
                  child: Text(s('apkInstallFailed'), style: t.note.copyWith(color: t.bad)),
                ),
              ],
            ),
            _ => const SizedBox.shrink(),
          },
        ),
        ValueListenableBuilder(
          valueListenable: Updates.autoUpdate,
          builder: (context, autoUpdate, _) => autoUpdate == null
              ? const SizedBox.shrink()
              : SettingRow(
                  icon: AppIcons.calendarClock,
                  title: s('autoUpdate'),
                  description: s('autoUpdateD'),
                  divider: true,
                  trailing: TriSwitch(
                    label: s('autoUpdate'),
                    state: autoUpdate ? SwitchState.on : SwitchState.off,
                    onChanged: (enabled) => unawaited(Updates.setAutoUpdate(enabled)),
                  ),
                ),
        ),
        ValueListenableBuilder(
          valueListenable: Updates.unsavedAutoUpdate,
          builder: (context, pending, _) => pending == null
              ? const SizedBox.shrink()
              : _SubRow(
                  children: [
                    Expanded(
                      child: Semantics(
                        liveRegion: true,
                        child: Text(s('preferencesSaveFailed'), style: t.note.copyWith(color: t.bad)),
                      ),
                    ),
                    const SizedBox(width: 8),
                    Button(
                      kind: ButtonKind.text,
                      height: Tokens.smallButtonHeight,
                      fontSize: 12,
                      label: s('retry'),
                      onPress: () => unawaited(Updates.setAutoUpdate(pending)),
                    ),
                  ],
                ),
        ),
      ],
    );
  }
}

/// Keep the entire version readable when the action needs most of the row.
class _AvailableUpdate extends StatelessWidget {
  const _AvailableUpdate({required this.notice, required this.actions});

  final UpdateNotice notice;
  final List<Widget> actions;

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    final s = S.current;
    final description = Row(
      children: [
        Icon(AppIcons.arrowDown, size: 14, color: t.accent),
        const SizedBox(width: 8),
        Expanded(
          child: Text(s('updAvailT', {'v': notice.version}), style: t.note),
        ),
      ],
    );
    return LayoutBuilder(
      builder: (context, constraints) => constraints.maxWidth < 420
          ? Column(
              crossAxisAlignment: CrossAxisAlignment.end,
              children: [description, const SizedBox(height: 10), ...actions, const SizedBox(height: 12)],
            )
          : _SubRow(children: [Expanded(child: description), const SizedBox(width: 8), ...actions]),
    );
  }
}

/// A line under a row, aligned with the row's title.
class _SubRow extends StatelessWidget {
  const _SubRow({required this.children});

  final List<Widget> children;

  @override
  Widget build(BuildContext context) => Padding(
    padding: const EdgeInsets.fromLTRB(20 + Tokens.rowIconSize + 14, 0, 20, 12),
    child: Row(children: children),
  );
}

class _Account extends StatelessWidget {
  const _Account({required this.app, required this.snapshot});

  final AppState app;
  final rust.UiSnapshot snapshot;

  @override
  Widget build(BuildContext context) {
    final s = S.current;
    return _Group(
      title: s('account'),
      children: [
        SettingRow(icon: AppIcons.user, title: s('user'), trailing: _Value(snapshot.accountName ?? '—')),
        SettingRow(
          icon: AppIcons.users,
          title: s('team'),
          divider: true,
          trailing: _Value(snapshot.teamName ?? '—'),
        ),
        SettingRow(
          icon: AppIcons.calendar,
          title: s('expires'),
          divider: true,
          trailing: _Value(subscriptionDate(snapshot.expiresAt) ?? '—', mono: true),
        ),
        SettingRow(
          icon: AppIcons.logOut,
          title: s('signOut'),
          divider: true,
          trailing: Button(
            kind: ButtonKind.secondary,
            label: s('signOutBtn'),
            onPress: () => confirmSignOut(context, app),
          ),
        ),
      ],
    );
  }
}

/// A dialog route can outlive the page below it, even across a sign-in.
/// Use the same session boundary that retires the account's inbox.
Future<void> confirmSignOut(BuildContext context, AppState app) async {
  final session = app.messages.session;
  final initial = session.value;
  final s = S.current;
  final confirmed = await showFDialog<bool>(
    context: context,
    builder: (context, style, animation) => ValueListenableBuilder(
      valueListenable: session,
      builder: (context, current, _) {
        if (current != initial) {
          final route = ModalRoute.of(context);
          WidgetsBinding.instance.addPostFrameCallback((_) {
            // A later dialog may already be above this one.
            if (route != null && route.isActive) route.navigator?.removeRoute(route);
          });
          return const SizedBox.shrink();
        }
        return FDialog(
          animation: animation,
          semanticsLabel: s('signOutQ'),
          builder: (context, style) => ConfirmContent(title: s('signOutQ'), body: s('signOutD'), confirm: s('signOut')),
        );
      },
    ),
  );
  if (confirmed == true && session.value == initial) await app.signOut();
}

/// A confirmation's content: title, text, Cancel and the action. Pops
/// true for the action.
class ConfirmContent extends StatelessWidget {
  const ConfirmContent({required this.title, required this.body, required this.confirm});

  final String title;
  final String body;
  final String confirm;

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    // This route can inherit a larger scale than the page underneath it.
    final line = MediaQuery.textScalerOf(context).scale(t.control.fontSize!) * t.control.height!;
    final height = max(Tokens.controlHeight, line.ceilToDouble() + 2);
    return SingleChildScrollView(
      padding: Tokens.dialogPadding,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Semantics(header: true, child: Text(title, style: t.bodyStrong.copyWith(fontSize: 15))),
          const SizedBox(height: 6),
          Text(body, style: t.sub),
          const SizedBox(height: 20),
          OverflowBar(
            alignment: MainAxisAlignment.end,
            overflowAlignment: OverflowBarAlignment.end,
            spacing: 8,
            overflowSpacing: 8,
            children: [
              Button(
                kind: ButtonKind.secondary,
                height: height,
                label: S.current('cancel'),
                onPress: () => Navigator.of(context).pop(false),
              ),
              Button(
                kind: ButtonKind.primary,
                height: height,
                label: confirm,
                onPress: () => Navigator.of(context).pop(true),
              ),
            ],
          ),
        ],
      ),
    );
  }
}

class _Advanced extends StatelessWidget {
  const _Advanced({required this.snapshot});

  final rust.UiSnapshot snapshot;

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    final s = S.current;
    final installed = snapshot.serviceInstalled;
    return _Group(
      title: s('advanced'),
      children: [
        // Development only (#519): release builds neither show nor honour it.
        if (Settings.apiOverrideAllowed) const _ApiOverride(),
        SettingRow(
          icon: AppIcons.server,
          title: s('service'),
          description: s('laterStep'),
          divider: true,
          trailing: Wrap(
            spacing: 10,
            runSpacing: 6,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Container(
                constraints: const BoxConstraints(minHeight: 22),
                padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
                decoration: BoxDecoration(
                  color: installed ? t.okSoft : t.sunk,
                  borderRadius: BorderRadius.circular(11),
                ),
                child: Text(
                  installed ? s('serviceOn') : s('serviceOff'),
                  style: t.note.copyWith(fontWeight: FontWeight.w500, color: installed ? t.ok : t.t3),
                ),
              ),
              // Enhanced mode is a later step: shown, not pressable.
              Button(
                kind: ButtonKind.secondary,
                label: installed ? s('uninstallBtn') : s('installBtn'),
                semanticsLabel: installed ? s('uninstall') : null,
                onPress: null,
              ),
            ],
          ),
        ),
        // Network diagnostics (#521): the DoH comparison only on the press.
        SettingRow(
          icon: AppIcons.globe,
          title: s('diagnostics'),
          description: s('diagnosticsSub'),
          divider: true,
          trailing: Button(
            kind: ButtonKind.secondary,
            label: s('diagnosticsRun'),
            onPress: () => unawaited(_showDiagnostics(context)),
          ),
        ),
      ],
    );
  }

  Future<void> _showDiagnostics(BuildContext context) => showFDialog<void>(
    context: context,
    builder: (context, style, animation) => FDialog(
      animation: animation,
      semanticsLabel: S.current('diagnostics'),
      builder: (context, style) => Padding(
        padding: Tokens.dialogPadding,
        child: SizedBox(
          width: 560,
          child: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Semantics(
                  header: true,
                  child: Text(S.current('diagnostics'), style: Tokens.of(context).bodyStrong.copyWith(fontSize: 15)),
                ),
                const SizedBox(height: 6),
                const DiagnosticsView(),
                const SizedBox(height: 20),
                Align(
                  alignment: Alignment.centerRight,
                  child: Button(
                    kind: ButtonKind.secondary,
                    label: S.current('close'),
                    onPress: () => Navigator.of(context).pop(),
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    ),
  );
}

/// The API override: a mono field under the title, the hint under it. It
/// saves on Enter and when focus leaves; the client reads it when it
/// starts, so the hint says it takes effect on the next launch.
class _ApiOverride extends StatefulWidget {
  const _ApiOverride();

  @override
  State<_ApiOverride> createState() => _ApiOverrideState();
}

class _ApiOverrideState extends State<_ApiOverride> {
  ApiOverrideResult? _result;

  void _submit(String text) {
    if (text.trim() == Settings.apiOverride.value) return;
    final result = Settings.setApiOverride(text);
    setState(() => _result = result);
  }

  @override
  Widget build(BuildContext context) {
    final t = Tokens.of(context);
    final s = S.current;
    final hint = switch (_result) {
      ApiOverrideResult.saved => s('apiSaved'),
      ApiOverrideResult.invalid => s('apiInvalid'),
      ApiOverrideResult.failed => s('preferencesSaveFailed'),
      null => s('apiHintNext'),
    };
    final failed = _result == ApiOverrideResult.invalid || _result == ApiOverrideResult.failed;
    return Padding(
      padding: Tokens.fieldBlockPadding,
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          const RowIcon(icon: AppIcons.link),
          const SizedBox(width: 14),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                SizedBox(
                  height: Tokens.rowIconSize,
                  child: Align(alignment: Alignment.centerLeft, child: Text(s('apiOverride'), style: t.rowTitle)),
                ),
                const SizedBox(height: 6),
                TextInput(
                  label: s('apiOverride'),
                  initial: Settings.apiOverride.value,
                  placeholder: s('apiPh'),
                  invalid: _result == ApiOverrideResult.invalid,
                  onChanged: (_) {
                    if (_result != null) setState(() => _result = null);
                  },
                  onSubmit: _submit,
                ),
                const SizedBox(height: 6),
                Semantics(
                  liveRegion: _result != null,
                  child: Text(hint, style: t.note.copyWith(color: failed ? t.bad : null)),
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}
