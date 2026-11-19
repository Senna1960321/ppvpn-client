// The generated runner's window (flutter create), plus the channel
// lib/activation.dart listens on (#401 step 4). scripts/ci-build.sh copies
// this over the generated file.
//
// A click on a notification comes back as ppvpn://push/<id>, which the push
// agent opens; opening the app again
// (the Dock icon, Finder) comes as a reopen. Both go to Dart; what arrives
// before Dart asks ("ready") is held until then. The application menu's
// Quit (⌘Q) goes to Dart as "quit" too, so that it quits as the tray's Quit
// does: the cores stopped, a silent update handed over (#548); before Dart
// listens it quits at once.
//
// It connects APNs to Dart (AppDelegate.swift), runs Sparkle (Updater
// below, the channel lib/updates.dart calls) and holds launch at login
// (LoginItem below, the channel lib/settings.dart calls).

import Cocoa
import FlutterMacOS
import ServiceManagement
import os

// BEGIN shared update presentation policy (also compiled by native QA).
@MainActor
private enum UpdatePromptPolicy {
  /// Read only the front application's on-screen geometry, not titles/content.
  /// CG display bounds and CG window bounds share the same coordinate system.
  static var shouldDeferPrompt: Bool {
    guard let front = NSWorkspace.shared.frontmostApplication,
      let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
        as? [[String: Any]] else { return true }
    let displays = NSScreen.screens.compactMap { screen -> CGRect? in
      guard let number = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber else { return nil }
      return CGDisplayBounds(number.uint32Value)
    }
    guard !displays.isEmpty else { return true }
    var foundWindow = false
    for window in windows {
      guard (window[kCGWindowOwnerPID as String] as? Int32) == front.processIdentifier,
        (window[kCGWindowLayer as String] as? Int) == 0,
        let bounds = window[kCGWindowBounds as String] as? [String: Any],
        let rect = CGRect(dictionaryRepresentation: bounds as CFDictionary) else { continue }
      foundWindow = true
      if displays.contains(where: { rect.contains($0) }) { return true }
    }
    // Finder's bare desktop is a known non-fullscreen state.
    return !foundWindow && front.bundleIdentifier != "com.apple.finder"
  }

  private static let relaunchKey = "PPVPNUpdateRelaunch"

  static func markRelaunch() {
    let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? ""
    UserDefaults.standard.set(["build": build, "at": Date().timeIntervalSince1970], forKey: relaunchKey)
    if !UserDefaults.standard.synchronize() {
      updateLog.warning("update relaunch provenance could not be saved")
    }
  }

  static func takeRelaunch() -> Bool {
    if ProcessInfo.processInfo.arguments.contains("--ppvpn-after-update") {
      UserDefaults.standard.removeObject(forKey: relaunchKey)
      return true
    }
    guard let saved = UserDefaults.standard.dictionary(forKey: relaunchKey),
      let from = saved["build"] as? String, let at = saved["at"] as? Double,
      let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String else { return false }
    let elapsed = Date().timeIntervalSince1970 - at
    let fresh = elapsed >= 0 && elapsed < 15 * 60
    let pending = fresh && build.compare(from, options: .numeric) == .orderedDescending
    if pending || !fresh {
      UserDefaults.standard.removeObject(forKey: relaunchKey)
      if !UserDefaults.standard.synchronize() {
        updateLog.warning("update relaunch provenance could not be cleared")
      }
    }
    return pending
  }
}
// END shared update presentation policy.

class MainFlutterWindow: NSWindow {
  // Nib visibility can precede Dart's ready callback. Reject an update-origin
  // first order before AppKit can display/activate it; Dart resumes it later.
  private let updateRelaunch = UpdatePromptPolicy.takeRelaunch()
  private var protectUpdateLaunch: Bool?
  private var deferredFirstOrder: Timer?

