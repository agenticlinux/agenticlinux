#!/bin/bash
# The smoke test. Runs either as PID 1's only job in the test VM (systemd.run=;
# output goes to the serial console, which test/smoke.sh reads on the host) or
# inside a container of the same image. The container mode runs on both
# architectures and skips what would need nested containers (docker, podman,
# llmman's container runtime); the VM mode only runs where hardware
# virtualization exists and covers everything.
llmman_data=/home/test/.local/share/llmman
finish() {
  [ "$1" -eq 0 ] && return
  # Which runtime the daemon picked and why a load failed
  tail -n 40 "$llmman_data/serve.log" 2>/dev/null || true
  systemctl --failed --no-pager || true
  journalctl -u docker -u docker.socket -u containerd -u firewalld --no-pager -n 60 || true
  echo SMOKE FAIL
}
trap 'finish $?' EXIT
set -eux

# Every client runs with this environment, which llmman launch hands on to the
# agent and the first client to find no daemon hands on to the daemon it spawns.
#
# LLMMAN_CONTEXT_LENGTH: without it the daemon asks llama-server for the
# model's full trained context, 256k tokens for qwen3.5:0.8b, whose six
# full-attention layers need 12 KB of KV cache per token: 3.2 GB in a guest
# that has 4-8 GB for everything. The load then OOMs, llmman halves the
# context and reloads, and that loop has run until llmman gave up on the
# server ("exited before becoming ready", 24 minutes per attempt, three
# attempts, SMOKE FAIL) on a host where the guest had a little less headroom.
# 64k tokens is 800 MB and well above an agent's prompt plus the 4096-token
# output cap.
#
# A 0.8b model at default sampling now and then never emits its end token and
# generates until the context is full, hours away.
# Bound the agent's turn at 4096 tokens, in the agent's own configuration (see
# the turn below): llama-server lets a request's limit override its own
# --n-predict.
client_env="LLMMAN_CONTEXT_LENGTH=65536"
as_test() { runuser -l test -c "$client_env $*"; }

# The container job passes the workflow's token as GH_TOKEN for llmman's GitHub
# API lookup (5000 requests an hour, against 60 for the runner's shared
# address). Only the pull-only call below gets it, so the agents and the llmman
# daemon never see it. It is named to runuser, not put in the -c string, which
# set -x would print.
as_test_gh() { runuser ${GH_TOKEN:+--whitelist-environment=GH_TOKEN} -l test -c "$client_env $*"; }

# Run a command up to three times. Clients crash now and then in the macOS
# runners' guests (CodexBar segfaulted, an agent aborted after its version);
# each failed try is logged with the kernel's crash lines, so a retry stays visible.
retry() {
  local i status=0
  for i in 1 2 3; do
    "$@" && return 0
    status=$?
    echo "attempt $i of 3 failed with status $status: $*"
    dmesg 2>/dev/null | grep -E 'segfault|general protection|traps:' | tail -n 3 || true
  done
  return "$status"
}

# The same for a registry request, with a pause between the tries that starts
# at a second and doubles (1, 2, 4 ... 64 s): Docker Hub's token endpoint has
# failed one pull ("failed to fetch anonymous token", hello-world, centos-base)
# and answered again moments later.
patiently() {
  local i delay=1
  for i in $(seq 8); do
    "$@" && return 0
    [ "$i" -lt 8 ] || break
    echo "attempt $i of 8 failed, retrying in $delay s: $*"
    sleep "$delay"
    delay=$((delay * 2))
  done
  return 1
}

# llmman's --runtime auto falls through docker -> podman -> bin on any failure
# (a slow docker info, a failed image pull) and keeps that choice; under
# rootless podman the model mount gets an SELinux label llama.cpp cannot read.
# Pin it instead: the image's Docker in the VM, the binary in a container.
if systemd-detect-virt -cq; then
  # llama-server inherits the daemon's environment here (in the VM llmman runs
  # it in a container and forwards only a fixed list of variables), so an
  # agent that sends no max_tokens can be bounded too. LLMMAN_LLM_LIBRARY=cpu
  # is what a GPU-less container gets anyway; it fixes the backend that
  # seed_llama_cpp has to fill.
  client_env="LLMMAN_RUNTIME=bin LLMMAN_LLM_LIBRARY=cpu LLAMA_ARG_N_PREDICT=4096 $client_env"
  inference=1
