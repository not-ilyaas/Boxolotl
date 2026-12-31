#!/bin/bash
# Signs an assembled app, on a Mac. usage: sign.sh <app> <vm.entitlements>
# It uses the Developer ID in this Mac's keychain. Without one, the signature is
# only good for this Mac. SIGN_AS names another identity, and "-" stands for none.
# TIMESTAMP=1 adds the time from Apple's server, which Apple's check asks for.
set -euo pipefail
app="$1" entitlements="$2"
own=$(security find-identity -v -p codesigning | awk '/"Developer ID Application: / && !n++ { print $2 }')
sign="${SIGN_AS:-${own:--}}"
stamp=--timestamp=none
[ -z "${TIMESTAMP:-}" ] || stamp=--timestamp
seal() { codesign --force --options runtime "$stamp" --sign "$sign" "$@"; }

plutil -lint -s "$app/Contents/Info.plist" "$entitlements"
# Only the machine process may use virtualization. Sign from the inside out.
seal --entitlements "$entitlements" "$app/Contents/MacOS/boxolotl-vm"
seal "$app/Contents/MacOS/boxolotl"
# Boxolotl puts this one on the disc for virtual Macs.
seal "$app/Contents/MacOS/boxolotl-clipboard"
seal "$app"
codesign --verify --deep --strict "$app"
by=$(codesign --display --verbose=2 "$app" 2>&1 | sed -n 's/^Authority=\(Developer ID Application: .*\)/\1/p')
if [ -n "$by" ]; then echo "Signed by $by"; else echo "Signed for this Mac only"; fi