  private func mayPresentUpdateLaunch() -> Bool {
    if protectUpdateLaunch == nil { protectUpdateLaunch = updateRelaunch }
    guard protectUpdateLaunch == true else { return true }
    if UpdatePromptPolicy.shouldDeferPrompt {
      // Flutter/window_manager can await the native first frame. Remember
      // the rejected nib order and resume it natively when safe, so that
      // recovering the window does not depend on that Dart callback.
      if deferredFirstOrder == nil && !ProcessInfo.processInfo.arguments.contains("--background") {
        updateLog.info("update launch: native first order deferred")
        deferredFirstOrder = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] timer in
          MainActor.assumeIsolated {
            guard let self else { timer.invalidate(); return }
            self.resumeDeferredFirstOrder()
          }
        }
      }
      return false
    }
    protectUpdateLaunch = false
    deferredFirstOrder?.invalidate()
    deferredFirstOrder = nil
    return true
  }

  private func resumeDeferredFirstOrder() {
    guard protectUpdateLaunch == true, !UpdatePromptPolicy.shouldDeferPrompt else { return }
    protectUpdateLaunch = false
    deferredFirstOrder?.invalidate()
    deferredFirstOrder = nil
    // This is the original update-origin startup request, before any
    // Flutter first frame. No shown window is hidden to suppress a prompt.
    super.orderFront(nil)
    if !UpdatePromptPolicy.shouldDeferPrompt {
      super.makeKeyAndOrderFront(nil)
      if !NSApp.isActive && !UpdatePromptPolicy.shouldDeferPrompt {
        // A process launched explicitly without activation may have its own
        // activation request declined on macOS 14+. Reopen this running bundle
        // through the original workspace activation path, only once and when
        // safe, instead of relying on the deprecated ignoringOtherApps flag.
        let configuration = NSWorkspace.OpenConfiguration()
        configuration.activates = true
        configuration.createsNewApplicationInstance = false
        configuration.allowsRunningApplicationSubstitution = false
        configuration.promptsUserIfNeeded = false
        configuration.appleEvent = Activation.updateResumeEvent()
        NSWorkspace.shared.openApplication(at: Bundle.main.bundleURL, configuration: configuration) { _, error in
          if error != nil { updateLog.error("update launch: workspace activation failed") }
        }
        updateLog.info("update launch: workspace activation requested")
      }
    }
    updateLog.info("update launch: native first order resumed")
  }

  override func order(_ place: NSWindow.OrderingMode, relativeTo otherWin: Int) {
    guard place == .out || mayPresentUpdateLaunch() else { return }
    super.order(place, relativeTo: otherWin)
  }

  override func orderFront(_ sender: Any?) {
    guard mayPresentUpdateLaunch() else { return }
    super.orderFront(sender)
  }

  override func orderFrontRegardless() {
    guard mayPresentUpdateLaunch() else { return }
    super.orderFrontRegardless()
  }

  override func makeKeyAndOrderFront(_ sender: Any?) {
    guard mayPresentUpdateLaunch() else { return }
    super.makeKeyAndOrderFront(sender)
  }

  private var activation: Activation?
  private var updater: Updater?
  private var loginItem: LoginItem?

  override func awakeFromNib() {
    let flutterViewController = FlutterViewController()
    let windowFrame = self.frame
    self.contentViewController = flutterViewController
    self.setFrame(windowFrame, display: true)

    RegisterGeneratedPlugins(registry: flutterViewController)
    activation = Activation(messenger: flutterViewController.engine.binaryMessenger)
    MacPush.shared.attach(messenger: flutterViewController.engine.binaryMessenger)
    updater = Updater(messenger: flutterViewController.engine.binaryMessenger, updateRelaunch: updateRelaunch)
    loginItem = LoginItem(messenger: flutterViewController.engine.binaryMessenger)

    super.awakeFromNib()
  }
}

private final class Activation: NSObject {
  private let channel: FlutterMethodChannel
  private var pending: [String] = []
  private var ready = false

