//! The VM driver: everything the app does to the VM goes through `Driver`, and
//! the real one only runs the `vmmbox` CLI (never QEMU or libvirt directly).

use crate::model::{VmInfo, parse_ps};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// No usable vmmbox; the message says how to get one.
    Missing(String),
    /// A vmmbox without `ps --json`.
    TooOld,
    Failed(String),
    /// Quit asked for the command to be abandoned.
    Cancelled,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Missing(m) | Error::Failed(m) => f.write_str(m),
            Error::TooOld => {
                f.write_str("this vmmbox is too old (it has no `ps --json`): update vmmbox")
            }
            Error::Cancelled => f.write_str("cancelled"),
        }
    }
}

/// Set by Quit (kills running commands, starts none) or, if made with
/// [`Cancel::until`], by the clock.
#[derive(Clone, Debug, Default)]
pub struct Cancel {
    flag: Arc<AtomicBool>,
    deadline: Option<Instant>,
    parent: Option<Arc<Cancel>>,
}

impl Cancel {
    /// Cancelled by itself when `deadline` has passed.
    pub fn until(deadline: Instant) -> Self {
        Self {
            flag: Arc::default(),
            deadline: Some(deadline),
            parent: None,
        }
    }

    /// Cancelled by itself, by `deadline`, or when `self` is cancelled.
    pub fn child_until(&self, deadline: Instant) -> Self {
        Self {
            parent: Some(Arc::new(self.clone())),
            ..Self::until(deadline)
        }
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
            || self.deadline.is_some_and(|d| Instant::now() >= d)
            || self.parent.as_ref().is_some_and(|p| p.is_cancelled())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == 0
    }

    /// Why a command failed: the last line it said on stderr, else its status.
    pub fn reason(&self) -> String {
        let said = self
            .stderr
            .split(['\n', '\r'])
            .map(str::trim)
            .rfind(|l| !l.is_empty());
        match said {
            Some(l) => l.strip_prefix("vmmbox: ").unwrap_or(l).to_string(),
            None => format!("exited with status {}", self.code),
        }
    }
}

pub trait Driver: Send + Sync {
    /// Every VM vmmbox has, running or not (`vmmbox ps -a --json`).
    fn ps(&self, cancel: &Cancel) -> Result<Vec<VmInfo>, Error>;
    /// `vmmbox run <image>`; `progress` gets each stderr line.
    fn boot(
        &self,
        image: &str,
        cancel: &Cancel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), Error>;
    /// `vmmbox run <image> <argv...>`, captured.
    fn exec(&self, image: &str, argv: &[&str], cancel: &Cancel) -> Result<Output, Error>;
    /// `exec` that also hands `on_line` each stderr line as it comes.
    fn exec_watched(
        &self,
        image: &str,
        argv: &[&str],
        cancel: &Cancel,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<Output, Error> {
        let _ = on_line;
        self.exec(image, argv, cancel)
    }
    /// `vmmbox stop <image>`: a graceful guest poweroff. Killed with `Err(Error::Cancelled)`
    /// when `cancel` is set, so pass a `Cancel::until`, not the engine's. A missing or stopped VM is not an error.
    fn stop(&self, image: &str, cancel: &Cancel) -> Result<(), Error>;
    /// Ends QEMU `pid` (SIGTERM, or SIGKILL if `hard`; the process tree on Windows),
    /// refusing a pid that is not a QEMU. Stands in for `vmmbox stop --force`, which needs 0.1.54 or later.
    fn terminate(&self, pid: u32, hard: bool) -> Result<(), Error>;
    /// The virtio-fs server pid vmmbox recorded (`fsd_pid` in the `vm.json` beside `key`);
    /// None when there is none, and on Windows.
    fn helper_pid(&self, key: &str) -> Option<u32>;
    /// Whether `pid` is a live virtio-fs server; an unreaped zombie is not.
    fn helper_running(&self, pid: u32) -> bool;
    /// SIGTERM, or SIGKILL if `hard`, to the virtio-fs server `pid`, refused if it is not one.
    fn terminate_helper(&self, pid: u32, hard: bool) -> Result<(), Error>;
    /// Whether vmmbox has `image` pulled already; `None` when that cannot be told.
    fn has_image(&self, image: &str) -> Option<bool> {
        crate::pull::present(image)
    }
}

/// `cmd.spawn()`, retried on ETXTBSY (a script just written, while another thread forks).
pub fn spawn(cmd: &mut Command) -> std::io::Result<std::process::Child> {
    let mut tries = 0;
    loop {
        match cmd.spawn() {
            Err(e) if e.raw_os_error() == Some(26) && tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(25));
            }
            other => return other,
        }
    }
}

/// How a command ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ending {
    Exited,
    /// Killed because `cancel` was set.
    Cancelled,
    /// Killed because it ran longer than its limit.
    TimedOut,
}

/// How long descendants' output is read after the command exits.
const DRAIN: Duration = Duration::from_millis(200);

/// How often a running command is looked at: tight for a short one (a `ps` takes milliseconds, and the
/// exit is noticed at the next look), looser the longer it runs.
fn poll_after(running: Duration) -> Duration {
    match running.as_millis() {
        0..500 => Duration::from_millis(1),
        500..5000 => Duration::from_millis(5),
        _ => Duration::from_millis(50),
    }
}

