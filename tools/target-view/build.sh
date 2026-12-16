#!/bin/sh
set -eu
[ "$(uname -s)" = Linux ] || { printf '%s\n' 'target-view requires Linux FUSE3 and Linux UAPI headers' >&2; exit 2; }
[ "$#" = 1 ] || { printf '%s\n' 'usage: build.sh ABSOLUTE-OUTPUT' >&2; exit 2; }
case "$1" in /*) ;; *) exit 2;; esac
src=$(dirname "$0")/main.c
if [ -n "${FUSE3_INCLUDEDIR:-}" ]; then
  # For qualification with a lock-verified extracted libfuse3-dev matching the system runtime.
  [ -f "$FUSE3_INCLUDEDIR/fuse.h" ] || exit 2
  "${CC:-cc}" -std=gnu11 -D_FILE_OFFSET_BITS=64 -O2 -Wall -Wextra -Werror -I"$FUSE3_INCLUDEDIR" "$src" -l:libfuse3.so.3 -pthread -o "$1"
else
  pkg-config --atleast-version=3.10 fuse3
  # Flags from the native host's trusted toolchain, not from an action or manifest.
  "${CC:-cc}" -std=gnu11 -D_FILE_OFFSET_BITS=64 -O2 -Wall -Wextra -Werror $(pkg-config --cflags fuse3) "$src" $(pkg-config --libs fuse3) -pthread -o "$1"
fi