  init(messenger: FlutterBinaryMessenger) {
    channel = FlutterMethodChannel(name: "ppvpn/activation", binaryMessenger: messenger)
    super.init()
    channel.setMethodCallHandler { [weak self] call, result in
      guard let self, call.method == "ready" else {
        result(FlutterMethodNotImplemented)
        return
      }
      self.ready = true
      result(self.pending)
      self.pending = []
    }
    // The window loads before the app finishes launching. Apple event
    // handlers set at will-finish replace AppKit's and come before the
    // launch's own URL.
    NotificationCenter.default.addObserver(
      self, selector: #selector(willFinishLaunching(_:)),
      name: NSApplication.willFinishLaunchingNotification, object: nil)
    NotificationCenter.default.addObserver(
      self, selector: #selector(didFinishLaunching(_:)),
      name: NSApplication.didFinishLaunchingNotification, object: nil)
  }

  /// The menu's terminate: items, to [quit].
  @objc private func didFinishLaunching(_ notification: Notification) {
    for top in NSApp.mainMenu?.items ?? [] {
      for item in top.submenu?.items ?? []
      where item.action == #selector(NSApplication.terminate(_:)) {
        item.target = self
        item.action = #selector(quit(_:))
      }
    }
  }

  private var quitting = false

  /// Once: Dart quits within `quitLimit` (handing over a silent update
  /// waits at most a minute for the service), else the app terminates.
  @objc private func quit(_ sender: Any?) {
    guard ready else {
      NSApp.terminate(sender)
      return
    }
    guard !quitting else { return }
    quitting = true
    channel.invokeMethod("activate", arguments: "quit")
    DispatchQueue.main.asyncAfter(deadline: .now() + Activation.quitLimit) {
      NSApp.terminate(nil)
    }
  }

  private static let quitLimit: TimeInterval = 90

  @objc private func willFinishLaunching(_ notification: Notification) {
    let events = NSAppleEventManager.shared()
    events.setEventHandler(
      self, andSelector: #selector(getURL(_:withReplyEvent:)),
      forEventClass: AEEventClass(kInternetEventClass), andEventID: AEEventID(kAEGetURL))
    events.setEventHandler(
      self, andSelector: #selector(reopen(_:withReplyEvent:)),
      forEventClass: AEEventClass(kCoreEventClass), andEventID: AEEventID(kAEReopenApplication))
  }

  @objc private func getURL(_ event: NSAppleEventDescriptor, withReplyEvent reply: NSAppleEventDescriptor) {
    if let url = event.paramDescriptor(forKeyword: AEKeyword(keyDirectObject))?.stringValue {
      send(url)
    }
  }

  // The one native update recovery already ordered the original window and
  // requested activation. Its own reopen must not become a second Dart show.
  private static let updateResumeKeyword = AEKeyword(0x70707675) // 'ppvu'

  static func updateResumeEvent() -> NSAppleEventDescriptor {
    let event = NSAppleEventDescriptor(
      eventClass: AEEventClass(kCoreEventClass), eventID: AEEventID(kAEReopenApplication),
      targetDescriptor: NSAppleEventDescriptor(processIdentifier: ProcessInfo.processInfo.processIdentifier),
      returnID: AEReturnID(kAutoGenerateReturnID), transactionID: AETransactionID(kAnyTransactionID))
    event.setParam(NSAppleEventDescriptor(boolean: true), forKeyword: updateResumeKeyword)
    return event
  }

  @objc private func reopen(_ event: NSAppleEventDescriptor, withReplyEvent reply: NSAppleEventDescriptor) {
    if event.paramDescriptor(forKeyword: Self.updateResumeKeyword)?.booleanValue == true {
      updateLog.info("update launch: internal reopen consumed without a second show")
      return
    }
    send("show")
  }

  private func send(_ item: String) {
    if ready {
      channel.invokeMethod("activate", arguments: item)
    } else {
      pending.append(item)
    }
  }
}

/// Launch at login through `SMAppService.mainApp`: the system holds the state,
/// read back on each `state`.
///
/// Channel ppvpn/login-item: `state` → {enabled, needsApproval}, `set` (a
/// Bool; a FlutterError with the system's description when it refused),
/// `openSettings` (System Settings › General › Login Items).
@MainActor
private final class LoginItem {
  private let channel: FlutterMethodChannel

