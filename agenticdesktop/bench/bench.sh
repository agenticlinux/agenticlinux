#!/usr/bin/env bash
# Times `agenticdesktop start`: cold (no VM), warm (a stopped VM) and adopted (a running VM,
# the app restarted) starts, or with --first-install a start from an empty VMMBOX_HOME.
# Prints median, min and max per phase from the numbers the app records (`status --json`,
# the `timing` object) and for the total, which is what `start` prints as `Ready in <s> s`.
#
#   AGENTICDESKTOP=path/to/agenticdesktop VMMBOX=path/to/vmmbox bench.sh [-n N] [--cold] [--warm] [--adopted] [--first-install]
#
# Without a mode: cold, warm and adopted. N defaults to 10.
# The VM is the app's (`agenticlinux` unless AGENTICDESKTOP_IMAGE says otherwise); cold removes
# it and the app's state files, never the pulled image or the QEMU bundle.
# --first-install deletes VMMBOX_HOME itself between runs, so point it at a scratch directory;
# it needs whatever vmmbox needs to fetch (VMMBOX_AGENTICLINUX_URL, VMMBOX_QEMU_ARCHIVE).
# Needs python3 for the JSON and the statistics. Raw per-run lines go to $BENCH_OUT (default: a temp dir).

set -u
AGD=${AGENTICDESKTOP:-agenticdesktop}
VMM=$(command -v "${VMMBOX:-vmmbox}") || { echo "bench.sh: vmmbox not found" >&2; exit 2; }
export AGENTICDESKTOP_VMMBOX=$VMM
# The app's VM is named after its image (AGENTICDESKTOP_IMAGE, default agenticlinux).
VM=${AGENTICDESKTOP_IMAGE:-agenticlinux}
VM=${VM%%:*}
n=10
modes=()
while [ $# -gt 0 ]; do
  case $1 in
    -n) n=$2; shift ;;
    --cold | --warm | --adopted | --first-install) modes+=("${1#--}") ;;
    -h | --help) sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "bench.sh: unknown argument $1" >&2; exit 2 ;;
  esac
  shift
done
[ ${#modes[@]} -gt 0 ] || modes=(cold warm adopted)
out=${BENCH_OUT:-$(mktemp -d)}
mkdir -p "$out"

state_dir() {
  if [ -n "${AGENTICDESKTOP_STATE_DIR:-}" ]; then echo "$AGENTICDESKTOP_STATE_DIR"
  elif [ -O "/run/user/$(id -u)" ]; then echo "/run/user/$(id -u)/agenticdesktop"
  else echo "/tmp/agenticdesktop-$(id -u)"; fi
}

stop_app() { "$AGD" stop >/dev/null 2>&1; }

# The state files except the instance lock, which a live daemon may hold.
clear_state() {
  find "$(state_dir)" -maxdepth 1 -name 'agenticdesktop-*' ! -name '*.lock' -delete 2>/dev/null || true
}

remove_vm() {
  stop_app || { echo "bench.sh: the app did not stop" >&2; return 1; }
  "$VMM" rm -f "$VM" >/dev/null 2>&1 || true
  local vms
  vms=$("$VMM" ps -a 2>/dev/null) || { echo "bench.sh: could not list the VMs" >&2; return 1; }
  if grep -q "^$VM " <<< "$vms"; then echo "bench.sh: could not remove $VM" >&2; return 1; fi
  clear_state
}

# One start: prints `total_seconds` and the timing object as one JSON line to $1.
one_start() {
  local file=$1 line json
  line=$("$AGD" start 2>/dev/null | sed -n 's/^Ready in \(.*\) s$/\1/p')
  if [ -z "$line" ]; then echo "bench.sh: start did not reach Ready" >&2; return 1; fi
  json=$("$AGD" status --json | python3 -c 'import json,sys; print(json.dumps(json.load(sys.stdin).get("timing") or {}))')
  printf '{"total_s": %s, "timing": %s}\n' "$line" "$json" >> "$file"
}

# Kills the app without letting it stop the VM, and the ssh forwards it left, so the next start adopts.
crash_app() {
  local pid
  pid=$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['pid'])" "$(state_dir)"/agenticdesktop-*-status.json 2>/dev/null) || return 1
  local kids
  kids=$(ps -A -o pid= -o ppid= | awk -v p="$pid" '$2 == p { print $1 }') || return 1
  kill -9 "$pid" 2>/dev/null
  # shellcheck disable=SC2086
  [ -z "$kids" ] || kill $kids 2>/dev/null
  sleep 0.3
}

summary() {
  python3 - "$1" "$2" <<'PY'
import json, statistics, sys
name, path = sys.argv[1], sys.argv[2]
rows = [json.loads(l) for l in open(path) if l.strip()]
phases = ["power_off", "vm_found", "pulled", "vm_up", "provisioned", "ssh_ok",
          "forwarders_ready", "podman_answers", "gateway_answers", "ready"]
print(f"\n{name}: {len(rows)} runs (milliseconds since the start of the cycle)")
print(f"  {'phase':<18}{'median':>9}{'min':>9}{'max':>9}")
def line(label, vals):
    if vals:
        print(f"  {label:<18}{statistics.median(vals):>9.0f}{min(vals):>9.0f}{max(vals):>9.0f}")
for p in phases:
    line(p.replace("_", " "), [r["timing"][p + "_ms"] for r in rows if r["timing"].get(p + "_ms") is not None])
line("total (Ready in)", [r["total_s"] * 1000 for r in rows])
PY
}

run_mode() {
  local mode=$1 file="$out/$1.jsonl"
  : > "$file"
  case $mode in
    cold)
      for _ in $(seq "$n"); do
        remove_vm || return 1
        one_start "$file" || return 1
      done ;;
    warm)
      "$VMM" ps -a 2>/dev/null | grep -q "^$VM " || { one_start "$out/warmup.jsonl" || return 1; }
      for _ in $(seq "$n"); do
        stop_app || return 1
        one_start "$file" || return 1
      done ;;
    adopted)
      stop_app || return 1
      one_start "$out/warmup.jsonl" || return 1
      for _ in $(seq "$n"); do
        crash_app || { echo "bench.sh: no app to crash" >&2; return 1; }
        one_start "$file" || return 1
      done ;;
    first-install)
      if [ -z "${VMMBOX_HOME:-}" ]; then echo "bench.sh: --first-install needs VMMBOX_HOME (a scratch directory)" >&2; return 1; fi
      for _ in $(seq "$n"); do
        stop_app || return 1
        rm -rf "${VMMBOX_HOME:?}"
        clear_state
        mkdir -p "$VMMBOX_HOME"
        one_start "$file" || return 1
      done ;;
  esac
  stop_app || true
  summary "$mode" "$file"
}

status=0
for m in "${modes[@]}"; do
  run_mode "$m" || status=1
done
echo
echo "raw lines: $out"
exit $status
