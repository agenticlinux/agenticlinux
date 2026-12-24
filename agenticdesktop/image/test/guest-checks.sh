#!/bin/bash
# Runs inside the guest as the host user, started by test.sh through vmmbox: prints
# "ok: ..." or "FAIL: ..." per check, then the boot timings.
set -u

pass=0
fail=0
check() {
  local what=$1
  shift
  if "$@"; then
    pass=$((pass + 1))
    echo "ok: $what"
  else
    fail=$((fail + 1))
    echo "FAIL: $what"
  fi
}
indent() { sed 's/^/    /'; }
has_line() { grep -qxF -- "$2" <<< "$1"; }
has_prefix() { grep -q -- "^$2" <<< "$1"; }
wait_for() { # SECONDS COMMAND...
  local n=$1
  shift
  while [ "$n" -gt 0 ]; do
    "$@" > /dev/null 2>&1 && return 0
    sleep 1
    n=$((n - 1))
  done
  return 1
}
# The guest home is the host's (shared) or an ordinary directory; when the shared home is
# mounted below it (a test home outside /home/<user>), the parent directories are root's.
[ "$(stat -c %u ~)" = "$(id -u)" ] || sudo chown "$(id -u):$(id -g)" ~

check "the root file system is xfs" test "$(findmnt -no FSTYPE /)" = xfs
check "SELinux is enforcing" test "$(getenforce)" = Enforcing
# After the final stage cloud-init is switched off by its marker file, which its status reports as "disabled"
check "cloud-init finished" wait_for 60 bash -c 'sudo -n cloud-init status 2>&1 | grep -qxE "status: (done|disabled)"'
extended=$(sudo -n cloud-init status --long 2>&1)
check "cloud-init finished with no warning" grep -qxE "extended_status: (done|disabled)" <<< "$extended"
check "cloud-init finished without errors" has_line "$extended" "errors: []"
indent <<< "$extended"
# once the final stage has run, later boots skip cloud-init (vmmbox seeds a VM once)
check "cloud-init is switched off for later boots" wait_for 30 test -e /etc/cloud/cloud-init.disabled
state=$(systemctl is-system-running --wait 2>&1)
check "the system is running ($state)" test "$state" = running
failed=$(systemctl --failed --no-legend --plain)
check "no failed unit" test -z "$failed"
[ -z "$failed" ] || indent <<< "$failed"

provision() {
  sudo -n env "VMMBOX_USER=$(id -un)" "VMMBOX_UID=$(id -u)" "VMMBOX_GID=$(id -g)" "VMMBOX_HOME=$HOME" \
    /usr/lib/agenticdesktop/provision.sh
}
t0=$EPOCHREALTIME
first=$(provision)
t1=$EPOCHREALTIME
second=$(provision)
t2=$EPOCHREALTIME
echo "    provision.sh: first $(((${t1/./} - ${t0/./}) / 1000)) ms, second $(((${t2/./} - ${t1/./}) / 1000)) ms (both through sudo)"
check "provision.sh prints isolation=" has_prefix "$first" isolation=
check "provision.sh prints next_boot=" has_prefix "$first" next_boot=
check "provision.sh prints state=" has_prefix "$first" state=
check "a second provision.sh run changes nothing" has_line "$second" isolation=same

XDG_RUNTIME_DIR=/run/user/$(id -u)
export XDG_RUNTIME_DIR
check "the user's podman.socket is active" wait_for 60 systemctl --user is-active podman.socket
check "the gateway user unit is active" wait_for 90 systemctl --user is-active openshell-gateway.service
check "the gateway listens" wait_for 30 bash -c 'exec 3<>/dev/tcp/127.0.0.1/17670'
override=/usr/lib/agenticdesktop/podman-service.conf
service_env=$(systemctl --user show -p Environment --value podman.service)
check "podman.service makes no image volumes" grep -qF "CONTAINERS_CONF_OVERRIDE=$override" <<< "$service_env"
check "the file it names is there" test -r "$override"
check "openshell --version" openshell --version

# Pull progress is output too; anything else is a warning.
progress='^(Trying to pull |Getting image source signatures|Copying (blob|config) |Writing manifest|Storing signatures|Resolving |Pulling |[0-9a-f]{64}$|hi$|$)'
for n in first second; do
  out=$(podman run --rm docker.io/library/alpine echo hi 2>&1)
  grep -qx hi <<< "$out" || out="$out"$'\n'"no output from the container"
  extra=$(grep -Ev "$progress" <<< "$out")
  check "$n podman run prints no warning" test -z "$extra"
  [ -z "$extra" ] || indent <<< "$extra"
done
check "no failed user unit" test -z "$(systemctl --user --failed --no-legend --plain)"

echo "--- boot timings"
systemd-analyze
systemd-analyze critical-chain | head -25
systemd-analyze blame --no-pager 2> /dev/null | grep -v '\.device$' | head -12
if [ -e /etc/cloud/cloud-init.disabled ]; then
  echo "(cloud-init is switched off)"
else
  cloud-init analyze show 2> /dev/null | grep -E "Finished stage|config-|Total Time" | tail -14
fi
echo "guest: $pass passed, $fail failed"
[ "$fail" = 0 ]
