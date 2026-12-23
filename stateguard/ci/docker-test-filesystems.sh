#!/bin/bash
# Without root: CACHE=DIR ci/docker-test-filesystems.sh [FILESYSTEM...] runs
# ci/test-filesystems.sh in a privileged container, keeping build products in DIR.
set -euo pipefail

cd "$(dirname "$0")/.."
cache=${CACHE:?set CACHE to a directory for the build cache}
mkdir -p "$cache/target" "$cache/cargo"
tag=stateguard-fs-test:$$
trap 'docker rmi -f "$tag" >/dev/null 2>&1 || true' EXIT

docker build -t "$tag" -f - ci <<'DOCKERFILE'
FROM quay.io/fedora/fedora:44
RUN dnf -y install cargo rust gcc make util-linux xfsprogs btrfs-progs e2fsprogs acl attr kmod && dnf clean all
DOCKERFILE

docker run --rm --privileged -v /dev:/dev \
  -v "$PWD:/src:ro" -v "$cache/target:/target" -v "$cache/cargo:/cargo" \
  -e CARGO_TARGET_DIR=/target -e CARGO_HOME=/cargo -e STATEGUARD_CI_WORK=/scratch \
  --tmpfs /scratch:exec,size=16g "$tag" \
  bash -ec 'cp -a /src /work && cd /work && rm -rf target && ci/test-filesystems.sh "$@"' bash "$@"
