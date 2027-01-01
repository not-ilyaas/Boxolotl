#!/bin/bash
# Tries updates on a Mac with the app in dist: one that works, one whose window
# opens, and one that does not open. Nothing in Applications is touched, but two
# windows of Boxolotl open and close.
set -euo pipefail
cd "$(dirname "$0")/.."
[ ! -e /tmp/bu ] || { echo "Remove /tmp/bu first." >&2; exit 1; }
mkdir -p "/tmp/bu/My Apps" /tmp/bu/box/Boxolotl
trap 'pkill -f "/tmp/bu/My Apps/" || true; rm -rf /tmp/bu' EXIT
app="/tmp/bu/My Apps/Boxolotl.app" work="/tmp/bu/My Apps/.Boxolotl-update" box=/tmp/bu/box/Boxolotl
version() { plutil -extract CFBundleShortVersionString raw -o - "$1/Contents/Info.plist"; }
wanted() { [ "$2" = "$3" ] || { echo "$1: \"$2\" instead of \"$3\"" >&2; exit 1; }; }
old=$(version dist/Boxolotl.app)

cp -R dist/Boxolotl.app "$app"
cp -R dist/Boxolotl.app scripts/cross/install.sh scripts/sign.sh app/src-tauri/vm.entitlements "$box/"
for k in CFBundleShortVersionString CFBundleVersion; do plutil -replace "$k" -string 99.0.0 "$box/Boxolotl.app/Contents/Info.plist"; done
tar -czf /tmp/bu/Boxolotl-mac.tar.gz -C /tmp/bu/box Boxolotl
sum=$(shasum -a 256 /tmp/bu/Boxolotl-mac.tar.gz | cut -d' ' -f1)
echo "[{\"tag_name\": \"v99.0.0\", \"assets\": [{\"name\": \"Boxolotl-mac.tar.gz\", \"state\": \"uploaded\", \"digest\": \"sha256:$sum\"}]}]" > /tmp/bu/releases.json

echo "== the command"
BOXOLOTL_PREVIEW=1 BOXOLOTL_HOME=/tmp/bu/home BOXOLOTL_RELEASES=file:///tmp/bu/releases.json \
  "$app/Contents/MacOS/boxolotl" update --install
wanted "after the update" "$(version "$app")" 99.0.0
codesign --verify --deep --strict "$app"
[ ! -e "$work" ] || { echo "$work is still there" >&2; exit 1; }

# As it is when the window has put the new version in place and closed.
left_behind() {
  mkdir -p "$work/new/Boxolotl"
  cp -R dist/Boxolotl.app "$work/new/Boxolotl/"
  printf v99.0.0 > "$work/starting"
  "$work/new/Boxolotl/Boxolotl.app/Contents/MacOS/boxolotl" after-update "$(sh -c 'echo $$')" "$app"
  sleep 3
  pgrep -f "/tmp/bu/My Apps/Boxolotl.app/Contents/MacOS/boxolotl-app" >/dev/null || { echo "no window is open" >&2; exit 1; }
  [ ! -e "$work" ] || { echo "$work is still there" >&2; exit 1; }
}
echo "== a window that opens"
left_behind
wanted "with a new window" "$(version "$app")" 99.0.0
pkill -f "/tmp/bu/My Apps/Boxolotl.app/"
sleep 2

echo "== a window that does not open"
printf '#!/bin/sh\nexit 1\n' > "$app/Contents/MacOS/boxolotl-app"
codesign --force --sign - "$app"
left_behind
wanted "after going back" "$(version "$app")" "$old"
echo "All three went well."
