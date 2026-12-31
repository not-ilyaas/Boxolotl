#!/bin/bash
# Builds dist/Boxolotl.app on a Mac: the window, the command and the machine
# process. See scripts/cross for building it without a Mac.
set -euo pipefail
cd "$(dirname "$0")/.."
target=aarch64-apple-darwin
export MACOSX_DEPLOYMENT_TARGET=14.0
source scripts/stamp.sh

cargo build --release --locked --target "$target" -p boxolotl-vm -p boxolotl-cli -p boxolotl-clipboard
cargo build --release --locked --target "$target" -p boxolotl-app --features custom-protocol
bash scripts/assemble.sh "${CARGO_TARGET_DIR:-target}/$target/release"
bash scripts/sign.sh dist/Boxolotl.app app/src-tauri/vm.entitlements
