//! The real binary against a fake vmmbox shell script: boot, staging then restart, and that every Quit path calls `vmmbox stop` once and exits only after it returns.
//! Each daemon is held by a [`Daemon`] guard that kills it on drop and has its own deadline, so none outlives its test.

#![cfg(unix)]

mod common;

use agenticdesktop::files::{STATE_DIR_ENV, account};
use common::script;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_agenticdesktop");

/// How long a daemon of these tests lives at most, on its own.
const DAEMON_DEADLINE_SECS: &str = "120";

/// A fake vmmbox with state in $FAKE_DIR; files there change it: `hang-ps`, `ps-delay`, `stop-noop`, `podman-down`, `provision-missing`, `stop-hang`, `real-qemu`.
/// `stop` takes two seconds; the first boot is followed by a stop and a second boot.
const FAKE_VMMBOX: &str = r##"#!/bin/sh
PATH=/usr/bin:/bin
d=$FAKE_DIR
alive() { case "$(ps -o stat= -p "$1" 2>/dev/null)" in ""|Z*) return 1 ;; esac; return 0; }
case "$3" in
bash) echo "$1 $2 bash" >> "$d/calls" ;;
sh) tool=${5##*exec }; tool=${tool%% *}; img=$2; shift 6; echo "run $img $tool $*" >> "$d/calls"; exit 0 ;;
*) echo "$*" >> "$d/calls" ;;
esac
case "$1" in
ps)
  [ -f "$d/hang-ps" ] && exec sleep 300
  [ -f "$d/ps-delay" ] && sleep "$(cat "$d/ps-delay")"
  if [ -f "$d/exists" ]; then
    if [ -f "$d/running" ] && { [ ! -f "$d/real-qemu" ] || alive "$(cat "$d/pid")"; }; then st=running; port=$(cat "$d/port"); pid=$(cat "$d/pid"); else st=stopped; port=null; pid=null; fi
    img=$(cat "$d/image" 2>/dev/null || echo agenticlinux:base)
    printf '[{"name":"agenticlinux","image":"'"$img"'","status":"%s","pid":%s,"started_at":1700000000,"ssh_host":"127.0.0.1","ssh_port":%s,"user":"eric","uid":1000,"gid":1000,"guest_home":"/home/eric","host_home":"/Users/eric","home_shared":true,"key":"%s/key","known_hosts":"%s/known_hosts"}]\n' "$st" "$pid" "$port" "$d" "$d"
  else
    echo '[]'
  fi ;;
run)
  img=$2
  case "$img" in *:*) ;; *) img=$img:base ;; esac
  shift 2
  if [ $# -eq 0 ]; then
    echo "$img" > "$d/image"
    echo "Starting agenticlinux: 4 CPUs" >&2
    [ -f "$d/boot-delay" ] && sleep "$(cat "$d/boot-delay")"
    n=$(cat "$d/boots" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "$d/boots"
    echo $((41000+n)) > "$d/port"
    if [ -f "$d/real-qemu" ]; then
      "$d/qemu-fake" </dev/null >/dev/null 2>&1 &
      echo $! > "$d/pid"
    else
      echo $((5000+n)) > "$d/pid"
    fi
    touch "$d/exists" "$d/running"
    [ -f "$d/staged" ] && touch "$d/full"
    exit 0
  fi
  script=$*
  case "$script" in
  *agenticdesktop:probe*)
    if [ -f "$d/full" ]; then
      echo os=full
      echo stage_active=inactive
      echo 'bootc={"status":{"staged":null}}'
    else
      touch "$d/staged"
      echo os=cloud
      echo stage_active=inactive
      echo 'bootc={"status":{"staged":{"image":{"image":{"image":"x"}}}}}'
    fi ;;
  *agenticdesktop:provision*)
    if [ -f "$d/provision-missing" ]; then echo "/usr/lib/agenticdesktop/provision.sh does not exist in the VM" >&2; exit 127; fi
    printf 'isolation=same\nnext_boot=same\nstate=/var/lib/agenticdesktop/1000\n' ;;
  *agenticdesktop:ping*)
    if [ -f "$d/podman-down" ]; then echo "curl: (52) Empty reply from server" >&2; exit 1; fi
    echo ping=ok ;;
  *agenticdesktop:gateway*)
    echo gateway=ok ;;
  *agenticdesktop:certs*)
    printf '@@file ca.crt\nCA\n@@file tls.crt\nCRT\n@@file tls.key\nKEY\n' ;;
  esac
  exit 0 ;;
stop)
  [ -f "$d/stop-hang" ] && exec sleep 300
  sleep 2
  [ -f "$d/stop-noop" ] && { echo "agenticlinux stopped"; exit 0; }
  [ -f "$d/real-qemu" ] && kill -9 "$(cat "$d/pid")" 2>/dev/null
  rm -f "$d/running"
  touch "$d/stop-done"
  echo "agenticlinux stopped" ;;
