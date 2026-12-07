//! The real binary started as `podman` and `openshell` (links to it, as `launchers
//! install` makes them) in front of fake host clients (shell scripts that print their
//! arguments), with a fake status file and instance lock standing in for the running app.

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
                "#!/bin/sh\necho \"ARGV: $*\"\necho \"LAUNCHER=${AGENTICDESKTOP_LAUNCHER-unset}\"\n",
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
        .env_remove("AGENTICDESKTOP_PODMAN")
        .env_remove("AGENTICDESKTOP_OPENSHELL")
        .env_remove("AGENTICDESKTOP_LAUNCHER")
        .env_remove("AGENTICDESKTOP_IMAGE")
        .env_remove("CONTAINER_HOST")
        .env_remove("CONTAINER_CONNECTION")
        .env_remove("OPENSHELL_GATEWAY");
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

#[test]
fn a_ready_app_gets_the_connection_first() {
    let mut rig = Rig::new("ready");
    rig.app("ready");
    let out = rig.launcher("podman").args(["ps", "-a"]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stdout.contains("ARGV: --connection agenticdesktop ps -a\n"),
        "{stdout}"
    );
    assert!(stdout.contains("LAUNCHER=1\n"), "{stdout}");
    assert_eq!(stderr, "");

    let out = rig
        .launcher("openshell")
        .args(["sandbox", "list"])
        .output()
        .unwrap();
    let (stdout, _) = text(&out);
    assert!(
        stdout.contains("ARGV: --gateway agenticdesktop sandbox list\n"),
        "{stdout}"
    );
}

#[test]
fn an_app_that_is_not_running_leaves_the_arguments_alone() {
    let rig = Rig::new("stopped");
    let out = rig.launcher("podman").args(["ps", "-a"]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("ARGV: ps -a\n"), "{stdout}");
    assert_eq!(
        stderr, "",
        "nothing is said when the app is simply not running"
    );
}

#[test]
fn a_stale_status_file_is_not_an_app() {
    let rig = Rig::new("stale");
    let files = rig.files();
    files.prepare().unwrap();
    let file = StatusFile {
        pid: std::process::id(),
        state: "ready".into(),
        ..Default::default()
    };
    files
        .write(&files.status(), &serde_json::to_vec(&file).unwrap())
        .unwrap();
    let out = rig.launcher("podman").arg("ps").output().unwrap();
    assert!(text(&out).0.contains("ARGV: ps\n"));
}

#[test]
fn an_app_that_is_not_ready_says_so_once_and_runs_the_local_client() {
    let mut rig = Rig::new("staging");
    rig.app("staging");
    let out = rig.launcher("podman").arg("ps").output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(stdout.contains("ARGV: ps\n"), "{stdout}");
    assert_eq!(
        stderr,
        "agenticdesktop: the VM is staging, using the local podman\n"
    );
}

#[test]
fn a_destination_the_user_chose_is_left_alone() {
    let mut rig = Rig::new("chosen");
    rig.app("ready");
    let out = rig
        .launcher("podman")
        .args(["--connection", "mine", "ps"])
        .output()
        .unwrap();
    assert!(text(&out).0.contains("ARGV: --connection mine ps\n"));

    let out = rig
        .launcher("podman")
        .arg("ps")
        .env("CONTAINER_HOST", "ssh://x")
        .output()
        .unwrap();
    assert!(text(&out).0.contains("ARGV: ps\n"));

    let out = rig
        .launcher("openshell")
        .arg("status")
        .env("OPENSHELL_GATEWAY", "mine")
        .output()
        .unwrap();
    assert!(text(&out).0.contains("ARGV: status\n"));

    let out = rig.launcher("podman").arg("--version").output().unwrap();
    assert!(text(&out).0.contains("ARGV: --version\n"));
}

#[test]
fn no_client_and_no_app_is_an_error_that_says_how_to_start() {
    let rig = Rig::new("nothing");
    for tool in ["podman", "openshell"] {
        let upper = format!("AGENTICDESKTOP_{}", tool.to_uppercase());
        let out = rig
            .launcher(tool)
            .arg("ps")
            .env(upper, "none")
            .output()
            .unwrap();
        let (stdout, stderr) = text(&out);
        assert_eq!(out.status.code(), Some(1), "{tool}");
        assert_eq!(stdout, "");
        assert!(stderr.contains("agenticdesktop is not running"), "{stderr}");
        assert!(
            stderr.contains("Start it from the tray, or run: agenticdesktop start"),
            "{stderr}"
        );
    }
}

#[test]
fn no_client_and_a_ready_app_runs_the_vms_own_tool() {
    let mut rig = Rig::new("vm");
    rig.app("ready");
    let out = rig
        .launcher("podman")
        .args(["ps", "-a"])
        .env("AGENTICDESKTOP_PODMAN", "none")
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stdout.starts_with("VMMBOX run agenticlinux sh -c "),
        "{stdout}"
    );
    assert!(stdout.contains("exec podman"), "{stdout}");
    assert!(
        stdout.trim_end().ends_with("agenticdesktop ps -a"),
        "{stdout}"
    );
}

#[test]
fn a_launcher_that_finds_itself_stops_instead_of_looping() {
    let mut rig = Rig::new("loop");
    rig.app("ready");
    // Named as the client, a launcher is run again and again until the guard ends it.
    let me = rig.dir.join("launchers/podman");
    let out = rig
        .launcher("podman")
        .arg("ps")
        .env("AGENTICDESKTOP_PODMAN", &me)
        .output()
        .unwrap();
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("launcher ran itself"), "{stderr}");
    assert!(stderr.contains("AGENTICDESKTOP_PODMAN"), "{stderr}");

    // And the variable a parent launcher left is what it counts.
    let out = rig
        .launcher("openshell")
        .arg("status")
        .env("AGENTICDESKTOP_LAUNCHER", "4")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).1.contains("launcher ran itself"));
    let out = rig
        .launcher("openshell")
        .arg("status")
        .env("AGENTICDESKTOP_LAUNCHER", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "a nested call is fine");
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
    let bin = rig.dir.join("home/.local/bin");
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

    // The installed launcher is the program under another name.
    let out = Command::new(bin.join("podman"))
        .arg("ps")
        .env(
            "PATH",
            format!("{}:{}", bin.display(), rig.dir.join("host").display()),
        )
        .env(STATE_DIR_ENV, rig.state_dir())
        .env_remove("AGENTICDESKTOP_PODMAN")
        .output()
        .unwrap();
    assert!(text(&out).0.contains("ARGV: ps\n"), "{:?}", text(&out));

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
