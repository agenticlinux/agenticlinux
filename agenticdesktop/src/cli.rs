//! The command line, hand-rolled: nine words and a hidden flag.

use crate::config::Config;
use crate::control::{self, Request};
use crate::driver::Driver;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq)]
pub enum Cmd {
    Tray,
    Daemon,
    Status {
        json: bool,
    },
    Start,
    Stop,
    Restart,
    Shell,
    Podman(Vec<OsString>),
    OpenShell(Vec<OsString>),
    Launchers {
        action: crate::launchers::Action,
        dir: Option<PathBuf>,
    },
    Version,
    Help,
    WriteIcons(PathBuf),
}

pub const USAGE: &str = "usage: agenticdesktop [command]

  (none)             start the tray app: boots the VM, forwards podman and OpenShell
  daemon             the same lifecycle with no tray, for headless hosts
  status [--json]    what is running, and how to reach podman and OpenShell
  start              start the daemon in the background and wait until it is ready
  stop               power the VM off cleanly (and quit a running tray or daemon)
  restart            restart the VM
  shell              a shell in the VM
  podman <args>      run the VM's podman
  openshell <args>   run the VM's openshell
  launchers install|remove|status [DIR]
                     podman and openshell launchers (default DIR: ~/.local/share/agenticdesktop/bin,
                     first on PATH in new shells; on
                     Windows the directory of this program): plain podman and
                     openshell then use the VM while the app is running
  --version          print the version

Environment: AGENTICDESKTOP_IMAGE (agenticlinux or agenticlinux:kde, ...),
AGENTICDESKTOP_VMMBOX (path of vmmbox), AGENTICDESKTOP_OPENSHELL_PORT.";

pub fn parse(args: &[String]) -> Result<Cmd, String> {
    let Some(first) = args.first() else {
        return Ok(Cmd::Tray);
    };
    let rest = &args[1..];
    let no_args = |cmd: Cmd| {
        if rest.is_empty() {
            Ok(cmd)
        } else {
            Err(format!("`{first}` takes no arguments"))
        }
    };
    match first.as_str() {
        "--version" | "-V" | "version" => no_args(Cmd::Version),
        "--help" | "-h" | "help" => Ok(Cmd::Help),
        "daemon" => no_args(Cmd::Daemon),
        "tray" => no_args(Cmd::Tray),
        "start" => no_args(Cmd::Start),
        "stop" => no_args(Cmd::Stop),
        "restart" => no_args(Cmd::Restart),
        "shell" => no_args(Cmd::Shell),
        "status" => match rest {
            [] => Ok(Cmd::Status { json: false }),
            [f] if f == "--json" => Ok(Cmd::Status { json: true }),
            _ => Err("usage: agenticdesktop status [--json]".into()),
        },
        "podman" => Ok(Cmd::Podman(rest.iter().map(OsString::from).collect())),
        "openshell" => Ok(Cmd::OpenShell(rest.iter().map(OsString::from).collect())),
        "launchers" => {
            use crate::launchers::Action;
            let usage =
                || "usage: agenticdesktop launchers install|remove|status [DIR]".to_string();
            let (action, dir) = match rest {
                [a] => (a, None),
                [a, d] => (a, Some(PathBuf::from(d))),
                _ => return Err(usage()),
            };
            let action = match action.as_str() {
                "install" => Action::Install,
                "remove" => Action::Remove,
                "status" => Action::Status,
                _ => return Err(usage()),
            };
            Ok(Cmd::Launchers { action, dir })
        }
        "--write-icons" => match rest {
            [dir] => Ok(Cmd::WriteIcons(PathBuf::from(dir))),
            _ => Err("usage: agenticdesktop --write-icons <dir>".into()),
        },
        other => Err(format!("unknown command `{other}`")),
    }
}

pub fn version() -> String {
    format!("agenticdesktop {}", env!("CARGO_PKG_VERSION"))
}