esac
"##;

struct Rig {
    dir: PathBuf,
    /// `AGENTICDESKTOP_IMAGE` for the daemon and the commands; the old staged image unless a test says otherwise.
    image: &'static str,
    /// The power-off budget in milliseconds, for the daemon and the commands.
    stop_budget_ms: Option<u64>,
}

impl Rig {
    /// The private directory of the state files.
    fn state_dir(&self) -> PathBuf {
        self.dir.join("run/agenticdesktop")
    }

    /// A state file of this account: `suffix` is `.log`, `-status.json`, ...
    fn state_file(&self, suffix: &str) -> PathBuf {
        self.state_dir()
            .join(format!("agenticdesktop-{}{suffix}", account()))
    }

    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("agenticdesktop-it-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tmp")).unwrap();
        std::fs::create_dir_all(dir.join("run")).unwrap();
        let vmmbox = dir.join("vmmbox");
        script(&vmmbox, FAKE_VMMBOX);
        Rig {
            dir,
            image: "agenticlinux",
            stop_budget_ms: None,
        }
    }

    /// A rig on the desktop image: no staging, no second boot.
    fn desktop(name: &str) -> Self {
        let mut rig = Rig::new(name);
        rig.image = "agenticlinux:desktop";
        rig
    }

    /// The fake QEMU of `real-qemu` mode: ends at SIGTERM unless told to ignore it.
    #[cfg(target_os = "linux")]
    fn fake_qemu(&self, ignore_term: bool) {
        let trap = if ignore_term { "trap '' TERM\n" } else { "" };
        let p = self.dir.join("qemu-fake");
        script(&p, &format!("#!/bin/sh\n{trap}while :; do sleep 1; done\n"));
        std::fs::write(self.dir.join("real-qemu"), "").unwrap();
    }

    /// Whether the fake QEMU is alive (a zombie is not).
    #[cfg(target_os = "linux")]
    fn qemu_alive(&self) -> bool {
        let Some(pid) = std::fs::read_to_string(self.dir.join("pid"))
            .ok()
            .and_then(|p| p.trim().parse::<u32>().ok())
        else {
            return false;
        };
        std::fs::read_to_string(format!("/proc/{pid}/status")).is_ok_and(|s| {
            !s.lines()
                .any(|l| l.starts_with("State:") && l.contains('Z'))
        })
    }

    fn log(&self) -> String {
        std::fs::read_dir(self.state_dir())
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().ends_with(".log"))
            .and_then(|e| std::fs::read_to_string(e.path()).ok())
            .unwrap_or_default()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(EXE);
        cmd.args(args)
            .env("FAKE_DIR", &self.dir)
            .env("AGENTICDESKTOP_VMMBOX", self.dir.join("vmmbox"))
            .env("AGENTICDESKTOP_SSH", "none")
            .env("TMPDIR", self.dir.join("tmp"))
            .env("HOME", &self.dir)
            .env(STATE_DIR_ENV, self.state_dir())
            .env("AGENTICDESKTOP_TEST_EXIT_AFTER_SECS", DAEMON_DEADLINE_SECS)
            .env_remove("AGENTICDESKTOP_TEST_STOP_BUDGET_MS")
            .env("AGENTICDESKTOP_IMAGE", self.image);
        if self.image.is_empty() {
            cmd.env_remove("AGENTICDESKTOP_IMAGE");
        }
        if let Some(ms) = self.stop_budget_ms {
            cmd.env("AGENTICDESKTOP_TEST_STOP_BUDGET_MS", ms.to_string());
        }
        cmd
    }

    fn daemon(&self) -> Daemon {
        let log = std::fs::File::create(self.dir.join("daemon.stderr")).unwrap();
        let child = self
            .command(&["daemon"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        Daemon::new(child)
    }

    fn status_json(&self) -> serde_json::Value {
        let out = self.command(&["status", "--json"]).output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or(serde_json::Value::Null)
    }

    fn wait_state(&self, want: &str) {
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            if self.status_json()["state"] == want {
                return;
            }
            assert!(
                Instant::now() < end,
                "never {want}: {}
{}
daemon stderr:
{}",
                self.status_json(),
                self.calls(),
                std::fs::read_to_string(self.dir.join("daemon.stderr")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Waits until the daemon has asked the fake vmmbox to boot (held by `boot-delay`), so it is in one of `NOT_READY`.
    /// Waiting for one particular state would race.
    fn wait_booting(&self) {
        let end = Instant::now() + Duration::from_secs(30);
        while self.boot_calls() == 0 {
            assert!(Instant::now() < end, "never booting: {}", self.calls());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn boot_calls(&self) -> usize {
        self.calls()
            .lines()
            .filter(|l| l.trim() == "run agenticlinux")
            .count()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default()
    }

    fn count(&self, word: &str) -> usize {
        self.calls()
            .lines()
            .filter(|l| l.split_whitespace().next() == Some(word))
            .count()
    }

    fn has(&self, file: &str) -> bool {
        Path::new(&self.dir.join(file)).exists()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let pid = std::fs::read_to_string(self.dir.join("pid"))
            .ok()
            .and_then(|p| p.trim().parse::<i32>().ok())
            .filter(|_| self.dir.join("real-qemu").exists());
        if let Some(pid) = pid {
            // SAFETY: signalling the fake QEMU this rig started.
            unsafe {
                libc::kill(pid, 9);
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A daemon of a test; dropping it sends SIGTERM, then SIGKILL after `GRACE`.
struct Daemon {
    child: Child,
    grace: Duration,
}

impl Daemon {
    fn new(child: Child) -> Self {
        Daemon {
            child,
            grace: GRACE,
        }
    }
}

const GRACE: Duration = Duration::from_secs(20);

/// The states a daemon is in from its start until the VM is up.
const NOT_READY: [&str; 3] = ["checking", "pulling", "starting"];
/// Their labels, as `status` prints them.
const NOT_READY_LABELS: [&str; 3] = ["Checking the VM", "Pulling image", "Starting"];

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_some() {
            return;
        }
        signal(&self.child, 15);
        let end = Instant::now() + self.grace;
        while Instant::now() < end {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_exit(child: &mut Child, limit: Duration) -> std::process::ExitStatus {
    let end = Instant::now() + limit;
    loop {
        if let Some(s) = child.try_wait().unwrap() {
            return s;
        }
        if Instant::now() > end {
            let _ = child.kill();
            panic!("the daemon did not exit");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn signal(child: &Child, sig: i32) {
    // SAFETY: signalling a child process we spawned and still own.
    unsafe {
        libc::kill(child.id() as i32, sig);
    }
}

fn quit_by_signal(name: &str, sig: i32) {
    let rig = Rig::new(name);
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    assert_eq!(rig.count("stop"), 1, "{}", rig.calls());
    let boots = rig
        .calls()
        .lines()
        .filter(|l| l.trim() == "run agenticlinux")
        .count();
    assert_eq!(boots, 2, "{}", rig.calls());
    let vm = rig.status_json()["vm"].clone();
    assert_eq!(vm["status"], "running");

    let before = rig.count("stop");
    signal(&daemon.child, sig);
    // `vmmbox stop` takes two seconds: the daemon and VM must stay up until it returns.
    let end = Instant::now() + Duration::from_secs(20);
    while rig.count("stop") == before {
        assert!(Instant::now() < end, "no vmmbox stop: {}", rig.calls());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        daemon.child.try_wait().unwrap().is_none(),
        "exited before vmmbox stop returned"
    );
    let status = wait_exit(&mut daemon.child, Duration::from_secs(30));
    assert!(status.success(), "{status:?}");
    assert!(rig.has("stop-done"));
    assert!(!rig.has("running"), "the VM was powered off");
    assert_eq!(rig.count("stop") - before, 1, "{}", rig.calls());
}

#[test]
fn sigterm_powers_the_vm_off_cleanly_and_exits_after() {
    quit_by_signal("term", 15);
}

#[test]
fn sigint_does_the_same() {
    quit_by_signal("int", 2);
}

#[test]
fn sighup_does_the_same() {
    quit_by_signal("hup", 1);
}

#[test]
fn stop_tells_the_running_daemon_which_powers_the_vm_off() {
    let rig = Rig::new("stopcmd");
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    let before = rig.count("stop");
    let out = rig.command(&["stop"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(rig.has("stop-done"));
    assert_eq!(rig.count("stop") - before, 1, "{}", rig.calls());
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(10)).success());
}

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path).unwrap().mode() & 0o777
}

/// The state files live alone in one private directory, and `stop` reaches the daemon through it.
#[test]
fn the_state_files_are_in_one_private_dir_and_stop_reaches_the_daemon() {
    let rig = Rig::new("statedir");
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    let state = rig.state_dir();
    assert_eq!(mode(&state), 0o700, "{}", state.display());
    assert_eq!(
        std::fs::metadata(&state).unwrap().uid(),
        rig.dir.metadata().unwrap().uid()
    );
    let mut names: Vec<String> = std::fs::read_dir(&state)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let want = ["-last-stop.json", "-status.json", ".lock", ".log"].map(|s| {
        rig.state_file(s)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    });
    assert_eq!(
        names, want,
        "the log, the lock, the status and the last stop"
    );
    assert_eq!(std::fs::read_dir(rig.dir.join("run")).unwrap().count(), 1);
    let before = rig.count("stop");
    let out = rig.command(&["stop"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(rig.has("stop-done"));
    assert_eq!(rig.count("stop") - before, 1, "{}", rig.calls());
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(10)).success());
}

/// Files are named by the account, not by `USER`.
#[test]
fn another_user_variable_reaches_the_same_daemon() {
    let rig = Rig::new("userenv");
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    let out = rig
        .command(&["status", "--json"])
        .env("USER", "someone-else")
        .env("USERNAME", "someone-else")
        .output()
        .unwrap();
    let status: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["state"], "ready", "{status}");
    let out = rig
        .command(&["stop"])
        .env("USER", "someone-else")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(10)).success());
}

/// A command file that is not a regular file of the user is not obeyed, and is removed.
#[test]
fn a_planted_command_file_does_not_quit_the_daemon() {
    let rig = Rig::new("planted");
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    let planted = rig.dir.join("quit-me");
    std::fs::write(&planted, "quit").unwrap();
    let command = rig.state_file("-quit");
    std::os::unix::fs::symlink(&planted, &command).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while command.symlink_metadata().is_ok() {
        assert!(Instant::now() < end, "the planted file was never looked at");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(1000));
    assert!(
        daemon.child.try_wait().unwrap().is_none(),
        "the daemon quit"
    );
    assert!(rig.has("running"), "the VM was powered off");
    assert_eq!(rig.status_json()["state"], "ready");
    assert!(planted.exists());
    let out = rig.command(&["stop"]).output().unwrap();
    assert!(out.status.success());
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(10)).success());
}

/// A state directory others can open, or a symlink in its place, is refused and the daemon does not start.
#[test]
fn a_daemon_refuses_a_state_dir_that_is_not_private() {
    let rig = Rig::new("hostile");
    let state = rig.state_dir();
    std::fs::create_dir(&state).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = rig.command(&["daemon"]).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("no group or other permissions"), "{err}");
    assert!(err.contains(&state.display().to_string()), "{err}");
    assert_eq!(rig.calls(), "", "no VM was touched");
    assert_eq!(std::fs::read_dir(rig.dir.join("tmp")).unwrap().count(), 0);

    std::fs::remove_dir(&state).unwrap();
    let elsewhere = rig.dir.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &state).unwrap();
    let out = rig.command(&["daemon"]).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("not a real directory"), "{err}");
    assert_eq!(rig.calls(), "");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn stop_without_an_app_runs_vmmbox_stop() {
    let rig = Rig::new("stopalone");
    std::fs::write(rig.dir.join("exists"), "").unwrap();
    std::fs::write(rig.dir.join("running"), "").unwrap();
    let out = rig.command(&["stop"]).output().unwrap();
    assert!(out.status.success());
    assert_eq!(rig.count("stop"), 1);
    assert!(!rig.has("running"));
}

#[test]
fn a_second_daemon_is_refused_and_an_adopted_vm_is_not_booted() {
    let rig = Rig::new("adopt");
    for f in ["exists", "running", "staged", "full"] {
        std::fs::write(rig.dir.join(f), "").unwrap();
    }
    std::fs::write(rig.dir.join("port"), "41999").unwrap();
    std::fs::write(rig.dir.join("pid"), "4242").unwrap();
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    assert!(
        !rig.calls().lines().any(|l| l.trim() == "run agenticlinux"),
        "adopted, not booted: {}",
        rig.calls()
    );
    let second = rig.command(&["daemon"]).output().unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("already running"));
    rig.command(&["stop"]).output().unwrap();
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(10)).success());
}

#[test]
fn passthrough_runs_the_tool_in_the_vm() {
    let rig = Rig::new("pass");
    let out = rig.command(&["podman", "ps", "-a"]).output().unwrap();
    assert!(out.status.success());
    assert!(
        rig.calls().contains("run agenticlinux podman ps -a"),
        "{}",
        rig.calls()
    );
    rig.command(&["openshell", "--version"]).output().unwrap();
    assert!(rig.calls().contains("run agenticlinux openshell --version"));
    rig.command(&["shell"]).output().unwrap();
    assert!(rig.calls().contains("run agenticlinux bash"));
}

#[test]
fn an_old_vm_is_reached_through_the_image_it_was_made_from_with_the_default_setting() {
    // No `AGENTICDESKTOP_IMAGE`: the default is the desktop image, but this VM is a base one.
    let mut rig = Rig::new("pass-old");
    rig.image = "";
    std::fs::write(rig.dir.join("exists"), "").unwrap();
    std::fs::write(rig.dir.join("image"), "agenticlinux:base\n").unwrap();
    let out = rig.command(&["podman", "ps"]).output().unwrap();
    assert!(out.status.success());
    assert!(
        rig.calls().contains("run agenticlinux:base podman ps"),
        "{}",
        rig.calls()
    );
    // With no VM the default is the desktop image.
    let rig = {
        let mut r = Rig::new("pass-new");
        r.image = "";
        r
    };
    rig.command(&["openshell", "--version"]).output().unwrap();
    assert!(
        rig.calls()
            .contains("run agenticlinux:desktop openshell --version"),
        "{}",
        rig.calls()
    );
}

#[test]
fn version_and_status_work_without_a_vm() {
    let rig = Rig::new("version");
    let out = rig.command(&["--version"]).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("agenticdesktop {}", env!("CARGO_PKG_VERSION"))
    );
    let out = rig.command(&["status"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("not running"), "{text}");
    assert!(text.contains("no VM yet"), "{text}");
}

/// The daemon's deadline ends it through the normal Quit path.
#[test]
fn a_daemon_ends_itself_at_its_deadline() {
    if !cfg!(debug_assertions) {
        return;
    }
    let rig = Rig::new("deadline");
    let log = std::fs::File::create(rig.dir.join("daemon.stderr")).unwrap();
    let mut cmd = rig.command(&["daemon"]);
    cmd.env("AGENTICDESKTOP_TEST_EXIT_AFTER_SECS", "10")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    let mut daemon = Daemon::new(cmd.spawn().unwrap());
    rig.wait_state("ready");
    let status = wait_exit(&mut daemon.child, Duration::from_secs(30));
    assert!(status.success(), "{status:?}");
    assert!(rig.has("stop-done"));
    assert!(!rig.has("running"));
    let stderr = std::fs::read_to_string(rig.dir.join("daemon.stderr")).unwrap();
    assert!(stderr.contains("test deadline of 10 s reached"), "{stderr}");
}

/// The guard kills a daemon that ignores SIGTERM, also on a panic.
#[test]
fn the_guard_kills_a_daemon_that_is_still_there_when_the_test_panics() {
    let rig = Rig::new("guard");
    let mut cmd = Command::new("/bin/sh");
    // Ignores SIGTERM, like a daemon stuck in `vmmbox stop`.
    let ready = rig.dir.join("trapped");
    let script = format!(
        "trap '' TERM; touch {}; i=0; while [ $i -lt 120 ]; do sleep 1; i=$((i+1)); done",
        ready.display()
    );
    cmd.args(["-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd.spawn().unwrap();
    let pid = child.id();
    let end = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        assert!(Instant::now() < end, "the stand-in never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let started = Instant::now();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut guard = Daemon::new(child);
        guard.grace = Duration::from_secs(2);
        panic!("the test failed");
    }));
    assert!(outcome.is_err());
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "SIGKILL only after the grace"
    );
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists() || !alive(pid),
        "the process {pid} survived its guard"
    );
    drop(rig);
}

fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 && !is_zombie(pid) }
}

fn is_zombie(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z "))
}

/// Ready only when the guest's podman answers; until then the state is Configuring.
#[test]
fn ready_waits_for_podman_and_status_says_so() {
    let rig = Rig::new("podman-health");
    std::fs::write(rig.dir.join("podman-down"), "").unwrap();
    let mut daemon = rig.daemon();
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        let v = rig.status_json();
        if v["state"] == "configuring" && v["detail"] == "waiting for podman" {
            assert_eq!(v["podman"]["answering"], false, "{v}");
            break;
        }
        assert!(
            Instant::now() < end,
            "never waiting for podman: {v}\n{}",
            rig.calls()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let text = rig.command(&["status"]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("Configuring (waiting for podman)"), "{text}");
    assert!(
        text.contains("podman: not answering (curl: (52) Empty reply from server)"),
        "{text}"
    );
    std::fs::remove_file(rig.dir.join("podman-down")).unwrap();
    rig.wait_state("ready");
    let v = rig.status_json();
    assert_eq!(v["podman"]["answering"], true, "{v}");
    let text = rig.command(&["status"]).output().unwrap();
    assert!(String::from_utf8_lossy(&text.stdout).contains("podman: answering"));
    rig.command(&["stop"]).output().unwrap();
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(30)).success());
}

