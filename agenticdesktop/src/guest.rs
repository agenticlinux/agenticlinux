//! What runs in the guest through `vmmbox run <image> bash -c <script>`: the desktop image's
//! `provision.sh`, the old image's scripts, and the parsers of what they print. The VM shares the
//! host user's home, so provisioning ([`provision_script`], or [`isolate_script`] on the old
//! image) keeps the guest's podman and gateway files in `/var/lib/agenticdesktop/<uid>`.

use crate::apps::WebApp;
use crate::config::GATEWAY_PORT;
use crate::model::Progress;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;

/// First line of each script. The tests' fake vmmbox tells scripts apart by it.
pub const PROVISION_MARK: &str = "# agenticdesktop:provision";
pub const PROBE_MARK: &str = "# agenticdesktop:probe";
pub const SAMPLE_MARK: &str = "# agenticdesktop:sample";
pub const LAYERS_MARK: &str = "# agenticdesktop:layers";
pub const PODMAN_MARK: &str = "# agenticdesktop:podman";
pub const OPENSHELL_MARK: &str = "# agenticdesktop:openshell";
pub const KICK_MARK: &str = "# agenticdesktop:kick";
pub const ISOLATE_MARK: &str = "# agenticdesktop:isolate";
pub const PING_MARK: &str = "# agenticdesktop:ping";
pub const PODMAN_LOG_MARK: &str = "# agenticdesktop:journal";
pub const GATEWAY_MARK: &str = "# agenticdesktop:gateway";
pub const PREPARE_STOP_MARK: &str = "# agenticdesktop:prepare-stop";

/// Seconds a guest unit gets to stop before it is killed (the default is 45).
pub const GUEST_STOP_TIMEOUT_SECS: u32 = 8;

/// The desktop image's provisioning script, run as root once per start.
pub const PROVISION_PATH: &str = "/usr/lib/agenticdesktop/provision.sh";

/// The guest's own directory for what must not live in the shared home:
/// `<STATE_ROOT>/<uid>/{config,state,data,containers}`.
pub const STATE_ROOT: &str = "/var/lib/agenticdesktop";

/// The graphroot of the guest's rootless podman, for user `uid`.
pub fn podman_graphroot(uid: u32) -> String {
    format!("{STATE_ROOT}/{uid}/containers/storage")
}

/// Where the guest's OpenShell client certificates are, for user `uid`: the
/// directory the gateway writes them to (`OPENSHELL_LOCAL_TLS_DIR`).
pub fn openshell_tls_dir(uid: u32) -> String {
    format!("{STATE_ROOT}/{uid}/state/openshell/tls")
}

/// Shell text that reads `<STATE_ROOT>/<uid>/<name>.env` into the environment,
/// or stops: running the tool without it would use the shared home.
fn load_env(name: &str) -> String {
    format!(
        r#"agd_env={STATE_ROOT}/$(id -u)/{name}.env
if [ ! -r "$agd_env" ]; then echo "agenticdesktop: the VM is not set up yet ($agd_env is missing); run agenticdesktop start first" >&2; exit 1; fi
set -a; . "$agd_env"; set +a"#
    )
}

/// Shell text that gives a command run over a plain ssh login the variables of a session, when the
/// login brought none: rootless podman looks for the user's runtime directory and its bus, and
/// without them warns that there is no systemd user session.
const SESSION_ENV: &str = r#"if [ -z "${XDG_RUNTIME_DIR:-}" ]; then XDG_RUNTIME_DIR=/run/user/$(id -u); export XDG_RUNTIME_DIR; fi
if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ] && [ -S "$XDG_RUNTIME_DIR/bus" ]; then DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus; export DBUS_SESSION_BUS_ADDRESS; fi"#;

/// The argv of `vmmbox run <image> ...` that runs the guest's `tool` with `args`
/// verbatim, in the isolated environment [`isolate_script`] or `provision.sh` set up.
pub fn tool_argv(tool: &str, args: &[OsString]) -> Vec<OsString> {
    let script = format!("{}\n{SESSION_ENV}\nexec {tool} \"$@\"", load_env(tool));
    ["sh", "-c", &script, "agenticdesktop"]
        .into_iter()
        .map(OsString::from)
        .chain(args.iter().cloned())
        .collect()
}

/// The argv of `vmmbox run <image> ...` for a shell in the guest, with the session variables.
pub fn shell_argv() -> Vec<OsString> {
    let script = format!("{SESSION_ENV}\nexec bash");
    ["sh", "-c", &script, "agenticdesktop"]
        .into_iter()
        .map(OsString::from)
        .collect()
}

/// The host account the desktop image provisions the guest for.
#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub user: String,
    pub uid: u32,
    pub gid: u32,
    /// The host home directory, at the path the guest sees it.
    pub home: String,
}

/// Runs the image's `provision.sh` as root for `account`: idempotent, and quick when nothing changes.
/// Exits 127 when the guest has no such script.
pub fn provision_script(account: &Account) -> String {
    format!(
        r#"{PROVISION_MARK}
p={PROVISION_PATH}
if [ ! -f "$p" ]; then echo "$p does not exist in the VM" >&2; exit 127; fi
exec sudo -n env VMMBOX_USER={} VMMBOX_UID={} VMMBOX_GID={} VMMBOX_HOME={} "$p"
"#,
        sh_quote(&account.user),
        account.uid,
        account.gid,
        sh_quote(&account.home),
    )
}

/// What `provision.sh` reported.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Provisioned {
    /// A running unit needs a restart for what was written (the script does that itself).
    pub isolation_changed: bool,
    /// Something was written that only the next guest boot applies.
    pub next_boot_changed: bool,
    /// The guest's directory for this user.
    pub state: String,
}

/// The status lines of a successful `provision.sh`; `None` when it did not print them.
pub fn parse_provision(stdout: &str) -> Option<Provisioned> {
    let mut seen = false;
    let mut p = Provisioned::default();
    for line in stdout.lines() {
        match line.trim().split_once('=') {
            Some(("isolation", v)) => {
                seen = true;
                p.isolation_changed = v == "changed";
            }
            Some(("next_boot", v)) => p.next_boot_changed = v == "changed",
            Some(("state", v)) => p.state = v.to_string(),
            _ => {}
        }
    }
    seen.then_some(p)
}

/// Says which OS the guest runs and how the stage service is doing: only the
/// full OS has `openshell`; `bootc status` blocks while the switch downloads, so
/// it runs under `timeout`, and the ostree repository size stands in for progress.
pub fn probe_script() -> String {
    format!(
        r#"{PROBE_MARK}
if command -v openshell >/dev/null 2>&1; then echo os=full; else echo os=cloud; fi
echo "stage_active=$(systemctl is-active agenticlinux-stage 2>/dev/null)"
echo "stage_result=$(systemctl show -p Result --value agenticlinux-stage 2>/dev/null)"
echo "stage_restarts=$(systemctl show -p NRestarts --value agenticlinux-stage 2>/dev/null)"
since=$(systemctl show -p ActiveEnterTimestamp --value agenticlinux-stage 2>/dev/null)
if [ -n "$since" ] && since=$(date -d "$since" +%s 2>/dev/null); then echo "stage_age=$(( $(date +%s) - since ))"; fi
echo "stage_mb=$(sudo -n timeout 5 du -sm /sysroot/ostree/repo 2>/dev/null | cut -f1)"
echo "bootc=$(timeout 10 sudo -n bootc status --json 2>/dev/null | tr -d '\n')"
exit 0
"#
    )
}

