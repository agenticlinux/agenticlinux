#!/bin/bash
# Check the files `make install` puts in a DESTDIR, and that uninstall removes them.
# Arguments: [SCRATCH_PARENT], or --update to rewrite ci/installed-files.txt.
set -euo pipefail

cd "$(dirname "$0")/.."
expected=ci/installed-files.txt
update=false
if [ "${1:-}" = --update ]; then
  update=true
  shift
fi

scratch=$(mktemp -d "${1:-${TMPDIR:-/tmp}}/stateguard-install.XXXXXX")
trap 'rm -rf "$scratch"' EXIT

make build
make install DESTDIR="$scratch" >/dev/null

actual=$(cd "$scratch" && find . \( -type f -o -type l \) -printf '%y %m %P %l\n' | sed 's/ $//' | LC_ALL=C sort -k3)

if $update; then
  printf '%s\n' "$actual" > "$expected"
  echo "wrote $expected"
  exit 0
fi

if diff -u "$expected" <(printf '%s\n' "$actual"); then
  echo "installed file list matches $expected"
else
  echo "installed files differ from $expected" >&2
  exit 1
fi

# enabled units, so that uninstall has their links to remove too
if command -v systemctl >/dev/null; then
  (cd "$scratch/usr/lib/systemd/system" && grep -l '^\[Install\]' -- *) | xargs systemctl --root="$scratch" enable
fi
make uninstall DESTDIR="$scratch" >/dev/null
left=$(cd "$scratch" && find . -mindepth 1 \( -type f -o -type l \) | head -5)
if [ -n "$left" ]; then
  echo "make uninstall left files behind:" >&2
  echo "$left" >&2
  exit 1
fi
echo "make uninstall removed everything it installed"
