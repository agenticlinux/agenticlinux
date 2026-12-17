#!/bin/bash
# Times first boots (a fresh VM each) and later boots of the image through vmmbox:
#   bench.sh <outdir> [runs]
# The image is served from <outdir> on 127.0.0.1 (VMMBOX_AGENTICLINUX_URL); run it
# with a private VMMBOX_HOME and XDG_RUNTIME_DIR, and HOME pointing at a scratch
# directory (the VM shares it). VMMBOX picks the binary (default: vmmbox).
# VARIANT=<name> serves the disk as another variant (default desktop; a vmmbox that does not
# know desktop can be given base). Prints min/median/max of "ssh port open" and
# "ssh command ok" (ms) of `vmmbox run agenticlinux:<variant> true`, which is what a client
# waits for (counted from the start of vmmbox, a fresh VM's creation included).
set -euo pipefail

out=$(readlink -f "${1:?usage: bench.sh <outdir> [runs]}")
runs=${2:-10}
vmmbox=${VMMBOX:-vmmbox}
port=${PORT:-8791}
variant=${VARIANT:-desktop}
arch=$(uname -m)

serve=$(mktemp -d)
ln -s "$out/agenticlinux-desktop-$arch.qcow2" "$serve/agenticlinux-$variant-$arch.qcow2"
sed "s/ agenticlinux-desktop-/ agenticlinux-$variant-/" "$out/agenticlinux-desktop-$arch.qcow2.sha256" > "$serve/agenticlinux-$variant-$arch.qcow2.sha256"
(cd "$serve" && exec python3 -m http.server "$port" --bind 127.0.0.1 > /dev/null 2>&1) &
server=$!
cleanup() {
  "$vmmbox" rm -f agenticlinux > /dev/null 2>&1 || true
  kill "$server" 2> /dev/null || true
  rm -rf "$serve"
}
trap cleanup EXIT
sleep 1
export VMMBOX_AGENTICLINUX_URL=http://127.0.0.1:$port/ VMMBOX_TIMING=1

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
trap 'cleanup; rm -rf "$tmp"' EXIT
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