  init(messenger: FlutterBinaryMessenger) {
    channel = FlutterMethodChannel(name: "ppvpn/login-item", binaryMessenger: messenger)
    channel.setMethodCallHandler { call, result in
      switch call.method {
      case "state":
        let status = SMAppService.mainApp.status
        result(["enabled": status == .enabled, "needsApproval": status == .requiresApproval])
      case "set":
        guard let enabled = call.arguments as? Bool else {
          return result(FlutterError(code: "arguments", message: "set takes a Bool", details: nil))
        }
        do {
          if enabled {
            try SMAppService.mainApp.register()
          } else {
            try SMAppService.mainApp.unregister()
          }
          result(nil)
        } catch {
          result(FlutterError(code: "failed", message: error.localizedDescription, details: nil))
        }
      case "openSettings":
        SMAppService.openSystemSettingsLoginItems()
        result(nil)
      default:
        result(FlutterMethodNotImplemented)
      }
    }
  }
}

private let updateLog = Logger(subsystem: "com.peakpassvpn.ppvpn.desktop", category: "update")

/// Sparkle 2: the appcast and the EdDSA key are the Info.plist keys
/// PPVPNUpdateFeedURL and SUPublicEDKey, which scripts/package-macos.sh
/// writes, and it adds Sparkle.framework to Contents/Frameworks.
/// The generated runner does not link Sparkle: the framework is loaded at
/// run time, and a build without it or without both keys (ci-build.sh
/// alone) has updates off, with no 「检查更新…」.
///
/// Channel ppvpn/update: `state` → {available, autoCheck}, `check`,
/// `setAutoCheck` (a Bool).
@MainActor
private final class Updater: NSObject {
  private let channel: FlutterMethodChannel
  private let feedURL: String?
  private var controller: SparkleUpdaterController?
  private var deferredCheck: Timer?
  private var deferredManual = false
  private var deferredScheduled = false

  private static var shouldDeferPrompt: Bool { UpdatePromptPolicy.shouldDeferPrompt }

