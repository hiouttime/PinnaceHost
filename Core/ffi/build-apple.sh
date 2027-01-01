#!/bin/zsh
# Builds pinnace-ffi for the Apple apps into Host/Apple/PinnaceCore: a static library per platform in
# pinnace_ffiFFI.xcframework, and the Swift that calls it. Both are build output, not in git: run this after changing
# Host/Core, and before the first Xcode build of a fresh checkout.
# Run from anywhere: Core/ffi/build-apple.sh [debug|quick|release] [client] [universal|mac|ios|sim ...]
# `release` is for the builds people download, and takes minutes to link; `quick` runs as fast and links at once (see
# ../../.cargo/config.toml). `client` leaves out what only a host is made of, for an app that is only a client; the
# package holds one or the other, whichever was built last, and without `client` it serves both kinds of app.
# With no platform it builds all three, the Mac's as one universal library. `mac` is the Apple silicon Mac alone, which
# is all a Debug Mac app links. A platform not named keeps the library from its last build while Host/Core has not
# changed since; otherwise that library is dropped, and its Xcode build fails until this runs for that platform again.
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
# xcode-select may point at the Command Line Tools, which have no iOS SDK.
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
# The packages' own minimums, so the C in ring is built for them too.
export MACOSX_DEPLOYMENT_TARGET=15.0 IPHONEOS_DEPLOYMENT_TARGET=26.0

core=${0:A:h:h}
package=${core:h}/Apple/PinnaceCore
profile=${1:-release}
platforms=("${@[2,-1]}")
flags=(--profile ${profile/#%debug/dev})
edition=full
if [[ ${platforms[1]:-} == client ]]; then
  edition=client
  flags+=(--no-default-features)
  shift platforms
fi
store=$core/target/apple/$edition
if (( ! $#platforms )); then platforms=(universal ios sim); fi
generated=$(mktemp -d)
trap 'rm -rf $generated' EXIT
mkdir $generated/headers
cd $core

targets=()
for platform in $platforms; do
  case $platform in
    universal) targets+=(aarch64-apple-darwin x86_64-apple-darwin) ;;
    mac) targets+=(aarch64-apple-darwin) ;;
    ios) targets+=(aarch64-apple-ios) ;;
    sim) targets+=(aarch64-apple-ios-sim) ;;
    *) echo "Unknown platform $platform: use universal, mac, ios or sim." >&2; exit 2 ;;
  esac
done
targets=(${(u)targets})
touch $generated/started
# The static library alone: Cargo optimizes a crate together with what it uses only when nothing else is made of it.
for target in $targets; do cargo rustc -p pinnace-ffi --lib --crate-type staticlib $flags --target $target; done
# After a manifest changes, cargo writes Cargo.lock itself. That is part of this build, not a change made after it.
if [[ Cargo.lock -nt $generated/started ]]; then touch -r Cargo.lock $generated/started; fi

# Beside each library in target/apple, a .from file names the cargo libraries it was made from, with their times and
# sizes. That tells an unchanged library from another profile's, or from the other kind of Mac library, without reading
# hundreds of megabytes. It goes before its library is replaced and comes back once the xcframework is written, so a run
# that was cut short is done again.
mkdir -p $store
changed=
built=()
for platform in $platforms; do
  case $platform in
    universal) library=mac sources=(target/{aarch64,x86_64}-apple-darwin/$profile/libpinnace_ffi.a) ;;
    mac) library=mac sources=(target/aarch64-apple-darwin/$profile/libpinnace_ffi.a) ;;
    ios) library=ios sources=(target/aarch64-apple-ios/$profile/libpinnace_ffi.a) ;;
    sim) library=sim sources=(target/aarch64-apple-ios-sim/$profile/libpinnace_ffi.a) ;;
  esac
  /usr/bin/stat -f '%N %Fm %z' $sources > $generated/$library.from
  if [[ ! -f $store/$library.a ]] || ! cmp -s $generated/$library.from $store/$library.from; then
    if (( $#sources > 1 )); then
      lipo -create -output $generated/$library.a $sources
    else
      cp -c $sources $generated/$library.a
    fi
    rm -f $store/$library.from
    mv $generated/$library.a $store/$library.a
    changed=1
  fi
  # A copy keeps cargo's time, which can be older than a source cargo had no need to rebuild for. The library is as new
  # as the sources this build read, so it takes the time the build began.
  touch -r $generated/started $store/$library.a
  built+=($library)
done

# A library this run did not build, and older than Host/Core's sources, was built from an earlier Core, so it goes.
for library in $store/*.a(N); do
  if (( $built[(Ie)${library:t:r}] )); then continue; fi
  if [[ -n $(find src protocol/src host/src ffi/src vendor Cargo.toml protocol/Cargo.toml host/Cargo.toml ffi/Cargo.toml Cargo.lock -type f -newer $library) ]]; then
    rm $library
    changed=1
    echo "Dropped ${library:t:r}: Host/Core changed after it was built. Run this for that platform to rebuild it." >&2
  fi
done

# The interface is read from the library of the first platform built; it is the same for every target.
cargo run -q -p pinnace-bindgen -- generate --library target/$targets[1]/$profile/libpinnace_ffi.a \
  --language swift --out-dir $generated
mv $generated/pinnace_ffiFFI.h $generated/headers/
mv $generated/pinnace_protocolFFI.h $generated/headers/
{
  cat $generated/pinnace_protocolFFI.modulemap
  echo
  cat $generated/pinnace_ffiFFI.modulemap
} > $generated/headers/module.modulemap

# Beside the hand-written WireRect.swift (PinnaceProtocolFFI) and Exports.swift (PinnaceCore).
# pinnace_ffi.swift references types exported by pinnace_protocol.swift without emitting a Swift import for it.
mkdir -p $package/Sources/PinnaceProtocolFFI $package/Sources/PinnaceCore
{
  echo "import PinnaceProtocolFFI"
  cat $generated/pinnace_ffi.swift
} > $generated/PinnaceFFI.swift
if ! cmp -s $generated/pinnace_protocol.swift $package/Sources/PinnaceProtocolFFI/PinnaceProtocolFFI.swift; then
  mv $generated/pinnace_protocol.swift $package/Sources/PinnaceProtocolFFI/PinnaceProtocolFFI.swift
  changed=1
fi
if ! cmp -s $generated/PinnaceFFI.swift $package/Sources/PinnaceCore/PinnaceFFI.swift; then
  mv $generated/PinnaceFFI.swift $package/Sources/PinnaceCore/PinnaceFFI.swift
  changed=1
fi
if [[ -n $changed || ! -d $package/pinnace_ffiFFI.xcframework ]]; then
  libraries=()
  for platform in mac ios sim; do
    if [[ -f $store/$platform.a ]]; then libraries+=(-library $store/$platform.a -headers $generated/headers); fi
  done
  xcodebuild -create-xcframework -output $generated/pinnace_ffiFFI.xcframework $libraries >/dev/null
  rm -rf $package/pinnace_ffiFFI.xcframework
  mv $generated/pinnace_ffiFFI.xcframework $package/
fi
for library in ${(u)built}; do mv -f $generated/$library.from $store/; done
echo "Built $package ($profile: ${platforms[*]})."