/// Runs `cmd` capturing output; stderr lines (ended by `\n` or `\r`) go to `on_line`.
/// Killed when `cancel` is set or after `limit`.
pub fn run_child(
    mut cmd: Command,
    cancel: &Cancel,
    limit: Option<Duration>,
    mut on_line: impl FnMut(&str),
) -> std::io::Result<(Output, Ending)> {
    if cancel.is_cancelled() {
        return Ok((Output::default(), Ending::Cancelled));
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn(&mut cmd)?;
    let (tx, rx) = mpsc::channel::<(bool, Vec<u8>)>();
    for (pipe, is_err) in [
        (
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
            false,
        ),
        (
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
            true,
        ),
    ] {
        if let Some(mut pipe) = pipe {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = pipe.read(&mut buf) {
                    if n == 0 || tx.send((is_err, buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
            });
        }
    }
    drop(tx);

    let started = Instant::now();
    let (mut out, mut err, mut line) = (Vec::new(), Vec::new(), Vec::new());
    let mut feed = |is_err: bool, chunk: Vec<u8>| {
        if !is_err {
            out.extend_from_slice(&chunk);
            return;
        }
        for &b in &chunk {
            err.push(b);
            if b == b'\n' || b == b'\r' {
                let text = String::from_utf8_lossy(&line).trim().to_string();
                if !text.is_empty() {
                    on_line(&text);
                }
                line.clear();
            } else {
                line.push(b);
            }
        }
    };
    let mut ending = Ending::Exited;
    let status = loop {
        let poll = poll_after(started.elapsed());
        match rx.recv_timeout(poll) {
            Ok((is_err, chunk)) => feed(is_err, chunk),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(poll),
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let cancelled = cancel.is_cancelled();
        if cancelled || limit.is_some_and(|l| started.elapsed() > l) {
            ending = if cancelled {
                Ending::Cancelled
            } else {
                Ending::TimedOut
            };
            let _ = child.kill();
            break child.wait()?;
        }
    };
    // A grandchild holding the pipes open (a VM's QEMU) must not hold us up: one deadline.
    let drain_end = Instant::now() + DRAIN;
    while let Some(left) = drain_end.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok((is_err, chunk)) => feed(is_err, chunk),
            Err(_) => break,
        }
    }
    if !line.is_empty() {
        let text = String::from_utf8_lossy(&line).trim().to_string();
        if !text.is_empty() {
            on_line(&text);
        }
    }
    let code = exit_code(status);
    Ok((
        Output {
            code,
            stdout: String::from_utf8_lossy(&out).into_owned(),
            stderr: String::from_utf8_lossy(&err).into_owned(),
        },
        ending,
    ))
}

pub fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    status.code().unwrap_or(255)
}

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// No console window for a child of the tray app on Windows.
#[cfg(windows)]
pub fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub fn no_window(_cmd: &mut Command) {}

/// `vmmbox ps` only reads state, so longer than this is hung.
const PS_LIMIT: Duration = Duration::from_secs(30);

/// The real driver: the `vmmbox` executable.
pub struct CliDriver {
    exe: PathBuf,
    ps_limit: Duration,
}

impl CliDriver {
    pub fn new(exe: PathBuf) -> Self {
        Self {
            exe,
            ps_limit: PS_LIMIT,
        }
    }

    #[cfg(all(test, unix))]
    fn with_ps_limit(mut self, ps: Duration) -> Self {
        self.ps_limit = ps;
        self
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.exe);
        no_window(&mut cmd);
        cmd
    }

    fn capture(
        &self,
        args: &[&str],
        cancel: &Cancel,
        limit: Option<Duration>,
        progress: &mut dyn FnMut(&str),
    ) -> Result<Output, Error> {
        let mut cmd = self.command();
        cmd.args(args);
        let (out, ending) = run_child(cmd, cancel, limit, progress)
            .map_err(|e| Error::Failed(format!("could not run {}: {e}", self.exe.display())))?;
        match ending {
            Ending::Exited => Ok(out),
            Ending::Cancelled => Err(Error::Cancelled),
            Ending::TimedOut => Err(Error::Failed(format!(
                "vmmbox {} did not return within {} s",
                args.first().copied().unwrap_or_default(),
                limit.unwrap_or_default().as_secs()
            ))),
        }
    }
}

/// An old vmmbox rejects `--json`.
fn rejects_json(out: &Output) -> bool {
    out.code != 0 && out.stderr.contains("--json")
}

impl Driver for CliDriver {
    fn ps(&self, cancel: &Cancel) -> Result<Vec<VmInfo>, Error> {
        let out = self.capture(
            &["ps", "-a", "--json"],
            cancel,
            Some(self.ps_limit),
            &mut |_| {},
        )?;
        if rejects_json(&out) {
            return Err(Error::TooOld);
        }
        if !out.ok() {
            return Err(Error::Failed(format!("vmmbox ps failed: {}", out.reason())));
        }
        parse_ps(&out.stdout).map_err(Error::Failed)
    }

    fn boot(
        &self,
        image: &str,
        cancel: &Cancel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), Error> {
        let out = self.capture(&["run", image], cancel, None, progress)?;
        if out.ok() {
            Ok(())
        } else {
            Err(Error::Failed(out.reason()))
        }
    }

    fn exec(&self, image: &str, argv: &[&str], cancel: &Cancel) -> Result<Output, Error> {
        self.exec_watched(image, argv, cancel, &mut |_| {})
    }

    fn exec_watched(
        &self,
        image: &str,
        argv: &[&str],
        cancel: &Cancel,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<Output, Error> {
        let mut args = vec!["run", image];
        args.extend_from_slice(argv);
        self.capture(&args, cancel, None, on_line)
    }

    fn stop(&self, image: &str, cancel: &Cancel) -> Result<(), Error> {
        let out = self.capture(&["stop", image], cancel, None, &mut |_| {})?;
        if out.ok() || out.stderr.contains("no VM named") {
            Ok(())
        } else {
            Err(Error::Failed(out.reason()))
        }
    }

    fn terminate(&self, pid: u32, hard: bool) -> Result<(), Error> {
        terminate_qemu(pid, hard)
    }

    fn helper_pid(&self, key: &str) -> Option<u32> {
        recorded_helper_pid(key)
    }

    fn helper_running(&self, pid: u32) -> bool {
        helper_alive(pid)
    }

    fn terminate_helper(&self, pid: u32, hard: bool) -> Result<(), Error> {
        terminate_virtiofsd(pid, hard)
    }
}

/// One field of `ps -p <pid>` (where there is no /proc), if the process exists.
#[cfg(unix)]
fn ps_field(pid: u32, field: &str) -> Option<String> {
    let out = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", field])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// The name of process `pid`, if there is one.
#[cfg(unix)]
fn process_name(pid: u32) -> Option<String> {
    match std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        Ok(name) => Some(name.trim().to_string()),
        Err(_) => ps_field(pid, "comm="),
    }
}

/// The command line of process `pid`, split into arguments.
#[cfg(unix)]
fn process_args(pid: u32) -> Vec<String> {
    if let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) {
        return raw
            .split(|b| *b == 0)
            .filter(|a| !a.is_empty())
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
    }
    ps_field(pid, "args=")
        .map(|args| args.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default()
}

/// Whether `pid` has exited and only awaits reaping, which counts as gone.
#[cfg(unix)]
fn is_zombie(pid: u32) -> bool {
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        // `pid (comm) S ...`: the name can hold anything, so look after the last `)`.
        return stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.trim_start().chars().next())
            == Some('Z');
    }
    ps_field(pid, "stat=").is_some_and(|stat| stat.starts_with('Z'))
}

