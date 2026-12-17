#!/bin/bash
# Installs an OCI layout into a sparse raw disk with bootc, through a loop device: the
# repository's install-disk.sh without its `docker save` and `docker system prune -af`
# (this one leaves other images on the Docker host alone). Run with Docker and a host that
# allows `docker run --privileged`.
#
# Usage: install.sh <oci-dir> <bootc-image> <size> <disk.raw> [bootc install options...]
set -euxo pipefail

oci=$(readlink -f "$1")
bootc=$2
size=$3
disk=$4
shift 4

here=$(dirname "$(readlink -f "$0")")
for _ in $(seq 12); do
  docker pull "$bootc" && break
  sleep 20
done

install_disk() {
  rm -f "$disk"
  truncate -s "$size" "$disk"
  local status=0
  timeout -k 2m 30m docker run --rm --name "bootc-install-$$" --privileged --pid=host \
    -v /dev:/dev -v "$oci:/oci:ro" -v "$PWD/$disk:/disk.raw" \
    -v "$here/../../usr/lib/bootc/install:/usr/lib/bootc/install:ro" \
    "$bootc" \
    bootc install to-disk --via-loopback --source-imgref oci:/oci \
    --target-imgref localhost/agenticdesktop-guest:latest --generic-image --skip-fetch-check \
    --karg console=ttyS0 --karg console=ttyAMA0 --karg no_timer_check --karg nousershstk "$@" /disk.raw || status=$?
  [ "$status" = 0 ] || docker rm -f "bootc-install-$$" > /dev/null 2>&1 || true
  return "$status"
}
# one retry on a fresh disk: the repository's install has failed once in a while
# for reasons that did not come back
install_disk "$@" || install_disk "$@"
