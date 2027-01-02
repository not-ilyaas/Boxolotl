#!/bin/bash
# Tries the disk tools with the real command: bash scripts/try-disks.sh [boxolotl] [folder]
# Everything happens in a new folder "Disk check" next to this script or in the
# given folder. Merged disks go to the Trash, as always. Needs about 3 GB for a
# moment. Disks from Hyper-V in the folder "from Hyper-V" are tried as well. Each
# needs a file with the SHA-256 of its content, such as start.vhdx.sha256.
set -u
export LC_ALL=C
here=$(cd "$(dirname "$0")" && pwd)
b=${1:-/Applications/Boxolotl.app/Contents/MacOS/boxolotl}
d=${2:-$here}/"Disk check"
log=$d/log.txt
good=0 bad=0
[ -x "$b" ] || { echo "There is no Boxolotl at $b."; exit 1; }
[ ! -e "$d" ] || { echo "Move the folder \"$d\" to the Trash first."; exit 1; }
mkdir -p "$d" || exit 1
free=$(df -Pk "$d" | awk 'NR == 2 { print int($4 / 1048576) }')
[ "$free" -ge 5 ] || { rmdir "$d"; echo "This needs 5 GB of free space, and there are only $free GB."; exit 1; }

works() { good=$((good + 1)); echo "  works   $1"; echo "WORKS $1" >> "$log"; }
fails() { bad=$((bad + 1)); echo "  FAILS   $1"; echo "FAILS $1" >> "$log"; }
check() { local what=$1; shift; if "$@" >> "$log" 2>&1; then works "$what"; else fails "$what"; fi; }
disk() { echo "\$ disk $*" >> "$log"; "$b" disk "$@" --yes < /dev/null >> "$log" 2>&1; }
refused() { ! disk "$@"; }
# A number or word from what Boxolotl says about a disk.
about() { "$b" disk info "$1" --json 2>> "$log" | tr -d ' \n' | grep -oE "\"$2\":\"?[^,\"}]*" | head -1 | sed 's/.*://; s/"//'; }
is() { local x; x=$(about "$1" "$2"); echo "$1: $2 is $x, wanted $3" >> "$log"; [ "$x" = "$3" ]; }
space() { du -k "$1" | awk '{ print int($1 / 1024) }'; }
# Random bytes at some megabyte of a raw disk.
put() { dd if=/dev/urandom of="$1" bs=1048576 seek="$2" count="$3" conv=notrunc 2>> "$log"; }
# A Mac's cp fills the gaps of a file, and -c shares them instead.
copy() { cp -c "$1" "$2" 2> /dev/null || cp "$1" "$2"; }
# The same content, whatever the two formats are.
holds() {
  rm -f "$d/back.img"
  disk convert "$1" "$d/back.img" && cmp "$d/back.img" "$2"
}
matches() {
  rm -f "$d/back.img"
  disk convert "$1" "$d/back.img" && [ "$(shasum -a 256 "$d/back.img" | cut -c1-64)" = "$(cut -c1-64 "$2")" ]
}
kind() { is "$1" format "$2" && is "$1" layout "$3" && is "$1" virtual_size $(($4 * 1073741824)); }

cd "$d" || exit 1
echo "1. New disks"
for x in "new.img raw dynamic" "new.vhdx vhdx dynamic" "new.vhd vhd dynamic" "full.vhdx vhdx fixed" "full.vhd vhd fixed"; do
  set -- $x
  one() {
    if [ "$3" = fixed ]; then disk create "$d/$1" --size 1 --fixed && [ "$(space "$1")" -ge 1000 ]
    else disk create "$d/$1" --size 1 && [ "$(space "$1")" -le 20 ]; fi && kind "$d/$1" "$2" "$3" 1
  }
  check "$2, $3" one "$@"
  rm -f full.*
done
check "an existing file is not overwritten" refused create "$d/new.vhdx" --size 1
rm -f new.*

