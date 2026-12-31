#!/bin/bash
# Puts the finished programs from a folder into dist/Boxolotl.app.
# usage: assemble.sh <folder with boxolotl, boxolotl-vm, boxolotl-app and boxolotl-clipboard>
set -euo pipefail
from="$(cd "$1" && pwd)"
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

app=dist/Boxolotl.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
# macOS file names ignore case, so the window cannot be called "Boxolotl" here.
install -m 755 "$from/boxolotl" "$from/boxolotl-vm" "$from/boxolotl-app" "$from/boxolotl-clipboard" "$app/Contents/MacOS/"
install -m 644 assets/brand/Boxolotl.icns LICENSE THIRD-PARTY-LICENCES.txt "$app/Contents/Resources/"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key><string>Boxolotl</string>
	<key>CFBundleDisplayName</key><string>Boxolotl</string>
	<key>CFBundleIdentifier</key><string>app.boxolotl</string>
	<key>CFBundleExecutable</key><string>boxolotl-app</string>
	<key>CFBundleIconFile</key><string>Boxolotl</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>$version</string>
	<key>CFBundleVersion</key><string>${BOXOLOTL_TEST:-$version}</string>
	<key>NSHumanReadableCopyright</key><string>© 2026 not-ilyaas</string>
	<key>LSMinimumSystemVersion</key><string>14.0</string>
	<key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
	<key>NSHighResolutionCapable</key><true/>
	<!-- What macOS shows when it asks about the local network. The same as in dock.rs. -->
	<key>NSLocalNetworkUsageDescription</key><string>Machines are in a network of their own on this Mac. Boxolotl needs this so that forwarded ports can lead to them, and to reach other Macs.</string>
	<key>NSRemovableVolumesUsageDescription</key><string>You are connecting a USB drive to this machine, which then reads and writes it by itself.</string>
	<!-- The Finder shows a machine's folder as one file. -->
	<key>UTExportedTypeDeclarations</key>
	<array>
		<dict>
			<key>UTTypeIdentifier</key><string>app.boxolotl.machine</string>
			<key>UTTypeDescription</key><string>Boxolotl machine</string>
			<key>UTTypeConformsTo</key><array><string>com.apple.package</string></array>
			<key>UTTypeTagSpecification</key>
			<dict><key>public.filename-extension</key><array><string>boxvm</string></array></dict>
		</dict>
	</array>
	<key>CFBundleDocumentTypes</key>
	<array>
		<dict>
			<key>CFBundleTypeName</key><string>Boxolotl machine</string>
			<key>CFBundleTypeRole</key><string>Viewer</string>
			<key>LSHandlerRank</key><string>Owner</string>
			<key>LSTypeIsPackage</key><true/>
			<key>LSItemContentTypes</key><array><string>app.boxolotl.machine</string></array>
		</dict>
	</array>
</dict>
</plist>
PLIST
echo "$app"
