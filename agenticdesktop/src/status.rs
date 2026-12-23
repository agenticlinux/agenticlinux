//! `agenticdesktop status`: what the running app says (its status file) plus
//! what can be looked at fresh: vmmbox, the VM, the host's podman and openshell.

use crate::config::Config;
use crate::control::app_running;
use crate::driver::{Cancel, CliDriver, Driver, Error};
use crate::files::StateFiles;
use crate::launcher::Launchers;
use crate::model::{LastStop, OpenShellStatus, PodmanStatus, StatusFile, VmInfo};
use crate::view;
use serde_json::{Value, json};

#[derive(Debug, Default)]
pub struct Report {
    pub version: String,
    pub image: String,
    pub app_running: bool,
    pub live: Option<StatusFile>,
    pub vmmbox: Option<String>,
    pub vmmbox_problem: Option<String>,
    pub vm: Option<VmInfo>,
    /// How the last power off went, from this app or an earlier one's record.
    pub last_stop: Option<LastStop>,
    pub podman: PodmanStatus,
    pub openshell: OpenShellStatus,
    /// How a plain `podman` and `openshell` resolve (see `launcher.rs`).
    pub launchers: Option<Launchers>,
    pub log: String,
}

/// Whether an app holds the instance lock, and its status file (read only if so).
pub fn live(files: &StateFiles) -> (bool, Option<StatusFile>) {
    let running = app_running(files);
    let file = running
        .then(|| files.read(&files.status()).ok())
        .flatten()
        .and_then(|t| serde_json::from_str::<StatusFile>(&t).ok());
    (running, file)
}

pub fn collect(cfg: &Config) -> Report {
    let (app_running, live) = live(&cfg.files);
    let mut r = Report {
        version: env!("CARGO_PKG_VERSION").into(),
        image: cfg.image.clone(),
        app_running,
        log: cfg.files.log().display().to_string(),
        ..Default::default()
    };
    match crate::app::vmmbox_path() {
        Ok(path) => {
            r.vmmbox = Some(path.display().to_string());
            match CliDriver::new(path).ps(&Cancel::default()) {
                Ok(vms) => r.vm = vms.into_iter().find(|v| v.name == cfg.vm_name()),
                Err(Error::TooOld) => r.vmmbox_problem = Some(Error::TooOld.to_string()),
                Err(e) => r.vmmbox_problem = Some(e.to_string()),
            }
        }
        Err(e) => r.vmmbox_problem = Some(e),
    }
    if let Some(l) = &live {
        r.podman = l.podman.clone();
        r.openshell = l.openshell.clone();
    }
    r.last_stop = crate::poweroff::load(&cfg.files).or_else(|| live.as_ref()?.last_stop.clone());
    apply_probe(&mut r, &cfg.openshell_endpoint());
    r.launchers = Some(crate::launcher::collect_launchers());
    r.live = live;
    r
}

/// Fills in the gateway endpoint when the app's own record has none.
fn apply_probe(r: &mut Report, endpoint: &str) {
    r.openshell
        .endpoint
        .get_or_insert_with(|| endpoint.to_string());
}

/// The label, plus the rest of an Error reason below it.
fn error_lines(l: &crate::model::StatusFile) -> String {
    let rest: Vec<&str> = l
        .reason
        .as_deref()
        .unwrap_or("")
        .lines()
        .skip(1)
        .filter(|x| !x.trim().is_empty())
        .collect();
    if rest.is_empty() {
        l.label.clone()
    } else {
        format!("{}\n{}", l.label, rest.join("\n"))
    }
}

/// `podman: answering` or `podman: not answering (reason)` per the last `_ping`; nothing when no app runs.
pub fn podman_health_line(p: &PodmanStatus, app_running: bool) -> Option<String> {
    match p.answering {
        Some(true) => Some("podman: answering".into()),
        Some(false) if p.answer_reason.is_empty() => Some("podman: not answering".into()),
        Some(false) => Some(format!("podman: not answering ({})", p.answer_reason)),
        None if app_running => Some("podman: not checked yet".into()),
        None => None,
    }
}

fn state_line(r: &Report) -> String {
    match (&r.live, r.app_running) {
        (Some(l), _) if l.state == "error" => error_lines(l),
        (Some(l), _) => crate::model::with_detail(&l.label, &l.detail),
        (None, true) => "Starting".into(),
        (None, false) => "not running".into(),
    }
}

