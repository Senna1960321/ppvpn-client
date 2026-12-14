#!/usr/bin/env bash
# Compile the production service with Robolectric and a non-native host.
# Run after ci-build.sh, reusing its Gradle wrapper, JDK and Android SDK.
set -euo pipefail
app=$(cd "$(dirname "$0")/.." && pwd)
work="$app/build/android-tunnel-tests"
# Use the same Flutter embedding as the app for the plugin's event channel.
flutter=$(command -v flutter) || { echo "Flutter is required on PATH" >&2; exit 1; }
flutter=$(realpath "$flutter")
export PPVPN_TEST_FLUTTER_JAR="${flutter%/*}/cache/artifacts/engine/android-arm64/flutter.jar"
if [ ! -f "$PPVPN_TEST_FLUTTER_JAR" ]; then
  echo "Missing $PPVPN_TEST_FLUTTER_JAR. Run flutter precache --android and retry." >&2
  exit 1
fi
main="$work/app/src/main"
tests="$work/app/src/test/kotlin/com/peakpassvpn/ppvpn"
mkdir -p "$main/kotlin/com/peakpassvpn/ppvpn/tunnel" "$tests"
cp "$app/runner/android/app/src/main/kotlin/com/peakpassvpn/ppvpn/"{TunnelService,VpnPlugin}.kt \
  "$main/kotlin/com/peakpassvpn/ppvpn/"
cp "$app/checks/android-tunnel/TunnelHost.kt" "$main/kotlin/com/peakpassvpn/ppvpn/tunnel/"
cp "$app/checks/android-tunnel/TunnelServiceTest.kt" "$tests/"
cat > "$work/settings.gradle.kts" <<'GRADLE'
pluginManagement { repositories { google(); mavenCentral(); gradlePluginPortal() } }
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "android-tunnel-tests"
include(":app")
GRADLE
cat > "$work/gradle.properties" <<'GRADLE'
android.useAndroidX=true
org.gradle.workers.max=2
org.gradle.jvmargs=-Xmx2g
GRADLE
cat > "$work/app/build.gradle.kts" <<'GRADLE'
plugins { id("com.android.application") version "9.1.0" }
android {
    namespace = "com.peakpassvpn.ppvpn"
    compileSdk = 36
    defaultConfig { applicationId = "com.peakpassvpn.ppvpn"; minSdk = 26; targetSdk = 36 }
    testOptions {
        unitTests.isIncludeAndroidResources = true
        unitTests.all {
            it.maxHeapSize = "1g"
            it.systemProperty("robolectric.dependency.repo.url", "https://repo.maven.apache.org/maven2")
            it.testLogging.events("passed", "failed", "skipped")
        }
    }
}
dependencies {
    implementation(files(System.getenv("PPVPN_TEST_FLUTTER_JAR")))
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.robolectric:robolectric:4.17")
}
GRADLE
cat > "$main/AndroidManifest.xml" <<'MANIFEST'
<manifest xmlns:android="http://schemas.android.com/apk/res/android">
    <application android:theme="@android:style/Theme.Material.Light.NoActionBar">
        <service android:name=".TunnelService" android:exported="false" android:permission="android.permission.BIND_VPN_SERVICE"/>
    </application>
</manifest>
MANIFEST
cd "$work"
"$app/android/gradlew" --no-daemon :app:testDebugUnitTest