else
  client_env="LLMMAN_RUNTIME=docker $client_env"
  # The host may skip the agent turns (smoke.sh SMOKE_INFERENCE): the nested
  # HVF guests on the Intel macOS runners are 5-10x slower than KVM or WHPX.
  modprobe qemu_fw_cfg || true
  inference=$(cat /sys/firmware/qemu_fw_cfg/by_name/opt/agenticlinux/inference/raw 2>/dev/null || echo 1)
  systemctl start multi-user.target network-online.target
  # The image masks it: bootc and the bootguard arm step cannot use /boot under it
  if systemctl is-active boot.automount; then false; fi
  # The boot does not rebuild the image's trust store, nor start nsresourced,
  # which still answers when asked (0: never started)
  started() { systemctl show -P ExecMainStartTimestampMonotonic "$1"; }
  test "$(started atomic-update-ca-trust.service)" = 0
  if systemctl cat systemd-nsresourced.socket >/dev/null 2>&1; then
    test "$(started systemd-nsresourced.service)" = 0
    varlinkctl info /run/systemd/io.systemd.NamespaceResource
    test -S /run/systemd/userdb/io.systemd.NamespaceResource
  fi
  # multi-user.target starts without error when docker.service failed, and
  # dockerd has failed to start at boot (Restart=always, but only three tries
  # in 60 s) and left the service and its socket failed for good: the socket
  # no longer activates it, and a start is refused until the failure is reset.
  patiently bash -c 'systemctl reset-failed docker.service docker.socket; systemctl start docker'
  # Kata: the initrd built at boot, and a configuration whose files exist
  if rpm -q kata-containers >/dev/null; then
    systemctl start kata-osbuilder-generate.service
    test -s /var/cache/kata-containers/kata-containers-initrd.img
    modprobe vhost_vsock
    kata-runtime env >/dev/null
  fi
  patiently docker pull hello-world
  docker run --rm hello-world
  patiently as_test "podman pull quay.io/podman/hello"
  as_test "podman run --rm quay.io/podman/hello"
  # Rootless Docker as a user sets it up. The tool needs the user's systemd,
  # which lingering starts (asynchronously, hence the start); --force because
  # test can reach the rootful socket; no pager, which on an unknown TERM
  # fails the tool's systemd check. hello-world comes from the rootful daemon,
  # not a second pull. Uninstalling frees the memory for the agent turns and
  # points the CLI back at the rootful daemon.
  uid=$(id -u test)
  loginctl enable-linger test
  systemctl start "user@$uid.service"
  runuser -l test -c "export XDG_RUNTIME_DIR=/run/user/$uid SYSTEMD_PAGER=
    dockerd-rootless-setuptool.sh install --force &&
    docker --context default save hello-world | docker --context rootless load -q &&
    docker --context rootless run --rm --pull never hello-world &&
    dockerd-rootless-setuptool.sh uninstall --force"
  loginctl disable-linger test
fi

# /tmp is /var/tmp bind-mounted over it, not a tmpfs (tmp.mount.d in this
# image): the same directory, on the root filesystem, nosuid and nodev. A
# container has no tmp.mount.
if ! systemd-detect-virt -cq; then
  test "$(stat -c %d:%i /tmp)" = "$(stat -c %d:%i /var/tmp)"
  test "$(findmnt -no FSTYPE /tmp)" != tmpfs
  findmnt -no OPTIONS /tmp | grep -q nosuid
  findmnt -no OPTIONS /tmp | grep -q nodev
fi

bootc status
# Automatic updates are on in every image, and only stage (README, Updates). A
# container has no systemd running: list-unit-files reads the state from the links
# in /etc as the image has them, and the preset, which is all the arm64, 16k and
# 64k jobs can check. The VM is an installed system, so there it is the /etc the
# install left, and systemd says what the service would run.
test "$(systemctl list-unit-files --no-legend bootc-fetch-apply-updates.timer | awk '{print $2, $3}')" = "enabled enabled"
if systemd-detect-virt -cq; then
  # The vendor's command is cleared and replaced
  test "$(grep -h '^ExecStart=' /usr/lib/systemd/system/bootc-fetch-apply-updates.service.d/*.conf)" = \
    $'ExecStart=\nExecStart=/usr/bin/bootc upgrade --quiet'
