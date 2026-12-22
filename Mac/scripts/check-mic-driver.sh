#!/bin/sh
# Loads the PinnaceMic audio driver into a test harness that stands in for coreaudiod, and checks its devices, their
# shared clock and the loopback from the feed to the microphone. Installs nothing and leaves coreaudiod alone.
# Pass a built PinnaceMic.driver, or nothing to build one first.
# Run from anywhere: Mac/scripts/check-mic-driver.sh [path/to/PinnaceMic.driver]
set -eu
mac=$(cd "$(dirname "$0")/.." && pwd)

# xcode-select may point at the Command Line Tools, whose SDK may lack the audio driver headers.
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

driver=${1:-}
if [ -z "$driver" ]; then
  xcodebuild -project "$mac/PinnaceHost.xcodeproj" -scheme PinnaceMic -configuration Debug \
    -destination 'generic/platform=macOS' -derivedDataPath "$work/build" CODE_SIGNING_ALLOWED=NO -quiet build
  driver="$work/build/Build/Products/Debug/PinnaceMic.driver"
fi

plutil -lint "$mac/PinnaceMic/Info.plist" "$driver/Contents/Info.plist"
xcrun --sdk macosx clang -std=gnu17 -Wall -Wextra -Wno-unused-parameter -framework CoreFoundation -framework CoreAudio \
  "$mac/PinnaceMic/Harness/harness.c" -o "$work/harness"
"$work/harness" "$driver"
