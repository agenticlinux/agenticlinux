#!/usr/bin/env bash
# Builds the macOS .dmg (ad hoc signed, not notarized; needs macOS tools).
#   packaging/desktop-dmg.sh <agenticdesktop> <vmmbox> <version> <out.dmg>
# <vmmbox> is the release pinned in vmmbox.pin; the app looks for it next to its executable.

set -euo pipefail

die() {
	printf 'desktop-dmg.sh: %s\n' "$*" >&2
	exit 1
}

[ $# -eq 4 ] || die "usage: desktop-dmg.sh <agenticdesktop> <vmmbox> <version> <out.dmg>"
desktop=$1 vmmbox=$2 version=$3 out=$4
[ -f "$desktop" ] || die "no such file: $desktop"
[ -f "$vmmbox" ] || die "no such file: $vmmbox"
case "$version" in
*[!0-9.]* | '') die "version \"$version\" is not MAJOR.MINOR.PATCH" ;;
esac

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
app="$work/dmg/AgenticDesktop.app"
iconset="$work/agenticdesktop.iconset"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$iconset"
install -m 755 "$desktop" "$app/Contents/MacOS/agenticdesktop"
install -m 755 "$vmmbox" "$app/Contents/MacOS/vmmbox"

"$desktop" --write-icons "$work/icons" >/dev/null
for size in 16 32 128 256; do
	cp "$work/icons/agenticdesktop-$size.png" "$iconset/icon_${size}x${size}.png"
	cp "$work/icons/agenticdesktop-$((size * 2)).png" "$iconset/icon_${size}x${size}@2x.png"
done
cp "$work/icons/agenticdesktop-512.png" "$iconset/icon_512x512.png"
cp "$work/icons/agenticdesktop-1024.png" "$iconset/icon_512x512@2x.png"
iconutil -c icns -o "$app/Contents/Resources/agenticdesktop.icns" "$iconset"

cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleExecutable</key><string>agenticdesktop</string>
	<key>CFBundleIdentifier</key><string>org.agenticlinux.desktop</string>
	<key>CFBundleName</key><string>AgenticDesktop</string>
	<key>CFBundleIconFile</key><string>agenticdesktop</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>$version</string>
	<key>CFBundleVersion</key><string>$version</string>
	<key>LSMinimumSystemVersion</key><string>13.0</string>
	<key>LSUIElement</key><true/>
	<key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist" >/dev/null

codesign --force --deep --sign - "$app"
ln -s /Applications "$work/dmg/Applications"
rm -f "$out"
# hdiutil is flaky on busy runners.
for try in 1 2 3; do
	hdiutil create -volname AgenticDesktop -srcfolder "$work/dmg" -ov -format UDZO "$out" >/dev/null && break
	[ "$try" -lt 3 ] || die "hdiutil create failed"
	sleep 5
done
printf '%s\n' "$out"
