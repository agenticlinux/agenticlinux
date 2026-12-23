#!/bin/bash
# Checks provision.sh against a scratch directory standing in for the guest's root
# (AGD_ROOT): what it writes and prints, and that a second run changes nothing.
# No root needed; strace is optional.
set -euo pipefail

here=$(dirname "$(readlink -f "$0")")
prov=$here/provision.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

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
has() { grep -qxF -- "$2" <<< "$1"; }

uid=$(id -u)
gid=$(id -g)
user=tester
state=/var/lib/agenticdesktop/$uid
export AGD_ROOT=$tmp/root VMMBOX_USER=$user VMMBOX_UID=$uid VMMBOX_GID=$gid
mkdir -p "$AGD_ROOT"

run() { bash "$prov"; }

# first run, as at the first start of the VM
out=$(run)
check "first run: isolation=changed" has "$out" isolation=changed
check "first run: next_boot=same (the image holds what a boot applies)" has "$out" next_boot=same
check "state directory is printed" has "$out" "state=$state"

R=$AGD_ROOT
for f in \
  "etc/containers/storage.rootless.conf.d/$uid/50-agenticdesktop.conf" \
  "$state/podman.env" "$state/openshell.env" \
  etc/subuid etc/subgid "var/lib/systemd/linger/$user"; do
  check "$f exists" test -e "$R/$f"
done
for d in "$state" "$state/config" "$state/state" "$state/data"; do
  check "$d is private" test "$(stat -c %a "$R$d")" = 700
done
check "storage is in the state directory" \
  grep -qF "graphroot = \"$state/containers/storage\"" "$R/etc/containers/storage.rootless.conf.d/$uid/50-agenticdesktop.conf"
check "podman.env points at the state directory" grep -qx "XDG_DATA_HOME=$state/data" "$R$state/podman.env"
check "gateway keeps its TLS files in the state directory" \
  grep -qx "OPENSHELL_LOCAL_TLS_DIR=$state/state/openshell/tls" "$R$state/openshell.env"
check "subuid range is added" grep -qE "^$user:100000:65536\$" "$R/etc/subuid"

# a second run: nothing changes and starts nothing
snapshot() { (cd "$R" && find . -printf '%p %y %m %s %T@ %l\n' | sort | sha256sum); }
before=$(snapshot)
out=$(run)
check "second run: isolation=same" has "$out" isolation=same
check "second run: next_boot=same" has "$out" next_boot=same
check "second run writes nothing" test "$before" = "$(snapshot)"
if command -v strace > /dev/null; then
  n=$(strace -f -qq -e trace=execve -o "$tmp/strace" bash "$prov" > /dev/null 2>&1; grep -c 'execve(.*= 0$' "$tmp/strace" || true)
  check "second run starts no process but bash ($n exec)" test "$n" = 1
else
  echo "strace not installed: the no-process check is skipped" >&2
fi

# a file that was edited is repaired and reported
echo '# edited' >> "$R$state/podman.env"
out=$(run)
check "a changed file is isolation=changed" has "$out" isolation=changed
check "...and next_boot stays same" has "$out" next_boot=same
check "...and is repaired" test "$(grep -c edited "$R$state/podman.env")" = 0
out=$(run)
check "...and then nothing changes" has "$out" isolation=same

# without the variables the user that runs it is taken
out=$(env -u VMMBOX_USER -u VMMBOX_UID -u VMMBOX_GID bash "$prov")
check "default user is the caller" has "$out" "state=$state"

# an existing user in subuid is not given a second range
echo "$user:200000:65536" > "$R/etc/subuid"
run > /dev/null
check "an existing subuid is kept" test "$(grep -c "^$user:" "$R/etc/subuid")" = 1

# a last record without its newline is kept, and ours starts on a line of its own
printf 'other:300000:65536' > "$R/etc/subgid"
run > /dev/null
check "an unterminated subgid record is kept" grep -qx 'other:300000:65536' "$R/etc/subgid"
check "...and ours follows it above its range" grep -qx "$user:365536:65536" "$R/etc/subgid"

echo "test-provision: $pass passed, $fail failed"
[ "$fail" = 0 ]