fn vm_line(r: &Report) -> String {
    match &r.vm {
        None => format!("no VM yet (`agenticdesktop start` creates {})", r.image),
        Some(vm) if vm.is_running() => format!(
            "{} ({}) running, ssh {}:{}",
            vm.name,
            vm.image,
            vm.ssh_host,
            vm.ssh_port.unwrap_or(0)
        ),
        Some(vm) => format!("{} ({}) stopped", vm.name, vm.image),
    }
}

pub fn render_text(r: &Report) -> String {
    let mut out = String::new();
    let mut put = |key: &str, value: String| {
        let mut lines = value.lines();
        out.push_str(&format!(
            "{:<10} {}\n",
            format!("{key}:"),
            lines.next().unwrap_or("")
        ));
        for l in lines {
            out.push_str(&format!("{:<10} {l}\n", ""));
        }
    };
    put("Version", format!("agenticdesktop {}", r.version));
    put(
        "App",
        match &r.live {
            Some(l) => format!("running (pid {})", l.pid),
            None if r.app_running => "running".into(),
            None => "not running".into(),
        },
    );
    put("State", state_line(r));
    put("VM", vm_line(r));
    if let Some(t) = r.live.as_ref().and_then(|l| l.timing.as_ref()) {
        put("Last start", crate::timeline::summary(t));
    }
    if let Some(last) = &r.last_stop {
        put("Last stop", last.line());
    }
    match (&r.vmmbox, &r.vmmbox_problem) {
        (Some(p), None) => put("vmmbox", p.clone()),
        (Some(p), Some(problem)) => put("vmmbox", format!("{p}: {problem}")),
        (None, problem) => put(
            "vmmbox",
            problem.clone().unwrap_or_else(|| "not found".into()),
        ),
    }
    if let Some(vm) = &r.vm {
        put(
            "Guest data",
            format!(
                "the VM's podman storage and OpenShell state are in {}/{} in the VM, not in the home directory it shares with this host",
                crate::guest::STATE_ROOT,
                vm.uid
            ),
        );
    }

    let p = &r.podman;
    let mut podman = Vec::new();
    if let Some(line) = podman_health_line(p, r.app_running) {
        podman.push(line);
    }
    if let Some(sock) = &p.socket {
        podman.push(format!(
            "socket {sock} ({})",
            if p.socket_up { "up" } else { "down" }
        ));
    }
    if let Some(text) = view::podman_copy_text(p).filter(|_| p.socket.is_some()) {
        podman.push(text);
    }
    if !p.note.is_empty() {
        podman.push(format!("note: {}", p.note));
    }
    if let Some(l) = &r.launchers {
        podman.push(format!("plain podman: {}", l.podman.plain));
    }
    put("Podman", podman.join("\n"));

    let o = &r.openshell;
    let mut shell = Vec::new();
    if let Some(endpoint) = &o.endpoint {
        shell.push(format!(
            "gateway {endpoint} (forward {})",
            if o.forward_up { "up" } else { "down" }
        ));
    }
    if !o.note.is_empty() {
        shell.push(format!("note: {}", o.note));
    }
    if let Some(l) = &r.launchers {
        shell.push(format!("plain openshell: {}", l.openshell.plain));
    }
    put("OpenShell", shell.join("\n"));
    put("Log", r.log.clone());
    out
}

