#!/bin/bash
# Install QEMU on a macOS Intel runner from the Nix binary cache, a pinned
# build, and check that it runs.
#
# Homebrew builds no bottles for macOS on Intel any more ("Homebrew no longer
# builds bottles for this configuration"), so `brew install qemu` compiled 21
# formulae from source (cmake alone took 19 to 27 minutes) and took 52 to 58
# minutes to fail: first at python@3.15's `brew link`, which found the runner
# image's own Python links, and, with that out of the way, in qemu's own
# configure ("AttributeError: module 'pip._vendor.distlib' has no attribute
# 'scripts'" from mkvenv.py, under Homebrew's python@3.15). Every formula that
# changes loses its bottle for good, so that build only gets slower.
# MacPorts has no x86_64 archive for some of qemu's dependencies either (xz
# 5.8.5: HTTP 404), so `port install` would compile those.
#
# A Nix store path is a build that does not change, and cache.nixos.org still
# serves the x86_64-darwin build of this one, signed, with its dependencies.
# Only the Nix installer, pinned by the SHA-256 of its script (which holds the
# SHA-256 of the tarball it unpacks), is downloaded from elsewhere. Nothing is
# compiled.
#
# smoke.sh finds the firmware next to the binary (../share/qemu), so QEMU is
# used from its store path.
set -euo pipefail

nix_version=2.35.0
nix_installer_sha256=78142338c3a78fe1b58f56ebcadbe7bbd22f9a304b954daff53c5d14608771f0
# qemu 11.0.1, from the nixpkgs unstable jobset's last x86_64-darwin build
qemu_store_path=/nix/store/z1qvqwrdkx9mk2qxiiyzfg4hkk9y3qxc-qemu-11.0.1

if [ "$(uname -s)-$(uname -m)" != Darwin-x86_64 ]; then
  echo "this script installs the x86_64-darwin build of qemu" >&2
  exit 1
fi

retry() {
  local i
  for i in 1 2 3; do
    "$@" && return 0
    [ "$i" -lt 3 ] || break
    echo "attempt $i of '$*' failed" >&2
    sleep $((i * 30))
  done
  return 1
}

dir=$(mktemp -d)
retry curl -fsSL --retry 3 -o "$dir/install" "https://releases.nixos.org/nix/nix-$nix_version/install"
echo "$nix_installer_sha256  $dir/install" | shasum -a 256 -c -
sh "$dir/install" --daemon --yes --no-channel-add --no-modify-profile
rm -rf "$dir"

nix=/nix/var/nix/profiles/default/bin/nix
retry sudo env NIX_SSL_CERT_FILE=/etc/ssl/cert.pem "$nix" \
  --extra-experimental-features nix-command copy \
  --from https://cache.nixos.org "$qemu_store_path"

[ -z "${GITHUB_PATH:-}" ] || echo "$qemu_store_path/bin" >> "$GITHUB_PATH"
"$qemu_store_path/bin/qemu-system-x86_64" --version
