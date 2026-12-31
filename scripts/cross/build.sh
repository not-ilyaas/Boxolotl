#!/bin/bash
# Builds the Mac programs on Linux, for people without a Mac at hand.
# It needs Rust with the aarch64-apple-darwin target, and nothing from Apple.
set -euo pipefail
cd "$(dirname "$0")/../.."
here="$PWD/scripts/cross"
target="${CARGO_TARGET_DIR:-$PWD/target}"
sdk="$target/mac-stubs"

# Files that only say where macOS keeps its libraries. The programs look the
# functions up when they start, so no list of functions is needed.
stub() {
  mkdir -p "$(dirname "$sdk$1")"
  printf -- '--- !tapi-tbd\ntbd-version: 4\ntargets: [ arm64-macos ]\ninstall-name: %s\n...\n' "'$2'" > "$sdk$1"
}
rm -rf "$sdk"
for l in System.B:System objc.A:objc iconv.2:iconv c++.1:c++; do
  stub "/usr/lib/lib${l#*:}.tbd" "/usr/lib/lib${l%:*}.dylib"
done
for l in c m; do cp "$sdk/usr/lib/libSystem.tbd" "$sdk/usr/lib/lib$l.tbd"; done
# The letter is the framework's version, a part of its path that rarely changes.
while read -r f v; do
  stub "/System/Library/Frameworks/$f.framework/$f.tbd" "/System/Library/Frameworks/$f.framework/Versions/$v/$f"
done < "$here/frameworks.txt"

export MACOSX_DEPLOYMENT_TARGET=14.0 SDKROOT="$sdk"
export CC_aarch64_apple_darwin="$here/cc.sh" AR_aarch64_apple_darwin=ar
export CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER=rust-lld
export CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS="-C link-arg=-undefined -C link-arg=dynamic_lookup"
source scripts/stamp.sh
cargo build --release --locked --target aarch64-apple-darwin -p boxolotl-vm -p boxolotl-cli -p boxolotl-clipboard
cargo build --release --locked --target aarch64-apple-darwin -p boxolotl-app --features custom-protocol