/// Runs everything but the tray, which needs a front-end. Returns the exit code.
pub fn run(cmd: Cmd, cfg: Config) -> i32 {
    match cmd {
        Cmd::Tray => unreachable!("the tray is started by main"),
        Cmd::Version => {
            println!("{}", version());
            0
        }
        Cmd::Help => {
            println!("{USAGE}");
            0
        }
        Cmd::Daemon => crate::app::run_daemon(cfg),
        Cmd::Status { json } => status(&cfg, json),
        Cmd::Start => start(&cfg),
        Cmd::Stop => stop(&cfg),
        Cmd::Restart => restart(&cfg),
        Cmd::Shell => passthrough(&cfg, crate::guest::shell_argv()),
        Cmd::Podman(args) => passthrough(&cfg, crate::guest::tool_argv("podman", &args)),
        Cmd::OpenShell(args) => passthrough(&cfg, crate::guest::tool_argv("openshell", &args)),
        Cmd::Launchers { action, dir } => crate::launchers::run(action, dir),
        Cmd::WriteIcons(dir) => match crate::icon::write_icons(&dir) {
            Ok(names) => {
                println!("wrote {} icons to {}", names.len(), dir.display());
                0
            }
            Err(e) => fail(&format!("cannot write icons to {}: {e}", dir.display())),
        },
    }
}

fn fail(msg: &str) -> i32 {
    eprintln!("agenticdesktop: {msg}");
    1
}

fn status(cfg: &Config, json: bool) -> i32 {
    let report = crate::status::collect(cfg);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&crate::status::to_json(&report)).unwrap_or_default()
        );
    } else {
        print!("{}", crate::status::render_text(&report));
    }
    0
}

/// The settings for the VM that exists: an old VM keeps the image it was made from.
fn vm_config(cfg: &Config, exe: &std::path::Path) -> Config {
    let vm = crate::driver::CliDriver::new(exe.to_path_buf())
        .ps(&crate::driver::Cancel::default())
        .ok()
        .and_then(|vms| vms.into_iter().find(|v| v.name == cfg.vm_name()));
    cfg.for_vm(vm.as_ref())
}

/// `vmmbox run <image> <argv...>` in this terminal and directory, starting the VM first if needed.
fn passthrough(cfg: &Config, argv: Vec<OsString>) -> i32 {
    let exe = match crate::app::vmmbox_path() {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    match crate::driver::interactive(&exe, &vm_config(cfg, &exe).image, &argv) {
        Ok(code) => code,
        Err(e) => fail(&format!("could not run {}: {e}", exe.display())),
    }
}

/// How often a waiting command looks at the app's status: a read of one small file.
const TICK: Duration = Duration::from_millis(10);

/// The wait between looks: `tick` at first, longer the longer it takes, so a long wait stays cheap
/// and a short one ends within `tick` of the answer.
fn pace(tick: Duration, waited: Duration) -> Duration {
    let slower = tick.saturating_mul(1 + u32::try_from(waited.as_secs() / 5).unwrap_or(u32::MAX));
    slower.min(Duration::from_millis(500).max(tick))
}

fn wait_until(limit: Duration, tick: Duration, mut done: impl FnMut() -> bool) -> bool {
    let began = Instant::now();
    let end = began + limit;
    while Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(pace(tick, began.elapsed()));
    }
    done()
}

/// Asks the running app; the error is the exit code, after saying why.
fn send_to_app(cfg: &Config, request: Request) -> Result<(), i32> {
    control::send(&cfg.files, request)
        .map_err(|e| fail(&format!("cannot reach the running app: {e}")))
}

fn read_status(cfg: &Config) -> Option<crate::model::StatusFile> {
    serde_json::from_str(&cfg.files.read(&cfg.files.status()).ok()?).ok()
}

