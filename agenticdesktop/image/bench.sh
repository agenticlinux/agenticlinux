#!/bin/bash
# Times first boots (a fresh VM each) and later boots of the image through vmmbox:
#   bench.sh <outdir> [runs]
# Served from <outdir> to a vmmbox with a private home (lib.sh; PORT=<n>, VMMBOX=<binary>,
# VARIANT=<name> as for test.sh). Prints min/median/max (ms) of "ssh port open" and
# "ssh command ok" of `vmmbox run agenticlinux:<variant> true`, counted from vmmbox's start.
set -euo pipefail

out=$(readlink -f "${1:?usage: bench.sh <outdir> [runs]}")
runs=${2:-10}
vmmbox=${VMMBOX:-vmmbox}
variant=${VARIANT:-desktop}

# shellcheck source=lib.sh source-path=SCRIPTDIR
. "$(dirname "$(readlink -f "$0")")/lib.sh"
rig_start "$out" "$variant" "${PORT:-}"

run() {
  VMMBOX_TIMING=1 timeout 300 "$vmmbox" run "agenticlinux:$variant" true 2>&1 |
    sed -n 's/.*vmmbox timing: *\([0-9.]*\) ms  ssh \(port open\|command ok\)/\2 \1/p' | tr '\n' ' '
  echo
}
summary() { # LABEL FILE: min/median/max per column
  for col in "port open" "command ok"; do
    sed -n "s/.*$col \([0-9.]*\).*/\1/p" "$2" | sort -n | awk -v l="$1 $col" \
      '{ v[NR] = $1 } END { if (NR) printf "%-22s n=%d min %5.0f median %5.0f max %5.0f ms\n", l, NR, v[1], v[int((NR + 1) / 2)], v[NR] }'
  done
}

tmp=$(mktemp -d)
trap 'rig_cleanup; rm -rf "$tmp"' EXIT
run > /dev/null # pulls the image
"$vmmbox" stop agenticlinux > /dev/null 2>&1 || true
for _ in $(seq "$runs"); do
  "$vmmbox" rm -f agenticlinux > /dev/null 2>&1
  run >> "$tmp/cold"
  "$vmmbox" stop agenticlinux > /dev/null 2>&1
done
for _ in $(seq "$runs"); do
  run >> "$tmp/warm"
  "$vmmbox" stop agenticlinux > /dev/null 2>&1
done
summary "first boot, ssh" "$tmp/cold"
summary "later boot, ssh" "$tmp/warm"
