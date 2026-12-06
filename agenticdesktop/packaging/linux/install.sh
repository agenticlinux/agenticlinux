#!/bin/sh
# Installs agenticdesktop from this tarball; needs vmmbox on PATH.
#   ./install.sh [--autostart | --uninstall]   # PREFIX=/usr/local, DESTDIR honoured
# Also links podman/openshell launchers to agenticdesktop unless INSTALL_LAUNCHERS=0.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
prefix=${PREFIX:-/usr/local}
dest=${DESTDIR:-}
launchers=${INSTALL_LAUNCHERS:-1}
autostart=0
uninstall=0
case "${1:-}" in
--autostart) autostart=1 ;;
--uninstall) uninstall=1 ;;
'') ;;
*)
	echo "usage: install.sh [--autostart | --uninstall]" >&2
	exit 2
	;;
esac

bin=$dest$prefix/bin

is_launcher() {
	[ -L "$1" ] && [ "$(basename "$(readlink "$1")")" = agenticdesktop ]
}

if [ "$uninstall" = 1 ]; then
	for tool in podman openshell; do
		if is_launcher "$bin/$tool"; then
			rm -f "$bin/$tool"
			echo "removed $bin/$tool"
		fi
	done
	rm -f "$bin/agenticdesktop" "$dest$prefix/share/applications/agenticdesktop.desktop"
	(cd "$here/share/icons" && find hicolor -name '*.png') | while read -r icon; do
		rm -f "$dest$prefix/share/icons/$icon"
	done
	rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/agenticdesktop.desktop"
	echo "uninstalled agenticdesktop from $prefix"
	exit 0
fi

install -d "$bin" "$dest$prefix/share/applications"
install -m 755 "$here/bin/agenticdesktop" "$bin/agenticdesktop"
sed "s|@BINDIR@|$prefix/bin|" "$here/share/applications/agenticdesktop.desktop" \
	>"$dest$prefix/share/applications/agenticdesktop.desktop"
(cd "$here/share/icons" && find hicolor -name '*.png') | while read -r icon; do
	install -d "$dest$prefix/share/icons/$(dirname "$icon")"
	install -m 644 "$here/share/icons/$icon" "$dest$prefix/share/icons/$icon"
done
if [ "$autostart" = 1 ]; then
	dir=${XDG_CONFIG_HOME:-$HOME/.config}/autostart
	mkdir -p "$dir"
	sed "s|@BINDIR@|$prefix/bin|" "$here/share/autostart/agenticdesktop.desktop" >"$dir/agenticdesktop.desktop"
fi
echo "installed agenticdesktop to $prefix"

if [ "$launchers" != 0 ]; then
	made=0
	for tool in podman openshell; do
		if is_launcher "$bin/$tool"; then
			ln -sfn agenticdesktop "$bin/$tool"
			made=1
		elif [ -e "$bin/$tool" ] || [ -L "$bin/$tool" ]; then
			echo "left $bin/$tool alone: it is not an agenticdesktop launcher" >&2
		else
			ln -s agenticdesktop "$bin/$tool"
			echo "made the launcher $bin/$tool"
			made=1
		fi
	done
	if [ "$made" = 1 ]; then
		echo "Plain podman and openshell now go to AgenticDesktop's VM while the app is running, and are the host's own otherwise."
		echo "To not have them: INSTALL_LAUNCHERS=0, or remove the two links."
	fi
fi