else
  systemctl is-active bootc-fetch-apply-updates.timer
  systemctl show -P ExecStart bootc-fetch-apply-updates.service | grep -F 'argv[]=/usr/bin/bootc upgrade --quiet ;'
  if systemctl show -P ExecStart bootc-fetch-apply-updates.service | grep -e --apply; then false; fi
fi
for c in "sbx version" "llmman --version" "herdr --version" \
         "codexbar --version" "qemu-img --version" "openshell --version" "nvkectl version" \
         "openshell-console -help" \
         "nerdctl --version" "kind version" "kubectl version --client" "helm version" "clusterctl version"; do
  retry as_test "$c"
done
# Kata Containers is Fedora's package; CentOS has none
if rpm -q kata-containers >/dev/null; then retry as_test "kata-runtime --version"; fi
# The Kubernetes node components and agenticlinux-k8s are Fedora's too. No
# cluster is needed: the kubeadm configuration must be one kubeadm accepts, and
# the kubelet must be off until 'agenticlinux-k8s up' (no systemd in a container).
if rpm -q kubernetes1.36-kubeadm >/dev/null; then
  for c in "kubeadm version -o short" "kubelet --version" "crictl --version" "agenticlinux-k8s help"; do
    retry as_test "$c"
  done
  as_test "agenticlinux-k8s kubeadm-config >/tmp/k8s-test.yaml && kubeadm config validate --config /tmp/k8s-test.yaml && rm -f /tmp/k8s-test.yaml"
  if ! systemd-detect-virt -cq; then test "$(systemctl is-enabled kubelet.service || true)" = disabled; fi
else
  test ! -e /usr/bin/agenticlinux-k8s
fi

test -f /usr/share/openshell-console/index.html

# The desktop apps: launcher, menu entry, and every shared library of the
# binary resolved; without a display that is as far as a check can go.
while read -r bin entry exe; do
  test -x "/usr/bin/$bin"
  test -e "/usr/share/applications/$entry.desktop"
  if ! libs=$(ldd "/usr/$exe") || grep 'not found' <<<"$libs"; then
    echo "/usr/$exe: missing or unresolved libraries"
    exit 1
  fi
done <<EOF
google-chrome-stable google-chrome         lib/google-chrome/chrome
codexbar-linux       com.steipete.CodexBar bin/codexbar-linux
EOF
# Except CodexBar's, which starts offscreen as at login: wait for its socket,
# check its Settings see autostart enabled, quit. It is stopped on any failure,
# so a retry starts clean.
retry as_test "QT_QPA_PLATFORM=offscreen timeout 120 /usr/libexec/codexbar-autostart &
  trap 'kill \$(jobs -p) 2>/dev/null; wait' EXIT
  for i in \$(seq 60); do codexbar-linux --snapshot >/dev/null 2>&1 && break; sleep 1; done
  codexbar-linux --autostart status | grep -q '\"enabled\":true' && codexbar-linux --quit && wait"

# No agent is in the image. Install one as a user would: npm's default prefix must
# be the user's home, as /usr is read-only, and its bin directory on PATH. pi has
# a short prompt, and shorter still without tools.
patiently as_test "npm install -g @earendil-works/pi-coding-agent"
as_test "test \"\$(command -v pi)\" = ~/.local/bin/pi"
retry as_test "pi --version"