/// `virtiofsd` (Linux) or `vmmbox virtiofsd` (macOS, where arguments are checked too
/// so another `vmmbox` is left alone).
#[cfg(unix)]
fn is_virtiofsd_process(name: &str, args: &[String]) -> bool {
    let base = std::path::Path::new(name)
        .file_name()
        .map_or(name.to_string(), |n| n.to_string_lossy().into_owned());
    base == "virtiofsd" || (base.contains("vmmbox") && args.iter().any(|a| a == "virtiofsd"))
}

/// `kill(2)` on a pid that the caller has just checked.
#[cfg(unix)]
fn send_signal(pid: u32, target: libc::pid_t, hard: bool, what: &str) -> Result<(), Error> {
    let sig = if hard { libc::SIGKILL } else { libc::SIGTERM };
    // SAFETY: kill(2) with a pid that was just checked to be the process meant.
    if unsafe { libc::kill(target, sig) } == 0 {
        Ok(())
    } else {
        Err(Error::Failed(format!(
            "could not signal {what} (pid {pid}): {}",
            std::io::Error::last_os_error()
        )))
    }
}

#[cfg(unix)]
fn signalable(pid: u32) -> Result<libc::pid_t, Error> {
    libc::pid_t::try_from(pid)
        .ok()
        .filter(|p| *p > 1)
        .ok_or_else(|| Error::Failed(format!("{pid} is not a process id to signal")))
}

/// Signals `pid` if `is_it` accepts its name and arguments, checked just before.
#[cfg(unix)]
fn terminate_checked(
    pid: u32,
    hard: bool,
    what: &str,
    is_it: impl Fn(&str, &[String]) -> bool,
) -> Result<(), Error> {
    let target = signalable(pid)?;
    match process_name(pid) {
        Some(name) if is_it(&name, &process_args(pid)) => {}
        Some(name) => {
            return Err(Error::Failed(format!(
                "process {pid} is {name}, not {what}: not signalling it"
            )));
        }
        None => return Err(Error::Failed(format!("there is no process {pid}"))),
    }
    send_signal(pid, target, hard, what)
}

/// See [`Driver::terminate`]; the name must contain "qemu", as vmmbox checks.
#[cfg(unix)]
pub fn terminate_qemu(pid: u32, hard: bool) -> Result<(), Error> {
    terminate_checked(pid, hard, "QEMU", |name, _| {
        name.to_ascii_lowercase().contains("qemu")
    })
}

/// See [`Driver::terminate_helper`].
#[cfg(unix)]
pub fn terminate_virtiofsd(pid: u32, hard: bool) -> Result<(), Error> {
    terminate_checked(pid, hard, "virtiofsd", is_virtiofsd_process)
}

/// See [`Driver::helper_running`].
#[cfg(unix)]
pub fn helper_alive(pid: u32) -> bool {
    process_name(pid)
        .is_some_and(|name| is_virtiofsd_process(&name, &process_args(pid)) && !is_zombie(pid))
}

/// See [`Driver::helper_pid`].
pub fn recorded_helper_pid(key: &str) -> Option<u32> {
    #[derive(serde::Deserialize)]
    struct Record {
        #[serde(default)]
        fsd_pid: Option<u32>,
    }
    if !cfg!(unix) || key.is_empty() {
        return None;
    }
    let json = std::fs::read_to_string(std::path::Path::new(key).parent()?.join("vm.json")).ok()?;
    serde_json::from_str::<Record>(&json).ok()?.fsd_pid
}

/// There is no virtio-fs server on Windows.
#[cfg(windows)]
pub fn terminate_virtiofsd(_pid: u32, _hard: bool) -> Result<(), Error> {
    Err(Error::Failed("there is no virtiofsd on Windows".into()))
}

#[cfg(windows)]
pub fn helper_alive(_pid: u32) -> bool {
    false
}

/// See [`Driver::terminate`]; the `/FI` image-name filter is the QEMU check.
#[cfg(windows)]
pub fn terminate_qemu(pid: u32, _hard: bool) -> Result<(), Error> {
    let mut cmd = Command::new("taskkill");
    no_window(&mut cmd);
    cmd.args([
        "/PID",
        &pid.to_string(),
        "/T",
        "/F",
        "/FI",
        "IMAGENAME eq qemu*",
    ]);
    let (out, ending) = run_child(
        cmd,
        &Cancel::until(Instant::now() + Duration::from_secs(10)),
        None,
        |_| {},
    )
    .map_err(|e| Error::Failed(format!("could not run taskkill: {e}")))?;
    match ending {
        Ending::Exited if out.ok() => Ok(()),
        Ending::Exited => Err(Error::Failed(format!(
            "taskkill could not end QEMU (pid {pid}): {}",
            if out.stderr.trim().is_empty() {
                out.stdout.trim().to_string()
            } else {
                out.reason()
            }
        ))),
        _ => Err(Error::Failed("taskkill did not return".into())),
    }
}

