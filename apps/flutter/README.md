# Flutter app

The desktop and mobile Flutter app, backed by the Rust client through
flutter_rust_bridge. Desktop releases use this app. Android builds have
separate Google Play and website APK distributions; the mobile tunnel host
and current device-validation scope are described in
[Mobile integration](../../docs/mobile.md).

## Layout

- `rust/`: the bridge crate `ppvpn-flutter` (a workspace member). `api.rs` is
  everything Dart can call; `bridge.rs` holds the one `Client`, its listener
  and the conversions; `hooks.rs` holds the platform hooks; `wns.rs` acquires
  and refreshes the Windows WNS push channel.
- `lib/app_state.dart` consumes the bridge's event stream. Each Test All
  action reserves a batch number in Rust before starting the async work.
  A new test or a change of the running core cancels the previous batch.
  The UI checks that number again when applying queued latency results.
- `lib/theme.dart`: every design token in one place: the unified design
  signed off on #387 (2026-10-20). It covers colours for light and dark,
  shadows, type, sizes and radii, with pixel values from the design sources.
  Latin text uses Inter (bundled by forui), numbers and addresses JetBrains
  Mono (`assets/fonts`, OFL), and Chinese the system font.
- `lib/widgets.dart`: the shared pieces drawn to the design: buttons, the
  three-state switch, the latency pill, flags, the brand mark. Each is
  keyboard-operable and announced to screen readers.
- `lib/strings.dart`: the handoff's `strings.json` (zh and en) for the keys
  the prototype shows.
- `lib/shell.dart`: the window frame, following the navigation decided on
  #387. It has a left sidebar (200 wide, 34-high items: overview, nodes,
  logs) and the account card and settings at the bottom. Messages open from
  a bell with the unread badge at the top right of the content area. There
  is no system title bar. On macOS the traffic lights sit at the top of the
  sidebar; on Windows and Linux the caption buttons are at the top right of
  the content area, right of the bell.
- `lib/pages/`: sign-in, overview, nodes, logs, settings, and the message
  center (opened from the bell; `lib/messages_state.dart` holds its pages).
  `lib/tray.dart`: the tray icon and its menu. `lib/settings.dart`: the
  app's own settings.
- `lib/activation.dart` with `rust/src/instance.rs`: one instance, and
  clicks on the push agent's notifications (#401 step 4), handled as the
  native apps do. A second launch hands its arguments to the running
  instance and exits; the running one shows its window. On Linux the lock
  and socket are `instance.lock` and `instance.sock` in the data
  directory. On Windows it is a named pipe, plus the toast's COM activator
  (`--toast-activated`, registered by the push agent). macOS retains
  `ppvpn://push/<id>` for legacy links; new APNs taps go through the push
  channel and open the current account's message center (see below).
- `runner/<os>/`: our files over the generated runner (`flutter create`).
  On macOS, `MainFlutterWindow.swift` handles `ppvpn://` links and reopens;
  `Runner/AppDelegate.swift` and `PushInbox.swift` receive APNs callbacks
  before Dart is ready. `scripts/ci-build.sh` registers the URL scheme and
  appends the mailbox to the generated AppDelegate source. `runner/macos`
  carries `AppIcon.appiconset` and `runner/windows` carries
  `resources/app_icon.ico`.
