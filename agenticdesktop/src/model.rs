//! What the app knows: the VM as `vmmbox ps --json` reports it, the lifecycle
//! state, and the status of the podman and OpenShell integrations.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// One element of `vmmbox ps -a --json`; every field has a default, so added or missing keys still parse.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct VmInfo {
    pub name: String,
    pub image: String,
    pub distro: String,
    pub version: String,
    pub arch: String,
    pub status: String,
    pub pid: Option<u32>,
    pub started_at: Option<u64>,
    pub ssh_host: String,
    pub ssh_port: Option<u16>,
    pub user: String,
    pub uid: u32,
    pub gid: u32,
    pub guest_home: String,
    pub host_home: String,
    pub home_shared: bool,
    pub key: String,
    pub known_hosts: String,
    pub cpus: Option<u32>,
    pub memory_bytes: Option<u64>,
}

/// How to reach the guest over ssh.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub uid: u32,
    pub key: PathBuf,
    pub known_hosts: PathBuf,
}

impl Target {
    /// The rootless podman API socket in the guest.
    pub fn podman_socket(&self) -> String {
        format!("/run/user/{}/podman/podman.sock", self.uid)
    }
}

impl VmInfo {
    pub fn is_running(&self) -> bool {
        self.status == "running" && self.ssh_port.is_some()
    }

    pub fn target(&self) -> Option<Target> {
        if !self.is_running() || self.key.is_empty() {
            return None;
        }
        Some(Target {
            host: if self.ssh_host.is_empty() {
                "127.0.0.1".into()
            } else {
                self.ssh_host.clone()
            },
            port: self.ssh_port?,
            user: self.user.clone(),
            uid: self.uid,
            key: PathBuf::from(&self.key),
            known_hosts: PathBuf::from(&self.known_hosts),
        })
    }

    /// Identifies one boot: a new pid or port is a VM someone restarted.
    pub fn boot_id(&self) -> (Option<u32>, Option<u16>, Option<u64>) {
        (self.pid, self.ssh_port, self.started_at)
    }
}

pub fn parse_ps(json: &str) -> Result<Vec<VmInfo>, String> {
    serde_json::from_str(json.trim())
        .map_err(|e| format!("unexpected `vmmbox ps --json` output: {e}"))
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Looking at what vmmbox has.
    Checking,
    Pulling,
    Starting,
    /// The cloud image is downloading the full OS in the background (old image only).
    Staging,
    Configuring,
    Ready,
    ShuttingDown,
    Stopped,
    Error(String),
}

impl State {
    /// The name `status --json` and the status file use.
    pub fn code(&self) -> &'static str {
        match self {
            State::Checking => "checking",
            State::Pulling => "pulling",
            State::Starting => "starting",
            State::Staging => "staging",
            State::Configuring => "configuring",
            State::Ready => "ready",
            State::ShuttingDown => "shutting_down",
            State::Stopped => "stopped",
            State::Error(_) => "error",
        }
    }

    pub fn label(&self) -> String {
        match self {
            State::Checking => "Checking the VM".into(),
            State::Pulling => "Pulling image".into(),
            State::Starting => "Starting".into(),
            State::Staging => "Staging the full OS (first run only)".into(),
            State::Configuring => "Configuring".into(),
            State::Ready => "Ready".into(),
            State::ShuttingDown => "Shutting down...".into(),
            State::Stopped => "Stopped".into(),
            State::Error(reason) => format!("Error: {}", one_line(reason)),
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            State::Error(r) => Some(r),
            _ => None,
        }
    }
}

/// `label (detail)`, or the label alone.
pub fn with_detail(label: &str, detail: &str) -> String {
    if detail.is_empty() {
        label.to_string()
    } else {
        format!("{label} ({detail})")
    }
}