/// `vmmbox run <image> <argv...>` on this terminal; returns the command's exit code.
pub fn interactive(
    exe: &std::path::Path,
    image: &str,
    argv: &[std::ffi::OsString],
) -> std::io::Result<i32> {
    let status = Command::new(exe)
        .arg("run")
        .arg(image)
        .args(argv)
        .status()?;
    Ok(exit_code(status))
}

#[cfg(test)]
pub mod fake {
    //! A fake vmmbox for the lifecycle tests: an in-memory VM and a scripted guest.

    use super::*;
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    pub struct FakeState {
        pub exists: bool,
        pub running: bool,
        pub port: u16,
        pub next_port: u16,
        pub pid: u32,
        /// The guest runs the full OS (it has openshell).
        pub full_os: bool,
        /// `bootc status` shows the full OS staged.
        pub staged: bool,
        /// Probes answered before the stage completes.
        pub staging_polls: u32,
        /// The full OS is booted on the next boot.
        pub boot_into_full: bool,
        /// The layers of the image being staged (digest, size), and how many of them the guest holds.
        pub layers: Vec<(String, u64)>,
        pub layers_held: usize,
        pub fail_boot: Option<String>,
        pub fail_exec: Option<String>,
        pub stage_failed: bool,
        pub calls: Vec<String>,
        pub exec_scripts: Vec<String>,
        pub block_boot: bool,
        /// The stage service is stopped until started.
        pub needs_kick: bool,
        /// The next stop fails and QEMU needs this many `ps` calls to exit.
        pub stop_fails_slowly: Option<u32>,
        pub dying: u32,
        /// `vmmbox stop` fails and the VM stays up.
        pub stop_stuck: bool,
        /// `vmmbox stop` takes this long (abandoned if its `Cancel` is set first).
        pub stop_takes: Option<Duration>,
        /// `vmmbox stop` ignores its `Cancel` (ends when the VM is killed, or after 10 s).
        pub stop_ignores_cancel: bool,
        /// QEMU ignores SIGTERM.
        pub ignores_term: bool,
        /// QEMU survives SIGKILL too (a process in uninterruptible sleep).
        pub unkillable: bool,
        /// Starting the stage service fails (`systemctl start` says no).
        pub fail_kick: Option<String>,
        /// Another process replaces the VM while the guest is being configured.
        pub replace_when_configuring: bool,
        /// The guest's podman and OpenShell data were moved out of the shared home.
        pub isolated: bool,
        pub fail_isolate: Option<String>,
        /// A failed isolation has written its files by then.
        pub isolate_wrote_first: bool,
        /// The guest's podman does not answer `_ping`: this many more asks fail.
        pub podman_failing_pings: u32,
        /// It never answers (podman.service exits at once).
        pub podman_down: bool,
        /// What `journalctl --user -u podman.service` shows.
        pub podman_journal: String,
        /// The OpenShell gateway never listens.
        pub gateway_down: bool,
        /// The desktop image's `provision.sh` is missing, or fails with this message.
        pub provision_missing: bool,
        pub fail_provision: Option<String>,
        /// What a successful run printed: the status lines, or this text instead.
        pub provision_says: Option<String>,
        /// `provision.sh` has run once (a second run changes nothing).
        pub provisioned: bool,
        /// The recorded virtio-fs server pid, and whether it is alive.
        pub fsd_pid: Option<u32>,
        pub fsd_up: bool,
        /// It exits this long after QEMU is gone (else only when signalled).
        pub fsd_exits_after: Option<Duration>,
        /// It ignores SIGTERM.
        pub fsd_ignores_term: bool,
        /// `vmmbox stop` waits until something has run in the guest, so tests do not race.
        pub stop_waits_for_exec: bool,
        /// The image the VM was made from (`ps` says it); empty is `agenticlinux:base`.
        pub image: String,
        /// Whether the image is already pulled.
        pub image_present: bool,
        fsd_gone_seen: Option<Instant>,
    }

    #[derive(Clone)]
    pub struct Fake(pub Arc<Mutex<FakeState>>);

    impl Default for Fake {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Fake {
        pub fn new() -> Self {
            Fake(Arc::new(Mutex::new(FakeState {
                next_port: 40000,
                pid: 100,
                ..Default::default()
            })))
        }

        pub fn running_cloud() -> Self {
            let f = Self::new();
            {
                let mut s = f.0.lock().unwrap();
                s.exists = true;
                s.running = true;
                s.port = 39999;
                s.pid = 99;
            }
            f
        }

        pub fn calls(&self) -> Vec<String> {
            self.0.lock().unwrap().calls.clone()
        }

        pub fn count(&self, prefix: &str) -> usize {
            self.calls()
                .iter()
                .filter(|c| c.starts_with(prefix))
                .count()
        }

        fn info(s: &FakeState) -> VmInfo {
            VmInfo {
                name: "agenticlinux".into(),
                image: if s.image.is_empty() {
                    "agenticlinux:base".into()
                } else {
                    s.image.clone()
                },
                status: if s.running { "running" } else { "stopped" }.into(),
                pid: s.running.then_some(s.pid),
                started_at: s.running.then_some(1_700_000_000),
                ssh_host: "127.0.0.1".into(),
                ssh_port: s.running.then_some(s.port),
                user: "eric".into(),
                uid: 1000,
                gid: 1000,
                guest_home: "/home/eric".into(),
                host_home: "/Users/eric".into(),
                home_shared: true,
                key: "/v/id_ed25519".into(),
                known_hosts: "/v/known_hosts".into(),
                ..Default::default()
            }
        }

        /// A new boot: new pid and port, into whichever OS is next.
        fn start(s: &mut FakeState) {
            s.exists = true;
            s.running = true;
            s.pid += 1;
            s.port = s.next_port;
            s.next_port += 1;
            s.full_os = s.boot_into_full;
        }

        /// Another process restarts the VM: a new port.
        pub fn restart_externally(&self) {
            let mut s = self.0.lock().unwrap();
            Self::start(&mut s);
        }