/// The image being staged and the layers already in the guest's ostree repository: cheap, so it can
/// run every few seconds.
pub fn sample_script() -> String {
    format!(
        r#"{SAMPLE_MARK}
echo "image=$(systemctl cat agenticlinux-stage 2>/dev/null | sed -n 's/^ExecStart=.* //p' | head -n 1)"
sudo -n ls /sysroot/ostree/repo/refs/heads/ostree/container/blob 2>/dev/null | sed 's/^/have=/'
exit 0
"#
    )
}

/// The layers of `image` and their sizes, from `skopeo inspect`.
pub fn layers_script(image: &str) -> String {
    format!(
        r#"{LAYERS_MARK}
timeout 30 skopeo inspect {}
"#,
        sh_quote(&format!("docker://{image}"))
    )
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The layers an image is made of, by digest, and the sizes of their compressed blobs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layers {
    sizes: HashMap<String, u64>,
}

impl Layers {
    pub fn parse(skopeo_inspect: &str) -> Option<Layers> {
        let v: serde_json::Value = serde_json::from_str(skopeo_inspect.trim()).ok()?;
        let sizes: HashMap<String, u64> = v
            .get("LayersData")?
            .as_array()?
            .iter()
            .filter_map(|l| {
                Some((
                    l.get("Digest")?.as_str()?.to_string(),
                    l.get("Size")?.as_u64()?,
                ))
            })
            .collect();
        (!sizes.is_empty()).then_some(Layers { sizes })
    }

    /// The bytes of the layers `have` holds (ostree names them `sha256_3A_<hex>`), of all of them.
    pub fn progress(&self, have: &HashSet<String>) -> Progress {
        let done = self
            .sizes
            .iter()
            .filter(|(digest, _)| have.contains(&digest.replace(':', "_3A_")))
            .map(|(_, size)| size)
            .sum();
        Progress {
            done,
            total: Some(self.sizes.values().sum()),
        }
    }
}

/// What `sample_script` printed.
#[derive(Debug, Default, PartialEq)]
pub struct Sample {
    pub image: String,
    pub have: HashSet<String>,
}

pub fn parse_sample(stdout: &str) -> Sample {
    let mut s = Sample::default();
    for line in stdout.lines() {
        match line.split_once('=') {
            Some(("image", v)) => s.image = v.trim().to_string(),
            Some(("have", v)) => {
                s.have.insert(v.trim().to_string());
            }
            _ => {}
        }
    }
    s
}

/// Starts the stage service again (after `reset-failed` if it gave up).
pub fn kick_script() -> String {
    format!(
        r#"{KICK_MARK}
sudo -n systemctl reset-failed agenticlinux-stage.service 2>/dev/null
sudo -n systemctl start --no-block agenticlinux-stage.service
"#
    )
}

/// The desktop image's copy, with LF even from a Windows checkout.
fn podman_service_conf() -> String {
    include_str!("../image/rootfs/usr/lib/agenticdesktop/podman-service.conf").replace("\r\n", "\n")
}

/// Keeps the guest's podman, gateway and user manager out of the shared home, with
/// sudo and only under /etc and /var/lib. Idempotent. Prints `isolation=changed`
/// when a running unit needs a restart for it, `next_boot=changed` for what only
/// a new guest boot applies (the user manager's `XDG_CONFIG_HOME`, so it finds no
/// units in the shared home, and the stop timeouts).
pub fn isolate_script() -> String {
    let podman_conf = podman_service_conf();
    format!(
        r#"{ISOLATE_MARK}
set -eu
uid=$(id -u)
gid=$(id -g)
root={STATE_ROOT}/$uid
changed=no
next_boot=no
write_file() {{
  tmp=$(mktemp)
  cat > "$tmp"
  [ -d "$(dirname "$1")" ] || sudo -n install -d -m 0755 "$(dirname "$1")"
  wrote=no
  if ! sudo -n cmp -s "$tmp" "$1"; then
    sudo -n install -m 0644 "$tmp" "$1"
    wrote=yes
  fi
  rm -f "$tmp"
}}
put() {{
  write_file "$1"
  [ "$wrote" = no ] || changed=yes
}}
put_boot() {{
  write_file "$1"
  [ "$wrote" = no ] || next_boot=yes
}}
sudo -n install -d -m 0755 {STATE_ROOT}
sudo -n install -d -m 0700 -o "$uid" -g "$gid" "$root" "$root/config" "$root/state" "$root/data"
put /etc/containers/storage.rootless.conf.d/$uid/50-agenticdesktop.conf <<EOF
# Written by agenticdesktop: the rootless storage stays out of the shared home.
[storage]
graphroot = "$root/containers/storage"
EOF
put "$root/podman.env" <<EOF
XDG_CONFIG_HOME=$root/config
XDG_DATA_HOME=$root/data
EOF
put "$root/openshell.env" <<EOF
XDG_CONFIG_HOME=$root/config
XDG_STATE_HOME=$root/state
XDG_DATA_HOME=$root/data
OPENSHELL_LOCAL_TLS_DIR=$root/state/openshell/tls
EOF
put /etc/agenticdesktop/podman-service.conf <<'EOF'
{podman_conf}EOF
put /etc/systemd/user/podman.service.d/50-agenticdesktop.conf <<'EOF'
# Written by agenticdesktop: podman's config and data stay out of the shared home.
[Service]
EnvironmentFile=-{STATE_ROOT}/%U/podman.env
# No anonymous volumes for image VOLUMEs, which OpenShell refuses; the CLI is not affected.
Environment=CONTAINERS_CONF_OVERRIDE=/etc/agenticdesktop/podman-service.conf
EOF
put /etc/systemd/user/openshell-gateway.service.d/50-agenticdesktop.conf <<'EOF'
# Written by agenticdesktop: the gateway keeps its files in {STATE_ROOT}/<uid>,
# not in the shared home. ProtectSystem=strict needs ReadWritePaths, and the
# ExecStartPre lines are repeated for the config directory there.
[Service]
StateDirectory=
ReadWritePaths={STATE_ROOT}/%U
EnvironmentFile=
EnvironmentFile=-{STATE_ROOT}/%U/openshell.env
EnvironmentFile=-{STATE_ROOT}/%U/config/openshell/gateway.env
ExecStartPre=
ExecStartPre=/usr/libexec/openshell-gateway-migrate-config {STATE_ROOT}/%U/config/openshell/gateway.toml /usr/share/openshell-gateway/gateway.toml.default /usr/share/openshell-gateway/gateway.toml.default.v1
ExecStartPre=/usr/bin/openshell-gateway config preflight
ExecStartPre=/usr/bin/openshell-gateway generate-certs --output-dir ${{OPENSHELL_LOCAL_TLS_DIR}} --server-san host.openshell.internal
EOF
for manager in system user; do
  put_boot /etc/systemd/$manager.conf.d/10-agenticdesktop-fast-stop.conf <<'EOF'
# Written by agenticdesktop: a unit still running {GUEST_STOP_TIMEOUT_SECS} s after its stop is killed,
# so that powering the VM off takes seconds. Applies from the next guest boot.
[Manager]
DefaultTimeoutStopSec={GUEST_STOP_TIMEOUT_SECS}s
EOF
done
put_boot /etc/systemd/system/user@$uid.service.d/50-agenticdesktop.conf <<EOF
# Written by agenticdesktop: this user manager reads units from the VM's own
# config directory, so the host account's user services in the shared home do
# not run in the VM. Applies from the next guest boot.
[Service]
Environment=XDG_CONFIG_HOME=$root/config
EOF
# Rootless podman needs subordinate ids for the other owners in an image, and the host account has
# none here: pulls like OpenShell's supervisor fail ("insufficient UIDs or GIDs in user namespace").
user=$(id -un)
subid=no
for f in subuid subgid; do
  if ! grep -q "^$user:" /etc/$f 2>/dev/null; then
    start=$(awk -F: 'BEGIN {{ m = 100000 }} $2 + $3 > m {{ m = $2 + $3 }} END {{ print m }}' /etc/$f 2>/dev/null || echo 100000)
    echo "$user:$start:65536" | sudo -n tee -a /etc/$f >/dev/null
    subid=yes
  fi
done
if [ "$subid" = yes ]; then
  changed=yes
  # A running user namespace keeps the old mapping until migrated.
  if command -v podman >/dev/null 2>&1; then
    (set -a; . "$root/podman.env"; set +a; podman system migrate >/dev/null 2>&1) || true
  fi
fi
[ "$next_boot" = no ] || sudo -n systemctl daemon-reload >/dev/null 2>&1 || true
if command -v restorecon >/dev/null 2>&1; then
  sudo -n restorecon -R {STATE_ROOT} /etc/containers/storage.rootless.conf.d /etc/systemd/user /etc/systemd/system /etc/systemd/system.conf.d /etc/systemd/user.conf.d >/dev/null 2>&1 || true
fi
echo "isolation=$(if [ "$changed" = yes ]; then echo changed; else echo same; fi)"
echo "next_boot=$(if [ "$next_boot" = yes ]; then echo changed; else echo same; fi)"
echo "state=$root"
"#
    )
}

/// Whether [`isolate_script`] changed what running units must be restarted for.
pub fn parse_isolation(stdout: &str) -> bool {
    stdout.lines().any(|l| l.trim() == "isolation=changed")
}

/// Whether [`isolate_script`] wrote what the guest applies from its next boot.
pub fn parse_next_boot(stdout: &str) -> bool {
    stdout.lines().any(|l| l.trim() == "next_boot=changed")
}

/// Runs beside the poweroff request: stops the app's user units and syncs, within
/// 5 s, never an error. Only for a VM that is up (`vmmbox run` would start one).
pub fn prepare_stop_script() -> String {
    // Stopping a web UI that was never started is harmless.
    let web = WebApp::ALL.map(WebApp::unit).join(" ");
    format!(
        r#"{PREPARE_STOP_MARK}
export XDG_RUNTIME_DIR=/run/user/$(id -u)
timeout -k 1 5 sh -c 'systemctl --user stop openshell-gateway.service podman.socket podman.service {web} >/dev/null 2>&1; sync' || true
exit 0
"#
    )
}

/// Linger and the rootless podman API socket, enabled with `--global` (links in
/// /etc/systemd/user: `--user enable` would write into the shared home). `restart`
/// restarts a running podman.service, which has the old environment.
pub fn podman_script(restart: bool) -> String {
    let restart = if restart {
        "systemctl --user try-restart podman.service\n"
    } else {
        ""
    };
    format!(
        r#"{PODMAN_MARK}
set -eu
user=$(id -un)
uid=$(id -u)
if [ "$(loginctl show-user "$user" -p Linger --value 2>/dev/null || true)" != yes ]; then
  sudo -n loginctl enable-linger "$user"
fi
export XDG_RUNTIME_DIR=/run/user/$uid
ready=
for _ in $(seq 60); do
  if systemctl --user show-environment >/dev/null 2>&1; then ready=1; break; fi
  sleep 1
done
[ -n "$ready" ] || {{ echo "the systemd user manager of $user did not start" >&2; exit 1; }}
systemctl --user daemon-reload
sudo -n systemctl --global enable podman.socket
{restart}systemctl --user start podman.socket
sock=$XDG_RUNTIME_DIR/podman/podman.sock
for _ in $(seq 30); do
  [ -S "$sock" ] && exit 0
  sleep 1
done
echo "podman.socket did not create $sock" >&2
exit 1
"#
    )
}

/// `GET /_ping` on the guest's podman socket must be `200` (a listening socket
/// proves nothing: this makes systemd start the service). Prints `ping=ok`, else
/// exits 1 with the reason.
pub fn ping_script() -> String {
    format!(
        r#"{PING_MARK}
export XDG_RUNTIME_DIR=/run/user/$(id -u)
sock=$XDG_RUNTIME_DIR/podman/podman.sock
[ -S "$sock" ] || {{ echo "there is no podman socket at $sock" >&2; exit 1; }}
if command -v curl >/dev/null 2>&1; then
  code=$(curl -sS -o /dev/null --max-time 10 -w '%{{http_code}}' --unix-socket "$sock" http://d/_ping) || exit 1
  [ "$code" = 200 ] || {{ echo "podman answered HTTP $code on $sock" >&2; exit 1; }}
else
  timeout 20 podman --url "unix://$sock" version >/dev/null 2>&1 || {{ echo "podman does not answer on $sock" >&2; exit 1; }}
fi
echo ping=ok
exit 0
"#
    )
}

/// Whether the gateway listens in the guest, for a host with no ssh to forward through: `gateway=ok`, else exit 1.
pub fn gateway_script() -> String {
    format!(
        r#"{GATEWAY_MARK}
(exec 3<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null || {{ echo "the openshell gateway does not listen on 127.0.0.1:{port}" >&2; exit 1; }}
echo gateway=ok
exit 0
"#,
        port = crate::config::GATEWAY_PORT
    )
}

/// The last lines podman.service said, for the error shown (always exit 0).
pub fn podman_log_script() -> String {
    format!(
        r#"{PODMAN_LOG_MARK}
export XDG_RUNTIME_DIR=/run/user/$(id -u)
journalctl --user -u podman.service -n 5 --no-pager -o cat 2>&1 | tail -n 5
exit 0
"#
    )
}

/// Starts the OpenShell gateway user unit, waits for its listener and registers it
/// for the guest's `openshell`. `restart` restarts a gateway with the old environment.
pub fn openshell_script(restart: bool) -> String {
    let env = load_env("openshell");
    let restart = if restart {
        "systemctl --user try-restart openshell-gateway\n"
    } else {
        ""
    };
    format!(
        r#"{OPENSHELL_MARK}
set -u
{env}
export XDG_RUNTIME_DIR=/run/user/$(id -u)
command -v openshell-gateway >/dev/null 2>&1 || {{ echo "openshell-gateway is not installed in the VM" >&2; exit 3; }}
systemctl --user daemon-reload
sudo -n systemctl --global enable openshell-gateway.service || {{ echo "could not enable the openshell-gateway user unit" >&2; exit 1; }}
{restart}systemctl --user start openshell-gateway || {{ echo "could not start the openshell-gateway user unit" >&2; exit 1; }}
ready=
for _ in $(seq 90); do
  if (exec 3<>/dev/tcp/127.0.0.1/{GATEWAY_PORT}) 2>/dev/null; then ready=1; break; fi
  if systemctl --user is-failed --quiet openshell-gateway; then break; fi
  sleep 1
done
if [ -z "$ready" ]; then
  echo "the openshell gateway does not listen on 127.0.0.1:{GATEWAY_PORT}: $(journalctl --user -u openshell-gateway -n 3 --no-pager -o cat 2>/dev/null | tail -n 1)" >&2
  exit 1
fi
openshell gateway add --local https://127.0.0.1:{GATEWAY_PORT} >/dev/null 2>&1 || true
exit 0
"#
    )
}

/// The probe's answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Probe {
    pub full_os: bool,
    pub stage_active: String,
    pub stage_result: String,
    pub restarts: u32,
    /// Seconds the service has been running, if it is.
    pub age_secs: Option<u64>,
    /// Size of the ostree repository in MB: grows as the image is fetched.
    pub repo_mb: Option<u64>,
    /// `bootc status` shows a staged deployment.
    pub staged: bool,
}

pub fn parse_probe(stdout: &str) -> Probe {
    let mut p = Probe::default();
    for line in stdout.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key {
            "os" => p.full_os = value == "full",
            "stage_active" => p.stage_active = value.into(),
            "stage_result" => p.stage_result = value.into(),
            "stage_restarts" => p.restarts = value.parse().unwrap_or(0),
            "stage_age" => p.age_secs = value.parse().ok(),
            "stage_mb" => p.repo_mb = value.parse().ok(),
            "bootc" => {
                p.staged = serde_json::from_str::<serde_json::Value>(value)
                    .ok()
                    .is_some_and(|v| v.pointer("/status/staged").is_some_and(|s| !s.is_null()));
            }
            _ => {}
        }
    }
    p
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    /// The guest runs the full OS.
    Full,
    /// The full OS is staged: stop the VM and run it again to boot it.
    Staged,
    /// Still downloading, with what to show. `idle` is a stage service that is
    /// not running and has not staged anything.
    Pending {
        detail: String,
        idle: bool,
    },
    Failed(String),
}

pub fn stage_outcome(p: &Probe) -> Stage {
    if p.full_os {
        return Stage::Full;
    }
    let busy = matches!(
        p.stage_active.as_str(),
        "active" | "activating" | "reloading"
    );
    // Staged and not running: boot it, even if the unit failed afterwards.
    if p.staged && !busy {
        return Stage::Staged;
    }
    if p.stage_active == "failed" {
        return Stage::Failed(
            "staging the full OS failed; see `journalctl -u agenticlinux-stage` in the VM".into(),
        );
    }
    let mut detail = if busy {
        "downloading in the background".to_string()
    } else {
        "waiting for the download to start".to_string()
    };
    if p.restarts > 0 {
        detail = format!("retrying after an error ({} so far)", p.restarts);
    }
    let mut facts = Vec::new();
    if let Some(age) = p.age_secs.filter(|_| busy) {
        facts.push(format!("{} min", age / 60));
    }
    if let Some(mb) = p.repo_mb.filter(|mb| *mb > 0 && busy) {
        facts.push(format!("{:.1} GB on disk", mb as f64 / 1024.0));
    }
    if !facts.is_empty() {
        detail = format!("{detail} ({})", facts.join(", "));
    }
    Stage::Pending {
        detail,
        idle: !busy && !p.staged,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOUD: &str = r#"os=cloud
stage_active=activating
stage_result=success
stage_restarts=0
stage_age=420
stage_mb=7168
bootc={"status":{"staged":null,"booted":{"image":{"image":{"image":"localhost/agenticlinux:cloud"}}}}}
"#;

    #[test]
    fn the_full_os_is_told_by_openshell() {
        let p = parse_probe("os=full\nstage_active=inactive\nbootc={}\n");
        assert!(p.full_os);
        assert_eq!(stage_outcome(&p), Stage::Full);
    }

    #[test]
    fn a_download_in_progress_is_pending_with_its_age_and_size() {
        let p = parse_probe(CLOUD);
        assert!(!p.staged);
        assert_eq!((p.age_secs, p.repo_mb), (Some(420), Some(7168)));
        match stage_outcome(&p) {
            Stage::Pending { detail, idle } => {
                assert!(
                    detail.contains("7 min") && detail.contains("7.0 GB on disk"),
                    "{detail}"
                );
                assert!(!idle);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_bootc_status_that_timed_out_is_not_staged() {
        // The probe's `bootc=` is empty when the sysroot lock was held.
        let p = parse_probe("os=cloud\nstage_active=active\nbootc=\n");
        assert!(!p.staged);
        assert!(matches!(
            stage_outcome(&p),
            Stage::Pending { idle: false, .. }
        ));
    }

    #[test]
    fn staged_and_finished_means_reboot() {
        let mut p = parse_probe(CLOUD);
        p.staged = true;
        // The switch is still finishing: not yet.
        assert!(matches!(stage_outcome(&p), Stage::Pending { .. }));
        p.stage_active = "inactive".into();
        assert_eq!(stage_outcome(&p), Stage::Staged);
        let staged_json = r#"os=cloud
stage_active=inactive
bootc={"status":{"staged":{"image":{"image":{"image":"docker.io/x/agenticlinux:kde"}}}}}
"#;
        assert!(parse_probe(staged_json).staged);
    }

    #[test]
    fn a_failed_unit_is_an_error_and_a_retry_is_not() {
        let mut p = parse_probe(CLOUD);
        p.stage_active = "failed".into();
        assert!(matches!(stage_outcome(&p), Stage::Failed(_)));
        p.stage_active = "activating".into();
        p.restarts = 2;
        match stage_outcome(&p) {
            Stage::Pending { detail, .. } => {
                assert!(detail.contains("retrying after an error (2"), "{detail}")
            }
            other => panic!("{other:?}"),
        }
        let idle = Probe {
            stage_active: "inactive".into(),
            ..Default::default()
        };
        assert!(
            matches!(stage_outcome(&idle), Stage::Pending { idle: true, detail } if detail.contains("waiting"))
        );
    }

    #[test]
    fn a_staged_deployment_is_booted_even_if_the_unit_failed_after_staging() {
        let mut p = parse_probe(CLOUD);
        p.staged = true;
        p.stage_active = "failed".into();
        assert_eq!(stage_outcome(&p), Stage::Staged);
        p.staged = false;
        assert!(matches!(stage_outcome(&p), Stage::Failed(_)));
    }

    #[test]
    fn garbage_in_the_probe_is_harmless() {
        let p = parse_probe("hello\nbootc=not json\nstage_restarts=x\n");
        assert_eq!(p, Probe::default());
    }

    const INSPECT: &str = r#"{"Name":"docker.io/x/y","LayersData":[
        {"MIMEType":"application/vnd.oci.image.layer.v1.tar+gzip","Digest":"sha256:aa","Size":100,"Annotations":null},
        {"Digest":"sha256:bb","Size":300},
        {"Digest":"sha256:cc","Size":600}]}"#;

    #[test]
    fn progress_is_the_share_of_the_images_bytes_the_repository_holds() {
        let layers = Layers::parse(INSPECT).unwrap();
        let sample = parse_sample(
            "image=docker.io/x/y:z\nhave=sha256_3A_aa\nhave=sha256_3A_cc\nhave=sha256_3A_other\nnoise\n",
        );
        assert_eq!(sample.image, "docker.io/x/y:z");
        assert_eq!(
            layers.progress(&sample.have),
            Progress {
                done: 700,
                total: Some(1000)
            }
        );
        assert_eq!(layers.progress(&HashSet::new()).done, 0);
        assert!(Layers::parse("not json").is_none());
        assert!(Layers::parse(r#"{"LayersData":[]}"#).is_none());
        assert!(Layers::parse("{}").is_none());
    }

    #[test]
    fn the_image_name_is_quoted_for_the_shell() {
        assert_eq!(sh_quote("a'b"), "'a'\\''b'");
        assert!(layers_script("x; reboot").contains("'docker://x; reboot'"));
    }

    fn account() -> Account {
        Account {
            user: "eric".into(),
            uid: 1000,
            gid: 1001,
            home: "/Users/eric".into(),
        }
    }

    #[test]
    fn provisioning_runs_the_image_script_as_root_with_the_account_and_says_when_it_is_missing() {
        let s = provision_script(&account());
        assert!(
            s.contains(
                "exec sudo -n env VMMBOX_USER='eric' VMMBOX_UID=1000 VMMBOX_GID=1001 VMMBOX_HOME='/Users/eric' \"$p\""
            ),
            "{s}"
        );
        assert!(
            s.contains("p=/usr/lib/agenticdesktop/provision.sh\n"),
            "{s}"
        );
        assert!(s.contains("exit 127"), "{s}");
        // A home with a quote in it stays one word.
        let odd = Account {
            home: "/Users/o'neil".into(),
            ..account()
        };
        assert!(provision_script(&odd).contains(r"VMMBOX_HOME='/Users/o'\''neil'"));
    }

    #[test]
    fn the_provisioning_status_lines_are_parsed_and_their_absence_is_told() {
        let p = parse_provision(
            "isolation=changed\nnext_boot=same\nstate=/var/lib/agenticdesktop/1000\n",
        )
        .unwrap();
        assert!(p.isolation_changed && !p.next_boot_changed);
        assert_eq!(p.state, "/var/lib/agenticdesktop/1000");
        let p = parse_provision("isolation=same\nnext_boot=changed\n").unwrap();
        assert!(!p.isolation_changed && p.next_boot_changed);
        assert_eq!(parse_provision("hello\n"), None);
        assert_eq!(parse_provision(""), None);
    }

    #[test]
    fn every_script_has_its_mark_and_is_valid_shell_text() {
        for (script, mark) in [
            (probe_script(), PROBE_MARK),
            (sample_script(), SAMPLE_MARK),
            (layers_script("docker.io/x/y:z"), LAYERS_MARK),
            (provision_script(&account()), PROVISION_MARK),
            (isolate_script(), ISOLATE_MARK),
            (podman_script(false), PODMAN_MARK),
            (podman_script(true), PODMAN_MARK),
            (openshell_script(false), OPENSHELL_MARK),
            (openshell_script(true), OPENSHELL_MARK),
            (kick_script(), KICK_MARK),
            (ping_script(), PING_MARK),
            (podman_log_script(), PODMAN_LOG_MARK),
            (prepare_stop_script(), PREPARE_STOP_MARK),
        ] {
            assert!(script.starts_with(mark));
            assert!(!script.contains("{{") && !script.contains("}}"), "{script}");
            assert!(!script.contains('\u{2014}'));
        }
        assert!(podman_script(false).contains("enable-linger"));
        assert!(podman_script(false).contains("systemctl --user start podman.socket"));
        assert!(openshell_script(false).contains("systemctl --user start openshell-gateway"));
        assert!(openshell_script(false).contains("17670"));
    }

    #[test]
    fn the_ping_asks_the_user_podman_socket_and_wants_a_200() {
        let s = ping_script();
        assert!(s.contains("/run/user/$(id -u)"), "{s}");
        assert!(s.contains("podman/podman.sock"));
        assert!(s.contains("--unix-socket"));
        assert!(s.contains("http://d/_ping"));
        assert!(s.contains("%{http_code}"));
        assert!(s.contains(r#"[ "$code" = 200 ]"#));
        assert!(
            podman_log_script().contains("journalctl --user -u podman.service -n 5 --no-pager")
        );
    }

    #[test]
    fn units_are_enabled_in_the_guests_etc_never_in_the_shared_home() {
        // `systemctl --user enable` links in ~/.config/systemd/user, which is the
        // host's own directory on a Linux host (and would enable the host's units).
        for s in [
            podman_script(true),
            openshell_script(true),
            isolate_script(),
        ] {
            assert!(!s.contains("--user enable"), "{s}");
            assert!(!s.contains("enable --now"), "{s}");
        }
        assert!(podman_script(false).contains("sudo -n systemctl --global enable podman.socket"));
        assert!(
            openshell_script(false)
                .contains("sudo -n systemctl --global enable openshell-gateway.service")
        );
    }

    #[test]
    fn running_units_are_restarted_only_when_the_isolation_changed() {
        assert!(!podman_script(false).contains("try-restart"));
        assert!(podman_script(true).contains("systemctl --user try-restart podman.service"));
        assert!(!openshell_script(false).contains("try-restart"));
        let on = openshell_script(true);
        let restart = on.find("try-restart openshell-gateway").unwrap();
        // Before `start`, which starts a gateway that was not running.
        assert!(restart < on.find("systemctl --user start openshell-gateway").unwrap());
        assert!(parse_isolation("isolation=changed\nstate=/x\n"));
        assert!(!parse_isolation("isolation=same\nstate=/x\n"));
        assert!(!parse_isolation(""));
    }

    #[test]
    fn the_provisioning_text_moves_podman_and_openshell_out_of_the_home() {
        let s = isolate_script();
        // podman: the rootless drop-in of this user, in /etc.
        assert!(s.contains("/etc/containers/storage.rootless.conf.d/$uid/50-agenticdesktop.conf"));
        assert!(s.contains(r#"graphroot = "$root/containers/storage""#));
        assert_eq!(
            podman_graphroot(1000),
            "/var/lib/agenticdesktop/1000/containers/storage"
        );
        // The user units, by drop-ins in /etc/systemd/user, never in a user's config.
        assert!(s.contains("/etc/systemd/user/podman.service.d/50-agenticdesktop.conf"));
        assert!(s.contains("/etc/systemd/user/openshell-gateway.service.d/50-agenticdesktop.conf"));
        assert!(s.contains("StateDirectory=\n"));
        // ProtectSystem=strict: the guest directory is writable, and the unit's
        // ExecStartPre lines (they use %E, the home's ~/.config) are redone for it.
        assert!(s.contains("ReadWritePaths=/var/lib/agenticdesktop/%U\n"));
        assert!(s.contains("ExecStartPre=\nExecStartPre=/usr/libexec/openshell-gateway-migrate-config /var/lib/agenticdesktop/%U/config/openshell/gateway.toml "));
        assert!(s.contains("ExecStartPre=/usr/bin/openshell-gateway config preflight\n"));
        assert!(s.contains("generate-certs --output-dir ${OPENSHELL_LOCAL_TLS_DIR} --server-san host.openshell.internal\n"));
        for home_specifier in ["%E/", "%h/", "%S/"] {
            assert!(!s.contains(home_specifier), "{home_specifier}");
        }
        assert!(s.contains(
            "EnvironmentFile=\nEnvironmentFile=-/var/lib/agenticdesktop/%U/openshell.env"
        ));
        assert!(s.contains("EnvironmentFile=-/var/lib/agenticdesktop/%U/podman.env"));
        // The file is there before the drop-in names it, and the CLI never reads it.
        let file = s.find("put /etc/agenticdesktop/podman-service.conf <<'EOF'");
        let named = s
            .find("Environment=CONTAINERS_CONF_OVERRIDE=/etc/agenticdesktop/podman-service.conf\n");
        assert!(file.is_some() && file < named, "{s}");
        assert!(s.contains("[engine]\nimage_volume_mode = \"ignore\"\nEOF"));
        assert!(!s.contains("containers.conf.d"));
        for var in [
            "XDG_CONFIG_HOME=$root/config",
            "XDG_STATE_HOME=$root/state",
            "XDG_DATA_HOME=$root/data",
            "OPENSHELL_LOCAL_TLS_DIR=$root/state/openshell/tls",
        ] {
            assert!(s.contains(var), "{var}");
        }
        assert_eq!(
            openshell_tls_dir(1000),
            "/var/lib/agenticdesktop/1000/state/openshell/tls"
        );
        // Nothing is written in the home directory (a Linux host would see it).
        for forbidden in ["$HOME", "~/", ".config/systemd", "XDG_CONFIG_HOME:-"] {
            assert!(!s.contains(forbidden), "{forbidden}");
        }
        // Every write is through sudo, and only when the content differs.
        assert!(s.contains("sudo -n cmp -s"));
        assert!(s.contains("sudo -n install"));
    }

    #[test]
    fn the_provisioning_text_makes_the_guest_stop_its_units_quickly() {
        let s = isolate_script();
        assert!(
            s.contains("put_boot /etc/systemd/$manager.conf.d/10-agenticdesktop-fast-stop.conf"),
            "{s}"
        );
        assert!(s.contains("for manager in system user; do"));
        assert!(s.contains("[Manager]\nDefaultTimeoutStopSec=8s\n"), "{s}");
        assert_eq!(GUEST_STOP_TIMEOUT_SECS, 8);
        // Not an isolation change: no running unit is restarted for it.
        assert!(s.contains("[ \"$wrote\" = no ] || next_boot=yes"));
        assert!(!parse_isolation("isolation=same\nnext_boot=changed\n"));
        assert!(parse_next_boot("isolation=same\nnext_boot=changed\n"));
        assert!(!parse_next_boot("isolation=changed\nnext_boot=same\n"));
        assert!(!parse_next_boot(""));
    }

    #[test]
    fn the_guests_user_manager_reads_units_from_its_own_config_dir() {
        let s = isolate_script();
        // One drop-in for this uid's user manager, in /etc/systemd/system.
        assert!(
            s.contains(
                "put_boot /etc/systemd/system/user@$uid.service.d/50-agenticdesktop.conf <<EOF"
            ),
            "{s}"
        );
        assert!(s.contains("[Service]\nEnvironment=XDG_CONFIG_HOME=$root/config\nEOF"));
        // Our units are enabled and dropped in under /etc, which is not moved.
        assert!(s.contains("/etc/systemd/user/podman.service.d/"));
        assert!(podman_script(false).contains("systemctl --global enable podman.socket"));
        // Applied at the next boot of the guest, and the manager told about the file.
        assert!(s.contains("[ \"$next_boot\" = no ] || sudo -n systemctl daemon-reload"));
        assert!(
            !s.contains("restart user@"),
            "no running unit is stopped for it"
        );
    }

    #[test]
    fn the_guest_step_before_power_off_is_bounded_and_never_an_error() {
        let s = prepare_stop_script();
        let stop =
            s.find("systemctl --user stop openshell-gateway.service podman.socket podman.service");
        // The socket goes before the service, so that it does not start it again.
        assert!(stop.is_some(), "{s}");
        assert!(s.contains("timeout -k 1 5 sh -c"), "{s}");
        assert!(s.contains("; sync'"), "{s}");
        assert!(s.contains("|| true"));
        assert!(s.trim_end().ends_with("exit 0"));
        // No podman client here: it would use the home's storage, which is the
        // host's own on a Linux host.
        assert!(
            !s.contains("podman stop") && !s.contains("podman kill"),
            "{s}"
        );
    }

    #[test]
    fn no_script_looks_in_the_home_for_openshell_or_podman_data() {
        for s in [openshell_script(false), podman_script(true)] {
            assert!(!s.contains("$HOME"), "{s}");
            assert!(!s.contains(".local/state"), "{s}");
            assert!(!s.contains(".config/openshell"), "{s}");
        }
        assert!(openshell_script(false).contains("/var/lib/agenticdesktop/$(id -u)/openshell.env"));
    }

    #[test]
    fn the_passthrough_runs_the_tool_after_loading_the_guest_environment() {
        let argv = tool_argv(
            "openshell",
            &["sandbox".into(), "list".into(), "a b".into()],
        );
        assert_eq!(&argv[..2], ["sh", "-c"]);
        assert_eq!(
            &argv[3..],
            ["agenticdesktop", "sandbox", "list", "a b"].map(OsString::from)
        );
        let script = argv[2].to_str().unwrap();
        assert!(script.contains("/var/lib/agenticdesktop/$(id -u)/openshell.env"));
        assert!(script.ends_with("exec openshell \"$@\""));
        let podman = tool_argv("podman", &[]);
        assert!(podman[2].to_str().unwrap().contains("/podman.env"));
        assert!(podman[2].to_str().unwrap().ends_with("exec podman \"$@\""));
    }

    #[test]
    fn the_guest_commands_get_the_session_variables_when_the_login_has_none() {
        for argv in [tool_argv("podman", &[]), shell_argv()] {
            let script = argv[2].to_str().unwrap();
            assert!(
                script.contains(r#"[ -z "${XDG_RUNTIME_DIR:-}" ]"#)
                    && script.contains("XDG_RUNTIME_DIR=/run/user/$(id -u)"),
                "{script}"
            );
            assert!(
                script.contains(r#"[ -S "$XDG_RUNTIME_DIR/bus" ]"#)
                    && script.contains("DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus"),
                "{script}"
            );
        }
        let shell = shell_argv();
        assert!(shell[2].to_str().unwrap().ends_with("exec bash"));
        // The runtime directory is set before podman runs.
        let s = tool_argv("podman", &[])[2].to_str().unwrap().to_string();
        assert!(s.find("XDG_RUNTIME_DIR=/run").unwrap() < s.find("exec podman").unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn the_passthrough_keeps_non_utf8_arguments() {
        use std::os::unix::ffi::OsStringExt;
        let bad = OsString::from_vec(b"/tmp/f\xffo".to_vec());
        let argv = tool_argv("podman", std::slice::from_ref(&bad));
        assert_eq!(argv[4], bad);
    }

    // The scripts run in the Linux guest (GNU tools): not where BSD ones differ.
    #[cfg(target_os = "linux")]
    mod shell {
        //! Runs the scripts' real text with bash, with /etc and /var/lib moved
        //! into a scratch directory and a `sudo` that just runs the command.

        use super::super::*;
        use crate::files::scratch;
        use std::path::{Path, PathBuf};
        use std::process::{Command, Output};

        fn tool(name: &str) -> PathBuf {
            ["/usr/bin", "/bin"]
                .iter()
                .map(|d| Path::new(d).join(name))
                .find(|p| p.exists())
                .unwrap_or_else(|| panic!("no {name} on this host"))
        }

        struct Sandbox {
            dir: PathBuf,
            bin: PathBuf,
            home: PathBuf,
        }

        impl Sandbox {
            fn new(name: &str) -> Self {
                let dir = scratch(name);
                let bin = dir.join("bin");
                let home = dir.join("home");
                std::fs::create_dir_all(&bin).unwrap();
                std::fs::create_dir_all(&home).unwrap();
                for tool in [
                    "id", "mktemp", "cat", "cmp", "install", "dirname", "rm", "sh", "grep", "awk",
                    "tee",
                ] {
                    let from = ["/usr/bin", "/bin"]
                        .iter()
                        .map(|d| Path::new(d).join(tool))
                        .find(|p| p.exists())
                        .unwrap();
                    std::os::unix::fs::symlink(from, bin.join(tool)).unwrap();
                }
                crate::files::write_script(bin.join("sudo"), "#!/bin/sh\nshift\nexec \"$@\"\n");
                Self { dir, bin, home }
            }

            /// The script with the guest's absolute paths inside the sandbox.
            fn confine(&self, script: &str) -> String {
                let d = self.dir.display();
                script
                    .replace(STATE_ROOT, &format!("{d}/var/lib/agenticdesktop"))
                    .replace("/etc/", &format!("{d}/etc/"))
            }

            fn run(&self, script: &str, args: &[&str]) -> Output {
                Command::new(tool("bash"))
                    .arg("-c")
                    .arg(self.confine(script))
                    .arg("agenticdesktop")
                    .args(args)
                    .env_clear()
                    .env("PATH", &self.bin)
                    .env("HOME", &self.home)
                    .output()
                    .unwrap()
            }

            fn root(&self) -> PathBuf {
                let uid =
                    String::from_utf8(Command::new(tool("id")).arg("-u").output().unwrap().stdout)
                        .unwrap();
                self.dir.join("var/lib/agenticdesktop").join(uid.trim())
            }

            fn read(&self, rel: &str) -> String {
                std::fs::read_to_string(self.dir.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
            }
        }

        fn out(o: &Output) -> String {
            String::from_utf8_lossy(&o.stdout).into_owned()
        }

        #[test]
        fn isolating_writes_the_guest_files_once_and_nothing_in_the_home() {
            let sb = Sandbox::new("gsh-isolate");
            let first = sb.run(&isolate_script(), &[]);
            assert!(
                first.status.success(),
                "{}",
                String::from_utf8_lossy(&first.stderr)
            );
            assert!(parse_isolation(&out(&first)), "{}", out(&first));
            let uid = sb
                .root()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let root = sb.root();

            let conf = sb.read(&format!(
                "etc/containers/storage.rootless.conf.d/{uid}/50-agenticdesktop.conf"
            ));
            assert!(
                conf.contains(&format!(
                    "graphroot = \"{}/containers/storage\"",
                    root.display()
                )),
                "{conf}"
            );
            assert_eq!(
                sb.read(&format!("var/lib/agenticdesktop/{uid}/podman.env")),
                format!(
                    "XDG_CONFIG_HOME={0}/config\nXDG_DATA_HOME={0}/data\n",
                    root.display()
                )
            );
            let env = sb.read(&format!("var/lib/agenticdesktop/{uid}/openshell.env"));
            for want in [
                format!("XDG_CONFIG_HOME={}/config", root.display()),
                format!("XDG_STATE_HOME={}/state", root.display()),
                format!(
                    "OPENSHELL_LOCAL_TLS_DIR={}/state/openshell/tls",
                    root.display()
                ),
            ] {
                assert!(env.contains(&want), "{env}");
            }
            let unit =
                sb.read("etc/systemd/user/openshell-gateway.service.d/50-agenticdesktop.conf");
            assert!(unit.contains("\nStateDirectory=\n"), "{unit}");
            assert!(unit.contains("\nReadWritePaths=/"), "{unit}");
            assert!(unit.contains("EnvironmentFile=-"), "{unit}");
            assert!(unit.contains("/%U/openshell.env"), "{unit}");
            let unit = sb.read("etc/systemd/user/podman.service.d/50-agenticdesktop.conf");
            assert!(unit.contains("/%U/podman.env"), "{unit}");
            let conf = sb.dir.join("etc/agenticdesktop/podman-service.conf");
            assert!(
                unit.contains(&format!(
                    "\nEnvironment=CONTAINERS_CONF_OVERRIDE={}\n",
                    conf.display()
                )),
                "{unit}"
            );
            assert_eq!(
                sb.read("etc/agenticdesktop/podman-service.conf"),
                podman_service_conf()
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&root).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o700);
            }
            // The home directory is untouched.
            assert_eq!(std::fs::read_dir(&sb.home).unwrap().count(), 0);

            // Idempotent: a second run changes nothing and says so.
            let second = sb.run(&isolate_script(), &[]);
            assert!(second.status.success());
            assert!(!parse_isolation(&out(&second)), "{}", out(&second));
            assert!(out(&second).contains("isolation=same"));
            std::fs::remove_dir_all(&sb.dir).unwrap();
        }

        #[test]
        fn the_user_gets_subordinate_ids_once_and_others_ranges_are_left_alone() {
            let sb = Sandbox::new("gsh-subid");
            let etc = sb.dir.join("etc");
            std::fs::create_dir_all(&etc).unwrap();
            std::fs::write(etc.join("subuid"), "other:100000:65536\n").unwrap();
            let first = sb.run(&isolate_script(), &[]);
            assert!(
                first.status.success(),
                "{}",
                String::from_utf8_lossy(&first.stderr)
            );
            assert!(parse_isolation(&out(&first)), "a new range restarts podman");
            let user = String::from_utf8_lossy(&sb.run("id -un", &[]).stdout)
                .trim()
                .to_string();
            let uid = std::fs::read_to_string(etc.join("subuid")).unwrap();
            assert!(uid.starts_with("other:100000:65536\n"), "{uid}");
            assert!(uid.contains(&format!("{user}:165536:65536\n")), "{uid}");
            let gid = std::fs::read_to_string(etc.join("subgid")).unwrap();
            assert!(gid.contains(&format!("{user}:100000:65536\n")), "{gid}");
            // Once: a second run adds nothing.
            let second = sb.run(&isolate_script(), &[]);
            assert!(!parse_isolation(&out(&second)), "{}", out(&second));
            assert_eq!(std::fs::read_to_string(etc.join("subuid")).unwrap(), uid);
            std::fs::remove_dir_all(&sb.dir).unwrap();
        }

        #[test]
        fn the_boot_drop_ins_are_written_once_and_say_when_they_apply() {
            let sb = Sandbox::new("gsh-faststop");
            let first = sb.run(&isolate_script(), &[]);
            assert!(first.status.success());
            assert!(parse_next_boot(&out(&first)), "{}", out(&first));
            for manager in ["system", "user"] {
                let conf = sb.read(&format!(
                    "etc/systemd/{manager}.conf.d/10-agenticdesktop-fast-stop.conf"
                ));
                assert!(
                    conf.contains("\n[Manager]\nDefaultTimeoutStopSec=8s\n"),
                    "{conf}"
                );
                assert!(conf.contains("next guest boot"), "{conf}");
            }
            // The user manager of this uid reads units from the guest's config
            // dir only, and that directory exists.
            let uid = sb
                .root()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let unit = sb.read(&format!(
                "etc/systemd/system/user@{uid}.service.d/50-agenticdesktop.conf"
            ));
            assert!(
                unit.contains(&format!(
                    "\n[Service]\nEnvironment=XDG_CONFIG_HOME={}/config\n",
                    sb.root().display()
                )),
                "{unit}"
            );
            assert!(sb.root().join("config").is_dir());
            assert!(!unit.contains(&sb.home.display().to_string()));
            // Idempotent: nothing is rewritten the second time.
            let path = sb.dir.join(format!(
                "etc/systemd/system/user@{uid}.service.d/50-agenticdesktop.conf"
            ));
            let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            let second = sb.run(&isolate_script(), &[]);
            assert!(!parse_next_boot(&out(&second)), "{}", out(&second));
            assert!(out(&second).contains("next_boot=same"));
            assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), stamp);
            // A drop-in that differs is rewritten, and that is not an isolation
            // change (running units are not restarted for it).
            std::fs::write(&path, "[Service]\nEnvironment=XDG_CONFIG_HOME=/home/x\n").unwrap();
            let third = sb.run(&isolate_script(), &[]);
            assert!(parse_next_boot(&out(&third)));
            assert!(!parse_isolation(&out(&third)), "{}", out(&third));
            assert!(
                std::fs::read_to_string(&path)
                    .unwrap()
                    .contains("/config\n")
            );
            // Nothing in the home.
            assert_eq!(std::fs::read_dir(&sb.home).unwrap().count(), 0);
            std::fs::remove_dir_all(&sb.dir).unwrap();
        }

        #[test]
        fn a_changed_drop_in_is_rewritten_and_reported() {
            let sb = Sandbox::new("gsh-rewrite");
            assert!(sb.run(&isolate_script(), &[]).status.success());
            let uid = sb
                .root()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let podman_env = sb
                .dir
                .join(format!("var/lib/agenticdesktop/{uid}/podman.env"));
            std::fs::write(&podman_env, "XDG_DATA_HOME=/elsewhere\n").unwrap();
            let again = sb.run(&isolate_script(), &[]);
            assert!(parse_isolation(&out(&again)));
            assert!(
                std::fs::read_to_string(&podman_env)
                    .unwrap()
                    .contains("/data\n")
            );
            // A VM provisioned by an earlier version has the drop-in without the override.
            let conf = sb.dir.join("etc/agenticdesktop/podman-service.conf");
            std::fs::remove_file(&conf).unwrap();
            std::fs::write(
                sb.dir
                    .join("etc/systemd/user/podman.service.d/50-agenticdesktop.conf"),
                "[Service]\nEnvironmentFile=-/x/%U/podman.env\n",
            )
            .unwrap();
            let upgraded = sb.run(&isolate_script(), &[]);
            assert!(parse_isolation(&out(&upgraded)), "{}", out(&upgraded));
            assert!(conf.is_file());
            std::fs::remove_dir_all(&sb.dir).unwrap();
        }

        #[test]
        fn podman_never_reads_its_config_from_the_shared_home() {
            let sb = Sandbox::new("gsh-podman-config");
            let host = sb.home.join(".config/containers");
            std::fs::create_dir_all(&host).unwrap();
            std::fs::write(
                host.join("storage.conf"),
                "[storage]\ngraphroot=\"/host\"\n",
            )
            .unwrap();
            crate::files::write_script(
                sb.bin.join("podman"),
                "#!/bin/sh\necho \"config=$XDG_CONFIG_HOME data=$XDG_DATA_HOME\"\n",
            );
            assert!(sb.run(&isolate_script(), &[]).status.success());
            let argv = tool_argv("podman", &[]);
            let o = sb.run(argv[2].to_str().unwrap(), &[]);
            let root = sb.root();
            let text = out(&o);
            assert!(
                text.contains(&format!("config={}/config ", root.display())),
                "{text}"
            );
            assert!(
                text.contains(&format!("data={}/data", root.display())),
                "{text}"
            );
            std::fs::remove_dir_all(&sb.dir).unwrap();
        }

        #[test]
        fn the_passthrough_gets_the_guest_environment_and_verbatim_arguments() {
            let sb = Sandbox::new("gsh-passthrough");
            crate::files::write_script(
                sb.bin.join("openshell"),
                "#!/bin/sh\necho \"config=$XDG_CONFIG_HOME state=$XDG_STATE_HOME tls=$OPENSHELL_LOCAL_TLS_DIR\"\nfor a in \"$@\"; do echo \"arg=[$a]\"; done\n",
            );
            let args = [
                OsString::from("sandbox"),
                "a b".into(),
                "$HOME".into(),
                "".into(),
            ];
            let argv = tool_argv("openshell", &args);
            let run = |sb: &Sandbox| {
                sb.run(
                    argv[2].to_str().unwrap(),
                    &argv[3..]
                        .iter()
                        .map(|a| a.to_str().unwrap())
                        .collect::<Vec<_>>(),
                )
            };

            // Not provisioned: refuses instead of using the home.
            let o = run(&sb);
            assert!(!o.status.success());
            assert!(String::from_utf8_lossy(&o.stderr).contains("not set up"));
            assert!(out(&o).is_empty());

            assert!(sb.run(&isolate_script(), &[]).status.success());
            let o = run(&sb);
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            let text = out(&o);
            let root = sb.root();
            assert!(
                text.contains(&format!("config={}/config ", root.display())),
                "{text}"
            );
            assert!(
                text.contains(&format!("tls={}/state/openshell/tls", root.display())),
                "{text}"
            );
            for a in ["sandbox", "a b", "$HOME", ""] {
                assert!(text.contains(&format!("arg=[{a}]")), "{text}");
            }
            std::fs::remove_dir_all(&sb.dir).unwrap();
        }
    }
}
