# shellcheck shell=bash
# Sourced by test.sh and bench.sh: the built disk served from 127.0.0.1 to a vmmbox with
# its own HOME, VMMBOX_HOME and XDG_RUNTIME_DIR, so no VM of the caller's is touched.
# Needs $vmmbox (a name or path), and sets $arch, $disk, $work and the environment.

case $(uname -m) in
  arm64) arch=aarch64 ;;
  *) arch=$(uname -m) ;;
esac
disk=agenticlinux-desktop-$arch.qcow2
server=
work=

rig_cleanup() {
  [ -z "$work" ] || "$vmmbox" rm -f agenticlinux > /dev/null 2>&1 || true
  [ -z "$server" ] || kill "$server" 2> /dev/null || true
  [ -z "$work" ] || rm -rf "$work"
}

# rig_start <outdir> <variant> [port]: the disk is served as agenticlinux-<variant>-<arch>.
rig_start() {
  local out=$1 variant=$2 port=${3:-} name
  name=agenticlinux-$variant-$arch
  vmmbox=$(command -v "$vmmbox")
  case $vmmbox in /*) ;; *) vmmbox=$PWD/$vmmbox ;; esac
  work=$(mktemp -d)
  export HOME=$work/home VMMBOX_HOME=$work/vmmbox XDG_RUNTIME_DIR=$work/run
  trap rig_cleanup EXIT
  mkdir -p "$work/serve" "$HOME" "$XDG_RUNTIME_DIR"
  chmod 700 "$XDG_RUNTIME_DIR"
  ln -s "$out/$disk" "$work/serve/$name.qcow2"
  sed "s/ $disk\$/ $name.qcow2/" "$out/$disk.sha256" > "$work/serve/$name.qcow2.sha256"
  [ -n "$port" ] || port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
  (cd "$work/serve" && exec python3 -m http.server "$port" --bind 127.0.0.1 > /dev/null 2>&1) &
  server=$!
  export VMMBOX_AGENTICLINUX_URL=http://127.0.0.1:$port/ VMMBOX_TIMING=1
  sleep 1
}
