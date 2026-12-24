#!/bin/bash
# The Apple Silicon installer's release files. Run from the repository root on
# aarch64, with Docker.
#
# Usage: asahi/build.sh <image-repository> <output-dir>
# <image-repository> holds the 16k-<desktop> variants. REPO_URL (optional): the
# project whose releases serve the files.
set -euxo pipefail

repo=$1
mkdir -p "$2"
out=$(readlink -f "$2")
repo_url=${REPO_URL:-https://github.com/agenticlinux/agenticlinux}
fedora=${FEDORA:-45}
root=$PWD
bootc=quay.io/fedora/fedora-bootc:$fedora

.github/retry.sh docker build -f asahi/Dockerfile --build-arg FEDORA="$fedora" -t agenticlinux:asahi .

work=$(mktemp -d "$root/asahi-work.XXXXXX")
trap 'rm -rf "$work"' EXIT
cd "$work"
# m1n1, the device trees and U-Boot in one file
docker run --rm --security-opt label=disable -v "$work:/w" agenticlinux:asahi \
  sh -c 'KVER=$(ls /usr/lib/modules) update-m1n1 /w/boot.bin'
# OCI_DIR, or install-disk.sh prunes Docker's store. 7G: all of it is packed.
mkdir oci
docker save agenticlinux:asahi | tar x -C oci
OCI_DIR=oci NO_VM_KARGS=1 MKFS_XFS="$root/asahi/mkfs.xfs" \
  "$root/install-disk.sh" agenticlinux:asahi "$bootc" "$bootc" 7G disk.raw
rm -rf oci

# retried: it downloads packages, icons and Fedora's installer_data.json
# shellcheck disable=SC2016 # $0 is the inner shell's
"$root/.github/retry.sh" docker run --rm --security-opt label=disable \
  -v "$work:/w" -v "$root/asahi:/asahi:ro" -v "$out:/out" \
  -e REPO_URL="$repo_url" -e OWNER="$(id -u):$(id -g)" "fedora:$fedora" \
  sh -c 'dnf -y install mtools python3 util-linux >/dev/null && /asahi/pack.py /w/disk.raw /w/boot.bin "$0" /out' "$repo"

cd "$out"
sha256sum agenticlinux-asahi.zip > agenticlinux-asahi.zip.sha256
ver=$(sed -n 's/^PKG_VER=//p' "$root/asahi/install.sh")
sum=$(sed -n 's/^PKG_SHA256=//p' "$root/asahi/install.sh")
curl -fsSL --retry 5 --retry-all-errors -o "installer-$ver.tar.gz" \
  "https://fedora-asahi-remix.org/installer/installer-$ver.tar.gz"
echo "$sum  installer-$ver.tar.gz" | sha256sum -c -
sed "s|https://github.com/agenticlinux/agenticlinux|$repo_url|g" "$root/asahi/install.sh" > install.sh