# That agent on a local model through llmman. A turn that runs away (see above)
# fails with the token limit, in about 10 minutes at the 7-8 tokens/s these
# runners generate, and is retried; each sample is independent and a retry
# finds the prompt already in llama-server's cache, so it costs generation time
# only. Two runaways in a row have been seen. The 1800 s budget per attempt
# is kept from when the largest agent prompt took up to 25 minutes on the
# arm64 runners, nearly all of it prompt processing.
if [ "$inference" != 0 ]; then
  # In a container llmman downloads llama.cpp itself (LLMMAN_RUNTIME=bin) and
  # looks the release up through GitHub's REST API with no token (unless the
  # container job passes GH_TOKEN, see as_test_gh): 60 requests an hour per IP
  # address, shared by every job behind the runner's address.
  # That has answered 403 to every try, and a daemon whose fetch failed
  # repeats it on every load, so fetch it once here, before the daemon starts.
  # Waiting out the limit does not help (centos-kde: 403 again after 882 s,
  # and again after 114 s more). The release's files are plain github.com
  # downloads, and llmman sends its token to the API only, never to those: with
  # GH_TOKEN the lookup now passes, and then the download of the pointer
  # release's nightly-tag.txt has answered 403 three tries in a row, 30 s apart
  # (xfce44, "download nightly-tag.txt from pointer release v1.1.1: ... returned
  # 403 Forbidden"). So when llmman fails, unpack the release it asked for into
  # its cache and run it again, fetching the files through the API with the
  # token when there is one.
  if systemd-detect-virt -cq; then
    # The cache is <build>/<backend>, complete once the sentinel exists. A pin
    # may be a semver tag (v1.1.1) whose nightly-tag.txt names the build; llmman
    # finds that build again through the .pointer-<pin> file beside the builds.
    seed_llama_cpp() {
      local pin=$1 tag=$1 arch dl ok=0
      local root=$llmman_data/llama.cpp dest
      local repo=ggml-org/llama.cpp
      local url=https://github.com/$repo/releases/download
      local api=https://api.github.com/repos/$repo
      get() { curl -fsS --retry 5 --retry-all-errors --retry-delay 10 "$@"; }
      # get with the token, which set -x would print: tracing is off for it;
      # no -L, so the token never reaches a redirect target
      gh_get() {
        local rc=0
        { set +x; } 2>/dev/null
        get -H "Authorization: Bearer $GH_TOKEN" -H "X-GitHub-Api-Version: 2022-11-28" "$@" || rc=$?
        set -x
        return "$rc"
      }
      # asset <release> <name> <file>: through the API when there is a token (it
      # answers with a redirect to the file), else, or if that fails, from the
      # download URL
      asset() {
        local id='' loc=''
        # -v, not -n "$GH_TOKEN": set -x would print the token
        if [[ -v GH_TOKEN ]]; then
          id=$(gh_get "$api/releases/tags/$1" | jq -r --arg name "$2" '.assets[] | select(.name == $name) | .id') || id=
          if [ -n "$id" ] &&
            loc=$(gh_get -H "Accept: application/octet-stream" -o /dev/null -w '%{redirect_url}' "$api/releases/assets/$id") &&
            [ -n "$loc" ] && get -L -o "$3" "$loc"; then
            return 0
          fi
        fi
        get -L -o "$3" "$url/$1/$2"
      }
      case $(uname -m) in x86_64) arch=x64 ;; aarch64) arch=arm64 ;; *) return 1 ;; esac
      dl=$(mktemp)
      if [[ $pin != b[0-9]* ]]; then
        asset "$pin" nightly-tag.txt "$dl" || { rm -f "$dl"; return 1; }
        tag=$(tr -d '[:space:]' <"$dl")
        [[ $tag =~ ^b[0-9]+$ ]] || { rm -f "$dl"; return 1; }
      fi
      dest=$root/$tag/cpu
      # seeded already: not the API
      if [ -e "$dest/.llmman-complete" ] &&
        [ "$(cat "$root/.pointer-$pin" 2>/dev/null || echo "$pin")" = "$tag" ]; then
        rm -f "$dl"
        return 1
      fi
      asset "$tag" "llama-$tag-bin-ubuntu-$arch.tar.gz" "$dl" &&
        runuser -l test -c "rm -rf '$dest' && mkdir -p '$dest' && tar -xzf - -C '$dest' &&
          touch '$dest/.llmman-complete' &&
          { [ '$pin' = '$tag' ] || { printf %s '$tag' >'$root/.pointer-$pin.tmp' &&
            mv '$root/.pointer-$pin.tmp' '$root/.pointer-$pin'; }; }" <"$dl" || ok=1
      rm -f "$dl"
      return "$ok"
    }
    pull_log=$(mktemp)
    for i in 1 2 3; do
      status=0
      as_test_gh "llmman serve --pull-only" >"$pull_log" 2>&1 || status=$?
      cat "$pull_log"
      [ "$status" -ne 0 ] || break
      [ "$i" -lt 3 ] || exit 1
      # "... rate limited (HTTP 403) for .../releases/tags/v1.1.1; it resets in 43 minutes",
      # "... releases/tags/b11429 returned 403" or "download .../releases/download/v1.1.1/nightly-tag.txt
      # returned 403 Forbidden": a pin is a build or a semver tag
      tag=
      [[ $(<"$pull_log") =~ releases/(tags|download)/([A-Za-z0-9._-]+) ]] && tag=${BASH_REMATCH[2]}
      if [ -z "$tag" ] || ! seed_llama_cpp "$tag"; then sleep $((i * 60)); fi
    done
  fi
  # The pull is a chain of registry requests; one has timed out, and Docker Hub
  # has answered 429, which three quick tries do not outlast
  patiently as_test "llmman pull qwen3.5:0.8b"
  prompt="Reply with exactly the word OK and nothing else"
  # pi asks for up to 16384 tokens unless told otherwise. llmman adds its models
  # to this file and keeps the override, whose key must be the id llmman gives the
  # model there: pi ignores any other.
  runuser -l test -c 'mkdir -p ~/.pi/agent && cat >~/.pi/agent/models.json' <<EOF
{"providers": {"llmman": {"modelOverrides": {"docker.io/ai/qwen3.5:0.8b": {"maxTokens": 4096}}}}}
EOF
  # No tools: the turn only asks for a word, and a 0.8b model that has them calls
  # one with bad arguments
  retry as_test "timeout 1800 llmman launch pi --model qwen3.5:0.8b -- --print --no-session --no-tools --no-extensions --no-skills '$prompt'"
