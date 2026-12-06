#!/usr/bin/env bash
# Prints the version MAJOR.MINOR.<commit count>; MAJOR.MINOR come from Cargo.toml (its PATCH is a placeholder).
#   packaging/version.sh [--apply]   # --apply also writes it into Cargo.toml and Cargo.lock
# Needs a full clone (fetch-depth: 0).

set -euo pipefail

die() {
	printf 'version.sh: %s\n' "$@" >&2
	exit 1
}

APPLY=0
case "${1:-}" in
"") ;;
--apply) APPLY=1 ;;
-h | --help)
	sed -n '2,/^$/s/^# \{0,1\}//p' "$0" >&2
	exit 2
	;;
*) die "unknown argument: $1" ;;
esac

CRATE_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
MANIFEST="$CRATE_DIR/Cargo.toml"
LOCKFILE="$CRATE_DIR/Cargo.lock"

read_manifest_version() {
	awk '
		/^\[package\]/ { in_pkg = 1; next }
		/^\[/          { in_pkg = 0 }
		in_pkg && /^[[:space:]]*version[[:space:]]*=/ {
			gsub(/^[^"]*"|".*$/, "")
			print
			exit
		}
	' "$MANIFEST"
}

read_lock_version() {
	awk '
		hit && /^version = / { gsub(/^[^"]*"|".*$/, ""); print; exit }
		$0 == "name = \"agenticdesktop\"" { hit = 1 }
	' "$LOCKFILE"
}

BASE="$(read_manifest_version)"
[ -n "$BASE" ] || die "could not read [package] version from $MANIFEST"
case "$BASE" in
[0-9]*.[0-9]*.[0-9]*) ;;
*) die "Cargo.toml version \"$BASE\" is not MAJOR.MINOR.PATCH" ;;
esac
MAJOR="${BASE%%.*}"
MINOR="${BASE#*.}"
MINOR="${MINOR%%.*}"
case "$MAJOR$MINOR" in
*[!0-9]*) die "Cargo.toml version \"$BASE\" has a non-numeric MAJOR or MINOR" ;;
esac

if git -C "$CRATE_DIR" rev-parse --is-shallow-repository 2>/dev/null | grep -qx true; then
	die "shallow clone: the commit count would be wrong (use fetch-depth: 0)"
fi
COUNT="$(git -C "$CRATE_DIR" rev-list --count HEAD)" || die "git rev-list failed (not a git checkout?)"
case "$COUNT" in
'' | *[!0-9]*) die "unexpected commit count \"$COUNT\"" ;;
esac

VERSION="$MAJOR.$MINOR.$COUNT"

if [ "$APPLY" -eq 1 ]; then
	awk -v v="$VERSION" '
		/^\[package\]/ { in_pkg = 1 }
		/^\[/ && !/^\[package\]/ { in_pkg = 0 }
		in_pkg && !done && /^[[:space:]]*version[[:space:]]*=/ {
			sub(/"[^"]*"/, "\"" v "\"")
			done = 1
		}
		{ print }
	' "$MANIFEST" >"$MANIFEST.tmp" && mv "$MANIFEST.tmp" "$MANIFEST"
	# Edited directly: `cargo update` needs the registry, `--locked` needs agreement.
	awk -v v="$VERSION" '
		hit && /^version = / { sub(/"[^"]*"/, "\"" v "\""); hit = 0 }
		$0 == "name = \"agenticdesktop\"" { hit = 1 }
		{ print }
	' "$LOCKFILE" >"$LOCKFILE.tmp" && mv "$LOCKFILE.tmp" "$LOCKFILE"
	[ "$(read_manifest_version)" = "$VERSION" ] || die "failed to write $VERSION to $MANIFEST"
	[ "$(read_lock_version)" = "$VERSION" ] || die "failed to write $VERSION to $LOCKFILE"
	printf 'version.sh: applied %s to Cargo.toml and Cargo.lock\n' "$VERSION" >&2
fi

printf '%s\n' "$VERSION"
