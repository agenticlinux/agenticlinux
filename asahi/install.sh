#!/bin/sh
# SPDX-License-Identifier: MIT
#
# The AgenticLinux installer for Apple Silicon Macs, run from macOS: Fedora Asahi
# Remix's bootstrap (https://fedora-asahi-remix.org/install) with its variables
# changed. It downloads the OS package itself: the installer's urlcache.py drops
# the query string of the URL a GitHub release redirects to.

set -e

export LC_ALL=en_US.UTF-8
export LANG=en_US.UTF-8
export PATH="/usr/bin:/bin:/usr/sbin:/sbin:$PATH"

RELEASE_URL=${RELEASE_URL:-https://github.com/agenticlinux/agenticlinux/releases/latest/download}
# asahi/build.sh reads these two lines, and re-hosts that installer unchanged
PKG_VER=0.9.2
PKG_SHA256=7968b93cf1b9e22078ee50e6f16b116ae3e7c404ff05dc91f4910b01d3b10af2
OS_PKG=agenticlinux-asahi.zip

export INSTALLER_BASE="$RELEASE_URL"
export INSTALLER_DATA="$RELEASE_URL/installer_data.json"
export DISTRO="AgenticLinux"
export DISTRO_DOCS=https://github.com/agenticlinux/agenticlinux#apple-silicon-macs
# Without these the installer reports no installs
unset REPORT REPORT_TAG

# TMPDIR is private on macOS: this directory's install.sh is run with sudo
TMP=${TMPDIR:-/tmp}
TMP=${TMP%/}/asahi-install
# The installer opens $REPO_BASE/os/<package> as a local file
export REPO_BASE="$TMP"

echo
echo "Bootstrapping installer:"

OLD=
if [ -e "$TMP" ]; then
    OLD="$TMP-$(date +%Y%m%d-%H%M%S)"
    mv "$TMP" "$OLD"
fi

# No -p: fail rather than use a directory someone else made meanwhile
mkdir "$TMP" "$TMP/os"
cd "$TMP"
if [ -n "$OLD" ] && [ -f "$OLD/os/$OS_PKG" ]; then
    mv "$OLD/os/$OS_PKG" os/
fi

fail() {
    echo "    $*" >&2
    exit 1
}

sha_ok() {
    [ -f "$1" ] && [ "$(shasum -a 256 "$1" | cut -d' ' -f1)" = "$2" ]
}

get() {
    curl --no-progress-meter -fL --retry 5 -o "$1" "$2" || fail "Error downloading $2"
}

# A complete download that is not this release's cannot be resumed
drop_complete() {
    [ ! -f "os/$OS_PKG" ] || [ "$(wc -c < "os/$OS_PKG")" -lt "$size" ] || rm "os/$OS_PKG"
}

PKG="installer-$PKG_VER.tar.gz"

echo "  Downloading..."

get "$PKG" "$INSTALLER_BASE/$PKG"
sha_ok "$PKG" "$PKG_SHA256" || fail "The installer's checksum does not match."
get installer_data.json "$INSTALLER_DATA"
get "os/$OS_PKG.sha256" "$RELEASE_URL/$OS_PKG.sha256"
sum="$(cut -d' ' -f1 "os/$OS_PKG.sha256")"

if ! sha_ok "os/$OS_PKG" "$sum"; then
    size="$(curl --no-progress-meter -fIL --retry 5 "$RELEASE_URL/$OS_PKG" |
        awk 'tolower($1) == "content-length:" { n = $2 } END { printf "%d", n }')"
    [ "${size:-0}" -gt 0 ] || fail "Error finding the OS package."
    have=0
    [ ! -f "os/$OS_PKG" ] || have="$(wc -c < "os/$OS_PKG")"
    # and 1 GB for the installer's own downloads and firmware
    need=$(((size - have) / 1024 + 1000000))
    free="$(df -Pk "$TMP" | awk 'NR == 2 { print $4 }')"
    [ "$free" -ge "$need" ] ||
        fail "Not enough free space in $TMP: $((need / 1000)) MB needed, $((free / 1000)) MB free."

    echo "  Downloading AgenticLinux ($((size / 1000000)) MB)..."
    for try in 1 2 3 4 5 6 7 8 9 10; do
        drop_complete
        if caffeinate -is curl -fL --progress-bar --speed-limit 1000 --speed-time 60 \
            -C - -o "os/$OS_PKG" "$RELEASE_URL/$OS_PKG"; then
            break
        fi
        echo "    Download interrupted ($try/10), resuming..."
        sleep 5
    done
    if ! sha_ok "os/$OS_PKG" "$sum"; then
        drop_complete
        fail "The OS package is incomplete or corrupt. Run this again to retry."
    fi
fi

echo "  Extracting..."

tar xf "$PKG"

echo "  Initializing..."
echo

if [ "$USER" != "root" ]; then
    echo "The installer needs to run as root."
    echo "Please enter your sudo password if prompted."
    exec caffeinate -dis sudo -E ./install.sh "$@"
else
    exec caffeinate -dis ./install.sh "$@"
fi
