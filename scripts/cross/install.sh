#!/bin/bash
# Installs the Boxolotl next to this file on this Mac, and opens it.
# With --prepare it is only made ready where it is, and nothing else changes. An
# installed Boxolotl updates itself that way, so every version has to keep that
# option, and boxolotl-app its --check.
set -euo pipefail
cd "$(dirname "$0")"
stop() { echo "$1" >&2; exit 1; }

[ "$(uname -s)" = Darwin ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ] || stop "Boxolotl needs a Mac with Apple silicon."
[ "$(sw_vers -productVersion | cut -d. -f1)" -ge 14 ] || stop "Boxolotl needs macOS 14 or newer."

prepare() {
  # It was built on another computer. macOS blocks such programs until they are
  # allowed here, and machines need a signature with the right to virtualize.
  xattr -cr Boxolotl.app
  if ! bash sign.sh Boxolotl.app vm.entitlements; then
    echo "That did not work, so this Mac signs it for itself."
    SIGN_AS=- bash sign.sh Boxolotl.app vm.entitlements
  fi
  # Starts all three programs once, to see that they run here.
  Boxolotl.app/Contents/MacOS/boxolotl host && Boxolotl.app/Contents/MacOS/boxolotl-app --check ||
    stop "Boxolotl does not run on this Mac. Please send the lines above."
}
if [ "${1:-}" = --prepare ]; then
  prepare
  exit
fi

pgrep -qf "boxolotl-vm run " && stop "Shut down your virtual machines first, then run this again."
pgrep -xq boxolotl-app && stop "Quit Boxolotl first, then run this again."
# A private switch ends by itself, half a minute after its last machine.
for i in $(seq 40); do
  pgrep -xq boxolotl-vm || break
  [ "$i" -gt 1 ] || echo "Waiting up to 40 seconds for a virtual switch to end..."
  sleep 1
done
pgrep -xq boxolotl-vm && stop "Boxolotl still works in the background. Run this again in a minute."

to=/Applications
[ -w "$to" ] || { to="$HOME/Applications"; mkdir -p "$to"; }
app="$to/Boxolotl.app"
if [ -e "$app" ]; then
  id=$(defaults read "$app/Contents/Info" CFBundleIdentifier 2>/dev/null || true)
  [ "$id" = app.boxolotl ] || stop "$app is another program. Move it away first."
fi
# First of all, so that the old version stays if this one does not run here.
prepare
rm -rf "$app"
cp -R Boxolotl.app "$app"
codesign --verify --deep --strict "$app"
echo
echo "Installed in $app"
open "$app"