fi

# stateguard: its units are up, a deletion under /var can be undone, homes are not
# covered and a user cannot reach the root-owned store. Needs the real systemd, so
# not in a container.
if ! systemd-detect-virt -cq; then
  systemctl is-enabled stateguard.socket stateguard-deployment.service stateguard-deployment-sync.service
  systemctl is-active stateguard.socket stateguard-deployment.service
  if systemctl is-enabled stateguard-checkpoint.timer; then false; fi
  # /var is root's tree; the user's request goes through the service
  [[ $(as_test 'stateguard status') == *'home directories are not covered'* ]]
  systemctl is-active stateguard.service
  file=/var/srv/stateguard-smoke.txt
  home_file=/var/home/test/stateguard-smoke.txt
  mkdir -p /var/srv
  echo precious >"$file"
  as_test 'echo mine > ~/stateguard-smoke.txt'
  # revision number of a checkpoint of /var
  checkpoint() {
    local out
    out=$(stateguard checkpoint --root /var -m "$1" --json)
    [[ $out =~ \"revision\":\ ([0-9]+) ]] || { echo "the $1 checkpoint recorded no revision" >&2; return 1; }
    echo "${BASH_REMATCH[1]}"
  }
  before=$(checkpoint smoke)
  if stateguard cat "$before" "$home_file"; then false; fi
  as_test 'echo changed > ~/stateguard-smoke.txt'
  rm "$file"
  wrecked=$(checkpoint wrecked)
  [[ $(stateguard log --root /var) == *' deployment '* ]]
  # 3: a running system changed something under /var again
  stateguard undo "$wrecked" --root /var || test $? -eq 3
  test "$(cat "$file")" = precious
  test "$(cat "$home_file")" = changed
  if as_test 'ls /var/lib/stateguard'; then false; fi
  if as_test 'rm -rf /var/lib/stateguard'; then false; fi
  test -d /var/lib/stateguard
fi

# /tmp and /var/tmp are one directory on disk, which nothing empties at
# shutdown the way a tmpfs is: agenticlinux-clean-var-tmp.service does, in its
# ExecStop, which stopping the unit runs. Last, because it also removes the
# PrivateTmp directories of running services. The dotfile, symlink and fifo are
# what rm -rf /var/tmp/* or a confined find would leave behind.
if ! systemd-detect-virt -cq; then
  unit=agenticlinux-clean-var-tmp.service
  systemctl is-enabled "$unit"
  systemctl is-active "$unit"
  # Stops after the bootguard arm step and stateguard's checkpoint: their bootc writes to /tmp
  [[ " $(systemctl show -p Before --value "$unit") " == *" bootguard-arm.service "* ]]
  [[ " $(systemctl show -p Before --value "$unit") " == *" stateguard-deployment.service "* ]]
  mkdir -p /var/tmp/clean-test/sub
  touch /var/tmp/clean-test/sub/file /var/tmp/.clean-test-dotfile /tmp/clean-test-file
  ln -s /nonexistent /var/tmp/clean-test/link
  mkfifo /var/tmp/clean-test/fifo
  systemctl stop "$unit"
  for f in /var/tmp/clean-test /var/tmp/.clean-test-dotfile /tmp/clean-test-file; do
    test ! -e "$f"
  done
  # The directory stays: it is the mount point of /tmp
  for d in /var/tmp /tmp; do
    test "$(stat -c %a "$d")" = 1777
  done
fi
echo SMOKE PASS