/// `status` works while the VM is starting, and says what a plain `podman` and `openshell` are.
#[test]
fn status_works_while_the_vm_is_starting() {
    let rig = Rig::new("clients");
    std::fs::write(rig.dir.join("boot-delay"), "6").unwrap();
    let mut daemon = rig.daemon();
    rig.wait_booting();
    let out = rig.command(&["status", "--json"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let state = v["state"].as_str().unwrap_or_default();
    assert!(NOT_READY.contains(&state), "{v}");
    assert!(v["podman"].get("client").is_none(), "{v}");
    assert_eq!(v["launchers"]["podman"]["installed"], true, "{v}");
    let text = rig.command(&["status"]).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix("State:"))
        .unwrap_or_default()
        .trim();
    assert!(
        NOT_READY_LABELS.iter().any(|l| line.starts_with(l)),
        "{text}"
    );
    assert!(text.contains("plain podman: launcher"), "{text}");
    assert!(text.contains("plain openshell: launcher"), "{text}");
    rig.command(&["stop"]).output().unwrap();
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(30)).success());
}

fn boots(rig: &Rig) -> usize {
    rig.boot_calls()
}

/// Runs `agenticdesktop stop` when dropped, for a daemon started by `start`.
struct StopOnDrop<'a>(&'a Rig);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        let _ = self.0.command(&["stop"]).output();
    }
}

