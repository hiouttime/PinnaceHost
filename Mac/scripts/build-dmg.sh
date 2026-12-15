#!/bin/sh
# Packages a signed/notarized PinnaceHost.app (or repacks an existing plain DMG in place) into a styled Retina DMG.
# Uses `create-dmg` (https://github.com/create-dmg/create-dmg) when installed, and otherwise falls back to macOS's
# built-in `hdiutil` + `SetFile` + Finder AppleScript pipeline with identical layout and icons.
#
# Usage:
#   Mac/scripts/build-dmg.sh <path/to/PinnaceHost.app> <output.dmg>
#   Mac/scripts/build-dmg.sh <existing.dmg> [output.dmg]
set -eu

if [ $# -lt 1 ] || [ $# -gt 2 ]; then
  echo "Usage: $0 <PinnaceHost.app | existing.dmg> [output.dmg]" >&2
  exit 1
fi

script_dir=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
assets_dir="$script_dir/dmg"
background="$assets_dir/background.tiff"
volicon="$assets_dir/VolumeIcon.icns"
volname="Pinnace"
app_name="PinnaceHost.app"

if [ ! -f "$background" ] || [ ! -f "$volicon" ]; then
  swift "$assets_dir/generate-assets.swift"
fi

input_path=$1
out_dmg=${2:-$1}

work=$(mktemp -d)
cleanup() {
  if [ -d "$work/src-mnt" ]; then hdiutil detach "$work/src-mnt" -force -quiet 2>/dev/null || true; fi
  if [ -d "$work/rw-mnt" ]; then hdiutil detach "$work/rw-mnt" -force -quiet 2>/dev/null || true; fi
  rm -rf "$work"
}
trap cleanup EXIT

stage="$work/stage"
mkdir -p "$stage"

case "$input_path" in
  *.dmg)
    mkdir -p "$work/src-mnt"
    hdiutil attach "$input_path" -nobrowse -readonly -mountpoint "$work/src-mnt" -quiet
    if [ ! -d "$work/src-mnt/$app_name" ]; then
      echo "Error: $app_name not found inside $input_path" >&2
      exit 1
    fi
    ditto "$work/src-mnt/$app_name" "$stage/$app_name"
    hdiutil detach "$work/src-mnt" -quiet
    rmdir "$work/src-mnt"
    ;;
  *.app|*.app/)
    ditto "${input_path%/}" "$stage/$app_name"
    ;;
  *)
    echo "Error: expected a .app bundle or .dmg file, got: $input_path" >&2
    exit 1
    ;;
esac

if [ -d "/Volumes/$volname" ]; then
  hdiutil detach "/Volumes/$volname" -force -quiet 2>/dev/null || true
fi
if [ -d "/Volumes/Pinnace Host" ]; then
  hdiutil detach "/Volumes/Pinnace Host" -force -quiet 2>/dev/null || true
fi

built_dmg="$work/PinnaceHost.dmg"

if command -v create-dmg >/dev/null 2>&1; then
  create-dmg \
    --volname "$volname" \
    --volicon "$volicon" \
    --background "$background" \
    --window-pos 200 140 \
    --window-size 660 428 \
    --icon-size 112 \
    --text-size 13 \
    --icon "$app_name" 178 204 \
    --hide-extension "$app_name" \
    --app-drop-link 482 204 \
    --no-internet-enable \
    "$built_dmg" \
    "$stage"
else
  ln -s /Applications "$stage/Applications"
  mkdir -p "$stage/.background"
  cp "$background" "$stage/.background/background.tiff"
  cp "$volicon" "$stage/.VolumeIcon.icns"

  rw_dmg="$work/rw.dmg"
  hdiutil create -volname "$volname" -srcfolder "$stage" -fs HFS+ -format UDRW "$rw_dmg" -quiet

  device=$(hdiutil attach -readwrite -noverify -noautoopen "$rw_dmg" | awk '/^\/dev\// { print $1; exit }')
  mount_dir="/Volumes/$volname"

  if command -v SetFile >/dev/null 2>&1; then
    SetFile -a V "$mount_dir/.background" "$mount_dir/.VolumeIcon.icns" 2>/dev/null || true
    SetFile -a C "$mount_dir" 2>/dev/null || true
  fi

  osascript <<EOF >/dev/null
tell application "Finder"
  tell disk "$volname"
    open
    set current view of container window to icon view
    set toolbar visible of container window to false
    set statusbar visible of container window to false
    set the bounds of container window to {200, 140, 860, 568}
    set opts to the icon view options of container window
    set arrangement of opts to not arranged
    set icon size of opts to 112
    set text size of opts to 13
    set background picture of opts to file ".background:background.tiff"
    set extension hidden of item "$app_name" of container window to true
    set position of item "$app_name" of container window to {178, 204}
    set position of item "Applications" of container window to {482, 204}
    close
    open
    update without registering applications
    delay 1
    close
  end tell
end tell
EOF

  rm -rf "$mount_dir/.fseventsd" "$mount_dir/.Trashes" 2>/dev/null || true
  sync
  hdiutil detach "$device" -quiet
  hdiutil convert "$rw_dmg" -format UDZO -imagekey zlib-level=9 -o "$built_dmg" -quiet
fi

mkdir -p "$(dirname "$out_dmg")"
mv -f "$built_dmg" "$out_dmg"

# Apply the custom icon to the .dmg file itself in Finder before mounting.
swift - "$volicon" "$out_dmg" <<'SWIFT' 2>/dev/null || true
import AppKit
let args = CommandLine.arguments
if let icon = NSImage(contentsOfFile: args[1]) {
  _ = NSWorkspace.shared.setIcon(icon, forFile: args[2], options: [])
}
SWIFT

echo "Built styled DMG: $out_dmg"