/// Tells a running app to quit (it powers the VM off itself); otherwise runs the same bounded power off here.
fn stop(cfg: &Config) -> i32 {
    let began = Instant::now();
    if control::app_running(&cfg.files) {
        if let Err(e) = send_to_app(cfg, Request::Quit) {
            return e;
        }
        eprintln!("Shutting down the VM...");
        // The power off has its own budget; the rest is the app's own cleanup.
        let limit = cfg.timing.stop.budget + Duration::from_secs(30);
        if wait_until(limit, TICK, || !control::app_running(&cfg.files)) {
            // The app gave up waiting for the VM (and logged it): a free lock is not the answer.
            return match vm_running(cfg) {
                Ok(false) => {
                    eprintln!("Stopped in {:.2} s", began.elapsed().as_secs_f64());
                    println!("stopped");
                    0
                }
                Ok(true) => fail("the app exited but the VM is still running; see the log"),
                Err(e) => fail(&format!(
                    "the app exited, but whether the VM is off could not be checked: {e}"
                )),
            };
        }
        return fail(&format!(
            "the running app did not exit within {} s; see the log",
            limit.as_secs()
        ));
    }
    vmmbox_stop(cfg)
}

/// Whether vmmbox says the VM runs.
fn vm_running(cfg: &Config) -> Result<bool, String> {
    let exe = crate::app::vmmbox_path()?;
    let vms = crate::driver::CliDriver::new(exe)
        .ps(&crate::driver::Cancel::default())
        .map_err(|e| e.to_string())?;
    Ok(vms
        .iter()
        .any(|v| v.name == cfg.vm_name() && v.is_running()))
}

/// Powers the VM off with no app running: guest poweroff first, QEMU ended after 30 s.
fn vmmbox_stop(cfg: &Config) -> i32 {
    let exe = match crate::app::vmmbox_path() {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    let cfg = &vm_config(cfg, &exe);
    let driver: std::sync::Arc<dyn crate::driver::Driver> =
        std::sync::Arc::new(crate::driver::CliDriver::new(exe));
    let t = &cfg.timing.stop;
    eprintln!(
        "Powering the VM off (at most {} s)...",
        crate::poweroff::secs(t.budget.as_secs_f64())
    );
    let (stopped, _) = crate::poweroff::power_off_recorded(&driver, cfg, Instant::now());
    let message = stopped.message(t);
    if stopped.off {
        eprintln!("{message}");
        println!("stopped");
        0
    } else {
        fail(&message)
    }
}

/// Starts `agenticdesktop daemon` detached and follows its status until Ready (0) or error (1); a running app is followed the same way.
fn start(cfg: &Config) -> i32 {
    start_from(cfg, Instant::now())
}

/// [`start`], counting the time to Ready from `began` (a restart's includes its power off).
fn start_from(cfg: &Config, began: Instant) -> i32 {
    if control::app_running(&cfg.files) {
        println!("already running; see `agenticdesktop status`");
        return follow(cfg, Instance::Held, 0, began);
    }
    match spawn_daemon() {
        Ok(child) => follow(cfg, Instance::Spawned(child), 0, began),
        Err(e) => fail(&format!("cannot start the daemon: {e}")),
    }
}

/// The app a command waits for; a status file is believed only if it is that app's (a dead daemon leaves its file behind).
enum Instance {
    /// The daemon just started; its status file has its process id.
    Spawned(std::process::Child),
    /// Whichever app holds the instance lock.
    Held,
}

impl Instance {
    fn owns(&self, s: &crate::model::StatusFile) -> bool {
        match self {
            Instance::Spawned(child) => s.pid == child.id(),
            Instance::Held => control::pid_alive(s.pid),
        }
    }
}

/// Follows to Ready and says how long it took, from `began`; `AGENTICDESKTOP_TIMING=1` adds the app's phases.
fn follow(cfg: &Config, mut instance: Instance, restarts: u64, began: Instant) -> i32 {
    let code = follow_with(
        cfg,
        &mut instance,
        restarts,
        TICK,
        Duration::from_secs(3600),
    );
    if code == 0 {
        println!("Ready in {:.2} s", began.elapsed().as_secs_f64());
        if std::env::var_os("AGENTICDESKTOP_TIMING").is_some_and(|v| !v.is_empty() && v != "0")
            && let Some(t) = read_status(cfg).and_then(|s| s.timing)
        {
            eprintln!("{}", crate::timeline::summary(&t));
        }
    }
    code
}

/// Follows `instance`'s status until Ready (0) or error (1), after at least `restarts` restarts.
fn follow_with(
    cfg: &Config,
    instance: &mut Instance,
    restarts: u64,
    tick: Duration,
    limit: Duration,
) -> i32 {
    let mut last = String::new();
    let mut code = 1;
    let mut gone = None;
    let reached = wait_until(limit, tick, || {
        let exited = match instance {
            Instance::Spawned(child) => child.try_wait().ok().flatten(),
            Instance::Held => None,
        };
        if let Some(status) = exited {
            // Another start won the lock: follow it; otherwise the daemon could not start.
            if control::app_running(&cfg.files) {
                *instance = Instance::Held;
            } else {
                gone = Some(format!(
                    "the daemon exited ({status}) before the VM was ready"
                ));
                return true;
            }
        }
        if matches!(*instance, Instance::Held) && !control::app_running(&cfg.files) {
            gone = Some("the app exited before the VM was ready".into());
            return true;
        }
        let Some(s) = read_status(cfg) else {
            return false;
        };
        if s.restarts < restarts || !instance.owns(&s) {
            return false;
        }
        let line = crate::model::with_detail(&s.label, &s.detail);
        if line != last {
            eprintln!("{line}");
            last = line;
        }
        match s.state.as_str() {
            "ready" => {
                code = 0;
                true
            }
            "error" => true,
            _ => false,
        }
    });
    if let Some(why) = gone {
        return fail(&why);
    }
    if !reached {
        return fail("timed out waiting for the VM; see `agenticdesktop status`");
    }
    code
}

fn restart(cfg: &Config) -> i32 {
    let began = Instant::now();
    if control::app_running(&cfg.files) {
        // Restarts the app has done so far (of this app, not of a dead one).
        let before = read_status(cfg)
            .filter(|s| control::pid_alive(s.pid))
            .map_or(0, |s| s.restarts);
        if let Err(e) = send_to_app(cfg, Request::Restart) {
            return e;
        }
        // The app may be busy (a vmmbox call) before taking the request: wait for the restart to begin, then for Ready.
        return follow(cfg, Instance::Held, before + 1, began);
    }
    let code = vmmbox_stop(cfg);
    if code != 0 {
        return code;
    }
    start_from(cfg, began)
}

/// Runs `cmd` detached (own process group on unix, no console on Windows) so Ctrl+C or a closed terminal does not end it.
fn detach(cmd: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | crate::driver::CREATE_NO_WINDOW,
        );
    }
    #[cfg(not(any(unix, windows)))]
    let _ = cmd;
}

