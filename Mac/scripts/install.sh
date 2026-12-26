#!/bin/sh
# Builds the host, replaces /Applications/PinnaceHost.app with it and opens it. Its Screen Recording and Accessibility
# grants follow the app's signature, which a new build keeps, so they carry over; one opened from DerivedData instead
# may be a build of another checkout of the code.
# Run from anywhere: Mac/scripts/install.sh
set -eu
cd "$(dirname "$0")/.."

# xcode-select may point at the Command Line Tools, which can't build an app.
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
# The Rust core the app links, built into the PinnaceCore package it depends on: the Apple silicon library, which is the
# only architecture a Debug build of the app links.
../Core/ffi/build-apple.sh release mac
# macOS replaces an activated camera extension only with one of another version, so each install gets its own.
# Provisioning updates let Xcode add the system extension capability to the app's profile.
set -- -project PinnaceHost.xcodeproj -scheme PinnaceHost -configuration Debug -destination 'platform=macOS' \
  -allowProvisioningUpdates CURRENT_PROJECT_VERSION="$(date +%s)"
xcodebuild "$@" -quiet build
products=$(xcodebuild "$@" -showBuildSettings 2>/dev/null | sed -n 's/^[[:space:]]*BUILT_PRODUCTS_DIR = //p' | head -n 1)

if pkill -x PinnaceHost; then
  while pgrep -x PinnaceHost >/dev/null; do sleep 0.2; done
fi
rm -rf /Applications/PinnaceHost.app
ditto "$products/PinnaceHost.app" /Applications/PinnaceHost.app
open -n /Applications/PinnaceHost.app
echo "Installed and opened /Applications/PinnaceHost.app."
