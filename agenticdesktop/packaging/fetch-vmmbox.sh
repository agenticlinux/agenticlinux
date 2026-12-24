#!/usr/bin/env bash
# Downloads a vmmbox asset and checks it against the release's checksums.txt, which vmmbox.pin pins.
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

# Downloads $1 to $out and checks that its sha256 is $2.
fetch() {
	curl -fsSL --retry 5 -o "$out" "https://github.com/ericcurtin/vmmbox/releases/download/$version/$1" ||
		die "could not download $1 $version"
	if command -v sha256sum >/dev/null 2>&1; then
		got="$(sha256sum "$out" | awk '{print $1}')"
	else
		got="$(shasum -a 256 "$out" | awk '{print $1}')"
	fi
	[ "$got" = "$2" ] || die "$1 $version has sha256 $got, not '$2'"
}

fetch checksums.txt "$(pin VMMBOX_CHECKSUMS_SHA256)"
want="$(awk -v asset="$asset" '$2 == asset {print $1}' "$out")"
[ -n "$want" ] || die "no $asset in checksums.txt $version"
fetch "$asset" "$want"
chmod +x "$out"
printf '%s\n' "$out"
