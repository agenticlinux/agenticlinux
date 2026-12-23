#!/bin/bash
# Checks the image build.sh made: shellcheck, the files, and a boot through vmmbox (lib.sh)
# that runs test/guest-checks.sh in the guest, then stops the VM and boots it again.
#   test.sh <outdir>      (the build's output directory)
# VMMBOX=<binary> picks vmmbox (default: on PATH; without one the boot is skipped).
# VARIANT=<name> serves the image as that variant (default desktop; base for an older vmmbox).
set -euo pipefail

here=$(dirname "$(readlink -f "$0")")
out=$(readlink -f "${1:?usage: test.sh <outdir>}")
variant=${VARIANT:-desktop}
vmmbox=${VMMBOX:-vmmbox}
# shellcheck source=lib.sh source-path=SCRIPTDIR
. "$here/lib.sh"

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
  # plus the repository's scripts the image build shares
  mapfile -t scripts < <(cd "$here/../.." && {
    find agenticdesktop/image agenticdesktop/guest -type f \( -name '*.sh' -o -path '*/usr/libexec/*' \)
    printf '%s\n' install-disk.sh rechunk.sh setcap-from-rpmdb.sh cloud/prepare.sh
  } | sort)
  check "shellcheck on ${#scripts[@]} scripts" shellcheck -S warning -x "${scripts[@]/#/$here/../../}"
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
  echo "disk: $(du -h --apparent-size "$out/$disk" | cut -f1) file, $(grep -o '"virtual-size": [0-9]*' <<< "$info" | head -1 | grep -o '[0-9]*$' | awk '{printf "%.0f GiB", $1 / 2^30}') virtual"
fi

# --- a boot through vmmbox -----------------------------------------------------
if ! command -v "$vmmbox" > /dev/null; then
  echo "no vmmbox (set VMMBOX=): the boot test is skipped" >&2
elif [ ! -w /dev/kvm ] && [ "$(uname -s)" = Linux ]; then
  echo "no access to /dev/kvm: the boot test is skipped" >&2
else
  rig_start "$out" "$variant"
  cp "$here/test/guest-checks.sh" "$HOME/guest-checks.sh"
  cd "$HOME"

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
