#!/usr/bin/env bash
# Renders the Homebrew formula/cask and Scoop manifest for one build; publishes nothing.
#   packaging/render.sh --version V --checksums checksums.txt --out-dir DIR --base-url URL [--repo owner/repo]
# checksums.txt (sha256sum format) must cover every asset the templates name.

set -euo pipefail

die() {
	printf 'render.sh: %s\n' "$*" >&2
	exit 1
}

VERSION="" CHECKSUMS="" OUT_DIR="" REPO="ericcurtin/agenticlinux" BASE_URL=""
while [ $# -gt 0 ]; do
	case "$1" in
	--version) VERSION="${2:-}"; shift 2 ;;
	--checksums) CHECKSUMS="${2:-}"; shift 2 ;;
	--out-dir) OUT_DIR="${2:-}"; shift 2 ;;
	--repo) REPO="${2:-}"; shift 2 ;;
	--base-url) BASE_URL="${2:-}"; shift 2 ;;
	*) die "unknown argument: $1" ;;
	esac
done
if ! { [ -n "$VERSION" ] && [ -n "$CHECKSUMS" ] && [ -n "$OUT_DIR" ] && [ -n "$BASE_URL" ]; }; then
	die "usage: render.sh --version V --checksums FILE --out-dir DIR --base-url URL"
fi
[ -f "$CHECKSUMS" ] || die "no such checksums file: $CHECKSUMS"
case "$VERSION" in
*[!0-9.]* | . | *..* | .* | *.) die "version \"$VERSION\" is not MAJOR.MINOR.PATCH" ;;
esac
dots="${VERSION//[!.]/}"
[ "${#dots}" -eq 2 ] || die "version \"$VERSION\" is not MAJOR.MINOR.PATCH"

HERE="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
DESCRIPTION="$(awk '/^description[[:space:]]*=/ { gsub(/^[^"]*"|".*$/, ""); print; exit }' "$HERE/../Cargo.toml")"
[ -n "$DESCRIPTION" ] || die "no description in Cargo.toml"
case "$DESCRIPTION" in
*[\"\\\|@]*) die "the description has a character render.sh cannot interpolate" ;;
esac

sha_for() {
	local hash
	hash="$(awk -v want="$1" '{ n = $NF; sub(/^\*/, "", n); sub(/.*\//, "", n); if (n == want) { print $1; exit } }' "$CHECKSUMS")"
	[ -n "$hash" ] || die "no sha256 for \"$1\" in $CHECKSUMS"
	[ "${#hash}" -eq 64 ] || die "malformed sha256 for \"$1\""
	case "$hash" in *[!0-9a-f]*) die "malformed sha256 for \"$1\"" ;; esac
	printf '%s' "$hash"
}

SHA_LINUX_X86_64="$(sha_for "agenticdesktop-$VERSION-x86_64-linux.tar.gz")"
SHA_LINUX_AARCH64="$(sha_for "agenticdesktop-$VERSION-aarch64-linux.tar.gz")"
SHA_DESKTOP_DMG="$(sha_for "agenticdesktop-$VERSION-aarch64-apple-darwin.dmg")"
SHA_WINDOWS_X86_64="$(sha_for "agenticdesktop-$VERSION-x86_64-pc-windows-msvc.exe")"
SHA_WINDOWS_AARCH64="$(sha_for "agenticdesktop-$VERSION-aarch64-pc-windows-msvc.exe")"
SHA_WINDOWS_X86_64_TRAY="$(sha_for "agenticdesktop-tray-$VERSION-x86_64-pc-windows-msvc.exe")"
SHA_WINDOWS_AARCH64_TRAY="$(sha_for "agenticdesktop-tray-$VERSION-aarch64-pc-windows-msvc.exe")"

render() {
	sed \
		-e "s|@VERSION@|$VERSION|g" \
		-e "s|@REPO@|$REPO|g" \
		-e "s|@DESCRIPTION@|$DESCRIPTION|g" \
		-e "s|@BASE_URL@|$BASE_URL|g" \
		-e "s|@SHA_LINUX_X86_64@|$SHA_LINUX_X86_64|g" \
		-e "s|@SHA_LINUX_AARCH64@|$SHA_LINUX_AARCH64|g" \
		-e "s|@SHA_DESKTOP_DMG@|$SHA_DESKTOP_DMG|g" \
		-e "s|@SHA_WINDOWS_X86_64@|$SHA_WINDOWS_X86_64|g" \
		-e "s|@SHA_WINDOWS_AARCH64@|$SHA_WINDOWS_AARCH64|g" \
		-e "s|@SHA_WINDOWS_X86_64_TRAY@|$SHA_WINDOWS_X86_64_TRAY|g" \
		-e "s|@SHA_WINDOWS_AARCH64_TRAY@|$SHA_WINDOWS_AARCH64_TRAY|g" \
		"$1"
}

for pkg in homebrew scoop; do
	while IFS= read -r src; do
		dest="$OUT_DIR/${src#"$HERE/"}"
		mkdir -p "$(dirname -- "$dest")"
		dest="${dest%.in}"
		render "$src" >"$dest"
		# The formula's own @BINDIR@ is Ruby text for the installer, not ours.
		if grep -n '@[A-Z_]\{2,\}@' "$dest" | grep -v '@BINDIR@'; then
			die "unsubstituted placeholder(s) left in $dest (see above)"
		fi
		printf '  %s\n' "$dest" >&2
	done < <(find "$HERE/$pkg" -type f -name '*.in' | sort)
done