/// The first non-empty line of `text`, cut to a length a menu can show.
pub fn one_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("unknown error");
    if line.chars().count() > 110 {
        let cut: String = line.chars().take(107).collect();
        format!("{cut}...")
    } else {
        line.to_string()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct PodmanStatus {
    /// The forwarded unix socket on the host (unix hosts), and whether it is up.
    pub socket: Option<String>,
    pub socket_up: bool,
    /// The guest's podman API answered the last `_ping`: `None` until asked, and again when the VM changed.
    pub answering: Option<bool>,
    /// Why it did not, when it did not.
    pub answer_reason: String,
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct OpenShellStatus {
    /// `https://127.0.0.1:<port>` on the host.
    pub endpoint: Option<String>,
    pub forward_up: bool,
    /// The gateway user unit answers in the guest.
    pub gateway: bool,
    pub note: String,
}

/// How the last power off of the VM went (`agenticdesktop status`).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct LastStop {
    /// From the request to the VM being off (or giving up), in tenths of a second.
    pub seconds: f64,
    /// The guest did not power off in the graceful window and QEMU was ended.
    pub forced: bool,
    /// The VM is off. False when even the forced stop did not end QEMU.
    pub off: bool,
    /// Why it was forced, or why it failed; empty for a plain power off.
    pub reason: String,
    /// Unix seconds when it finished.
    pub at: u64,
}

impl LastStop {
    /// The one line `status` shows for it.
    pub fn line(&self) -> String {
        if !self.off {
            format!(
                "the VM could not be powered off ({} s): {}",
                crate::poweroff::secs(self.seconds),
                self.reason
            )
        } else if self.forced {
            format!(
                "forced after {} s ({}); the VM's next boot recovers from a crash-consistent disk",
                crate::poweroff::secs(self.seconds),
                self.reason
            )
        } else {
            format!("powered off in {} s", crate::poweroff::secs(self.seconds))
        }
    }
}

/// How the last start went: milliseconds since the start of the cycle (the request, for a restart),
/// each set once the phase was reached. Every field is optional so older readers and writers agree.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct StartTiming {
    /// `cold` (no VM yet), `warm` (a stopped VM), `adopted` (a running VM), `legacy` (the staged old image).
    pub kind: String,
    /// A restart's power off, when this start followed one.
    pub power_off_ms: Option<u64>,
    /// vmmbox said what exists.
    pub vm_found_ms: Option<u64>,
    /// The image (and the QEMU bundle) were downloaded: only when this start had to pull.
    pub pulled_ms: Option<u64>,
    /// The VM runs (vmmbox started it and the guest let it log in).
    pub vm_up_ms: Option<u64>,
    /// `provision.sh` ran in the guest (desktop image only).
    pub provisioned_ms: Option<u64>,
    /// The first ssh connection to the guest is up (a forwarder's end is bound).
    pub ssh_ok_ms: Option<u64>,
    /// Both forwarders are bound.
    pub forwarders_ready_ms: Option<u64>,
    /// podman answered `_ping` through the forwarded socket.
    pub podman_answers_ms: Option<u64>,
    /// The gateway answered through the forwarded port.
    pub gateway_answers_ms: Option<u64>,
    /// Ready was published.
    pub ready_ms: Option<u64>,
}

/// A download in progress: bytes so far, and of how many when that is known.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Progress {
    pub done: u64,
    pub total: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub state: State,
    pub detail: String,
    pub progress: Option<Progress>,
    pub vm: Option<VmInfo>,
    pub podman: PodmanStatus,
    pub openshell: OpenShellStatus,
    /// Restarts the engine has begun: lets `agenticdesktop restart` tell its own restart from an earlier Ready.
    pub restarts: u64,
    /// The last power off, this run's or the one before it.
    pub last_stop: Option<LastStop>,
    /// The phases of the last start that reached Ready.
    pub timing: Option<StartTiming>,
}