/// A `vmmbox ps` that never returns must not make Quit hang.
#[test]
fn quit_powers_the_vm_off_even_when_vmmbox_ps_hangs() {
    let rig = Rig::new("hungps");
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    std::fs::write(rig.dir.join("hang-ps"), "").unwrap();
    let before = rig.count("ps");
    let end = Instant::now() + Duration::from_secs(30);
    while rig.count("ps") == before {
        assert!(Instant::now() < end, "no ps: {}", rig.calls());
        std::thread::sleep(Duration::from_millis(20));
    }
    let stops = rig.count("stop");
    signal(&daemon.child, 15);
    let status = wait_exit(&mut daemon.child, Duration::from_secs(30));
    assert!(status.success(), "{status:?}");
    assert!(rig.has("stop-done"));
    assert!(!rig.has("running"), "the VM was powered off");
    assert_eq!(rig.count("stop") - stops, 1, "{}", rig.calls());
}

/// `stop` says "stopped" only when the VM is off.
#[test]
fn stop_does_not_report_success_when_the_vm_is_still_running() {
    let rig = Rig::new("stopliar");
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    std::fs::write(rig.dir.join("stop-noop"), "").unwrap();
    let out = rig.command(&["stop"]).output().unwrap();
    assert!(!out.status.success(), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("still running"), "{err}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("stopped"));
    assert!(rig.has("running"));
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(10)).success());
}

