#!/bin/bash
# Checks the image build.sh made: the scripts with shellcheck, the files, and a boot
# through vmmbox (a private VMMBOX_HOME, XDG_RUNTIME_DIR and home, the image served from
# 127.0.0.1) that runs test/guest-checks.sh in the guest, then stops the VM and boots it
# again for the timings.
#   test.sh <outdir>      (the build's output directory)
# VMMBOX=<binary> picks vmmbox (default: vmmbox on PATH; without one the boot is skipped).
# VARIANT=<name> is the vmmbox variant to serve the image as (default desktop; a vmmbox
# that does not know it can be tried with base, which serves the same disk).
set -euo pipefail

here=$(dirname "$(readlink -f "$0")")
out=$(readlink -f "${1:?usage: test.sh <outdir>}")
variant=${VARIANT:-desktop}
vmmbox=${VMMBOX:-vmmbox}
case $(uname -m) in
  arm64) arch=aarch64 ;;
  *) arch=$(uname -m) ;;
esac
disk=agenticlinux-desktop-$arch.qcow2

pass=0
fail=0
check() {
  local what=$1
  shift
  if "$@"; then
    pass=$((pass + 1))
  else
    fail=$((fail + 1))
    echo "FAIL: $what" >&2
  fi
}

# --- the scripts ---------------------------------------------------------------
if command -v shellcheck > /dev/null; then
  mapfile -t scripts < <(cd "$here/../.." && find agenticdesktop/image agenticdesktop/guest -type f \
    \( -name '*.sh' -o -path '*/usr/libexec/*' \) | sort)
  check "shellcheck on ${#scripts[@]} scripts" shellcheck -x "${scripts[@]/#/$here/../../}"
else
  echo "shellcheck is not installed: the script checks are skipped" >&2
fi
check "provision.sh against a scratch root" "$here/../guest/test-provision.sh" > /dev/null

# --- the files -----------------------------------------------------------------
sha_ok() { (cd "$out" && sha256sum -c --quiet "$disk.sha256"); }
check "sha256 of the disk" sha_ok
if command -v qemu-img > /dev/null; then
  info=$(qemu-img info --output json "$out/$disk")
  check "the disk is a qcow2" grep -q '"format": "qcow2"' <<< "$info"
  check "the disk is zlib-compressed (the other cloud assets' format)" test -z "$(grep zstd <<< "$info")"
  echo "disk: $(du -h --apparent-size "$out/$disk" | cut -f1) file, $(grep -o '"virtual-size": [0-9]*' <<< "$info" | grep -o '[0-9]*$' | awk '{printf "%.0f GiB", $1 / 2^30}') virtual"
fi

# --- a boot through vmmbox -----------------------------------------------------
if ! command -v "$vmmbox" > /dev/null; then
  echo "no vmmbox (set VMMBOX=): the boot test is skipped" >&2
elif [ ! -w /dev/kvm ] && [ "$(uname -s)" = Linux ]; then
  echo "no access to /dev/kvm: the boot test is skipped" >&2
else
  vmmbox=$(command -v "$vmmbox")
  case $vmmbox in /*) ;; *) vmmbox=$PWD/$vmmbox ;; esac
  work=$(mktemp -d)
  export HOME=$work/home VMMBOX_HOME=$work/vmmbox XDG_RUNTIME_DIR=$work/run
  server=
  cleanup() {
    "$vmmbox" rm -f agenticlinux > /dev/null 2>&1 || true
    [ -z "$server" ] || kill "$server" 2> /dev/null || true
    rm -rf "$work"
  }
  trap cleanup EXIT
  mkdir -p "$work/serve" "$work/home" "$work/run"
  chmod 700 "$work/run"
  ln -s "$out/$disk" "$work/serve/agenticlinux-$variant-$arch.qcow2"
  sed "s/ $disk\$/ agenticlinux-$variant-$arch.qcow2/" "$out/$disk.sha256" > "$work/serve/agenticlinux-$variant-$arch.qcow2.sha256"
  port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
  (cd "$work/serve" && exec python3 -m http.server "$port" --bind 127.0.0.1 > /dev/null 2>&1) &
  server=$!
  export VMMBOX_AGENTICLINUX_URL=http://127.0.0.1:$port/ VMMBOX_TIMING=1
  cp "$here/test/guest-checks.sh" "$HOME/guest-checks.sh"
  cd "$HOME"
  sleep 1

  # ms of the "ssh command ok" line, counted from the VM's start (the create of a
  # VM from a large image is vmmbox's and is not part of a boot)
  ssh_ms() { awk '/spawn qemu/ {s = $3} /ssh command ok/ {o = $3} END {printf "%.0f", o - s}' "$1"; }
  timeout 900 "$vmmbox" run "agenticlinux:$variant" true > "$work/first.log" 2>&1 || true
  echo "first boot of a fresh VM: first ssh command after $(ssh_ms "$work/first.log") ms"
  check "the first ssh command worked" grep -q "ssh command ok" "$work/first.log"
  # the VM is up: the checks run in it
  if timeout 900 "$vmmbox" run "agenticlinux:$variant" bash guest-checks.sh > "$work/guest.log" 2>&1; then
    pass=$((pass + 1))
  else
    fail=$((fail + 1))
    echo "FAIL: guest checks" >&2
  fi
  grep -v '^vmmbox timing' "$work/guest.log" || true

  if "$vmmbox" stop agenticlinux > /dev/null 2>&1; then
    timeout 300 "$vmmbox" run "agenticlinux:$variant" true > "$work/second.log" 2>&1 || true
    echo "restart of the stopped VM: first ssh command after $(ssh_ms "$work/second.log") ms"
    check "the restart's ssh command worked" grep -q "ssh command ok" "$work/second.log"
    # shellcheck disable=SC2016
    check "after the restart no cloud-init unit ran and the key stayed" \
      timeout 120 "$vmmbox" run "agenticlinux:$variant" bash -c 'test "$(systemctl is-active cloud-init-main.service cloud-init-local.service cloud-final.service | sort -u)" = inactive && sudo -n cloud-init status | grep -q disabled'
    # after a restart everything is still in place (linger starts the user's units)
    # shellcheck disable=SC2016
    check "after the restart the gateway unit is active without provisioning" \
      timeout 120 "$vmmbox" run "agenticlinux:$variant" bash -c 'for _ in $(seq 60); do systemctl --user is-active openshell-gateway.service && exit 0; sleep 1; done; exit 1'
  else
    fail=$((fail + 1))
    echo "FAIL: vmmbox stop" >&2
  fi
fi

echo "test: $pass passed, $fail failed"
[ "$fail" = 0 ]