pub fn to_json(r: &Report) -> Value {
    let (state, label, reason, detail) = match &r.live {
        Some(l) => (
            l.state.clone(),
            l.label.clone(),
            l.reason.clone(),
            l.detail.clone(),
        ),
        None if r.app_running => ("starting".into(), "Starting".into(), None, String::new()),
        None => (
            "not_running".into(),
            "not running".into(),
            None,
            String::new(),
        ),
    };
    json!({
        "version": r.version,
        "image": r.image,
        "app": { "running": r.app_running, "pid": r.live.as_ref().map(|l| l.pid) },
        "state": state,
        "label": label,
        "reason": reason,
        "detail": detail,
        "vmmbox": { "path": r.vmmbox, "problem": r.vmmbox_problem },
        "vm": r.vm,
        "stopped_forced": r.last_stop.as_ref().map(|l| l.forced),
        "last_stop_seconds": r.last_stop.as_ref().map(|l| l.seconds),
        "last_stop": r.last_stop,
        "timing": r.live.as_ref().and_then(|l| l.timing.clone()),
        "podman": r.podman,
        "openshell": r.openshell,
        "launchers": r.launchers,
        "log": r.log,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Snapshot, State};

    fn live() -> Report {
        let mut s = Snapshot::new();
        s.state = State::Ready;
        let mut file = StatusFile::from_snapshot(&s, 1);
        file.pid = 77;
        file.podman = PodmanStatus {
            socket: Some("/run/user/1000/agenticdesktop/podman.sock".into()),
            socket_up: true,
            ..Default::default()
        };
        file.openshell = OpenShellStatus {
            endpoint: Some("https://127.0.0.1:17671".into()),
            forward_up: true,
            gateway: true,
            ..Default::default()
        };
        Report {
            version: "1.2.3".into(),
            image: "agenticlinux".into(),
            app_running: true,
            podman: file.podman.clone(),
            openshell: file.openshell.clone(),
            live: Some(file),
            vmmbox: Some("/usr/bin/vmmbox".into()),
            log: "/tmp/agenticdesktop-e.log".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_ready_app_prints_the_docker_host_and_the_gateway() {
        let text = render_text(&live());
        assert!(text.contains("Version:"), "{text}");
        assert!(text.contains("agenticdesktop 1.2.3"));
        assert!(text.contains("running (pid 77)"));
        assert!(text.contains("State:     Ready"));
        assert!(text.contains("DOCKER_HOST=unix:///run/user/1000/agenticdesktop/podman.sock"));
        assert!(
            text.contains("gateway https://127.0.0.1:17671 (forward up)"),
            "{text}"
        );
        assert!(!text.contains('\u{2014}'));
    }

    #[test]
    fn status_says_whether_podman_answers() {
        let mut r = live();
        assert!(render_text(&r).contains("podman: not checked yet"));
        r.podman.answering = Some(true);
        let text = render_text(&r);
        assert!(text.contains("podman: answering\n"), "{text}");
        assert!(!text.contains("not answering"));
        let v = to_json(&r);
        assert_eq!(v["podman"]["answering"], true);
        assert_eq!(v["podman"]["answer_reason"], "");
        r.podman.answering = Some(false);
        r.podman.answer_reason = "curl: (52) Empty reply from server".into();
        let text = render_text(&r);
        assert!(
            text.contains("podman: not answering (curl: (52) Empty reply from server)"),
            "{text}"
        );
        let v = to_json(&r);
        assert_eq!(v["podman"]["answering"], false);
        assert_eq!(
            v["podman"]["answer_reason"],
            "curl: (52) Empty reply from server"
        );
        // Added fields only: the ones that were there are still there.
        assert_eq!(v["podman"]["socket_up"], true);
        assert_eq!(v["state"], "ready");
        // Not asked yet, with an app running; nothing without one.
        let p = PodmanStatus::default();
        assert_eq!(
            podman_health_line(&p, true).as_deref(),
            Some("podman: not checked yet")
        );
        assert_eq!(podman_health_line(&p, false), None);
    }

    #[test]
    fn an_error_shows_its_cause_lines_below_the_label() {
        let mut r = live();
        let mut s = Snapshot::new();
        s.state = State::Error(
            "podman is not answering in the VM after 90 s: stat /home/e/.config: no such file\nask: curl failed\npodman.service (journalctl --user -u podman.service -n 5):\n  stat /home/e/.config: no such file"
                .into(),
        );
        r.live = Some(StatusFile::from_snapshot(&s, 1));
        let text = render_text(&r);
        assert!(
            text.contains("State:     Error: podman is not answering in the VM after 90 s"),
            "{text}"
        );
        assert!(text.contains("\n           ask: curl failed\n"), "{text}");
        assert!(text.contains("podman.service (journalctl"), "{text}");
        assert!(
            to_json(&r)["reason"]
                .as_str()
                .unwrap()
                .contains("journalctl")
        );
    }

    #[test]
    fn the_guest_data_line_says_what_is_outside_the_shared_home() {
        let mut r = live();
        r.vm = Some(VmInfo {
            name: "agenticlinux".into(),
            uid: 1000,
            status: "running".into(),
            ssh_port: Some(1),
            ..Default::default()
        });
        let text = render_text(&r);
        assert!(text.contains("/var/lib/agenticdesktop/1000"), "{text}");
        assert!(!text.contains("Warning"), "{text}");
    }

    #[test]
    fn json_has_the_state_and_the_integrations() {
        let v = to_json(&live());
        assert_eq!(v["state"], "ready");
        assert_eq!(v["app"]["running"], true);
        assert_eq!(
            v["podman"]["socket"],
            "/run/user/1000/agenticdesktop/podman.sock"
        );
        assert_eq!(v["openshell"]["gateway"], true);
        let idle = to_json(&Report::default());
        assert_eq!(idle["state"], "not_running");
    }

    fn stopped(forced: bool) -> LastStop {
        LastStop {
            seconds: if forced { 31.2 } else { 2.4 },
            forced,
            off: true,
            reason: if forced {
                "vmmbox stop did not return in 15 s".into()
            } else {
                String::new()
            },
            at: 1_796_565_802,
        }
    }

    #[test]
    fn json_has_the_last_stop_as_new_fields_only() {
        let mut r = live();
        let before = to_json(&r);
        assert!(before["stopped_forced"].is_null());
        assert!(before["last_stop_seconds"].is_null());
        assert!(before["last_stop"].is_null());
        r.last_stop = Some(stopped(true));
        let v = to_json(&r);
        assert_eq!(v["stopped_forced"], true);
        assert_eq!(v["last_stop_seconds"], 31.2);
        assert_eq!(v["last_stop"]["forced"], true);
        assert_eq!(v["last_stop"]["off"], true);
        assert_eq!(
            v["last_stop"]["reason"],
            "vmmbox stop did not return in 15 s"
        );
        r.last_stop = Some(stopped(false));
        let v = to_json(&r);
        assert_eq!(v["stopped_forced"], false);
        assert_eq!(v["last_stop_seconds"], 2.4);
        // Every key that was there is still there, with its value.
        for key in [
            "version",
            "image",
            "app",
            "state",
            "label",
            "reason",
            "detail",
            "vmmbox",
            "vm",
            "podman",
            "openshell",
            "launchers",
            "log",
        ] {
            assert!(v.get(key).is_some(), "{key}");
            assert_eq!(v[key], before[key], "{key}");
        }
    }

    #[test]
    fn the_text_says_how_the_last_power_off_went_on_one_line() {
        let mut r = live();
        assert!(!render_text(&r).contains("Last stop"));
        r.last_stop = Some(stopped(false));
        let text = render_text(&r);
        assert!(text.contains("Last stop: powered off in 2.4 s\n"), "{text}");
        r.last_stop = Some(stopped(true));
        let text = render_text(&r);
        let line = text.lines().find(|l| l.starts_with("Last stop:")).unwrap();
        assert!(line.contains("forced after 31.2 s"), "{line}");
        assert!(
            line.contains("vmmbox stop did not return in 15 s"),
            "{line}"
        );
        assert!(line.contains("crash-consistent"), "{line}");
        assert!(!line.contains("Error") && !line.contains('!'), "{line}");
        assert!(!text.contains('\u{2014}'));
        // Not part of the state: the state line is untouched.
        assert!(text.contains("State:     Ready"));
    }

    #[test]
    fn the_status_file_carries_the_last_stop() {
        let mut s = Snapshot::new();
        s.last_stop = Some(stopped(true));
        let file = StatusFile::from_snapshot(&s, 5);
        let back: StatusFile =
            serde_json::from_str(&serde_json::to_string(&file).unwrap()).unwrap();
        assert_eq!(back.last_stop, s.last_stop);
        // A status file from before this field still reads.
        let old: StatusFile = serde_json::from_str(r#"{"pid":1,"state":"ready"}"#).unwrap();
        assert_eq!(old.last_stop, None);
    }

    #[test]
    fn an_old_vmmbox_says_update() {
        let r = Report {
            vmmbox: Some("/v".into()),
            vmmbox_problem: Some(Error::TooOld.to_string()),
            ..Default::default()
        };
        assert!(render_text(&r).contains("update vmmbox"));
    }
}