/// `restart` must not take the Ready from before its request, even when the engine takes the request late.
#[test]
fn restart_waits_for_the_restart_and_not_for_an_earlier_ready() {
    let rig = Rig::new("restartack");
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    assert_eq!(boots(&rig), 2, "{}", rig.calls());
    // The engine's next check of the VM takes a few seconds.
    std::fs::write(rig.dir.join("ps-delay"), "4").unwrap();
    let before = rig.count("ps");
    let end = Instant::now() + Duration::from_secs(30);
    while rig.count("ps") == before {
        assert!(Instant::now() < end, "no ps: {}", rig.calls());
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::remove_file(rig.dir.join("ps-delay")).unwrap();
    let out = rig.command(&["restart"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        boots(&rig),
        3,
        "restart returned before the restart: {}",
        rig.calls()
    );
    assert_eq!(rig.status_json()["state"], "ready");
    rig.command(&["stop"]).output().unwrap();
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(10)).success());
}

/// `start` with a daemon running that is not Ready yet waits for it.
#[test]
fn start_waits_for_a_daemon_that_is_still_starting() {
    let rig = Rig::new("startheld");
    std::fs::write(rig.dir.join("boot-delay"), "2").unwrap();
    let mut daemon = rig.daemon();
    rig.wait_booting();
    let out = rig.command(&["start"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(rig.status_json()["state"], "ready");
    rig.command(&["stop"]).output().unwrap();
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(10)).success());
}

/// A daemon that died without cleaning up leaves a status file: `start` waits for the one it started.
#[test]
fn start_does_not_believe_the_status_file_a_dead_daemon_left() {
    let rig = Rig::new("stalestart");
    let state = rig.state_dir();
    std::fs::create_dir(&state).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut gone = Command::new("true").spawn().unwrap();
    gone.wait().unwrap();
    std::fs::write(
        rig.state_file("-status.json"),
        format!(r#"{{"pid":{},"state":"ready","label":"Ready"}}"#, gone.id()),
    )
    .unwrap();
    let _stop = StopOnDrop(&rig);
    let out = rig.command(&["start"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(boots(&rig), 2, "{}", rig.calls());
    assert!(rig.has("running") && rig.has("full"));
    assert_eq!(rig.status_json()["state"], "ready");
}

/// The power off stays under its budget even when the guest never goes, and the log and `status` say it was forced.
#[cfg(target_os = "linux")]
#[test]
fn a_guest_that_never_powers_off_is_cut_off_inside_the_budget() {
    let mut rig = Rig::new("forced");
    rig.stop_budget_ms = Some(6000);
    rig.fake_qemu(false);
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    assert!(rig.qemu_alive());
    std::fs::write(rig.dir.join("stop-hang"), "").unwrap();
    let started = Instant::now();
    let out = rig.command(&["stop"]).output().unwrap();
    let took = started.elapsed();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(took >= Duration::from_secs(3), "{took:?}");
    assert!(took < Duration::from_secs(9), "{took:?}");
    assert!(!rig.qemu_alive(), "QEMU was ended");
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(10)).success());
    let log = rig.log();
    assert!(
        log.contains("VM did not power off in 3 s, stopped it forcibly after"),
        "{log}"
    );
    assert!(
        log.contains("(reason: vmmbox stop did not return in 3 s"),
        "{log}"
    );
    let v = rig.status_json();
    assert_eq!(v["stopped_forced"], true, "{v}");
    let secs = v["last_stop_seconds"].as_f64().unwrap();
    assert!((3.0..6.5).contains(&secs), "{secs}");
    assert_eq!(v["last_stop"]["off"], true);
    let text =
        String::from_utf8_lossy(&rig.command(&["status"]).output().unwrap().stdout).into_owned();
    assert!(text.contains("Last stop: forced after"), "{text}");
}

/// A QEMU that ignores SIGTERM is killed.
#[cfg(target_os = "linux")]
#[test]
fn a_qemu_that_ignores_sigterm_is_killed_inside_the_budget() {
    let mut rig = Rig::new("forced-kill");
    rig.stop_budget_ms = Some(6000);
    rig.fake_qemu(true);
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    std::fs::write(rig.dir.join("stop-hang"), "").unwrap();
    let started = Instant::now();
    let status = {
        signal(&daemon.child, 15);
        wait_exit(&mut daemon.child, Duration::from_secs(15))
    };
    let took = started.elapsed();
    assert!(status.success(), "{status:?}");
    // 3 s for the guest, 1 s for SIGTERM to be ignored, then SIGKILL.
    assert!(took >= Duration::from_secs(4), "{took:?}");
    assert!(took < Duration::from_secs(9), "{took:?}");
    assert!(!rig.qemu_alive(), "QEMU was killed");
    let log = rig.log();
    assert!(log.contains("SIGKILL"), "{log}");
    assert!(log.contains("QEMU ignored SIGTERM"), "{log}");
    assert_eq!(rig.status_json()["stopped_forced"], true);
}

/// A process that is not a zombie.
#[cfg(target_os = "linux")]
fn process_alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/status")).is_ok_and(|s| {
        !s.lines()
            .any(|l| l.starts_with("State:") && l.contains('Z'))
    })
}