- The native apps' identity (#401 step 5), set by `scripts/ci-build.sh` in
  the generated runner:
  - macOS: `PPVPN.app`, bundle id `com.peakpassvpn.ppvpn.desktop`, macOS
    13 or later, with the native Info.plist's display name, category,
    copyright (PeakPass Labs LLC) and localizations;
  - Windows: `ppvpn.exe`, window title `PPVPN`, and the version resource's
    company (PeakPass Labs LLC), product and copyright;
  - Linux: `ppvpn`, application id `com.peakpassvpn.ppvpn.desktop` (the
    desktop entry's name), window title `PPVPN`.

  The version is `PPVPN_VERSION` (default: the workspace's, `Cargo.toml`)
  and the build number `PPVPN_BUILD_NUMBER` (default 0), the names
  release.yml gives the installer jobs. macOS's `CFBundleVersion` is
  `<version>.<build>`, as the native app's. The Dart package stays
  `ppvpn_flutter`, and so does the bridge library (`libppvpn_flutter`).
  Native desktop builds take the bridge and locally built Windows push agent
  from Cargo's artifact records, including when `build.target` names the host.
- `assets/tray/`: the shipped tray icons: the macOS template images
  (`menubar-*`) and the Windows colour icons (`tray-*`) for not connected,
  in progress, connected and error.

## What it does and does not do

- Signs in with the device code, picks a node, and connects with the
  **system proxy** (compatible mode, on the in-process standard core) or in
  **enhanced mode** (TUN through the privileged service, #401). Enhanced
  mode installs the service on first use, after an explanation, behind the
  system's admin prompt, exactly as the native apps do (same paths and
  helpers: `rust/src/hooks.rs`). The helpers (`ppvpn-service-install`,
  `-uninstall`, and on macOS `ppvpn-service`) must sit next to the app's
  executable; `scripts/ci-build.sh` does not put them there. On macOS
  `scripts/package-macos.sh` puts them in the bundle, and on Windows
  `scripts/package-windows.ps1` stages them into the installer (see below).
- Quitting from the tray puts the system proxy back (`Client::shutdown`).
  Closing the window only hides it.
- The app takes over the native apps' data in place (#401 step 5): the
  same data and log directories (`rust/src/dirs.rs`), so the client's own
  files there (node, connection and routing mode, push agent state) carry
  over both ways, and an upgrade from the native app, or a rollback to it,
  needs no copy:
  - macOS: `~/Library/Application Support/PPVPN` (0700), logs in
    `~/Library/Logs/PPVPN`;
  - Linux: `$XDG_DATA_HOME/ppvpn`, logs in `$XDG_STATE_HOME/ppvpn/logs`;
  - Windows: `%LOCALAPPDATA%\PPVPN`, logs in its `logs` folder.
- The sign-in is the native apps' own too, the same bytes in the same
  store (`rust/src/credentials.rs`):
  - macOS: the 0600 file `credentials` in the data directory, excluded
    from Time Machine (the native app's release name; its Debug builds
    use `credentials.debug`);
  - Windows: the Credential Manager's generic credential
    `PPVPN/desktop.credentials` (user `PPVPN`);
  - Linux: the Secret Service item the native app stores through
    libsecret (schema `com.peakpassvpn.ppvpn.desktop`, attributes
    `service`, `account` = `credentials`, `xdg:schema`), reached over
    D-Bus; the 0600 file `credentials` in the data directory when the
    session has no Secret Service.
- The settings page (#401 step 3) sets the appearance, the language and
  the routing mode, and shows the account, the version and the system
  service's status. Update controls are available when the build has an
  updater or notice feed (see [Updates](#updates)). Website Android builds
  expose the same version/update section from the sign-in page and Me.
- Launch at login (#401 step 4) is the native apps' own, off by default,
  its state read from the system: `SMAppService.mainApp` on macOS, in the
  runner's Swift (`LoginItem` in `MainFlutterWindow.swift`, channel
  `ppvpn/login-item`; with the approval hint and System Settings › Login
  Items); in `rust/src/autostart.rs` the `PPVPN` value under HKCU's
  `Run` key on Windows (with the hint when Settings › Apps › Startup
  turned it off; the value is pointed at the current executable at every
  start), and `$XDG_CONFIG_HOME/autostart/com.peakpassvpn.ppvpn.desktop`
  on Linux. The
  Windows and Linux entries pass `--background`: the app starts in the
  tray with no window. For that, `scripts/ci-build.sh` takes the
  first-frame show out of those two runners, and `main.dart` shows the
  window otherwise.
- Appearance and the API override are the native apps' settings
  (`rust/src/settings.rs`): on macOS the user defaults of
  `com.peakpassvpn.ppvpn.desktop` (`appearance`, `apiBaseOverride`), on
  Windows `app-settings.json` in the data directory and on Linux
  `$XDG_CONFIG_HOME/ppvpn/settings.json` (`Appearance`,
  `ApiBaseOverride`; the native apps' other keys are kept). The native
  apps have no language setting: this app keeps its own next to those
  (`language` or `Language`), which they ignore. The API override
  (Settings → Advanced) takes effect on the next launch; `PPVPN_API_BASE`
  wins over it. Only a debug build of the Rust library shows and honours
  the override (#519); a release build, what `scripts/ci-build.sh` and
  release.yml make, keeps a saved one but ignores it. Without either the
  backend is the one compiled in from `PPVPN_API_BASE_DEFAULT` (required by
  `scripts/ci-build.sh`; CI and releases pass it, docs/release.md 后端地址,
  #517). No backend address is written in the code.
- Quit the native app before trying it: both use the same data, sign-in
  and system proxy setting, and both have the same identity (bundle id,
  executable names).
- Flags are 4:3 images from flag-icons (MIT, `assets/flags/LICENSE`), only
  for the countries we expect; any other country gets its code on a tile.
  There are no emoji flags: platforms draw them differently, and Windows
  draws them as letters.
- Not yet (to-dos on #387 and #401): the node search field and context
  menu, and the message rows' context menu.

## Building

CI builds the shipping desktop GUI apps on macOS and Windows in the `flutter`
job (`ubuntu-latest` runs `FLUTTER_TARGET=checks` for bridge codegen, Dart
static analysis and UI regression checks; Linux desktop GUI installers and
repositories are retired, #677), and mobile apps in `android` and `ios`.
`tools/ci-changes.sh` selects the affected jobs, including the Android job when
its updater test harness changes. `scripts/ci-build.sh` does the following:

1. for platform builds, generates a fresh runner template in a temporary
   directory on each build. It copies the selected platform into the app,
   overlays `runner/<os>/`, gives it the native apps' identity (above),
   and keeps the window hidden until `main.dart` shows it on Windows.
   Android records copied app Kotlin sources in `android/.ppvpn-kotlin.json`.
   A later build removes a source dropped from the overlay only if its
   generated copy still matches the recorded contents. Review warnings for
   local edits or files left by builds predating the manifest.
2. generates the bridge glue (`flutter_rust_bridge_codegen generate`);
3. analyses the Dart code and, when `FLUTTER_TARGET=checks`, runs the host
   `checks/` tests and exits without building a native runner (both are skipped
   when `PPVPN_SKIP_ANALYZE=1`);
4. builds the Rust library and the app in release mode, with the version
   and build number;
5. copies the library into the bundle.

`scripts/smoke.sh` then starts the built macOS or Windows app and checks that
it is still running after 20 s. It takes a screenshot and notes the resident
memory and the bundle's sizes. The job summary shows those numbers, and the
artifact `flutter-<os>` holds the screenshot. Nothing generated is committed
(see `.gitignore`).

`e2e/run.sh` runs the signed-in flow end to end on macOS and Windows (#401
step 1). It covers device sign-in, choosing a node, connecting in standard
mode, a request through the node, disconnecting and signing out. Pass the
release bundle from `scripts/ci-build.sh` as the first argument, or omit it
to use the standard release bundle for this platform. The test loads the
bridge packaged with that app. The setup is:

- the real client and core, against `e2e/mock_backend.py` (Python standard
  library, on loopback) and `test/fakenode` as the node;
- `integration_test/signed_in_test.dart` drives the UI;
- `PPVPN_FLUTTER_HOME` keeps the app's data apart (its sign-in and
  settings too, as plain files in that home: never the keyring or the
  native apps' settings), and
  `PPVPN_TEST_TRUST_LOCAL_BACKEND=1` lets the client accept the loopback
  backend.

Pinned versions:

| Component | Version | Pinned in |
| --- | --- | --- |
| Flutter | 3.47.7 | `scripts/install-flutter.sh` |
| flutter_rust_bridge | 2.13.0 | crate, Dart package and codegen |
| forui | 0.27.6 | `pubspec.yaml` |
| tray_manager | 0.8.0 | `pubspec.yaml` |
| nativeapi | 0.5.2 | `pubspec.yaml` |
| window_manager | 0.5.2 | `pubspec.yaml` |

## Android distributions

On Linux, set `FLUTTER_TARGET=android`, the Android SDK/NDK paths and
`PPVPN_API_BASE_DEFAULT`, then run `scripts/ci-build.sh` with the Rust and
Flutter toolchains used by CI. The script generates the runner and bridge,
then selects both the native flavor and Dart's `PPVPN_ANDROID_CHANNEL`:

| Build inputs | Distribution | Output under `apps/flutter/` |
| --- | --- | --- |
| `ANDROID_FORMAT=apk` (default) | `apk` by default | `build/app/outputs/flutter-apk/app-apk-release.apk` |
| `ANDROID_FORMAT=aab` | `play` by default | `build/app/outputs/bundle/playRelease/app-play-release.aab` |
| `ANDROID_FORMAT=apk ANDROID_DISTRIBUTION=play` | Play behavior in an APK for testing | `build/app/outputs/flutter-apk/app-play-release.apk` |

`ANDROID_DISTRIBUTION` can explicitly be `play` or `apk`; AAB builds require
`play`. Both use application ID `com.peakpassvpn.ppvpn`, minimum API 26 and
arm64-v8a/x86_64. `PPVPN_BUILD_NUMBER` is the versionCode, with local zero
mapped to 1. `scripts/android-distribution.py` generates the flavors and
embeds `<PPVPN_UPDATE_SITE>/android/<PPVPN_RELEASE_CHANNEL>/latest.json`
only in `apk`; without both values its updater is unavailable.

Play's source set has no APK downloader, installer provider or install
permission. Its UI hides external purchase and About links; message and
notification links pass the same restricted origin/path policy in
`lib/distribution.dart`. Missing or unknown Dart distribution metadata uses
the Play policy. `apk` retains website behavior and the native updater.

`ANDROID_KEYSTORE_FILE`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`
and `ANDROID_KEY_PASSWORD` select the signing key; without a key the local
build uses the template's debug key. Play AABs use the upload key. Published
website APKs require the app-signing identity and pinned certificate
described in [Android release configuration](../../docs/release.md#android-分发与签名).
`scripts/check-android-signature.sh` checks AAB JAR signatures with `keytool`
and APK signatures with `apksigner`, including APKs without a v1 signature.

The native and workflow tests have a separate
[runner and prerequisites](../../tools/desktop/ci/android-update-tests/README.md).
Flutter's `checks/` tests cover Play link policy and the phone update UI;
the emulator VPN smoke test selects `--flavor apk` and the matching Dart
distribution explicitly.

## macOS packaging

`scripts/package-macos.sh <PPVPN.app> arm64|x86_64` packages the app that
`scripts/ci-build.sh` built as the native release packaged its app
(#401 step 5; #522 removed it), into the same artifacts in `dist/macos`. Into a
copy of the bundle, at the native app's paths, it puts:

- the old agent's plist at `Contents/Library/LaunchAgents`, only so
  `SMAppService` can unregister an existing job; neither `PPVPN Agent.app`
  nor `PPVPNClientFFI.framework` is bundled;
- the service helpers in `Contents/MacOS`, where `rust/src/hooks.rs` looks
  for them;
- Sparkle (resolved independently by `packaging/macos/SparkleArtifacts`,
  pinned by its `Package.resolved`) at
  `Contents/Frameworks`, and the Info.plist keys the native build set: the appcast (`PPVPN_UPDATE_FEED_URL`,
  else the channel's feed from `PPVPN_UPDATE_SITE` and
  `PPVPN_RELEASE_CHANNEL`) and the EdDSA key (`PPVPN_SPARKLE_PUBLIC_KEY`).

Then `apps/macos/scripts/package-app.sh` does the rest. It thins the bundle
to the one architecture and signs it inside out with the hardened runtime
and the entitlements prepared from `packaging/macos/PPVPN.entitlements`.
Developer ID builds set `PPVPN_CODESIGN_IDENTITY` and `PPVPN_CODESIGN_TEAM`
and must provide `PPVPN_MACOS_APNS_PROFILE` for
`com.peakpassvpn.ppvpn.desktop`. `scripts/macos-push-profile.py` checks its
expiry, Developer ID distribution, app ID, team, production APNs entitlement
and signing certificate, embeds it at `Contents/embedded.provisionprofile`,
and adds the three required app/team/APNs entitlements before signing.
Without a team, packaging removes those entitlements and any stale profile,
sets `PPVPNAPNsEnabled=false`, and signs ad-hoc or with the supplied test
identity. It then writes
`PPVPN-<version>-<platform>.dmg` (with the Sparkle signature when
`SPARKLE_PRIVATE_KEY_FILE` is set), the `.pkg` (id
`com.peakpassvpn.ppvpn.desktop.pkg`, with the native postinstall, and the
same signature for the service's silent updates, #548) and
`release-meta-<platform>.json`.

Sparkle resolution uses `swift package --disable-keychain resolve` and a
scratch directory under `build/macos-package-<arch>/SourcePackages`; it
does not build the old agent or its generated client. The local package
directory is named `SparkleArtifacts` to avoid colliding with the remote
dependency's SwiftPM identity, `sparkle`.

CI (job `flutter`, macOS) packages the arm64 slice with a throwaway
self-signed identity and debug service helpers. It checks the bundle,
signatures, DMG, expanded `.pkg` and release-meta. release.yml builds and
packages each requested architecture in its own job chain through
`tools/desktop/ci/build-macos-native.sh` (`PPVPN_FLUTTER_BUNDLE`), with the
release's signing and Sparkle keys. The APNs profile secret belongs to the
protected packaging job; see [release prerequisites](../../docs/release.md#macos-apns-签名与配置).

## macOS push notifications

The macOS runner registers with APNs when packaging enabled it, and asks
for notification permission after sign-in. Native callbacks retain the
latest token and a pending tap until Dart starts listening. The shared
push bridge passes the hex token, desktop bundle ID and signed APNs
environment (`sandbox` / `production`) to Rust, which binds a private
32-byte installation proof (`apple-push-installation.json`) through
`GET /api/v1/devices/apple/config`, `POST /api/v1/devices/apple/installations`,
`.../bindings` and `.../registrations` (`platform=macos`), instead of the
legacy `/api/v1/devices` endpoint. The OS token is kept in `push-token.json`
across sign-outs; token rotation updates the active binding, and sign-out
calls `DELETE .../bindings/{binding_id}` while preserving the installation
proof. All five 409 conflict codes follow the `#539` contract (in particular,
`DEVICE_TOKEN_OWNERSHIP_CONFLICT` logs and defers without retrying or
prompting the user to sign in again).

A tap exchanges `delivery_id` (`push:<id>`) for the signed-in account's
authorized inbox message via `GET /api/v1/messages/deliveries/{delivery_id}`.
Payload account IDs, text and URLs are never used as trusted identity or
message content, and a 404 never falls back to payload `message_id`; an
unavailable message leaves the inbox list open. Repeated taps and cold-launch
taps received before session restoration are handled. Unread polling pauses
with Flutter's background lifecycle state and refreshes on return.

At launch, `AppDelegate.swift` unregisters the legacy `SMAppService` job,
and the Rust client removes local legacy agent files (`push-agent.json`,
cursor and shown cache) while preserving the user's sign-in and installation
identity. Same-account registrations from the legacy push-agent era are taken
over directly on the backend, so no authenticated delete of the old backend
device is needed first. Real signed delivery and an upgrade from an installed
agent still require the
[manual macOS checks](../../docs/desktop/qa-checklist.md#macos).

## Windows installer

`scripts/package-windows.ps1` (Windows, after `scripts/ci-build.sh`) builds
the installer the native Windows release ships, from this app: the same
NSIS script (`packaging/windows/ppvpn.nsi`), install directory
(`C:\Program Files\PPVPN`), service handling, shortcuts, uninstall entry
and `/PURGE`, and the same artifacts,
`dist/windows/PPVPN-<version>-windows-x64-setup.exe` (+ `.sha256`) and
`release-meta-windows-x64.json`. It stages the release bundle (`ppvpn.exe`,
`flutter_windows.dll`, `ppvpn_flutter.dll`, the plugins' DLLs, `data\`), the
Rust push agent, `ppvpn-service`, `-install` and `-uninstall`, `wintun.dll`,
`WinSparkle.dll` (the native app's WinSparkle version) and the
notifications' icon (`Assets\AppLogo.png`). `install-files.txt` lists what
it installs, so an upgrade from the native app removes the native app's
files, and the next upgrade this app's. Authenticode signing and the
update feed's EdDSA signature take the native build's environment
(`WINDOWS_SIGN_COMMAND`, `PPVPN_WINDOWS_PUBLISHER_EKU`, `SPARKLE_PRIVATE_KEY`);
when signing is enabled, `scripts/sign-staged-pe.ps1` signs our own binaries and
every unsigned staged `.exe`/`.dll` (while preserving valid third-party
signatures such as `wintun.dll` and the Visual C++ runtime) and verifies that
every staged PE file has a valid Authenticode signature before building the
installer. The version is `PPVPN_VERSION` and `PPVPN_BUILD_NUMBER`, as for
`ci-build.sh`, and the bundle's `ppvpn.exe` must carry it.

What the installer expects of the app, as of the native one:

- the quit event `Local\PPVPN.Desktop.Quit`: the running instance creates
  it (`rust/src/instance.rs`); set, the app quits as the tray's Quit does.
  The ordinary installer and uninstaller set it before replacing or
  removing the files; service updates use the separate mode below;
- `ppvpn.exe --set-shortcut-aumid <.lnk>` stamps the AppUserModelID
  `PeakPass.PPVPN` on the shortcut the installer created and exits
  (`rust/src/aumid.rs`). At every start the app also sets it as the
  process's AppUserModelID and writes its notification registration
  (display name, icon, `ppvpn.exe --toast-activated` as the click
  activator), as the push agent does; the uninstaller removes it.

The privileged service invokes the installer with `/S /SERVICEUPDATE`
after the initiating app exits (#548). This mode refuses to proceed while
`tasklist` reports any `ppvpn.exe`, including another user's session, or
when enumeration fails. It leaves those apps running and exits before
stopping the service or push agent. It also suppresses the installer's app
and push-agent relaunch; the service's independent update process handles
reopening the app in its original user's session. The request and result
contract is in [host integration, section 16](../../docs/host-integration.md#16-桌面特权服务静默更新548).

In CI (`ci.yml`, job `flutter` on Windows) the installer is built
unsigned, then `scripts/smoke-installer.ps1` installs it, checks the
installation and held-file handling, sets the quit event, and uninstalls
with `/PURGE`. The artifact `flutter-installer-windows` holds the
installer.

## Updates

From the native apps' feeds, as they update (`lib/updates.dart`):

- macOS: Sparkle, which the runner loads from `Contents/Frameworks` when
  `scripts/package-macos.sh` bundled it (`MainFlutterWindow.swift`,
  `Updater`). The retired macOS push agent is no longer part of updates.
- Windows: WinSparkle (`rust/src/update.rs`) with the feed and key baked
  into the bridge when it is built (`PPVPN_UPDATE_FEED_URL`, else
  `PPVPN_UPDATE_SITE` and `PPVPN_RELEASE_CHANNEL`; `PPVPN_SPARKLE_PUBLIC_KEY`),
  its state under the native app's registry key and the automatic-check
  switch as `AutoCheckUpdates` in `app-settings.json`. Once its installer
  runs, the app hides and waits for the installer's quit event, then
  quits on its own after 30 s.
- Website Android APK: initialized before the phone UI starts, including
  while signed out. It checks after 15 seconds and every 24 hours, or from
  Check for Updates. A new check clears the previous update offer and
  installation prompts. If the check fails, retry Check for Updates.
  Download and Install opens Android's install permission
  settings when needed; return and tap again after granting permission.
  The native plugin checks the HTTPS origin, bytes, package/version and
  installed signer before sharing a private-cache file with Android's
  installer. The user confirms installation; Play builds use store updates.

Builds without a feed have updates off and no
「检查更新…」.

## Linux platform status (#677)

Linux desktop GUI `.deb`/`.rpm` packages, APT/DNF repositories, Linux GUI
release builds and the Linux desktop privileged service (`ppvpn-service`) are
retired; Linux distribution is converged onto the static `ppvpn-cli` (`ppvpn`)
command-line archives built by `tools/cli/build-release.sh`. Linux engine TUN
and routing integration coverage runs in `make test-system` (`ci.yml` job
`linux`).
