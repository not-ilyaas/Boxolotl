#!/bin/sh
# Stands in for macOS's diskutil in the tests. It knows the Mac's own disk and a
# stick, which the files "gone", "busy" and "mounted" next to it describe, and
# notes in "asked" what it was told to do.
cd "$(dirname "$0")" || exit 1
text() { echo "<key>$1</key><string>$2</string>"; }
plist() { echo '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>'; cat; echo '</dict></plist>'; }
stick() {
  [ -e gone ] && return
  echo "<dict>$(text DeviceIdentifier disk4)<key>Partitions</key><array><dict>$(text VolumeName PHOTOS)"
  [ -e mounted ] && text MountPoint /Volumes/PHOTOS
  echo '</dict></array></dict>'
}
case "$*" in
  'list -plist') { echo '<key>AllDisksAndPartitions</key><array>'
    echo "<dict>$(text DeviceIdentifier disk0)</dict><dict>$(text DeviceIdentifier disk3)<key>APFSPhysicalStores</key>"
    echo "<array><dict>$(text DeviceIdentifier disk0s2)</dict></array><key>APFSVolumes</key><array><dict>"
    echo "$(text VolumeName Data)$(text MountPoint /System/Volumes/Data)</dict></array></dict>$(stick)</array>"; } | plist ;;
  'list -plist external physical') { echo '<key>WholeDisks</key><array>'
    [ -e gone ] || echo '<string>disk4</string>'; echo '</array>'; } | plist ;;
  'info -plist disk4') { text DeviceIdentifier disk4; text MediaName 'Ultra Stick'; text VirtualOrPhysical Physical
    echo '<key>WholeDisk</key><true/><key>Internal</key><false/><key>WritableMedia</key><true/>'
    echo '<key>Size</key><integer>31000000000</integer><key>DeviceBlockSize</key><integer>512</integer>'; } | plist ;;
  'unmountDisk disk4') echo "$*" >> asked
    if [ -e busy ]; then echo 'Unmount was dissented by PID 77 (Preview)' >&2; exit 1; fi; rm -f mounted ;;
  'mountDisk disk4') echo "$*" >> asked; [ -e gone ] && exit 1; touch mounted ;;
  *) echo "Not expected: $*" >> asked; exit 1 ;;
esac