        pub fn kill_vm(&self) {
            self.0.lock().unwrap().running = false;
        }
    }

    impl Driver for Fake {
        fn ps(&self, _cancel: &Cancel) -> Result<Vec<VmInfo>, Error> {
            let mut s = self.0.lock().unwrap();
            s.calls.push("ps".into());
            if s.dying > 0 {
                s.dying -= 1;
                if s.dying == 0 {
                    s.running = false;
                }
            }
            Ok(if s.exists {
                vec![Self::info(&s)]
            } else {
                vec![]
            })
        }

        fn boot(
            &self,
            image: &str,
            cancel: &Cancel,
            progress: &mut dyn FnMut(&str),
        ) -> Result<(), Error> {
            let (existed, block) = {
                let mut s = self.0.lock().unwrap();
                s.calls.push(format!("boot {image}"));
                (s.exists, s.block_boot)
            };
            if let Some(why) = self.0.lock().unwrap().fail_boot.clone() {
                return Err(Error::Failed(why));
            }
            if !existed {
                progress("Creating VM 'agenticlinux' from agenticlinux:base...");
            }
            progress("Starting agenticlinux: 4 CPUs");
            while block && !cancel.is_cancelled() {
                std::thread::sleep(Duration::from_millis(5));
            }
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let mut s = self.0.lock().unwrap();
            if !s.running {
                if !s.exists {
                    s.image = if image.contains(':') {
                        image.to_string()
                    } else {
                        format!("{image}:base")
                    };
                }
                Self::start(&mut s);
            }
            Ok(())
        }

