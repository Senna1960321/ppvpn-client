// Opening links (#473). The desktops start the system's browser from Rust
// (rust/src/hooks.rs open_url). iOS and Android cannot start a process, so
// there the app channel shows the page inside the app: SFSafariViewController
// as a page sheet on iOS (runner/ios PPVPNPlugin), a Custom Tab or else the
// browser on Android (runner/android MainActivity).

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import 'mobile.dart';
import 'distribution.dart';
import 'src/rust/api.dart' as rust;

const _app = MethodChannel('com.peakpassvpn.ppvpn/app');
const _deviceAuthorizePath = '/dashboard/device/authorize';

String? _configuredSiteOrigin() {
  try {
    return rust.siteUrl(path: '');
  } catch (_) {
    // Uninitialised in standalone Dart checks.
    return null;
  }
}

bool _isLoopbackHost(String host) {
  final lower = host.toLowerCase();
  return lower == 'localhost' ||
      lower == '127.0.0.1' ||
      lower == '::1' ||
      lower == '[::1]';
}

bool _hasUnsafeVerificationPath(String path) {
  if (!path.startsWith('/') || path.startsWith('//') || path.contains('//')) {
    return true;
  }
  for (final code in path.codeUnits) {
    if (code <= 0x20 || code == 0x5c || code == 0x25) {
      return true;
    }
  }
  return path.split('/').any((segment) => segment == '.' || segment == '..');
}

/// Resolves and validates a device-authorization URL (same-origin absolute or
/// `/`-relative) against [siteOrigin] (or the configured client site origin
/// when the Rust bridge is initialised). Returns `null` when untrusted.
String? resolveAuthenticationUrl(String url, {String? siteOrigin}) {
  if (url.isEmpty || url.contains('#')) return null;
  for (final code in url.codeUnits) {
    if (code <= 0x20 || code == 0x5c) return null;
  }

  final originText = siteOrigin ?? _configuredSiteOrigin();
  Uri? configuredOrigin;
  if (originText != null && originText.isNotEmpty) {
    final parsedOrigin = Uri.tryParse(originText);
    if (parsedOrigin == null ||
        parsedOrigin.host.isEmpty ||
        parsedOrigin.userInfo.isNotEmpty) {
      return null;
    }
    final originSchemeAllowed = parsedOrigin.scheme == 'https' ||
        (parsedOrigin.scheme == 'http' &&
            (kDebugMode || _isLoopbackHost(parsedOrigin.host)));
    if (!originSchemeAllowed) return null;
    configuredOrigin = parsedOrigin;
  }

  Uri uri;
  if (url.startsWith('/')) {
    if (configuredOrigin == null) return null;
    final queryIndex = url.indexOf('?');
    final rawPath = queryIndex == -1 ? url : url.substring(0, queryIndex);
    final rawQuery = queryIndex == -1 ? null : url.substring(queryIndex + 1);
    if (_hasUnsafeVerificationPath(rawPath)) return null;
    uri = Uri(
      scheme: configuredOrigin.scheme,
      host: configuredOrigin.host,
      port: configuredOrigin.hasPort ? configuredOrigin.port : null,
      path: rawPath,
      query: rawQuery,
    );
  } else {
    final beforeQuery = url.split('?').first;
    final schemeSep = beforeQuery.indexOf('://');
    if (schemeSep <= 0) return null;
    final afterScheme = beforeQuery.substring(schemeSep + 3);
    final slash = afterScheme.indexOf('/');
    if (slash < 0 || _hasUnsafeVerificationPath(afterScheme.substring(slash))) {
      return null;
    }
    final parsed = Uri.tryParse(url);
    if (parsed == null ||
        parsed.host.isEmpty ||
        parsed.userInfo.isNotEmpty ||
        parsed.hasFragment) {
      return null;
    }
    final schemeAllowed = parsed.scheme == 'https' ||
        (parsed.scheme == 'http' &&
            (kDebugMode || _isLoopbackHost(parsed.host)));
    if (!schemeAllowed) return null;
    if (configuredOrigin != null && parsed.origin != configuredOrigin.origin) {
      return null;
    }
    uri = parsed;
  }

  if (uri.path != _deviceAuthorizePath) return null;
  final Map<String, List<String>> params;
  try {
    params = uri.queryParametersAll;
  } on FormatException {
    return null;
  }
  final codes = params['user_code'];
  if (params.length != 1 ||
      codes == null ||
      codes.length != 1 ||
      codes.single.isEmpty) {
    return null;
  }
  return uri.toString();
}

/// Opens [url]; false when nothing could show it.
Future<bool> openUrl(String url) async {
  if (!canOpenUrl(url)) return false;
  if (!mobile) return rust.openUrl(url: url);
  try {
    return await _app.invokeMethod<bool>('openUrl', url) ?? false;
  } on PlatformException catch (error) {
    debugPrint('openUrl: $error');
    return false;
  }
}

bool canOpenUrl(String url) => !playDistribution || permittedPlayLink(url, rust.siteUrl(path: ''));

/// Device authorization must not inherit another account's browser cookies.
/// iOS uses a private system authentication session; ordinary links retain
/// their normal browsing session. Android keeps its Custom Tab flow.
Future<bool> openAuthenticationUrl(String url, {String? siteOrigin}) async {
  final resolved = resolveAuthenticationUrl(url, siteOrigin: siteOrigin);
  if (resolved == null) return false;
  if (defaultTargetPlatform != TargetPlatform.iOS) return openUrl(resolved);
  try {
    return await _app.invokeMethod<bool>('openAuthenticationUrl', resolved) ??
        false;
  } on PlatformException catch (error) {
    debugPrint('openAuthenticationUrl: $error');
    // Never fall back to the cookie-sharing browser for authentication.
    return false;
  }
}

/// Closes the page [openUrl] showed, if it is still up (after the sign-in
/// it was opened for): iOS dismisses the sheet; Android brings the app back
/// over its Custom Tab, which finishes it.
Future<void> closeBrowser() async {
  if (!mobile) return;
  try {
    await _app.invokeMethod<void>('closeBrowser');
  } on PlatformException catch (error) {
    debugPrint('closeBrowser: $error');
  }
}
