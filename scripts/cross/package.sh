#!/bin/bash
# Builds everything on Linux and packs it for a Mac: dist/Boxolotl-mac.tar.gz
# usage: package.sh [number of the test version]
export BOXOLOTL_TEST="${1:-}"
set -euo pipefail
cd "$(dirname "$0")/../.."
bash scripts/cross/build.sh
bash scripts/assemble.sh "${CARGO_TARGET_DIR:-target}/aarch64-apple-darwin/release"
box=$(mktemp -d)
trap 'rm -rf "$box"' EXIT
mkdir "$box/Boxolotl"
cp -R dist/Boxolotl.app "$box/Boxolotl/"
install -m 755 scripts/cross/install.sh scripts/cross/notarize.sh scripts/sign.sh "$box/Boxolotl/"
install -m 644 app/src-tauri/vm.entitlements LICENSE "$box/Boxolotl/"
# On a Windows drive every file looks executable.
chmod 644 "$box/Boxolotl/Boxolotl.app/Contents/Info.plist" "$box/Boxolotl/Boxolotl.app/Contents/Resources/"*
tar --owner=0 --group=0 --numeric-owner --format=ustar -czf dist/Boxolotl-mac.tar.gz -C "$box" Boxolotl
echo dist/Boxolotl-mac.tar.gz
