#!/usr/bin/env bash
# The signed-in flow end to end (#401 step 1): starts test/fakenode and
# mock_backend.py on loopback, then runs integration_test/signed_in_test.dart
# on this platform's desktop device (macOS or Windows) against them, with the
# release bundle's library (PPVPN_FLUTTER_LIB) and an empty profile of
# its own. After the test, the fakenode must have seen the request through the
# node. CI passes the bundle output of ci-build.sh. With no argument, use
# that script's standard build location. Needs Go (test/go.mod) and Python 3.
set -euo pipefail

app=$(cd "$(dirname "$0")/.." && pwd)
root=$(cd "$app/../.." && pwd)
case "$(uname -s)" in
  Darwin)
    device=macos exe=
    bundle=${1:-"$app/build/macos/Build/Products/Release/PPVPN.app"}
    bridge=Contents/Frameworks/libppvpn_flutter.dylib ;;
  MINGW* | MSYS*)
    device=windows exe=.exe
    bundle=${1:-"$app/build/windows/x64/runner/Release"}
    bridge=ppvpn_flutter.dll ;;
  *) echo "e2e/run.sh: unsupported desktop GUI platform $(uname -s)" >&2; exit 1 ;;
esac
if [ ! -s "$bundle/$bridge" ]; then
  echo "e2e/run.sh: missing $bundle/$bridge; run ci-build.sh first" >&2
  exit 1
fi
lib=$(cd "$bundle" && pwd)/$bridge
work=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null || true' EXIT
win() { if command -v cygpath >/dev/null; then cygpath -w "$1"; else echo "$1"; fi; }

ss_port=18388 http_port=18080 api_port=18090
(cd "$root/test" && CGO_ENABLED=0 go build -o "$work/fakenode$exe" ./fakenode)
"$work/fakenode$exe" -ss "127.0.0.1:$ss_port" -key AAAAAAAAAAAAAAAAAAAAAA== \
  -http "127.0.0.1:$http_port" >"$work/fakenode.log" 2>&1 &
python=$(command -v python3 || command -v python)
echo "e2e: $("$python" --version 2>&1) at $python"
"$python" -u "$app/e2e/mock_backend.py" --port "$api_port" --node-port "$ss_port" \
  --log "$work/backend.log" >"$work/backend.out" 2>&1 &
for f in fakenode.log backend.out; do
  for _ in $(seq 300); do grep -q '^ready' "$work/$f" && break; sleep 0.1; done
  grep -q '^ready' "$work/$f" || {
    echo "::error::$f did not get ready"; cat "$work/$f"; jobs -l
    (lsof -nP -iTCP:"$api_port" -iTCP:"$ss_port" 2>/dev/null || netstat -an 2>/dev/null | grep -E "$api_port|$ss_port") || true
    exit 1
  }
done

home=$work/home
mkdir -p "$home"
export PPVPN_API_BASE=http://127.0.0.1:$api_port PPVPN_TEST_TRUST_LOCAL_BACKEND=1 \
  PPVPN_FLUTTER_LIB=$(win "$lib") PPVPN_FLUTTER_HOME=$(win "$home") \
  PPVPN_E2E_TARGET=http://127.0.0.1:$http_port/

status=0
(cd "$app" && flutter test integration_test/signed_in_test.dart -d "$device") || status=$?
echo "--- backend requests"; cat "$work/backend.log" || true
echo "--- fakenode"; cat "$work/fakenode.log" || true
if [ $status -ne 0 ]; then
  echo "--- client logs"; find "$home" -name '*.log' -exec tail -n 40 {} + 2>/dev/null || true
  exit $status
fi
grep -q "conn 127.0.0.1:$http_port" "$work/fakenode.log" || {
  echo "::error::the request did not go through the fakenode"; exit 1; }
echo "e2e: ok"
