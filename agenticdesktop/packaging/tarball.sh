#!/usr/bin/env bash
# Builds the Linux tarball (binary, .desktop entries, icons, install.sh; vmmbox is not bundled).
#   packaging/tarball.sh <agenticdesktop> <version> <arch> <out.tar.gz>

set -euo pipefail

die() {
	printf 'tarball.sh: %s\n' "$*" >&2
	exit 1
}

[ $# -eq 4 ] || die "usage: tarball.sh <agenticdesktop> <version> <arch> <out.tar.gz>"
bin=$1 version=$2 arch=$3 out=$4
[ -f "$bin" ] || die "no such file: $bin"
case "$version" in
*[!0-9.]* | '') die "version \"$version\" is not MAJOR.MINOR.PATCH" ;;
esac
here="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
root="$(dirname -- "$here")"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
name="agenticdesktop-$version-$arch"
dir="$work/$name"
mkdir -p "$dir/bin" "$dir/share/applications" "$dir/share/autostart" "$dir/share/icons"
install -m 755 "$bin" "$dir/bin/agenticdesktop"
install -m 644 "$here/linux/agenticdesktop.desktop" "$dir/share/applications/"
install -m 644 "$here/linux/agenticdesktop-autostart.desktop" "$dir/share/autostart/agenticdesktop.desktop"
install -m 755 "$here/linux/install.sh" "$dir/install.sh"
install -m 644 "$root/README.md" "$dir/README.md"
[ ! -f "$root/../LICENSE" ] || install -m 644 "$root/../LICENSE" "$dir/LICENSE"

"$bin" --write-icons "$work/icons" >/dev/null
for size in 16 22 24 32 48 64 128 256 512; do
	install -d "$dir/share/icons/hicolor/${size}x${size}/apps"
	install -m 644 "$work/icons/agenticdesktop-$size.png" "$dir/share/icons/hicolor/${size}x${size}/apps/agenticdesktop.png"
done

tar -C "$work" -czf "$out" "$name"
printf '%s\n' "$out"