  private func deferCheck(manual: Bool) {
    deferredManual = deferredManual || manual
    deferredScheduled = deferredScheduled || !manual
    guard deferredCheck == nil else { return }
    deferredCheck = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
      MainActor.assumeIsolated { self?.resumeDeferredCheck() }
    }
  }

  private func resumeDeferredCheck() {
    guard !Self.shouldDeferPrompt else { return }
    let show = deferredManual || (deferredScheduled && controller?.updater.automaticallyChecksForUpdates == true)
    deferredCheck?.invalidate()
    deferredCheck = nil
    deferredManual = false
    deferredScheduled = false
    // Sparkle's documented way to reveal its already prepared update alert.
    if show { controller?.checkForUpdates(nil) }
  }

  init(messenger: FlutterBinaryMessenger, updateRelaunch: Bool) {
    channel = FlutterMethodChannel(name: "ppvpn/update", binaryMessenger: messenger)
    let info = Bundle.main.infoDictionary ?? [:]
    let feed = (info["PPVPNUpdateFeedURL"] as? String)?.trimmingCharacters(in: .whitespaces) ?? ""
    let key = (info["SUPublicEDKey"] as? String)?.trimmingCharacters(in: .whitespaces) ?? ""
    feedURL = feed.isEmpty ? nil : feed
    super.init()
    if feedURL != nil, !key.isEmpty {
      controller = Self.makeController(delegate: self)
    } else {
      updateLog.info("updates off: no feed or no public key in this build")
    }
    channel.setMethodCallHandler { [weak self] call, result in
      guard let self else { return result(nil) }
      switch call.method {
      case "state":
        result(["available": self.controller != nil,
                "autoCheck": self.controller?.updater.automaticallyChecksForUpdates ?? false])
      case "check":
        if Self.shouldDeferPrompt { self.deferCheck(manual: true) }
        else { self.controller?.checkForUpdates(nil) }
        result(nil)
      case "promptDeferred":
        result(Self.shouldDeferPrompt)
      case "takeUpdateRelaunch":
        result(updateRelaunch)
      case "setAutoCheck":
        if let enabled = call.arguments as? Bool {
          self.controller?.updater.automaticallyChecksForUpdates = enabled
          if !enabled {
            // Keep the existing Sparkle session pending, but never show it
            // while automatic checks are off. A later fallback enable can
            // resume that same alert without creating another update UI.
            if !self.deferredManual {
              self.deferredCheck?.invalidate()
              self.deferredCheck = nil
            }
          } else if self.deferredScheduled {
            self.deferCheck(manual: false)
          }
        }
        result(nil)
      default:
        result(FlutterMethodNotImplemented)
      }
    }
  }

  /// SPUStandardUpdaterController from the bundled framework, started.
  private static func makeController(delegate: AnyObject) -> SparkleUpdaterController? {
    guard let url = Bundle.main.privateFrameworksURL?.appendingPathComponent("Sparkle.framework"),
      let bundle = Bundle(url: url), bundle.load(),
      let controllerClass = NSClassFromString("SPUStandardUpdaterController"),
      let updaterClass = NSClassFromString("SPUUpdater"),
      let driverClass = NSClassFromString("SPUStandardUserDriver"),
      class_getClassMethod(driverClass, NSSelectorFromString("ppvpnHasPreShowGate")) != nil
    else {
      updateLog.info("updates off: no patched Sparkle.framework in this build")
      return nil
    }
    // Sparkle's classes have these methods (SPUStandardUpdaterController.h,
    // SPUUpdater.h); the protocols only let Swift call them.
    class_addProtocol(controllerClass, SparkleUpdaterController.self)
    class_addProtocol(updaterClass, SparkleUpdater.self)
    guard let type = controllerClass as? SparkleUpdaterController.Type else { return nil }
    let controller = type.init(startingUpdater: true, updaterDelegate: delegate, userDriverDelegate: delegate)
    updateLog.info("updates on")
    return controller
  }

  // SPUUpdaterDelegate, which Sparkle asks with respondsToSelector:.

  // Pinned standard Sparkle driver's actual pre-show hook covers manual
  // delayed results as well as permissions, errors and status windows.
  @objc nonisolated func ppvpnShouldDeferUpdatePrompt() -> Bool {
    MainActor.assumeIsolated { Self.shouldDeferPrompt }
  }

  // Official SPUStandardUserDriverDelegate hooks. Non-fullscreen returns the
  // native default. No replacement user driver, window or in-app message.
  @objc nonisolated var supportsGentleScheduledUpdateReminders: Bool { true }

  @objc(standardUserDriverShouldHandleShowingScheduledUpdate:andInImmediateFocus:)
  nonisolated func shouldShowScheduledUpdate(_ update: AnyObject, immediateFocus: Bool) -> Bool {
    MainActor.assumeIsolated { !Self.shouldDeferPrompt }
  }

  @objc(standardUserDriverWillHandleShowingUpdate:forUpdate:state:)
  nonisolated func willShowUpdate(_ handleShowingUpdate: Bool, update: AnyObject, state: AnyObject) {
    MainActor.assumeIsolated {
      if !handleShowingUpdate { deferCheck(manual: false) }
    }
  }

  @objc(standardUserDriverWillFinishUpdateSession)
  nonisolated func finishUpdateSession() {
    MainActor.assumeIsolated {
      deferredCheck?.invalidate()
      deferredCheck = nil
      deferredScheduled = false
      deferredManual = false
    }
  }

  @objc(feedURLStringForUpdater:)
  nonisolated func feedURLString(for updater: AnyObject) -> String? {
    MainActor.assumeIsolated { feedURL }
  }

  @objc(updater:willInstallUpdate:)
  nonisolated func updater(_ updater: AnyObject, willInstallUpdate item: AnyObject) {
    MainActor.assumeIsolated {
      updateLog.info("update: installing")
      UpdatePromptPolicy.markRelaunch()
    }
  }
}

/// What the runner calls of SPUStandardUpdaterController.
@objc private protocol SparkleUpdaterController: NSObjectProtocol {
  init(startingUpdater: Bool, updaterDelegate: AnyObject?, userDriverDelegate: AnyObject?)
  var updater: SparkleUpdater { get }
  func checkForUpdates(_ sender: Any?)
}

/// What the runner calls of SPUUpdater.
@objc private protocol SparkleUpdater: NSObjectProtocol {
  var automaticallyChecksForUpdates: Bool { get set }
}