echo "2. Convert, and back again"
disk create "$d/a.img" --size 2
put a.img 3 5; put a.img 1500 20
for to in vhdx vhd; do
  check "raw to $to" disk convert "$d/a.img" "$d/a.$to"
  check "$to has the same content" holds "$d/a.$to" a.img
  check "raw to $to with a fixed size" disk convert "$d/a.img" "$d/full.$to" --fixed
  check "it has the same content" holds "$d/full.$to" a.img
  rm -f "full.$to"
done
check "VHDX to VHD" disk convert "$d/a.vhdx" "$d/b.vhd"
check "it has the same content" holds "$d/b.vhd" a.img
rm -f b.vhd

echo "3. Change the size"
copy a.img larger.img; copy a.img r.img
dd if=/dev/zero of=larger.img bs=1048576 seek=3071 count=1 conv=notrunc 2>> "$log"
for f in r.img a.vhdx a.vhd; do
  check "${f##*.}: larger" disk resize "$d/$f" --size 3
  check "${f##*.}: the same content, and zeros behind it" holds "$d/$f" larger.img
  check "${f##*.}: smaller again" disk resize "$d/$f" --size 2
  check "${f##*.}: the same content" holds "$d/$f" a.img
  check "${f##*.}: it does not cut off data" refused resize "$d/$f" --size 1
  check "${f##*.}: nothing was lost" holds "$d/$f" a.img
done
rm -f larger.img r.img

echo "4. Compact"
copy a.img c.img
put c.img 600 300; dd if=/dev/zero of=c.img bs=1048576 seek=600 count=300 conv=notrunc 2>> "$log"; sync
before=$(space c.img)
check "raw" disk compact "$d/c.img"
echo "$before MB before, $(space c.img) MB after" >> "$log"
check "raw: about 300 MB came back" [ $((before - $(space c.img))) -ge 290 ]
check "raw: the same content" cmp c.img a.img
for f in a.vhdx a.vhd; do
  check "${f##*.}" disk compact "$d/$f"
  check "${f##*.}: the same content" holds "$d/$f" a.img
done
rm -f c.img

echo "5. Differences to another disk"
for x in vhdx vhd; do
  child="Boxolotl check.$x"
  check "$x: a new one" disk create "$d/$child" --parent "$d/a.$x"
  check "$x: it knows its parent" is "$d/$child" layout differencing
  check "$x: it shows the parent's content" holds "$d/$child" a.img
  mkdir -p moved; mv "a.$x" "moved/b.$x"
  check "$x: it says so when the parent is gone" refused convert "$d/$child" "$d/never.img"
  disk convert "$d/a.img" "$d/wrong.$x"
  check "$x: it refuses a wrong parent" refused reconnect "$d/$child" "$d/wrong.$x"
  check "$x: it finds the parent again" disk reconnect "$d/$child" "$d/moved/b.$x"
  check "$x: the same content" holds "$d/$child" a.img
  check "$x: merge" disk merge "$d/$child"
  check "$x: the merged disk has the same content" holds "$d/moved/b.$x" a.img
  check "$x: the child is no longer there" [ ! -e "$child" ]
  rm -rf moved "wrong.$x"
done

if [ -d "$here/from Hyper-V" ]; then
  echo "6. Disks from Hyper-V"
  cp "$here/from Hyper-V/"*.*hd* .
  for child in *.avhd*; do
    x=${child%_*}.${child##*.a}
    check "$x: the checkpoint has the right content" matches "$d/$child" "$x.sha256"
    check "$x: merge the checkpoint" disk merge "$d/$child"
    check "$x: the merged disk has the right content" matches "$d/$x" "$x.sha256"
    check "$x: compact" disk compact "$d/$x"
    check "$x: the right content" matches "$d/$x" "$x.sha256"
  done
fi

echo
if [ "$bad" = 0 ]; then
  cd "$here" && rm -rf "$d"
  echo "All $good checks work. The disks are deleted again."
else
  rm -f ./*.img
  echo "$bad of $((good + bad)) checks FAIL. What happened is in $log"
  exit 1
fi