fn spawn_daemon() -> std::io::Result<std::process::Child> {
    use std::process::{Command, Stdio};
    // The command-line program, also when the tray program is the one running.
    let mut cmd = Command::new(crate::exes::console_exe()?);
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut cmd);
    cmd.spawn()
}

/// Windows, no command: starts the tray program detached and returns at once; a running tray is left alone.
#[cfg(windows)]
pub fn launch_tray(cfg: &Config) -> i32 {
    use std::process::{Command, Stdio};
    if control::app_running(&cfg.files) {
        println!("agenticdesktop: already running");
        return 0;
    }
    let exe = match crate::exes::tray_exe() {
        Ok(exe) if exe.is_file() => exe,
        Ok(exe) => {
            return fail(&format!(
                "{} not found; it belongs next to agenticdesktop.exe",
                exe.display()
            ));
        }
        Err(e) => return fail(&format!("cannot find this program: {e}")),
    };
    let mut cmd = Command::new(&exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut cmd);
    match cmd.spawn() {
        Ok(_) => 0,
        Err(e) => fail(&format!("could not run {}: {e}", exe.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Cmd, String> {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn the_wait_between_looks_starts_tight_and_stays_cheap_for_a_long_wait() {
        let tick = Duration::from_millis(10);
        assert_eq!(pace(tick, Duration::ZERO), tick);
        assert_eq!(pace(tick, Duration::from_secs(4)), tick);
        assert!(pace(tick, Duration::from_secs(30)) > tick);
        assert_eq!(
            pace(tick, Duration::from_secs(3600)),
            Duration::from_millis(500)
        );
        assert_eq!(
            pace(Duration::from_secs(2), Duration::from_secs(3600)),
            Duration::from_secs(2),
            "never below the tick asked for"
        );
    }

    #[test]
    fn no_arguments_start_the_tray() {
        assert_eq!(p(&[]), Ok(Cmd::Tray));
    }

    #[test]
    fn the_commands_parse() {
        assert_eq!(p(&["daemon"]), Ok(Cmd::Daemon));
        assert_eq!(p(&["status"]), Ok(Cmd::Status { json: false }));
        assert_eq!(p(&["status", "--json"]), Ok(Cmd::Status { json: true }));
        assert_eq!(p(&["start"]), Ok(Cmd::Start));
        assert_eq!(p(&["stop"]), Ok(Cmd::Stop));
        assert_eq!(p(&["restart"]), Ok(Cmd::Restart));
        assert_eq!(p(&["shell"]), Ok(Cmd::Shell));
        assert_eq!(p(&["--version"]), Ok(Cmd::Version));
        assert_eq!(p(&["-V"]), Ok(Cmd::Version));
        assert_eq!(
            p(&["--write-icons", "/tmp/i"]),
            Ok(Cmd::WriteIcons(PathBuf::from("/tmp/i")))
        );
    }

    #[test]
    fn passthrough_keeps_every_argument_verbatim() {
        assert_eq!(
            p(&["podman", "ps", "-a", "--format", "{{.Names}}"]),
            Ok(Cmd::Podman(vec![
                "ps".into(),
                "-a".into(),
                "--format".into(),
                "{{.Names}}".into()
            ]))
        );
        assert_eq!(
            p(&["openshell", "--version"]),
            Ok(Cmd::OpenShell(vec!["--version".into()]))
        );
        assert_eq!(p(&["podman"]), Ok(Cmd::Podman(vec![])));
    }

    #[test]
    fn the_launchers_command_takes_an_action_and_a_directory() {
        use crate::launchers::Action;
        assert_eq!(
            p(&["launchers", "install"]),
            Ok(Cmd::Launchers {
                action: Action::Install,
                dir: None
            })
        );
        assert_eq!(
            p(&["launchers", "remove", "/x"]),
            Ok(Cmd::Launchers {
                action: Action::Remove,
                dir: Some(PathBuf::from("/x"))
            })
        );
        assert_eq!(
            p(&["launchers", "status", "d"]),
            Ok(Cmd::Launchers {
                action: Action::Status,
                dir: Some(PathBuf::from("d"))
            })
        );
        assert!(p(&["launchers"]).is_err());
        assert!(p(&["launchers", "frob"]).is_err());
        assert!(p(&["launchers", "install", "a", "b"]).is_err());
    }

    #[test]
    fn bad_input_is_an_error() {
        assert!(p(&["nope"]).is_err());
        assert!(p(&["stop", "now"]).is_err());
        assert!(p(&["status", "-x"]).is_err());
        assert!(p(&["--write-icons"]).is_err());
    }

    #[test]
    fn the_version_line_is_the_name_and_the_version() {
        assert_eq!(
            version(),
            format!("agenticdesktop {}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn the_help_does_not_advertise_the_hidden_flag() {
        assert!(!USAGE.contains("write-icons"));
        assert!(!USAGE.contains('\u{2014}'));
    }

    #[cfg(unix)]
    mod waiting {
        use super::super::*;
        use crate::files::{hold_lock, scratch, write_status};
        use std::process::{Child, Command};

        const TICK: Duration = Duration::from_millis(10);

        fn sleeper() -> Child {
            Command::new("sleep").arg("30").spawn().unwrap()
        }

        /// A process id that is not in use (its process has been reaped).
        fn dead_pid() -> u32 {
            let mut c = Command::new("true").spawn().unwrap();
            c.wait().unwrap();
            c.id()
        }

        fn end(instance: Instance) {
            if let Instance::Spawned(mut child) = instance {
                let _ = child.kill();
                let _ = child.wait();
            }
        }

        fn run(cfg: &Config, instance: &mut Instance, restarts: u64, limit: Duration) -> i32 {
            follow_with(cfg, instance, restarts, TICK, limit)
        }

        const SHORT: Duration = Duration::from_millis(300);
        const LONG: Duration = Duration::from_secs(5);

        #[test]
        fn a_dead_daemons_status_is_not_taken_for_the_one_just_started() {
            let dir = scratch("cli-stale");
            let cfg = Config::test(&dir);
            for state in ["ready", "error"] {
                write_status(&cfg.files, dead_pid(), state, 0);
                let mut new = Instance::Spawned(sleeper());
                assert_eq!(run(&cfg, &mut new, 0, SHORT), 1, "believed a stale {state}");
                end(new);
            }
            for (state, code) in [("ready", 0), ("error", 1)] {
                let child = sleeper();
                write_status(&cfg.files, child.id(), state, 0);
                let mut new = Instance::Spawned(child);
                assert_eq!(run(&cfg, &mut new, 0, LONG), code, "{state}");
                end(new);
            }
            let child = sleeper();
            write_status(&cfg.files, child.id(), "starting", 0);
            let mut new = Instance::Spawned(child);
            assert_eq!(run(&cfg, &mut new, 0, SHORT), 1);
            end(new);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_daemon_that_ends_without_an_app_is_reported_not_waited_for() {
            let dir = scratch("cli-exited");
            let cfg = Config::test(&dir);
            let mut new = Instance::Spawned(Command::new("false").spawn().unwrap());
            let started = Instant::now();
            assert_eq!(run(&cfg, &mut new, 0, Duration::from_secs(60)), 1);
            assert!(started.elapsed() < LONG);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_running_app_is_waited_for_until_ready_by_its_own_live_status() {
            let dir = scratch("cli-held");
            let cfg = Config::test(&dir);
            let _lock = hold_lock(&cfg.files);
            let me = std::process::id();
            write_status(&cfg.files, dead_pid(), "ready", 0);
            assert_eq!(
                run(&cfg, &mut Instance::Held, 0, Duration::from_millis(300)),
                1
            );
            write_status(&cfg.files, me, "staging", 0);
            assert_eq!(
                run(&cfg, &mut Instance::Held, 0, Duration::from_millis(300)),
                1
            );
            let writer = {
                let cfg = cfg.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(200));
                    write_status(&cfg.files, me, "ready", 0);
                })
            };
            assert_eq!(run(&cfg, &mut Instance::Held, 0, Duration::from_secs(5)), 0);
            writer.join().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_ready_from_before_a_restart_request_is_not_its_answer() {
            let dir = scratch("cli-restart");
            let cfg = Config::test(&dir);
            let _lock = hold_lock(&cfg.files);
            let me = std::process::id();
            write_status(&cfg.files, me, "ready", 4);
            assert_eq!(
                run(&cfg, &mut Instance::Held, 5, Duration::from_millis(300)),
                1
            );
            write_status(&cfg.files, me, "starting", 5);
            let writer = {
                let cfg = cfg.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(200));
                    write_status(&cfg.files, me, "ready", 5);
                })
            };
            assert_eq!(run(&cfg, &mut Instance::Held, 5, Duration::from_secs(5)), 0);
            writer.join().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn an_app_that_exits_while_followed_is_reported() {
            let dir = scratch("cli-vanished");
            let cfg = Config::test(&dir);
            assert_eq!(
                run(&cfg, &mut Instance::Held, 0, Duration::from_secs(60)),
                1
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn pid_alive_knows_this_process_from_a_gone_one() {
            assert!(control::pid_alive(std::process::id()));
            assert!(!control::pid_alive(dead_pid()));
            assert!(!control::pid_alive(0));
            assert!(!control::pid_alive(u32::MAX));
        }
    }
}