/// A helper process of a test: ended when dropped.
#[cfg(target_os = "linux")]
struct Helper(Child);

#[cfg(target_os = "linux")]
impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
impl Rig {
    /// A process called `name` that ignores SIGTERM, and a `vm.json` recording it as the VM's virtio-fs server.
    fn record_server(&self, name: &str) -> Helper {
        let bin = self.dir.join("helpers");
        std::fs::create_dir_all(&bin).unwrap();
        let p = bin.join(name);
        script(
            &p,
            "#!/bin/sh\ntrap '' TERM\n: > ready\nwhile :; do sleep 1; done\n",
        );
        let child = Command::new(&p)
            .current_dir(&bin)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Until its trap is set, SIGTERM would end it.
        let end = Instant::now() + Duration::from_secs(5);
        while !bin.join("ready").exists() {
            assert!(Instant::now() < end, "{name} never ready");
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::write(
            self.dir.join("vm.json"),
            format!(r#"{{"name":"agenticlinux","fsd_pid":{}}}"#, child.id()),
        )
        .unwrap();
        Helper(child)
    }
}

/// After a forced stop the virtio-fs server is gone within the budget (SIGKILL if it ignores SIGTERM) and the log says so.
#[cfg(target_os = "linux")]
#[test]
fn a_forced_stop_leaves_no_virtio_fs_server_behind() {
    let mut rig = Rig::new("forced-fsd");
    rig.stop_budget_ms = Some(6000);
    rig.fake_qemu(false);
    let fsd = rig.record_server("virtiofsd");
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    assert!(process_alive(fsd.0.id()));
    std::fs::write(rig.dir.join("stop-hang"), "").unwrap();
    let started = Instant::now();
    let out = rig.command(&["stop"]).output().unwrap();
    let took = started.elapsed();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // 3 s for the guest, then QEMU, then 0.4 s + 0.2 s for the server: all inside 6 s.
    assert!(took >= Duration::from_millis(3600), "{took:?}");
    assert!(took < Duration::from_secs(6), "{took:?}");
    assert!(!rig.qemu_alive(), "QEMU was ended");
    assert!(!process_alive(fsd.0.id()), "the server was ended");
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(10)).success());
    let log = rig.log();
    assert!(log.contains("virtio-fs server"), "{log}");
    assert!(log.contains("SIGKILL"), "{log}");
    assert!(rig.status_json()["last_stop"]["off"] == true);
}

/// A recorded pid that is some other process now is never signalled.
#[cfg(target_os = "linux")]
#[test]
fn a_recorded_pid_that_is_not_a_virtio_fs_server_is_left_alone() {
    let mut rig = Rig::new("forced-notfsd");
    rig.stop_budget_ms = Some(6000);
    rig.fake_qemu(false);
    let other = rig.record_server("not-a-server");
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    std::fs::write(rig.dir.join("stop-hang"), "").unwrap();
    let out = rig.command(&["stop"]).output().unwrap();
    assert!(out.status.success());
    assert!(!rig.qemu_alive(), "QEMU was ended");
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(10)).success());
    assert!(process_alive(other.0.id()), "not ours to end");
}

