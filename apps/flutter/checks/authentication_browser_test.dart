import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:ppvpn_flutter/links.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const channel = MethodChannel('com.peakpassvpn.ppvpn/app');
  const url =
      'https://example.com/dashboard/device/authorize?user_code=TEST-CODE';
  final calls = <MethodCall>[];

  setUp(() {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    calls.clear();
  });
  tearDown(() {
    debugDefaultTargetPlatformOverride = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, null);
  });

  test('iOS device login uses private authentication for every attempt', () async {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (call) async {
          calls.add(call);
          return true;
        });
    expect(await openAuthenticationUrl(url), isTrue);
    // A subsequent login or reopening the page must use the same private path,
    // not the normal cookie-sharing page that retained the previous account.
    expect(await openAuthenticationUrl(url), isTrue);
    expect(calls.map((call) => call.method), [
      'openAuthenticationUrl',
      'openAuthenticationUrl',
    ]);
    expect(calls.every((call) => call.arguments == url), isTrue);
  });

  test('failed private login never falls back to a shared browser', () async {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (call) async {
          calls.add(call);
          throw PlatformException(code: 'authentication-unavailable');
        });
    expect(await openAuthenticationUrl(url), isFalse);
    expect(calls.map((call) => call.method), ['openAuthenticationUrl']);
  });

  test('relative authentication paths resolve onto the configured site origin', () async {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (call) async {
          calls.add(call);
          return true;
        });
    expect(
      resolveAuthenticationUrl(
        '/dashboard/device/authorize?user_code=TEST-CODE',
        siteOrigin: 'https://mirror.example.net:8443/',
      ),
      'https://mirror.example.net:8443/dashboard/device/authorize?user_code=TEST-CODE',
    );
    expect(
      await openAuthenticationUrl(
        '/dashboard/device/authorize?user_code=TEST-CODE',
        siteOrigin: 'https://mirror.example.com/',
      ),
      isTrue,
    );
    expect(
      calls.single.arguments,
      'https://mirror.example.com/dashboard/device/authorize?user_code=TEST-CODE',
    );
  });

  test('untrusted or malformed authentication URLs are refused before channel invocation', () async {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(channel, (call) async {
          calls.add(call);
          return true;
        });
    const site = 'https://mirror.example.com/';
    for (final bad in [
      'https://evil.example.com/dashboard/device/authorize?user_code=TEST-CODE',
      '//evil.example.com/dashboard/device/authorize?user_code=TEST-CODE',
      r'/\evil.example.com/dashboard/device/authorize?user_code=TEST-CODE',
      '/evil/../dashboard/device/authorize?user_code=TEST-CODE',
      '/./dashboard/device/authorize?user_code=TEST-CODE',
      '/%2e%2e/dashboard/device/authorize?user_code=TEST-CODE',
      '/dashboard/device/authorize?user_code=TEST-CODE#frag',
      '/dashboard/device/authorize?user_code=TEST-CODE&next=https://evil.example',
      '/dashboard/device/authorize',
      '/dashboard/subscriptions?user_code=TEST-CODE',
      'javascript:alert(1)',
    ]) {
      expect(
        await openAuthenticationUrl(bad, siteOrigin: site),
        isFalse,
        reason: bad,
      );
    }
    expect(calls, isEmpty);
  });
}
