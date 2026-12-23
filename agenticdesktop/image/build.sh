#!/bin/bash
# Builds the AgenticDesktop guest image with Docker only (no sudo of its own; the
# install step needs `docker run --privileged` and loop devices):
#   build.sh <outdir>
# writes agenticlinux-desktop-<arch>.qcow2 and its .sha256 for the architecture of
# the Docker host (DOCKER_DEFAULT_PLATFORM=linux/arm64 builds the other one, emulated).
# BOOTC picks the base image (default: the Dockerfile's).
set -euo pipefail

here=$(dirname "$(readlink -f "$0")")
out=$(readlink -f "${1:?usage: build.sh <outdir>}")
bootc=${BOOTC:-$(sed -n 's/^ARG BOOTC=//p' "$here/Dockerfile")}
[ -n "$bootc" ] || { echo "no base image: set BOOTC" >&2; exit 1; }
# the Docker host's architecture, or the one DOCKER_DEFAULT_PLATFORM asks for (emulated)
case ${DOCKER_DEFAULT_PLATFORM:-$(uname -m)} in
  *arm64* | *aarch64*) arch=aarch64 ;;
  *amd64* | *x86_64*) arch=x86_64 ;;
  *) arch=$(uname -m) ;;
esac
name=agenticlinux-desktop-$arch
mkdir -p "$out"
work=$(mktemp -d "$out/.work.XXXXXX")
trap 'rm -rf "$work"' EXIT

# A build of this size meets network trouble now and then: the downloads retry on
# their own, and so does the whole build (its layers are cached).
for i in 1 2 3; do
  rm -rf "$work/oci"
  docker build --build-arg "BOOTC=$bootc" --build-context "guest=$here/../guest" \
    --build-context "repo=$here/../.." --target chunked --output "type=local,dest=$work/oci" "$here" && break
  [ "$i" -lt 3 ] || exit 1
  echo "build failed, trying again ($i/3)" >&2
  sleep 30
done
# The disk is sparse and vmmbox grows it; xfs adds allocation groups of the size it was made
# with, so 32 GiB (the cloud image's) keeps the first boot's grow short. sshd starts early.
(cd "$work" && OCI_DIR=oci "$here/../../install-disk.sh" localhost/agenticdesktop-guest:latest "$bootc" \
  localhost/agenticdesktop-guest:latest 32G disk.raw --karg systemd.wants=sshd.service)
qemu-img convert -c -O qcow2 "$work/disk.raw" "$work/$name.qcow2"
(cd "$work" && sha256sum "$name.qcow2" > "$name.qcow2.sha256")
mv "$work/$name.qcow2" "$work/$name.qcow2.sha256" "$out/"
ls -l "$out"
