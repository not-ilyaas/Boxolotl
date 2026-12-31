#!/bin/bash
# Installs the Boxolotl next to this file on this Mac, and opens it.
set -euo pipefail
cd "$(dirname "$0")"
stop() { echo "$1" >&2; exit 1; }

[ "$(uname -s)" = Darwin ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ] || stop "Boxolotl needs a Mac with Apple silicon."
[ "$(sw_vers -productVersion | cut -d. -f1)" -ge 14 ] || stop "Boxolotl needs macOS 14 or newer."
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
  rm -rf "$app"
fi
cp -R Boxolotl.app "$app"
# It was built on another computer. macOS blocks such programs until they are
# allowed here, and machines need a signature with the right to virtualize.
xattr -cr "$app"
if ! bash sign.sh "$app" vm.entitlements; then
  echo "That did not work, so this Mac signs it for itself."
  SIGN_AS=- bash sign.sh "$app" vm.entitlements
fi
# Starts the command and the machine process once, to see that they run here.
"$app/Contents/MacOS/boxolotl" host || stop "Boxolotl does not run on this Mac. Please send the lines above."
echo
echo "Installed in $app"
open "$app"
