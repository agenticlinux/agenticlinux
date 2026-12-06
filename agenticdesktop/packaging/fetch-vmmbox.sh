#!/usr/bin/env bash
# Downloads the vmmbox asset pinned in vmmbox.pin and checks its sha256.
#   packaging/fetch-vmmbox.sh <asset> <out>   (e.g. vmmbox-aarch64-apple-darwin)

set -euo pipefail

die() {
	printf 'fetch-vmmbox.sh: %s\n' "$*" >&2
	exit 1
}

[ $# -eq 2 ] || die "usage: fetch-vmmbox.sh <asset> <out>"
asset=$1 out=$2
here="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"

# Read the pin without sourcing it.
pin() { sed -n "s/^$1=//p" "$here/vmmbox.pin" | head -n 1; }
version="$(pin VMMBOX_VERSION)"
key="VMMBOX_SHA256_${asset#vmmbox-}"
key="${key//[-.]/_}"
want="$(pin "$key")"
[ -n "$version" ] || die "no VMMBOX_VERSION in vmmbox.pin"
[ -n "$want" ] || die "no $key in vmmbox.pin"

curl -fsSL --retry 5 -o "$out" "https://github.com/ericcurtin/vmmbox/releases/download/v$version/$asset" ||
	die "could not download $asset v$version"
if command -v sha256sum >/dev/null 2>&1; then
	got="$(sha256sum "$out" | awk '{print $1}')"
else
	got="$(shasum -a 256 "$out" | awk '{print $1}')"
fi
[ "$got" = "$want" ] || die "$asset has sha256 $got, not the $want pinned in vmmbox.pin"
chmod +x "$out"
printf '%s\n' "$out"
