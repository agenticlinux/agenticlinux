#!/bin/bash
# agenticdesktop:provision
# Keeps one user's podman and OpenShell gateway files in /var/lib/agenticdesktop/<uid>, out of
# the shared home. Run as root, once per start; idempotent (a second run writes nothing):
#   sudo -n env VMMBOX_USER=.. VMMBOX_UID=.. VMMBOX_GID=.. VMMBOX_HOME=.. provision.sh
# Without the variables it takes the user behind sudo. When something changed, it enables linger
# and starts the units with --no-block; an unchanged run starts them too if one is not active.
# AGD_ROOT=<dir> puts every path under <dir> (tests). Prints, for the engine:
#   isolation=changed|same   a running unit needs a restart for what was written
#   next_boot=changed|same   what only a new boot applies (the image holds that: always same)
#   state=<dir>              the guest's directory for this user

set -eu
umask 022

STATE_ROOT=/var/lib/agenticdesktop
R=${AGD_ROOT:-}

if [ -z "${VMMBOX_USER:-}" ] || [ -z "${VMMBOX_UID:-}" ] || [ -z "${VMMBOX_GID:-}" ]; then
  if [ "$EUID" = 0 ] && [ -n "${SUDO_UID:-}" ]; then
    VMMBOX_UID=$SUDO_UID
    VMMBOX_GID=${SUDO_GID:-$(id -g "$SUDO_UID")}
    VMMBOX_USER=${SUDO_USER:-$(id -un "$SUDO_UID")}
  else
    VMMBOX_UID=$(id -u)
    VMMBOX_GID=$(id -g)
    VMMBOX_USER=$(id -un)
  fi
fi
if [ "$EUID" != 0 ] && [ -z "$R" ]; then
  echo "provision.sh: run it as root" >&2
  exit 1
fi
uid=$VMMBOX_UID
gid=$VMMBOX_GID
user=$VMMBOX_USER
root=$STATE_ROOT/$uid

changed=no

# put FILE < content: writes it unless it already has exactly that content.
put() {
  local path=$R$1 new cur=
  IFS= read -r -d '' new || true
  if [ -f "$path" ]; then
    IFS= read -r -d '' cur < "$path" || true
    [ "$cur" != "$new" ] || return 0
  else
    [ -d "${path%/*}" ] || mkdir -p "${path%/*}"
  fi
  printf '%s' "$new" > "$path"
  changed=yes
}

missing=()
for d in "$STATE_ROOT" "$root" "$root/config" "$root/state" "$root/data"; do
  [ -d "$R$d" ] || missing+=("$R$d")
done
if [ "${#missing[@]}" != 0 ]; then
  install -d -m 0700 -o "$uid" -g "$gid" "${missing[@]}"
  chmod 755 "$R$STATE_ROOT"
  changed=yes
fi
put "/etc/containers/storage.rootless.conf.d/$uid/50-agenticdesktop.conf" <<EOT
# Written by agenticdesktop: the rootless storage stays out of the shared home.
[storage]
graphroot = "$root/containers/storage"
EOT
put "$root/podman.env" <<EOT
XDG_CONFIG_HOME=$root/config
XDG_DATA_HOME=$root/data
EOT
put "$root/openshell.env" <<EOT
XDG_CONFIG_HOME=$root/config
XDG_STATE_HOME=$root/state
XDG_DATA_HOME=$root/data
OPENSHELL_LOCAL_TLS_DIR=$root/state/openshell/tls
EOT

# The host account may have no subordinate ids, and pulls of images with other owners fail
# ("insufficient UIDs or GIDs in user namespace").
subid=no
for f in subuid subgid; do
  have=no
  top=100000
  if [ -f "$R/etc/$f" ]; then
    while IFS=: read -r name start count || [ -n "$name" ]; do
      [ "$name" != "$user" ] || have=yes
      case $start$count in *[!0-9]* | '') continue ;; esac
      [ $((start + count)) -le "$top" ] || top=$((start + count))
    done < "$R/etc/$f"
  fi
  if [ "$have" = no ]; then
    [ -d "$R/etc" ] || mkdir -p "$R/etc"
    # a last record without its newline must not run into ours
    [ ! -s "$R/etc/$f" ] || [ -z "$(tail -c1 "$R/etc/$f")" ] || echo >> "$R/etc/$f"
    echo "$user:$top:65536" >> "$R/etc/$f"
    subid=yes
  fi
done
if [ "$subid" = yes ]; then
  changed=yes
  # A running user namespace keeps the old mapping until migrated (nothing to
  # migrate before podman has stored anything).
  if [ -z "$R" ] && [ -d "$root/containers/storage" ] && command -v podman >/dev/null 2>&1; then
    runuser -u "$user" -- env "XDG_CONFIG_HOME=$root/config" "XDG_DATA_HOME=$root/data" \
      podman system migrate >/dev/null 2>&1 || true
  fi
fi

# Linger makes the user manager (and so podman.socket and the gateway) start at
# boot without a login.
lingered=no
if [ ! -e "$R/var/lib/systemd/linger/$user" ]; then
  lingered=yes
  if [ -z "$R" ] && [ -S /run/systemd/private ] && command -v loginctl >/dev/null 2>&1; then
    loginctl enable-linger "$user"
  else
    [ -d "$R/var/lib/systemd/linger" ] || mkdir -p "$R/var/lib/systemd/linger"
    : > "$R/var/lib/systemd/linger/$user"
  fi
fi

user_systemctl() { runuser -u "$user" -- env "XDG_RUNTIME_DIR=/run/user/$uid" systemctl --user "$@"; }
need=$changed$lingered
# Nothing was written: start the units only if an earlier attempt left them down.
if [ -z "$R" ] && [ "$need" = nono ]; then
  [ -S "/run/user/$uid/systemd/private" ] &&
    user_systemctl is-active --quiet podman.socket &&
    user_systemctl is-active --quiet openshell-gateway.service || need=yes
fi

if [ -z "$R" ] && [ "$need" != nono ]; then
  command -v restorecon >/dev/null 2>&1 &&
    restorecon -R "$STATE_ROOT" /etc/containers/storage.rootless.conf.d >/dev/null 2>&1 || true
  ready=
  for _ in $(seq 100); do
    if [ -S "/run/user/$uid/systemd/private" ] && user_systemctl show-environment >/dev/null 2>&1; then
      ready=1
      break
    fi
    sleep 0.1
  done
  if [ -n "$ready" ]; then
    [ "$changed" = no ] || user_systemctl try-restart podman.service openshell-gateway.service || true
    user_systemctl start --no-block podman.socket openshell-gateway.service \
      agenticdesktop-gateway-register.service || true
  else
    echo "the systemd user manager of $user did not start" >&2
  fi
fi

[ "$changed" = yes ] && changed=changed || changed=same
printf 'isolation=%s\nnext_boot=same\nstate=%s\n' "$changed" "$root"
