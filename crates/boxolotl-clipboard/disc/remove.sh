#!/bin/bash
# Removes the shared clipboard from this virtual Mac.
set -euo pipefail
id=app.boxolotl.clipboard
folder="$HOME/Library/Application Support/Boxolotl"
launchctl bootout "gui/$UID/$id" 2>/dev/null || true
rm -rf "$folder/Boxolotl Clipboard.app"
rm -f "$HOME/Library/LaunchAgents/$id.plist" "$HOME/Library/Logs/Boxolotl Clipboard.log"
rmdir "$folder" 2>/dev/null || true
echo "Removed. This virtual Mac has a clipboard of its own again."
