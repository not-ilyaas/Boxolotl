#!/bin/bash
# Stands in for Apple's C compiler. The only C-like file in the build is
# try_catch.m, see try_catch.rs. Anything else is an error, not a guess.
out=; source=
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift ;;
    *try_catch.m) source=1 ;;
    *.c | *.m | *.mm | *.cpp | *.S) echo "cc.sh cannot compile $1" >&2; exit 1 ;;
  esac
  shift
done
[ -n "$source" ] || exit 0
exec rustc --edition 2024 --target aarch64-apple-darwin -O -C panic=abort --emit "obj=$out" "$(dirname "$0")/try_catch.rs"
