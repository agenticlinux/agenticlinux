#!/bin/sh
# ci/distro-test.sh IMAGE: test and build with the distribution's own Rust, in docker.
# A Rust older than rust-version in Cargo.toml is reported as SKIPPED.
set -eu

if [ "${1:-}" = --inside ]; then
  # shellcheck source=/dev/null
  . /etc/os-release
  dnf -y install cargo gcc make acl attr
  msrv=$(sed -n 's/^rust-version *= *"\(.*\)"/\1/p' Cargo.toml)
  have=$(rustc --version | cut -d' ' -f2)
  echo "$PRETTY_NAME: rustc $have, cargo $(cargo --version | cut -d' ' -f2); rust-version $msrv"
  if [ "$(printf '%s\n%s\n' "$msrv" "$have" | sort -V | head -n1)" != "$msrv" ]; then
    echo "SKIPPED: $PRETTY_NAME ships rustc $have, older than the required $msrv"
    exit 0
  fi
  # the tests run as root here, which also runs the ones that need two other users
  STATEGUARD_REQUIRE_ROOT_TESTS=1 cargo test --locked
  make build
  echo "PASSED on $PRETTY_NAME with rustc $have"
  exit 0
fi

image=${1:?usage: ci/distro-test.sh IMAGE}
cd "$(dirname "$0")/.."
tag=stateguard-distro:$$
trap 'docker rmi -f "$tag" >/dev/null 2>&1 || true' EXIT

docker build --pull --progress=plain --build-arg "IMAGE=$image" -t "$tag" -f - . <<'DOCKERFILE'
ARG IMAGE=quay.io/fedora/fedora:45
FROM ${IMAGE}
COPY . /src
WORKDIR /src
RUN sh ci/distro-test.sh --inside
DOCKERFILE