impl Snapshot {
    pub fn new() -> Self {
        Self {
            state: State::Checking,
            detail: String::new(),
            progress: None,
            vm: None,
            podman: PodmanStatus::default(),
            openshell: OpenShellStatus::default(),
            restarts: 0,
            last_stop: None,
            timing: None,
        }
    }
}

impl Default for Snapshot {
    fn default() -> Self {
        Self::new()
    }
}

/// What the running app writes for `agenticdesktop status`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct StatusFile {
    pub pid: u32,
    pub updated: u64,
    pub state: String,
    pub label: String,
    pub reason: Option<String>,
    pub detail: String,
    pub progress: Option<Progress>,
    pub vm: Option<VmInfo>,
    pub podman: PodmanStatus,
    pub openshell: OpenShellStatus,
    pub restarts: u64,
    pub last_stop: Option<LastStop>,
    pub timing: Option<StartTiming>,
}

impl StatusFile {
    pub fn from_snapshot(s: &Snapshot, updated: u64) -> Self {
        Self {
            pid: std::process::id(),
            updated,
            state: s.state.code().into(),
            label: s.state.label(),
            reason: s.state.reason().map(String::from),
            detail: s.detail.clone(),
            progress: s.progress.clone(),
            vm: s.vm.clone(),
            podman: s.podman.clone(),
            openshell: s.openshell.clone(),
            restarts: s.restarts,
            last_stop: s.last_stop.clone(),
            timing: s.timing.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PS: &str = r#"[{"name":"agenticlinux","image":"agenticlinux:base","distro":"agenticlinux","version":"base","arch":"x86_64","status":"running","pid":4242,"started_at":1700000000,"ssh_host":"127.0.0.1","ssh_port":40022,"user":"eric","uid":1000,"gid":1000,"guest_home":"/home/eric","host_home":"/home/eric","home_shared":true,"key":"/v/vms/agenticlinux/id_ed25519","known_hosts":"/v/vms/agenticlinux/known_hosts","cpus":8,"memory_bytes":8589934592,"disk_bytes":34359738368,"disk_used_bytes":1,"future_key":true}]"#;

    #[test]
    fn ps_json_parses_and_ignores_new_keys() {
        let vms = parse_ps(PS).unwrap();
        assert_eq!(vms.len(), 1);
        let vm = &vms[0];
        assert!(vm.is_running());
        assert_eq!(vm.uid, 1000);
        let t = vm.target().unwrap();
        assert_eq!(t.port, 40022);
        assert_eq!(t.podman_socket(), "/run/user/1000/podman/podman.sock");
    }

    #[test]
    fn a_stopped_vm_has_no_target() {
        let json = r#"[{"name":"agenticlinux","image":"agenticlinux:base","status":"stopped","pid":null,"ssh_port":null,"key":"/k"}]"#;
        let vm = &parse_ps(json).unwrap()[0];
        assert!(!vm.is_running());
        assert!(vm.target().is_none());
        assert_eq!(parse_ps("[]").unwrap(), vec![]);
        assert!(parse_ps("not json").is_err());
    }

    #[test]
    fn labels_and_codes() {
        assert_eq!(State::Pulling.label(), "Pulling image");
        assert_eq!(State::ShuttingDown.label(), "Shutting down...");
        assert_eq!(State::Error("boom\nmore".into()).label(), "Error: boom");
        assert_eq!(State::Error("x".into()).code(), "error");
        assert_eq!(one_line("   \n"), "unknown error");
        assert!(one_line(&"a".repeat(300)).ends_with("..."));
    }

    #[test]
    fn the_status_file_round_trips() {
        let mut s = Snapshot::new();
        s.state = State::Error("no kvm".into());
        let file = StatusFile::from_snapshot(&s, 5);
        let json = serde_json::to_string(&file).unwrap();
        let back: StatusFile = serde_json::from_str(&json).unwrap();
        assert_eq!(back, file);
        assert_eq!(back.reason.as_deref(), Some("no kvm"));
    }
}