/// A plain power off is not marked as forced, and says how long it took.
#[test]
fn a_guest_that_powers_off_is_not_forced_and_status_says_how_long() {
    let rig = Rig::new("plainstop");
    let mut daemon = rig.daemon();
    rig.wait_state("ready");
    let out = rig.command(&["stop"]).output().unwrap();
    assert!(out.status.success());
    assert!(wait_exit(&mut daemon.child, Duration::from_secs(10)).success());
    let v = rig.status_json();
    assert_eq!(v["stopped_forced"], false, "{v}");
    let secs = v["last_stop_seconds"].as_f64().unwrap();
    assert!((1.5..10.0).contains(&secs), "the fake takes 2 s: {secs}");
    assert!(rig.log().contains("VM stopped in 2"), "{}", rig.log());
}

/// `stop` with no app runs the same bounded power off, even if `stop` hangs.
#[cfg(target_os = "linux")]
#[test]
fn stop_without_an_app_is_bounded_too() {
    let mut rig = Rig::new("stopalone-hang");
    rig.stop_budget_ms = Some(4000);
    rig.fake_qemu(false);
    std::fs::write(rig.dir.join("exists"), "").unwrap();
    std::fs::write(rig.dir.join("running"), "").unwrap();
    let child = Command::new(rig.dir.join("qemu-fake"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::fs::write(rig.dir.join("pid"), child.id().to_string()).unwrap();
    std::fs::write(rig.dir.join("port"), "41001").unwrap();
    std::fs::write(rig.dir.join("stop-hang"), "").unwrap();
    let reaper = std::thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    });
    let started = Instant::now();
    let out = rig.command(&["stop"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
    reaper.join().unwrap();
    assert!(!rig.qemu_alive());
    assert!(String::from_utf8_lossy(&out.stdout).contains("stopped"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("stopped it forcibly"));
    assert_eq!(rig.status_json()["stopped_forced"], true);
}

#[test]
fn the_desktop_image_starts_without_staging_says_how_long_and_stops_without_a_guest_step() {
    let rig = Rig::desktop("desktop-fast");
    let started = Instant::now();
    let out = rig.command(&["start"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{stdout}{}", rig.calls());
    let line = stdout
        .lines()
        .find(|l| l.starts_with("Ready in "))
        .unwrap_or_else(|| panic!("no Ready line: {stdout}"));
    let secs: f64 = line
        .trim_start_matches("Ready in ")
        .trim_end_matches(" s")
        .parse()
        .unwrap();
    assert!(
        secs > 0.0 && secs <= started.elapsed().as_secs_f64() + 0.01,
        "{line}"
    );
    // One boot, no stop and second boot for staging, and no setup script.
    assert_eq!(rig.count("stop"), 0, "{}", rig.calls());
    assert_eq!(rig.boot_calls(), 0, "boots are `run agenticlinux:desktop`");
    let calls = rig.calls();
    assert_eq!(
        calls
            .lines()
            .filter(|l| *l == "run agenticlinux:desktop")
            .count(),
        1,
        "{calls}"
    );
    let scripts = calls.lines().filter(|l| l.ends_with(" bash")).count();
    assert!(
        (1..=3).contains(&scripts),
        "the provisioning, and at most the podman and gateway asks, run in the guest: {calls}"
    );
    let json = rig.status_json();
    assert_eq!(json["state"], "ready");
    let t = &json["timing"];
    assert_eq!(t["kind"], "cold");
    assert!(
        t["ready_ms"].as_u64().unwrap() >= t["provisioned_ms"].as_u64().unwrap()
            && t["provisioned_ms"].as_u64().unwrap() >= t["vm_up_ms"].as_u64().unwrap(),
        "{t}"
    );
    assert!(t["podman_answers_ms"].is_u64() && t["gateway_answers_ms"].is_u64());
    // The stop takes the fake's two seconds and runs no prepare step.
    let out = rig.command(&["stop"]).output().unwrap();
    assert!(out.status.success());
    assert!(
        !rig.calls().contains("agenticdesktop:prepare-stop"),
        "{}",
        rig.calls()
    );
}

/// An image without `provision.sh` is an error that names it, and nothing is forwarded or asked.
#[test]
fn a_desktop_vm_without_its_provision_script_is_an_error_that_says_so() {
    let rig = Rig::desktop("desktop-noprovision");
    std::fs::write(rig.dir.join("provision-missing"), "").unwrap();
    let daemon = rig.daemon();
    rig.wait_state("error");
    let v = rig.status_json();
    let why = v["reason"].as_str().unwrap_or_default();
    assert!(why.contains("provision.sh"), "{v}");
    let calls = rig.calls();
    assert!(
        !calls.contains("agenticdesktop:ping")
            && calls.lines().filter(|l| l.ends_with(" bash")).count() >= 1,
        "{calls}"
    );
    drop(daemon);
}
