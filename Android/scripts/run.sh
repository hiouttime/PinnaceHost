#!/bin/sh
# Installs the debug build (./gradlew :app:assembleDebug) on the device adb talks to and runs the host from it as the
# shell user, in the foreground, in place of one the app started. The app does not follow a host started this way.
# Arguments go to the host, e.g. --pair to open a pairing window.
set -eu

here=$(cd "$(dirname "$0")/.." && pwd)
adb=${ADB:-${ANDROID_HOME:-$HOME/Library/Android/sdk}/platform-tools/adb}

"$adb" install -r "$here/app/build/outputs/apk/debug/app-debug.apk"
"$adb" shell 'umask 077; pm disable --user current app.pinnace.host/android.app.AppDetailsActivity >/dev/null 2>&1 || true; content call --uri content://app.pinnace.host.launcher --method sync >/dev/null 2>&1 || true; mkdir -p /data/local/tmp/pinnace; while pkill -u shell -x libpinnace.so; do sleep 0.1; done'
apk=$("$adb" shell pm path app.pinnace.host | tr -d '\r' | sed 's/^package://')
exec "$adb" shell RUST_LOG=${RUST_LOG:-info} "${apk%/base.apk}/lib/arm64/libpinnace.so" "$@"
