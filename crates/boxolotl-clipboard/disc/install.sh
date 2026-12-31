#!/bin/bash
# Shares the clipboard of this virtual Mac with the real one. It installs a small
# program for your user only, and needs no password.
set -euo pipefail
stop() { printf '\n%s\n' "$1" >&2; exit 1; }

# The disc has to be free at the end, so continue with a copy.
if [ -z "${BOXOLOTL_FROM:-}" ]; then
  from="$(cd "$(dirname "$0")" && pwd)"
  copy=$(mktemp -d)
  cp "$from/boxolotl-clipboard" "$copy/boxolotl-clipboard" || stop "Terminal may not read the disc. Run this again and choose Allow."
  cp "$0" "$copy/install.sh"
  cd /
  export BOXOLOTL_FROM="$from"
  exec /bin/bash "$copy/install.sh"
fi
new="$(cd "$(dirname "$0")" && pwd)"
trap 'rm -f "$new/boxolotl-clipboard" "$new/install.sh"; rmdir "$new"' EXIT

[ "$(uname -s)" = Darwin ] && [ "$(uname -m)" = arm64 ] || stop "This is for a virtual Mac."
[ "$(sysctl -n kern.hv_vmm_present 2>/dev/null || true)" != 0 ] ||
  stop "This is a real Mac. Open the disc inside the virtual Mac, in the machine's window."

id=app.boxolotl.clipboard
app="$HOME/Library/Application Support/Boxolotl/Boxolotl Clipboard.app"
agent="$HOME/Library/LaunchAgents/$id.plist"
log="$HOME/Library/Logs/Boxolotl Clipboard.log"

echo "Installing the shared clipboard..."
launchctl bootout "gui/$UID/$id" 2>/dev/null || true
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$HOME/Library/LaunchAgents" "$HOME/Library/Logs"
cp "$new/boxolotl-clipboard" "$app/Contents/MacOS/"
chmod 755 "$app/Contents/MacOS/boxolotl-clipboard"
xattr -cr "$app"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key><string>Boxolotl Clipboard</string>
	<key>CFBundleDisplayName</key><string>Boxolotl Clipboard</string>
	<key>CFBundleIdentifier</key><string>$id</string>
	<key>CFBundleExecutable</key><string>boxolotl-clipboard</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>1</string>
	<key>CFBundleVersion</key><string>1</string>
	<key>LSUIElement</key><true/>
</dict>
</plist>
PLIST
codesign --force --sign - "$app" 2>/dev/null || stop "macOS could not sign the program."
"$app/Contents/MacOS/boxolotl-clipboard" --version > /dev/null || stop "The program does not run on this version of macOS."

cat > "$agent" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key><string>$id</string>
	<key>AssociatedBundleIdentifiers</key><string>$id</string>
	<key>ProgramArguments</key>
	<array><string>$app/Contents/MacOS/boxolotl-clipboard</string></array>
	<key>RunAtLoad</key><true/>
	<key>KeepAlive</key><true/>
	<key>LimitLoadToSessionType</key><string>Aqua</string>
	<key>ProcessType</key><string>Interactive</string>
	<key>StandardErrorPath</key><string>$log</string>
</dict>
</plist>
PLIST
plutil -lint -s "$app/Contents/Info.plist" "$agent"
: > "$log"
# The old one may need a moment to end.
for i in 1 2 3 4 5 6 7 8 9 10; do
  if launchctl bootstrap "gui/$UID" "$agent" 2>/dev/null; then break; fi
  [ "$i" -lt 10 ] || stop "macOS did not start the program. Restart the virtual Mac: it starts when you log in."
  sleep 1
done

for i in 1 2 3 4 5 6 7 8 9 10; do
  if grep -q "Connected to Boxolotl" "$log"; then
    diskutil quiet eject "$BOXOLOTL_FROM" 2>/dev/null || true
    printf '\nDone. What you copy here can be pasted on your Mac, and the other way round.\n'
    printf 'If macOS asks whether Boxolotl Clipboard may paste, allow it.\n'
    exit 0
  fi
  sleep 1
done
printf '\nInstalled, but it does not reach Boxolotl yet:\n'
cat "$log"
stop "Shut the virtual Mac down, start it again in Boxolotl, and try to copy something."
