//! The real binary started as `podman` and `openshell` (links to it, as `launchers
//! install` makes them) in front of fake host clients (shell scripts that print their
//! arguments: they must never run), with a fake status file and instance lock standing in for
//! the running app.

#![cfg(unix)]

mod common;

use agenticdesktop::files::{STATE_DIR_ENV, StateFiles, account, private_file};
use agenticdesktop::model::StatusFile;
use common::script;
use std::fs::File;
use std::path::PathBuf;
use std::process::{Command, Output};

const EXE: &str = env!("CARGO_BIN_EXE_agenticdesktop");

struct Rig {
    dir: PathBuf,
    /// The lock an app holds while it runs.
    lock: Option<File>,
}

impl Rig {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "agenticdesktop-launcher-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["launchers", "host", "run"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for tool in ["podman", "openshell"] {
            std::os::unix::fs::symlink(EXE, dir.join("launchers").join(tool)).unwrap();
            script(
                &dir.join("host").join(tool),
                "#!/bin/sh\necho \"ARGV: $*\"\n",
            );
        }
        script(&dir.join("vmmbox"), "#!/bin/sh\necho \"VMMBOX $*\"\n");
        Rig { dir, lock: None }
    }

    fn state_dir(&self) -> PathBuf {
        self.dir.join("run/agenticdesktop")
    }

    fn files(&self) -> StateFiles {
        StateFiles::new(self.state_dir(), &account())
    }

    /// An app that runs and is in `state`.
    fn app(&mut self, state: &str) {
        let files = self.files();
        files.prepare().unwrap();
        let file = StatusFile {
            pid: std::process::id(),
            state: state.into(),
            ..Default::default()
        };
        files
            .write(&files.status(), &serde_json::to_vec(&file).unwrap())
            .unwrap();
        let held = private_file(&files.lock(), false).unwrap();
        held.try_lock().unwrap();
        self.lock = Some(held);
    }

    fn launcher(&self, tool: &str) -> Command {
        let mut cmd = Command::new(self.dir.join("launchers").join(tool));
        cmd.env(
            "PATH",
            format!(
                "{}:{}:/usr/bin:/bin",
                self.dir.join("launchers").display(),
                self.dir.join("host").display()
            ),
        )
        .env(STATE_DIR_ENV, self.state_dir())
        .env("HOME", &self.dir)
        .env("AGENTICDESKTOP_VMMBOX", self.dir.join("vmmbox"))
        .env("AGENTICDESKTOP_IMAGE", "agenticlinux");
        cmd
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn text(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// What a launcher ran, whichever tool it is: the VM's own (through vmmbox), never a host client.
fn runs_the_vms_tool(stdout: &str, tool: &str, args: &str) {
    assert!(
        stdout.starts_with("VMMBOX run agenticlinux sh -c "),
        "{stdout}"
    );
    assert!(stdout.contains(&format!("exec {tool}")), "{stdout}");
    assert!(
        stdout
            .trim_end()
            .ends_with(&format!("agenticdesktop {args}")),
        "{stdout}"
    );
    assert!(!stdout.contains("ARGV:"), "a host client ran: {stdout}");
}

#[test]
fn a_ready_app_runs_the_vms_own_tool_whatever_the_host_has() {
    let mut rig = Rig::new("ready");
    rig.app("ready");
    let out = rig.launcher("podman").args(["ps", "-a"]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    runs_the_vms_tool(&stdout, "podman", "ps -a");

    let out = rig
        .launcher("openshell")
        .args(["sandbox", "list"])
        .output()
        .unwrap();
    runs_the_vms_tool(&text(&out).0, "openshell", "sandbox list");

    // Nothing is inserted or left out: what the user typed is what the VM's tool gets.
    let out = rig
        .launcher("podman")
        .args(["--connection", "mine", "ps"])
        .env("CONTAINER_HOST", "ssh://x")
        .output()
        .unwrap();
    runs_the_vms_tool(&text(&out).0, "podman", "--connection mine ps");
    let out = rig.launcher("podman").arg("--version").output().unwrap();
    runs_the_vms_tool(&text(&out).0, "podman", "--version");
}

#[test]
fn without_a_ready_app_the_launcher_says_so_and_runs_nothing() {
    let mut staging = Rig::new("staging");
    staging.app("staging");
    let stopped = Rig::new("stopped");
    let stale = Rig::new("stale");
    {
        // A status file nobody holds the lock for is a dead app's.
        let files = stale.files();
        files.prepare().unwrap();
        let file = StatusFile {
            pid: std::process::id(),
            state: "ready".into(),
            ..Default::default()
        };
        files
            .write(&files.status(), &serde_json::to_vec(&file).unwrap())
            .unwrap();
    }
    for (rig, state) in [
        (&staging, "staging"),
        (&stopped, "stopped"),
        (&stale, "stopped"),
    ] {
        for tool in ["podman", "openshell"] {
            let out = rig.launcher(tool).arg("ps").output().unwrap();
            let (stdout, stderr) = text(&out);
            assert_eq!(out.status.code(), Some(1), "{tool} {state}");
            assert_eq!(stdout, "", "no client ran");
            assert!(
                stderr.contains(&format!("agenticdesktop is not running (state: {state})")),
                "{stderr}"
            );
            assert!(
                stderr.contains("Start it from the tray, or run: agenticdesktop start"),
                "{stderr}"
            );
        }
    }
}

#[test]
fn the_normal_command_line_is_unchanged() {
    let rig = Rig::new("normal");
    let out = Command::new(EXE).arg("--version").output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("agenticdesktop {}", env!("CARGO_PKG_VERSION"))
    );
    // A link under another name is just the program.
    let other = rig.dir.join("launchers/agenticdesktop-tray");
    std::os::unix::fs::symlink(EXE, &other).unwrap();
    let out = Command::new(&other).arg("--version").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("agenticdesktop "));
}

#[test]
fn launchers_install_makes_links_that_work_and_status_sees_them() {
    let rig = Rig::new("install");
    let bin = rig.dir.join("home/.local/share/agenticdesktop/bin");
    let run = |args: &[&str]| {
        Command::new(EXE)
            .args(args)
            .env("HOME", rig.dir.join("home"))
            .env("PATH", &bin)
            .output()
            .unwrap()
    };
    let out = run(&["launchers", "install"]);
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("podman: created"), "{stdout}");
    assert!(stdout.contains("openshell: created"), "{stdout}");
    let target = std::fs::read_link(bin.join("podman")).unwrap();
    assert_eq!(target, std::fs::canonicalize(EXE).unwrap());
    assert!(run(&["launchers", "install"]).status.success());
    let status = text(&run(&["launchers", "status"])).0;
    assert!(status.contains("podman: launcher (current)"), "{status}");

    // The installed launcher is the program under another name: with no app it says so.
    let out = Command::new(bin.join("podman"))
        .arg("ps")
        .env(STATE_DIR_ENV, rig.state_dir())
        .output()
        .unwrap();
    assert!(
        text(&out).1.contains("agenticdesktop is not running"),
        "{:?}",
        text(&out)
    );

    // A host's own podman in the way is refused, with exit 1.
    std::fs::remove_file(bin.join("openshell")).unwrap();
    std::fs::write(bin.join("openshell"), "real").unwrap();
    let out = run(&["launchers", "install"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        std::fs::read_to_string(bin.join("openshell")).unwrap(),
        "real"
    );
    let out = run(&["launchers", "remove"]);
    assert!(out.status.success());
    assert!(!bin.join("podman").exists());
    assert!(bin.join("openshell").exists());
}
