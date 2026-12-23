#!/bin/bash
# ci/adopt.sh BASE_IMAGE: build examples/Dockerfile on it (which runs `bootc container
# lint`) and check the binary and the enabled units.
set -euo pipefail

base=${1:?usage: ci/adopt.sh BASE_IMAGE}
cd "$(dirname "$0")/.."
tag=bootguard-adopt:$$
trap 'docker rmi -f "$tag" >/dev/null 2>&1 || true' EXIT

docker build -f examples/Dockerfile --build-arg "BASE=$base" -t "$tag" .

docker run --rm --entrypoint /bin/sh "$tag" -ec '
  test -x /usr/bin/bootguard
  /usr/bin/bootguard 2>&1 | grep -q "^usage: bootguard"
  test -f /usr/lib/bootguard/bootguard.conf
  test -f /usr/lib/bootc/kargs.d/30-bootguard.toml
  test "$(readlink /etc/systemd/system/systemd-bless-boot.service)" = /dev/null
  for u in boot check arm; do
    test -f /usr/lib/systemd/system/bootguard-$u.service
    state=$(systemctl is-enabled bootguard-$u.service)
    echo "bootguard-$u.service: $state"
    test "$state" = enabled
  done
  echo "adoption check passed"
'
