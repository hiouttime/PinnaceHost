#!/bin/sh
# Builds a Developer ID signed, notarized PinnaceHost DMG into Mac/.build/, for Macs that aren't in a development profile.
# The app in it is universal, for Apple silicon and Intel Macs.
# The Developer ID profile isn't bound to devices, so iCloud works on any Mac, in CloudKit's Production environment:
# deploy the container's schema to Production first, and pair it with phone builds from TestFlight or the App Store.
# Signing and notarizing go through the team account signed in to Xcode, as Organizer's Direct Distribution does.
# Run from anywhere: Mac/scripts/package.sh
set -eu
cd "$(dirname "$0")/.."

# xcode-select may point at the Command Line Tools, which can't build an app.
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
archive="$work/PinnaceHost.xcarchive"

../Core/ffi/build-apple.sh release universal
xcodebuild -project PinnaceHost.xcodeproj -scheme PinnaceHost -configuration Release \
  -destination 'generic/platform=macOS' -archivePath "$archive" -allowProvisioningUpdates -quiet archive
# One DMG serves Apple silicon and Intel Macs, and the updater fetches it on both, so a build missing either slice
# stops here rather than reaching the Macs it can't open on.
app_binary="$archive/Products/Applications/PinnaceHost.app/Contents/MacOS/PinnaceHost"
for arch in arm64 x86_64; do
  lipo "$app_binary" -verify_arch $arch || { echo "PinnaceHost has no $arch slice: $(lipo -archs "$app_binary")" >&2; exit 1; }
done

cat > "$work/ExportOptions.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>method</key><string>developer-id</string>
  <key>destination</key><string>upload</string>
  <key>signingStyle</key><string>automatic</string>
  <key>iCloudContainerEnvironment</key><string>Production</string>
</dict>
</plist>
EOF
xcodebuild -exportArchive -archivePath "$archive" -exportOptionsPlist "$work/ExportOptions.plist" \
  -exportPath "$work/upload" -allowProvisioningUpdates -quiet

# The notarized app can be exported, stapled, only once Apple has accepted it; until then the export fails. A rejected
# one never succeeds: after 15 minutes, show why, which Organizer's Archives list also does.
tries=0
until xcodebuild -exportNotarizedApp -archivePath "$archive" -exportPath "$work/stage" >"$work/notarized.log" 2>&1; do
  tries=$((tries + 1))
  if [ $tries -ge 60 ]; then grep -v '\[MT\]' "$work/notarized.log" >&2; exit 1; fi
  echo "Waiting for notarization…"
  sleep 15
done

# The app inside carries the stapled ticket Gatekeeper checks, so the image itself isn't signed or notarized.
version=$(/usr/libexec/PlistBuddy -c "Print CFBundleShortVersionString" "$work/stage/PinnaceHost.app/Contents/Info.plist")
dmg=".build/PinnaceHost-$version.dmg"
mkdir -p .build
rm -f "$dmg"
scripts/build-dmg.sh "$work/stage/PinnaceHost.app" "$dmg"
