#!/bin/bash
# Makes a Boxolotl that opens on every Mac without a warning: signs the one next
# to this file with your Developer ID, has Apple check it, and packs the result.
# See docs/SIGNING.md for what it needs once. Passwords never pass through here:
# Apple's own tool keeps them in your keychain.
set -euo pipefail
cd "$(dirname "$0")"
stop() { echo "$1" >&2; exit 1; }
profile=boxolotl

case "$(security find-identity -v -p codesigning)" in
  *'"Developer ID Application: '*) ;;
  *) stop "This Mac has no valid \"Developer ID Application\" certificate yet. Make one in your Apple developer account first." ;;
esac
xcrun --find notarytool >/dev/null 2>&1 || stop "Apple's tools are missing. Run this first:  xcode-select --install"
xcrun notarytool history --keychain-profile "$profile" >/dev/null 2>&1 ||
  stop "Apple's tool cannot sign in. Run this once:  xcrun notarytool store-credentials $profile
If you did that already, check the internet connection."

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
app="$work/Boxolotl.app"
cp -R Boxolotl.app "$app"
xattr -cr "$app"
TIMESTAMP=1 bash sign.sh "$app" vm.entitlements

echo "Sending it to Apple. The answer usually takes a few minutes..."
ditto -c -k --sequesterRsrc --keepParent "$app" "$work/check.zip"
# The tool can end well although Apple said no, so the answer itself counts.
xcrun notarytool submit "$work/check.zip" --keychain-profile "$profile" --wait --output-format plist > "$work/answer.plist" ||
  stop "Apple did not take the app. The lines above say why."
answer() { plutil -extract "$1" raw -o - "$work/answer.plist" 2>/dev/null || true; }
if [ "$(answer status)" != Accepted ]; then
  xcrun notarytool log "$(answer id)" --keychain-profile "$profile" >&2 || true
  stop "Apple's answer: $(answer status). Please send the lines above."
fi

# With the ticket inside, a Mac does not have to ask Apple.
xcrun stapler staple "$app"
spctl --assess --type execute --verbose=2 "$app"
info() { plutil -extract "$1" raw -o - "$app/Contents/Info.plist"; }
to="$HOME/Downloads/Boxolotl-$(info CFBundleShortVersionString)-$(info CFBundleVersion).zip"
ditto -c -k --sequesterRsrc --keepParent "$app" "$to"
echo
echo "Done: $to"
echo "It opens on every Mac with Apple silicon and macOS 14 or newer."