        fn exec(&self, image: &str, argv: &[&str], _cancel: &Cancel) -> Result<Output, Error> {
            let mut s = self.0.lock().unwrap();
            let script = argv.last().copied().unwrap_or_default();
            s.calls.push(format!(
                "exec {image} {}",
                argv.first().copied().unwrap_or_default()
            ));
            s.exec_scripts.push(script.to_string());
            if let Some(why) = s
                .fail_exec
                .clone()
                .filter(|_| script.contains(crate::guest::PODMAN_MARK))
            {
                return Ok(Output {
                    code: 1,
                    stdout: String::new(),
                    stderr: format!("{why}\n"),
                });
            }
            let ok = |stdout: String| {
                Ok(Output {
                    code: 0,
                    stdout,
                    stderr: String::new(),
                })
            };
            if script.contains(crate::guest::PROVISION_MARK) {
                if s.provision_missing {
                    return Ok(Output {
                        code: 127,
                        stdout: String::new(),
                        stderr: format!(
                            "{} does not exist in the VM\n",
                            crate::guest::PROVISION_PATH
                        ),
                    });
                }
                if let Some(why) = s.fail_provision.clone() {
                    return Ok(Output {
                        code: 1,
                        stdout: String::new(),
                        stderr: format!("{why}\n"),
                    });
                }
                let changed = !s.provisioned;
                s.provisioned = true;
                if let Some(text) = s.provision_says.clone() {
                    return ok(text);
                }
                let word = if changed { "changed" } else { "same" };
                return ok(format!(
                    "isolation={word}\nnext_boot={word}\nstate=/var/lib/agenticdesktop/1000\n"
                ));
            }
            if script.contains(crate::guest::PING_MARK) {
                if s.podman_down || s.podman_failing_pings > 0 {
                    s.podman_failing_pings = s.podman_failing_pings.saturating_sub(1);
                    return Ok(Output {
                        code: 1,
                        stdout: String::new(),
                        stderr: "curl: (52) Empty reply from server\n".into(),
                    });
                }
                return ok("ping=ok\n".into());
            }
            if script.contains(crate::guest::PODMAN_LOG_MARK) {
                return ok(s.podman_journal.clone());
            }
            if script.contains(crate::guest::GATEWAY_MARK) {
                if s.gateway_down {
                    return Ok(Output {
                        code: 1,
                        stdout: String::new(),
                        stderr: "the openshell gateway does not listen on 127.0.0.1:17670\n".into(),
                    });
                }
                return ok("gateway=ok\n".into());
            }
            if script.contains(crate::guest::OPENSHELL_MARK) && s.gateway_down {
                return Ok(Output {
                    code: 1,
                    stdout: String::new(),
                    stderr: "the openshell gateway does not listen on 127.0.0.1:17670: no responsive Podman API socket found\n".into(),
                });
            }
            if script.contains(crate::guest::ISOLATE_MARK) {
                if std::mem::take(&mut s.replace_when_configuring) {
                    Self::start(&mut s);
                }
                if let Some(why) = s.fail_isolate.clone() {
                    s.isolated |= s.isolate_wrote_first;
                    return Ok(Output {
                        code: 1,
                        stdout: String::new(),
                        stderr: format!("{why}\n"),
                    });
                }
                let changed = !s.isolated;
                s.isolated = true;
                return ok(format!(
                    "isolation={}\nstate=/var/lib/agenticdesktop/1000\n",
                    if changed { "changed" } else { "same" }
                ));
            }
            if script.contains(crate::guest::KICK_MARK) {
                if let Some(why) = s.fail_kick.clone() {
                    return Ok(Output {
                        code: 1,
                        stdout: String::new(),
                        stderr: format!("{why}\n"),
                    });
                }
                s.needs_kick = false;
                s.stage_failed = false;
                return ok(String::new());
            }
            if script.contains(crate::guest::PROBE_MARK) {
                if !s.full_os && !s.staged && !s.needs_kick {
                    if s.staging_polls > 0 {
                        s.staging_polls -= 1;
                    } else if !s.stage_failed {
                        s.staged = true;
                        s.boot_into_full = true;
                    }
                }
                let staged = if s.staged && !s.full_os {
                    r#"{"status":{"staged":{"image":{"image":{"image":"docker.io/x/agenticlinux:base"}}},"booted":{"image":{"image":{"image":"localhost/agenticlinux:cloud"}}}}}"#
                } else {
                    r#"{"status":{"staged":null,"booted":{"image":{"image":{"image":"docker.io/x/agenticlinux:base"}}}}}"#
                };
                let unit = if s.stage_failed { "failed" } else { "inactive" };
                return ok(format!(
                    "os={}\nstage_active={unit}\nstage_result=success\nstage_restarts=0\nstage_age=60\nstage_mb=1024\nbootc={staged}\n",
                    if s.full_os { "full" } else { "cloud" }
                ));
            }
            if script.contains(crate::guest::SAMPLE_MARK) {
                let held = s.layers.iter().take(s.layers_held);
                let have: String = held
                    .map(|(d, _)| format!("have={}\n", d.replace(':', "_3A_")))
                    .collect();
                return ok(format!("image=docker.io/x/agenticlinux:base\n{have}"));
            }
            if script.contains(crate::guest::LAYERS_MARK) {
                let layers: Vec<String> = s
                    .layers
                    .iter()
                    .map(|(d, n)| format!(r#"{{"Digest":"{d}","Size":{n}}}"#))
                    .collect();
                return ok(format!(r#"{{"LayersData":[{}]}}"#, layers.join(",")));
            }
            ok(String::new())
        }

        fn stop(&self, image: &str, cancel: &Cancel) -> Result<(), Error> {
            let (takes, ignores_cancel) = {
                let mut s = self.0.lock().unwrap();
                s.calls.push(format!("stop {image}"));
                if s.stop_stuck {
                    return Err(Error::Failed("could not stop QEMU (pid 1)".into()));
                }
                if let Some(polls) = s.stop_fails_slowly.take() {
                    s.dying = polls;
                    return Err(Error::Failed("could not stop QEMU (pid 1)".into()));
                }
                (s.stop_takes, s.stop_ignores_cancel)
            };
            let Some(takes) = takes else {
                self.0.lock().unwrap().running = false;
                return Ok(());
            };
            let waited = Instant::now();
            while self.0.lock().unwrap().stop_waits_for_exec
                && self.0.lock().unwrap().exec_scripts.is_empty()
                && waited.elapsed() < Duration::from_secs(10)
            {
                std::thread::sleep(Duration::from_millis(2));
            }
            let started = Instant::now();
            loop {
                std::thread::sleep(Duration::from_millis(2));
                let mut s = self.0.lock().unwrap();
                if !s.running {
                    return Err(Error::Failed("QEMU was ended while vmmbox waited".into()));
                }
                if started.elapsed() >= takes {
                    s.running = false;
                    return Ok(());
                }
                drop(s);
                if cancel.is_cancelled() && !ignores_cancel {
                    return Err(Error::Cancelled);
                }
                if started.elapsed() > Duration::from_secs(10) {
                    return Err(Error::Failed("vmmbox stop is hung".into()));
                }
            }
        }

        fn terminate(&self, pid: u32, hard: bool) -> Result<(), Error> {
            let mut s = self.0.lock().unwrap();
            s.calls.push(format!(
                "terminate {} {pid}",
                if hard { "KILL" } else { "TERM" }
            ));
            if !s.running || pid != s.pid {
                return Err(Error::Failed(format!("there is no process {pid}")));
            }
            if s.unkillable || (!hard && s.ignores_term) {
                return Ok(());
            }
            s.running = false;
            Ok(())
        }

        fn helper_pid(&self, _key: &str) -> Option<u32> {
            self.0.lock().unwrap().fsd_pid
        }

        fn helper_running(&self, pid: u32) -> bool {
            let mut s = self.0.lock().unwrap();
            if Some(pid) != s.fsd_pid || !s.fsd_up {
                return false;
            }
            if let (false, Some(after)) = (s.running, s.fsd_exits_after) {
                let seen = *s.fsd_gone_seen.get_or_insert_with(Instant::now);
                if seen.elapsed() >= after {
                    s.fsd_up = false;
                }
            }
            s.fsd_up
        }

        fn has_image(&self, _image: &str) -> Option<bool> {
            Some(self.0.lock().unwrap().image_present)
        }

        fn terminate_helper(&self, pid: u32, hard: bool) -> Result<(), Error> {
            let mut s = self.0.lock().unwrap();
            s.calls.push(format!(
                "terminate_helper {} {pid}",
                if hard { "KILL" } else { "TERM" }
            ));
            if Some(pid) != s.fsd_pid || !s.fsd_up {
                return Err(Error::Failed(format!("there is no process {pid}")));
            }
            if hard || !s.fsd_ignores_term {
                s.fsd_up = false;
            }
            Ok(())
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::files::{scratch, write_script};

    fn script(dir: &std::path::Path, body: &str) -> PathBuf {
        let p = dir.join("vmmbox");
        write_script(&p, &format!("#!/bin/sh\n{body}\n"));
        p
    }

    #[test]
    fn ps_runs_the_cli_and_parses_its_json() {
        let dir = scratch("ps");
        let exe = script(
            &dir,
            r#"[ "$*" = "ps -a --json" ] || exit 9
echo '[{"name":"agenticlinux","image":"agenticlinux:base","status":"stopped","key":"/k"}]'"#,
        );
        let vms = CliDriver::new(exe).ps(&Cancel::default()).unwrap();
        assert_eq!(vms[0].name, "agenticlinux");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_old_vmmbox_is_told_apart() {
        let dir = scratch("old");
        let exe = script(
            &dir,
            "echo \"error: unexpected argument '--json' found\" >&2; exit 2",
        );
        assert_eq!(
            CliDriver::new(exe).ps(&Cancel::default()).unwrap_err(),
            Error::TooOld
        );
        assert!(Error::TooOld.to_string().contains("update vmmbox"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn boot_streams_progress_and_reports_the_last_line_on_failure() {
        let dir = scratch("boot");
        let exe = script(
            &dir,
            "echo 'Starting agenticlinux' >&2; printf 'download 50%%\\rdownload 100%%\\n' >&2; echo 'vmmbox: no KVM' >&2; exit 1",
        );
        let mut lines = Vec::new();
        let err = CliDriver::new(exe)
            .boot("agenticlinux", &Cancel::default(), &mut |l| {
                lines.push(l.to_string())
            })
            .unwrap_err();
        assert_eq!(err, Error::Failed("no KVM".into()));
        assert_eq!(lines[0], "Starting agenticlinux");
        assert!(lines.contains(&"download 50%".to_string()));
        assert!(lines.contains(&"download 100%".to_string()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exec_passes_the_command_through_vmmbox_run() {
        let dir = scratch("exec");
        let exe = script(&dir, r#"printf '%s|' "$@"; exit 3"#);
        let out = CliDriver::new(exe)
            .exec(
                "agenticlinux:kde",
                &["bash", "-c", "echo hi"],
                &Cancel::default(),
            )
            .unwrap();
        assert_eq!(out.code, 3);
        assert_eq!(out.stdout, "run|agenticlinux:kde|bash|-c|echo hi|");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stop_tolerates_a_vm_that_does_not_exist() {
        let dir = scratch("stop");
        let exe = script(
            &dir,
            "echo \"vmmbox: no VM named 'agenticlinux'; create it\" >&2; exit 1",
        );
        let cancel = Cancel::default();
        assert!(CliDriver::new(exe).stop("agenticlinux", &cancel).is_ok());
        let exe = script(&dir, "echo 'vmmbox: could not stop QEMU' >&2; exit 1");
        assert_eq!(
            CliDriver::new(exe)
                .stop("agenticlinux", &cancel)
                .unwrap_err(),
            Error::Failed("could not stop QEMU".into())
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancel_kills_a_running_command() {
        let dir = scratch("cancel");
        let exe = script(&dir, "exec sleep 30");
        let cancel = Cancel::default();
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            c2.cancel();
        });
        let started = Instant::now();
        let err = CliDriver::new(exe)
            .boot("agenticlinux", &cancel, &mut |_| {})
            .unwrap_err();
        assert_eq!(err, Error::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(10));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_is_started_once_cancelled() {
        let dir = scratch("cancelled-first");
        let marker = dir.join("ran");
        let exe = script(&dir, &format!("touch {}", marker.display()));
        let cancel = Cancel::default();
        cancel.cancel();
        let driver = CliDriver::new(exe);
        assert_eq!(driver.ps(&cancel).unwrap_err(), Error::Cancelled);
        assert_eq!(
            driver.exec("agenticlinux", &["true"], &cancel).unwrap_err(),
            Error::Cancelled
        );
        assert!(!marker.exists(), "the command was started");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_child_cancel_follows_its_parent_but_not_the_reverse() {
        let parent = Cancel::default();
        let child = parent.child_until(Instant::now() + Duration::from_secs(60));
        child.cancel();
        assert!(!parent.is_cancelled());
        let child = parent.child_until(Instant::now() + Duration::from_secs(60));
        assert!(!child.is_cancelled());
        parent.cancel();
        assert!(child.is_cancelled());
    }

    #[test]
    fn a_grandchild_holding_the_pipes_does_not_hang_us() {
        let dir = scratch("grandchild");
        let exe = script(&dir, "sleep 5 &\necho started >&2");
        let started = Instant::now();
        CliDriver::new(exe)
            .boot("agenticlinux", &Cancel::default(), &mut |_| {})
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(4));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_descendant_that_keeps_writing_does_not_hold_the_drain_open() {
        let dir = scratch("chatty");
        // Exits at once; a background loop keeps writing to stderr for 2 s.
        let exe = script(
            &dir,
            "(i=0; while [ $i -lt 40 ]; do echo tick >&2; sleep 0.05; i=$((i+1)); done) &\necho started >&2",
        );
        let started = Instant::now();
        CliDriver::new(exe)
            .boot("agenticlinux", &Cancel::default(), &mut |_| {})
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "took {:?}",
            started.elapsed()
        );
        std::thread::sleep(Duration::from_millis(2200));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_hung_ps_gives_up_instead_of_blocking_the_engine() {
        let dir = scratch("hungps");
        let exe = script(&dir, "exec sleep 30");
        let driver = CliDriver::new(exe).with_ps_limit(Duration::from_millis(300));
        let started = Instant::now();
        let err = driver.ps(&Cancel::default()).unwrap_err();
        assert!(
            matches!(&err, Error::Failed(m) if m.contains("vmmbox ps did not return")),
            "{err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn quit_abandons_a_running_ps() {
        let dir = scratch("cancelps");
        let exe = script(&dir, "exec sleep 30");
        let cancel = Cancel::default();
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            c2.cancel();
        });
        let started = Instant::now();
        let err = CliDriver::new(exe).ps(&cancel).unwrap_err();
        assert_eq!(err, Error::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_hung_stop_is_killed_when_its_time_is_up() {
        let dir = scratch("hungstop");
        let exe = script(&dir, "exec sleep 30");
        let driver = CliDriver::new(exe);
        let started = Instant::now();
        let cancel = Cancel::until(Instant::now() + Duration::from_millis(300));
        let err = driver.stop("agenticlinux", &cancel).unwrap_err();
        assert_eq!(err, Error::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_deadline_cancels_by_itself_and_a_flag_cancels_at_once() {
        let late = Cancel::until(Instant::now() + Duration::from_secs(60));
        assert!(!late.is_cancelled());
        late.cancel();
        assert!(late.is_cancelled());
        assert!(Cancel::until(Instant::now()).is_cancelled());
        assert!(!Cancel::default().is_cancelled());
    }

    #[test]
    fn terminate_refuses_what_is_not_qemu() {
        // This process is a test binary; pid 1 is never touched.
        let err = terminate_qemu(std::process::id(), true).unwrap_err();
        assert!(err.to_string().contains("not QEMU"), "{err}");
        assert!(terminate_qemu(1, true).is_err());
        assert!(terminate_qemu(0, false).is_err());
        assert!(terminate_qemu(u32::MAX - 1, false).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminate_sends_sigterm_and_then_sigkill_to_a_qemu_that_ignores_it() {
        use std::os::unix::process::ExitStatusExt;
        let dir = scratch("term");
        let mut child = fake_process(&dir, "qemu-fake", true);
        terminate_qemu(child.id(), false).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(child.try_wait().unwrap().is_none(), "it ignored SIGTERM");
        terminate_qemu(child.id(), true).unwrap();
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
        assert!(terminate_qemu(child.id(), true).is_err());
        let mut polite = fake_process(&dir, "qemu-fake", false);
        terminate_qemu(polite.id(), false).unwrap();
        assert_eq!(polite.wait().unwrap().signal(), Some(libc::SIGTERM));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_virtio_fs_server_is_told_by_its_name_and_a_vmmbox_by_its_arguments_too() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_virtiofsd_process("virtiofsd", &[]));
        assert!(is_virtiofsd_process("/usr/libexec/virtiofsd", &[]));
        assert!(is_virtiofsd_process(
            "/opt/vmmbox/vmmbox",
            &args(&["vmmbox", "virtiofsd", "--socket", "/s"])
        ));
        assert!(!is_virtiofsd_process(
            "vmmbox",
            &args(&["vmmbox", "run", "x"])
        ));
        assert!(!is_virtiofsd_process(
            "qemu-system-x86_64",
            &args(&["virtiofsd"])
        ));
        assert!(!is_virtiofsd_process("virtiofsd-helper", &[]));
        assert!(!is_virtiofsd_process("sleep", &args(&["sleep", "1"])));
    }

    #[test]
    fn the_recorded_virtio_fs_server_is_read_from_the_vm_json_beside_the_key() {
        let dir = scratch("fsdpid");
        let key = dir.join("id_ed25519");
        let key = key.to_str().unwrap();
        assert_eq!(recorded_helper_pid(key), None, "no vm.json");
        assert_eq!(recorded_helper_pid(""), None);
        std::fs::write(
            dir.join("vm.json"),
            r#"{"name":"a","pid":5,"fsd_pid":4321}"#,
        )
        .unwrap();
        assert_eq!(recorded_helper_pid(key), Some(4321));
        std::fs::write(dir.join("vm.json"), r#"{"name":"a","fsd_pid":null}"#).unwrap();
        assert_eq!(recorded_helper_pid(key), None);
        std::fs::write(dir.join("vm.json"), r#"{"name":"a"}"#).unwrap();
        assert_eq!(recorded_helper_pid(key), None);
        std::fs::write(dir.join("vm.json"), "{ not json").unwrap();
        assert_eq!(recorded_helper_pid(key), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn terminate_helper_refuses_what_is_not_a_virtio_fs_server() {
        let err = terminate_virtiofsd(std::process::id(), true).unwrap_err();
        assert!(err.to_string().contains("not virtiofsd"), "{err}");
        assert!(terminate_virtiofsd(1, true).is_err());
        assert!(terminate_virtiofsd(0, false).is_err());
        assert!(terminate_virtiofsd(u32::MAX - 1, false).is_err());
        assert!(!helper_alive(std::process::id()));
        assert!(!helper_alive(u32::MAX - 1));
    }

    /// A script process named `name` (the kernel names it after its file), optionally ignoring SIGTERM.
    #[cfg(target_os = "linux")]
    fn fake_process(dir: &std::path::Path, name: &str, ignore_term: bool) -> std::process::Child {
        let p = dir.join(name);
        let ready = dir.join(format!("ready-{name}"));
        let trap = if ignore_term { "trap '' TERM\n" } else { "" };
        write_script(
            &p,
            &format!(
                "#!/bin/sh\n{trap}: > {}\nwhile :; do sleep 1; done\n",
                ready.display()
            ),
        );
        let child = spawn(&mut Command::new(&p)).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while !ready.exists() || process_name(child.id()).as_deref() != Some(name) {
            assert!(Instant::now() < end, "never ready");
            std::thread::sleep(Duration::from_millis(10));
        }
        child
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_virtio_fs_server_is_ended_by_sigterm_or_else_sigkill_and_a_qemu_is_not_touched() {
        use std::os::unix::process::ExitStatusExt;
        let dir = scratch("fsdterm");
        let mut stubborn = fake_process(&dir, "virtiofsd", true);
        assert!(helper_alive(stubborn.id()));
        terminate_virtiofsd(stubborn.id(), false).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(stubborn.try_wait().unwrap().is_none(), "it ignored SIGTERM");
        assert!(helper_alive(stubborn.id()));
        terminate_virtiofsd(stubborn.id(), true).unwrap();
        // Not reaped yet, and already not alive.
        let end = Instant::now() + Duration::from_secs(5);
        while helper_alive(stubborn.id()) {
            assert!(Instant::now() < end, "still alive after SIGKILL");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(stubborn.wait().unwrap().signal(), Some(libc::SIGKILL));
        assert!(!helper_alive(stubborn.id()));
        assert!(terminate_virtiofsd(stubborn.id(), true).is_err());

        let mut polite = fake_process(&dir, "virtiofsd", false);
        terminate_virtiofsd(polite.id(), false).unwrap();
        assert_eq!(polite.wait().unwrap().signal(), Some(libc::SIGTERM));

        // A QEMU is not a virtio-fs server, and the other way round.
        let mut qemu = fake_process(&dir, "qemu-fake", false);
        assert!(!helper_alive(qemu.id()));
        let err = terminate_virtiofsd(qemu.id(), true).unwrap_err();
        assert!(err.to_string().contains("not virtiofsd"), "{err}");
        assert!(qemu.try_wait().unwrap().is_none());
        let mut server = fake_process(&dir, "virtiofsd", false);
        let err = terminate_qemu(server.id(), true).unwrap_err();
        assert!(err.to_string().contains("not QEMU"), "{err}");
        assert!(server.try_wait().unwrap().is_none());
        terminate_qemu(qemu.id(), false).unwrap();
        qemu.wait().unwrap();
        terminate_virtiofsd(server.id(), false).unwrap();
        server.wait().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
