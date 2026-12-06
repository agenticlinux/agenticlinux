//! Launcher mode: `podman` and `openshell` as copies, links or MSIX aliases of this program.
//! They hand over to the host's real client with the VM selected while the app is Ready,
//! or run the VM's own tool when the host has no client. See the README.

use crate::cli::Cmd;
use crate::config::{CONNECTION, Config};
use crate::tools::{self, Own, is_launcher};
use serde::Serialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Nesting depth in the environment of the client a launcher runs; also marks a file as ours.
pub const LAUNCHER_ENV: &str = "AGENTICDESKTOP_LAUNCHER";

/// More nesting than this is a loop.
const MAX_DEPTH: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Podman,
    OpenShell,
}

impl Tool {
    pub const ALL: [Tool; 2] = [Tool::Podman, Tool::OpenShell];

    pub fn name(self) -> &'static str {
        match self {
            Tool::Podman => "podman",
            Tool::OpenShell => "openshell",
        }
    }

    fn override_var(self) -> &'static str {
        match self {
            Tool::Podman => "AGENTICDESKTOP_PODMAN",
            Tool::OpenShell => "AGENTICDESKTOP_OPENSHELL",
        }
    }

    fn select_flag(self) -> &'static str {
        match self {
            Tool::Podman => "--connection",
            Tool::OpenShell => "--gateway",
        }
    }

    /// Long flags (no dashes) by which the user chose a destination.
    fn destination_long(self) -> &'static [&'static str] {
        match self {
            Tool::Podman => &["connection", "url", "remote", "host"],
            Tool::OpenShell => &["gateway"],
        }
    }

    /// Short flags, which mean something else after the subcommand, so count before it only.
    fn destination_short(self) -> &'static [&'static str] {
        match self {
            Tool::Podman => &["-c", "-H", "-r"],
            Tool::OpenShell => &["-g"],
        }
    }

    fn destination_env(self) -> &'static [&'static str] {
        match self {
            Tool::Podman => &["CONTAINER_HOST", "CONTAINER_CONNECTION"],
            Tool::OpenShell => &["OPENSHELL_GATEWAY"],
        }
    }

    /// Flags before the subcommand that make it a question to the program itself.
    fn plain_flags(self) -> &'static [&'static str] {
        match self {
            Tool::Podman => &["--version", "-v", "--help", "-h"],
            Tool::OpenShell => &["--version", "-V", "--help", "-h"],
        }
    }

    /// Subcommands that do not talk to a service (or that manage where it is).
    fn plain_subcommands(self) -> &'static [&'static str] {
        match self {
            Tool::Podman => &["help", "version", "completion", "machine", "manpages"],
            Tool::OpenShell => &["help", "completions", "gateway"],
        }
    }

    /// Flags before the subcommand that take the next argument as their value.
    fn value_flags(self) -> &'static [&'static str] {
        match self {
            Tool::Podman => &[
                "cgroup-manager",
                "conmon",
                "connection",
                "events-backend",
                "hooks-dir",
                "host",
                "identity",
                "imagestore",
                "log-level",
                "module",
                "network-cmd-path",
                "network-config-dir",
                "out",
                "root",
                "runroot",
                "runtime",
                "runtime-flag",
                "ssh",
                "storage-driver",
                "storage-opt",
                "tmpdir",
                "url",
                "volumepath",
            ],
            Tool::OpenShell => &["gateway"],
        }
    }
}

/// The tool a program is started as: the file stem of `argv0`, case-insensitive, `/` or `\` separators.
pub fn tool_from_argv0(argv0: &str) -> Option<Tool> {
    let name = argv0.rsplit(['/', '\\']).next().unwrap_or(argv0);
    let name = name.to_ascii_lowercase();
    match name.strip_suffix(".exe").unwrap_or(&name) {
        "podman" => Some(Tool::Podman),
        "openshell" => Some(Tool::OpenShell),
        _ => None,
    }
}

/// Windows testing hook: the name to use as `argv[0]` when it is not `podman` or `openshell`
/// (the MSIX alias starts this program under all three names).
pub const ARGV0_ENV: &str = "AGENTICDESKTOP_ARGV0";

/// The tool from `argv0`, else from the testing hook `hook` ([`ARGV0_ENV`]).
pub fn tool_from_invocation(argv0: &str, hook: Option<&str>) -> Option<Tool> {
    tool_from_argv0(argv0).or_else(|| hook.and_then(tool_from_argv0))
}

/// The value of [`ARGV0_ENV`] on Windows; nothing elsewhere, where `argv[0]` is the name used.
pub fn hook_from_env() -> Option<String> {
    if cfg!(windows) {
        std::env::var(ARGV0_ENV).ok().filter(|v| !v.is_empty())
    } else {
        None
    }
}

/// What `launchers status` prints about how this process was started.
pub fn render_invocation(argv0: &str, hook: Option<&str>) -> String {
    let mode = match tool_from_invocation(argv0, hook) {
        Some(tool) => format!("launcher mode for {}", tool.name()),
        None => "no launcher mode".to_string(),
    };
    let mut out = format!("started as (argv[0]): {argv0}\n");
    if let Some(hook) = hook {
        out.push_str(&format!("{ARGV0_ENV}: {hook}\n"));
    }
    out.push_str(&format!("by that name this program runs: {mode}\n"));
    out
}

fn arg_str(arg: &OsString) -> &str {
    arg.to_str().unwrap_or("")
}

/// `args` with the VM selected first, unless the user chose a destination or the command needs no service.
/// Short flags count only before the subcommand; long ones anywhere before `--`.
pub fn insert_destination(
    tool: Tool,
    args: &[OsString],
    env_set: &dyn Fn(&str) -> bool,
) -> Vec<OsString> {
    if wants_selection(tool, args, env_set) {
        let mut out = vec![
            OsString::from(tool.select_flag()),
            OsString::from(CONNECTION),
        ];
        out.extend(args.iter().cloned());
        out
    } else {
        args.to_vec()
    }
}

fn wants_selection(tool: Tool, args: &[OsString], env_set: &dyn Fn(&str) -> bool) -> bool {
    if tool.destination_env().iter().any(|v| env_set(v)) {
        return false;
    }
    let mut sub: Option<&str> = None;
    let mut next: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        let a = arg_str(&args[i]);
        i += 1;
        if a == "--" {
            break;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, has_value) = match long.split_once('=') {
                Some((name, _)) => (name, true),
                None => (long, false),
            };
            if tool.destination_long().contains(&name) {
                return false;
            }
            if sub.is_none() {
                if tool
                    .plain_flags()
                    .contains(&a.split('=').next().unwrap_or(a))
                {
                    return false;
                }
                if !has_value && tool.value_flags().contains(&name) {
                    i += 1;
                }
            }
        } else if a.starts_with('-') && a.len() > 1 {
            if sub.is_none()
                && (tool.destination_short().contains(&a) || tool.plain_flags().contains(&a))
            {
                return false;
            }
        } else if sub.is_none() {
            sub = Some(a);
        } else if next.is_none() {
            next = Some(a);
        }
    }
    let Some(sub) = sub else {
        return false;
    };
    if tool.plain_subcommands().contains(&sub) {
        return false;
    }
    !(tool == Tool::Podman && sub == "system" && matches!(next, Some("connection" | "service")))
}

/// What the app is doing, as the status file and the lock say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppState {
    NotRunning,
    Ready,
    /// Running but not Ready: the state's code (`staging`, `error`, ...).
    Other(String),
}

impl AppState {
    fn label(&self) -> String {
        match self {
            AppState::NotRunning => "stopped".into(),
            AppState::Ready => "ready".into(),
            AppState::Other(code) => code.replace('_', " "),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Hand over to the host's client, selecting the VM if `select_vm`, after a stderr `note` if any.
    RunReal {
        select_vm: bool,
        note: Option<String>,
    },
    /// The host has no client: run the VM's own tool.
    RunVm,
    /// Nothing to run: say why.
    Refuse(String),
}

pub fn decide(tool: Tool, state: &AppState, real_client: bool) -> Action {
    match (state, real_client) {
        (AppState::Ready, true) => Action::RunReal {
            select_vm: true,
            note: None,
        },
        (AppState::Ready, false) => Action::RunVm,
        (AppState::NotRunning, true) => Action::RunReal {
            select_vm: false,
            note: None,
        },
        (AppState::Other(code), true) => {
            let phrase = if code == "error" {
                "in an error state".to_string()
            } else {
                code.replace('_', " ")
            };
            Action::RunReal {
                select_vm: false,
                note: Some(format!(
                    "the VM is {phrase}, using the local {}",
                    tool.name()
                )),
            }
        }
        (state, false) => Action::Refuse(format!(
            "agenticdesktop is not running (state: {}). Start it from the tray, or run: agenticdesktop start",
            state.label()
        )),
    }
}

/// The app's state as `agenticdesktop status` reads it: the lock, then the live status file.
pub fn app_state(files: &crate::files::StateFiles) -> AppState {
    match crate::status::live(files) {
        (false, _) => AppState::NotRunning,
        (true, Some(l)) if crate::control::pid_alive(l.pid) => {
            if l.state == "ready" {
                AppState::Ready
            } else {
                AppState::Other(l.state)
            }
        }
        (true, _) => AppState::Other("starting".into()),
    }
}

/// The host's own client: the override variable, else the first non-launcher on `PATH` or in `tools.rs` places.
pub fn real_client(tool: Tool) -> Option<PathBuf> {
    tools::client_from_env_or(tool.override_var(), || match tool {
        Tool::Podman => tools::find_podman(),
        Tool::OpenShell => tools::find_openshell(),
    })
}

fn depth_from(value: Option<&str>) -> u32 {
    value.and_then(|v| v.trim().parse().ok()).unwrap_or(0)
}

/// Runs the launcher for `tool`; returns the exit code, or does not return on unix when it execs the client.
pub fn run(tool: Tool, args: Vec<OsString>) -> i32 {
    let depth = depth_from(std::env::var(LAUNCHER_ENV).ok().as_deref());
    if depth >= MAX_DEPTH {
        eprintln!(
            "agenticdesktop: the {name} launcher ran itself {depth} times: the {name} it finds is \
             another launcher. Set AGENTICDESKTOP_{up} to the real {name}, or `none`.",
            name = tool.name(),
            up = tool.name().to_ascii_uppercase(),
        );
        return 1;
    }
    let cfg = Config::from_env();
    let real = real_client(tool);
    match decide(tool, &app_state(&cfg.files), real.is_some()) {
        Action::Refuse(message) => {
            eprintln!("{message}");
            1
        }
        Action::RunVm => {
            let args: Vec<String> = args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            swallow_ctrl_c();
            crate::cli::run(
                match tool {
                    Tool::Podman => Cmd::Podman(args),
                    Tool::OpenShell => Cmd::OpenShell(args),
                },
                cfg,
            )
        }
        Action::RunReal { select_vm, note } => {
            if let Some(note) = note {
                eprintln!("agenticdesktop: {note}");
            }
            let Some(real) = real else {
                return 1;
            };
            let args = if select_vm {
                insert_destination(tool, &args, &|v| {
                    std::env::var_os(v).is_some_and(|x| !x.is_empty())
                })
            } else {
                args
            };
            hand_over(tool, &real, args, depth + 1)
        }
    }
}

#[cfg(unix)]
fn hand_over(tool: Tool, real: &Path, args: Vec<OsString>, depth: u32) -> i32 {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(real)
        .arg0(tool.name())
        .args(args)
        .env(LAUNCHER_ENV, depth.to_string())
        .exec();
    eprintln!("agenticdesktop: cannot run {}: {err}", real.display());
    if err.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

#[cfg(not(unix))]
fn hand_over(_tool: Tool, real: &Path, args: Vec<OsString>, depth: u32) -> i32 {
    swallow_ctrl_c();
    match std::process::Command::new(real)
        .args(args)
        .env(LAUNCHER_ENV, depth.to_string())
        .status()
    {
        Ok(status) => crate::driver::exit_code(status),
        Err(e) => {
            eprintln!("agenticdesktop: cannot run {}: {e}", real.display());
            126
        }
    }
}

/// Windows sends Ctrl+C to the launcher too; leave it to the client.
#[cfg(windows)]
fn swallow_ctrl_c() {
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler,
    };
    use windows_sys::core::BOOL;
    unsafe extern "system" fn handler(event: u32) -> BOOL {
        BOOL::from(event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT)
    }
    // SAFETY: registers a handler function that lives for the whole process.
    unsafe {
        SetConsoleCtrlHandler(Some(handler), 1);
    }
}

#[cfg(not(windows))]
fn swallow_ctrl_c() {}

/// How a plain `podman` or `openshell` resolves now, for `agenticdesktop status`.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct LauncherInfo {
    /// A launcher of ours is on `PATH`.
    pub installed: bool,
    /// What a plain command finds first on `PATH`.
    pub path: Option<String>,
    /// The host's own client.
    pub real_client: Option<String>,
    pub plain: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Launchers {
    pub podman: LauncherInfo,
    pub openshell: LauncherInfo,
}

pub fn collect_launchers() -> Launchers {
    Launchers {
        podman: plain_info(Tool::Podman),
        openshell: plain_info(Tool::OpenShell),
    }
}

fn plain_info(tool: Tool) -> LauncherInfo {
    let own = Own::current();
    let file = tools::exe(tool.name(), cfg!(windows));
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let first = tools::find_in_dirs(&file, &dirs, &|_| false);
    let launcher = tools::find_in_dirs(&file, &dirs, &|p| !is_launcher(p, &own));
    describe(
        tool,
        first.as_deref(),
        launcher.as_deref(),
        real_client(tool).as_deref(),
        cfg!(target_os = "linux"),
    )
}

/// The `status` line for one tool: `first` on `PATH`, our `launcher`, the host's `real` client.
pub fn describe(
    tool: Tool,
    first: Option<&Path>,
    launcher: Option<&Path>,
    real: Option<&Path>,
    linux: bool,
) -> LauncherInfo {
    let name = tool.name();
    let flag = format!("{} {CONNECTION}", tool.select_flag());
    let show = |p: &Path| p.display().to_string();
    let shadowed = match (launcher, first) {
        (Some(l), Some(f)) if f != l => format!(
            "; but {} comes first on PATH, so plain {name} is that one",
            show(f)
        ),
        _ => String::new(),
    };
    let plain = match (launcher, real) {
        (Some(l), Some(r)) => format!(
            "launcher {}: runs {} with {flag} while the app is Ready, and as it is otherwise{shadowed}",
            show(l),
            show(r)
        ),
        (Some(l), None) => format!(
            "launcher {}: runs the VM's {name} while the app is Ready (no {name} on the host){shadowed}",
            show(l)
        ),
        (None, _) => {
            let install = "`agenticdesktop launchers install` adds the launcher";
            match first {
                Some(f) if tool == Tool::Podman && linux => format!(
                    "launcher not installed: plain {name} is {}, which ignores the default connection on Linux ({install}, or use {flag})",
                    show(f)
                ),
                Some(f) => format!(
                    "launcher not installed: plain {name} is {}, which {} ({install})",
                    show(f),
                    if tool == Tool::Podman {
                        "uses the default connection while the app runs"
                    } else {
                        "uses the registered gateway while the app runs"
                    }
                ),
                None => format!("launcher not installed, and no {name} on PATH ({install})"),
            }
        }
    };
    LauncherInfo {
        installed: launcher.is_some(),
        path: first.map(show),
        real_client: real.map(show),
        plain,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{hold_lock, scratch, write_status};

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn insert(tool: Tool, args: &[&str], env: &[&str]) -> Vec<String> {
        insert_destination(tool, &os(args), &|v| env.contains(&v))
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_tool_comes_from_the_name_the_program_was_started_as() {
        for (argv0, want) in [
            ("podman", Some(Tool::Podman)),
            ("podman.exe", Some(Tool::Podman)),
            ("PODMAN.EXE", Some(Tool::Podman)),
            ("Podman", Some(Tool::Podman)),
            ("/x/y/openshell", Some(Tool::OpenShell)),
            ("./openshell", Some(Tool::OpenShell)),
            (r"C:\tools\podman.exe", Some(Tool::Podman)),
            (r"C:\tools\OpenShell.EXE", Some(Tool::OpenShell)),
            ("agenticdesktop", None),
            ("agenticdesktop.exe", None),
            ("agenticdesktop-tray", None),
            ("agenticdesktop-tray.exe", None),
            ("/usr/bin/podman-remote", None),
            ("podman.sh", None),
            ("/opt/podman/agenticdesktop", None),
            (r"C:\podman\agenticdesktop.exe", None),
            ("", None),
        ] {
            assert_eq!(tool_from_argv0(argv0), want, "{argv0}");
        }
    }

    #[test]
    fn the_testing_hook_is_a_fallback_for_argv0() {
        assert_eq!(tool_from_invocation("podman", None), Some(Tool::Podman));
        assert_eq!(
            tool_from_invocation("podman.exe", Some("openshell")),
            Some(Tool::Podman)
        );
        assert_eq!(tool_from_invocation("agenticdesktop.exe", None), None);
        assert_eq!(
            tool_from_invocation(r"C:\a\agenticdesktop.exe", Some("podman")),
            Some(Tool::Podman)
        );
        assert_eq!(
            tool_from_invocation("agenticdesktop.exe", Some("OpenShell.exe")),
            Some(Tool::OpenShell)
        );
        assert_eq!(
            tool_from_invocation("agenticdesktop.exe", Some("agenticdesktop")),
            None
        );
    }

    #[test]
    fn the_invocation_text_says_what_argv0_was() {
        assert_eq!(
            render_invocation("agenticdesktop", None),
            "started as (argv[0]): agenticdesktop\nby that name this program runs: no launcher mode\n"
        );
        assert_eq!(
            render_invocation(
                r"C:\Users\e\AppData\Local\Microsoft\WindowsApps\podman.exe",
                None
            ),
            "started as (argv[0]): C:\\Users\\e\\AppData\\Local\\Microsoft\\WindowsApps\\podman.exe\nby that name this program runs: launcher mode for podman\n"
        );
        let text = render_invocation("agenticdesktop.exe", Some("openshell"));
        assert!(text.contains("AGENTICDESKTOP_ARGV0: openshell\n"), "{text}");
        assert!(text.ends_with("launcher mode for openshell\n"), "{text}");
    }

    #[test]
    fn podman_gets_the_connection_first() {
        assert_eq!(
            insert(Tool::Podman, &["ps", "-a"], &[]),
            ["--connection", "agenticdesktop", "ps", "-a"]
        );
        assert_eq!(
            insert(Tool::Podman, &["info"], &[]),
            ["--connection", "agenticdesktop", "info"]
        );
        assert_eq!(
            insert(Tool::Podman, &["--log-level", "debug", "images"], &[]),
            [
                "--connection",
                "agenticdesktop",
                "--log-level",
                "debug",
                "images"
            ]
        );
        // A subcommand's own -c and -v are not the global ones.
        assert_eq!(
            insert(
                Tool::Podman,
                &["run", "-c", "512", "-v", "/a:/b", "img"],
                &[]
            ),
            [
                "--connection",
                "agenticdesktop",
                "run",
                "-c",
                "512",
                "-v",
                "/a:/b",
                "img"
            ]
        );
        assert_eq!(
            insert(Tool::Podman, &["system", "df"], &[]),
            ["--connection", "agenticdesktop", "system", "df"]
        );
    }

    #[test]
    fn a_destination_the_user_chose_is_left_alone() {
        for args in [
            &["--connection", "other", "ps"][..],
            &["--connection=other", "ps"],
            &["-c", "other", "ps"],
            &["--url", "ssh://x", "ps"],
            &["-H", "ssh://x", "ps"],
            &["--host=ssh://x", "ps"],
            &["--remote", "ps"],
            &["-r", "ps"],
            &["ps", "--connection", "other"],
            &["ps", "--url=ssh://x"],
        ] {
            assert_eq!(insert(Tool::Podman, args, &[]), args, "{args:?}");
        }
        for var in ["CONTAINER_HOST", "CONTAINER_CONNECTION"] {
            assert_eq!(insert(Tool::Podman, &["ps"], &[var]), ["ps"], "{var}");
        }
        // The variable of the other tool does not count.
        assert_eq!(
            insert(Tool::Podman, &["ps"], &["OPENSHELL_GATEWAY"]).len(),
            3
        );
        // After `--` the arguments are the command's.
        assert_eq!(
            insert(
                Tool::Podman,
                &["run", "img", "--", "--connection", "x"],
                &[]
            )
            .len(),
            7
        );
    }

    #[test]
    fn podman_commands_that_do_not_talk_to_a_service_stay_plain() {
        for args in [
            &[][..],
            &["--version"],
            &["-v"],
            &["version"],
            &["help"],
            &["--help"],
            &["-h"],
            &["completion", "bash"],
            &["machine", "list"],
            &["--log-level", "debug", "machine", "init"],
            &["system", "connection", "list"],
            &["system", "service", "--time", "0"],
            &["manpages", "/tmp"],
        ] {
            assert_eq!(insert(Tool::Podman, args, &[]), args, "{args:?}");
        }
    }

    #[test]
    fn openshell_gets_the_gateway_first() {
        assert_eq!(
            insert(Tool::OpenShell, &["sandbox", "list"], &[]),
            ["--gateway", "agenticdesktop", "sandbox", "list"]
        );
        assert_eq!(
            insert(Tool::OpenShell, &["status"], &[]),
            ["--gateway", "agenticdesktop", "status"]
        );
        for args in [
            &["--gateway", "mine", "status"][..],
            &["--gateway=mine", "status"],
            &["-g", "mine", "status"],
            &["status", "--gateway", "mine"],
            &[],
            &["--version"],
            &["-V"],
            &["--help"],
            &["help"],
            &["completions", "bash"],
            &["gateway", "list"],
        ] {
            assert_eq!(insert(Tool::OpenShell, args, &[]), args, "{args:?}");
        }
        assert_eq!(
            insert(Tool::OpenShell, &["status"], &["OPENSHELL_GATEWAY"]),
            ["status"]
        );
        assert_eq!(
            insert(Tool::OpenShell, &["status"], &["CONTAINER_HOST"]).len(),
            3
        );
    }

    #[test]
    fn arguments_that_are_not_utf8_are_passed_on_untouched() {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let odd = OsString::from_vec(vec![0x66, 0xff, 0x6f]);
            let args = vec![OsString::from("ps"), odd.clone()];
            let out = insert_destination(Tool::Podman, &args, &|_| false);
            assert_eq!(out.len(), 4);
            assert_eq!(out[3], odd);
        }
    }

    fn other(code: &str) -> AppState {
        AppState::Other(code.into())
    }

    #[test]
    fn every_state_and_client_case_has_an_answer() {
        let select = Action::RunReal {
            select_vm: true,
            note: None,
        };
        let plain = Action::RunReal {
            select_vm: false,
            note: None,
        };
        for tool in Tool::ALL {
            assert_eq!(decide(tool, &AppState::Ready, true), select);
            assert_eq!(decide(tool, &AppState::Ready, false), Action::RunVm);
            assert_eq!(decide(tool, &AppState::NotRunning, true), plain);
            let Action::Refuse(message) = decide(tool, &AppState::NotRunning, false) else {
                panic!("not refused");
            };
            assert!(
                message.contains("agenticdesktop is not running"),
                "{message}"
            );
            assert!(message.contains("state: stopped"), "{message}");
            assert!(
                message.ends_with("Start it from the tray, or run: agenticdesktop start"),
                "{message}"
            );
        }
        for code in [
            "checking",
            "pulling",
            "starting",
            "staging",
            "configuring",
            "shutting_down",
            "stopped",
            "error",
        ] {
            let Action::RunReal { select_vm, note } = decide(Tool::Podman, &other(code), true)
            else {
                panic!("{code}");
            };
            assert!(!select_vm, "{code}");
            let note = note.unwrap_or_default();
            assert!(note.starts_with("the VM is "), "{note}");
            assert!(note.ends_with(", using the local podman"), "{note}");
            assert!(!note.contains('_'), "{note}");
            let Action::Refuse(message) = decide(Tool::OpenShell, &other(code), false) else {
                panic!("{code}");
            };
            assert!(
                message.contains(&format!("state: {}", code.replace('_', " "))),
                "{message}"
            );
        }
        assert_eq!(
            decide(Tool::Podman, &other("staging"), true),
            Action::RunReal {
                select_vm: false,
                note: Some("the VM is staging, using the local podman".into())
            }
        );
        assert_eq!(
            decide(Tool::OpenShell, &other("error"), true),
            Action::RunReal {
                select_vm: false,
                note: Some("the VM is in an error state, using the local openshell".into())
            }
        );
    }

    #[test]
    fn the_nesting_depth_comes_from_the_variable() {
        assert_eq!(depth_from(None), 0);
        assert_eq!(depth_from(Some("1")), 1);
        assert_eq!(depth_from(Some(" 3 ")), 3);
        assert_eq!(depth_from(Some("yes")), 0);
    }

    #[test]
    fn the_app_state_needs_the_lock_and_a_live_writer() {
        let dir = scratch("launcher-state");
        let me = std::process::id();
        let files = crate::files::StateFiles::new(dir.clone(), "t");
        assert_eq!(app_state(&files), AppState::NotRunning);
        // A status file with nobody holding the lock is a dead app's.
        write_status(&files, me, "ready", 0);
        assert_eq!(app_state(&files), AppState::NotRunning);
        let held = hold_lock(&files);
        assert_eq!(app_state(&files), AppState::Ready);
        write_status(&files, me, "staging", 0);
        assert_eq!(app_state(&files), other("staging"));
        // A file whose writer is gone is not believed.
        write_status(&files, u32::MAX, "ready", 0);
        assert_eq!(app_state(&files), other("starting"));
        drop(held);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn status_says_how_a_plain_command_resolves() {
        let l = p("/usr/local/bin/podman");
        let r = p("/usr/bin/podman");
        let info = describe(Tool::Podman, Some(&l), Some(&l), Some(&r), true);
        assert!(info.installed);
        assert_eq!(info.path.as_deref(), Some("/usr/local/bin/podman"));
        assert_eq!(info.real_client.as_deref(), Some("/usr/bin/podman"));
        assert!(
            info.plain
                .contains("runs /usr/bin/podman with --connection agenticdesktop"),
            "{}",
            info.plain
        );
        let info = describe(Tool::OpenShell, Some(&l), Some(&l), Some(&r), true);
        assert!(
            info.plain.contains("--gateway agenticdesktop"),
            "{}",
            info.plain
        );
        // No client on the host: the VM's own tool.
        let info = describe(Tool::Podman, Some(&l), Some(&l), None, true);
        assert!(
            info.plain.contains("runs the VM's podman"),
            "{}",
            info.plain
        );
        // Something else comes first on PATH.
        let info = describe(Tool::Podman, Some(&r), Some(&l), Some(&r), true);
        assert!(info.installed);
        assert!(info.plain.contains("comes first on PATH"), "{}", info.plain);
        // No launcher: the host's podman as it is (Linux ignores the connection).
        let info = describe(Tool::Podman, Some(&r), None, Some(&r), true);
        assert!(!info.installed);
        assert!(
            info.plain.starts_with("launcher not installed"),
            "{}",
            info.plain
        );
        assert!(
            info.plain.contains("ignores the default connection"),
            "{}",
            info.plain
        );
        let info = describe(Tool::Podman, Some(&r), None, Some(&r), false);
        assert!(
            info.plain.contains("uses the default connection"),
            "{}",
            info.plain
        );
        let info = describe(Tool::OpenShell, Some(&r), None, Some(&r), true);
        assert!(info.plain.contains("registered gateway"), "{}", info.plain);
        let info = describe(Tool::Podman, None, None, None, true);
        assert!(info.plain.contains("no podman on PATH"), "{}", info.plain);
        assert!(info.path.is_none());
        for info in [
            describe(Tool::Podman, None, None, None, true),
            describe(Tool::Podman, Some(&l), Some(&l), Some(&r), true),
        ] {
            assert!(!info.plain.contains('\u{2014}'));
        }
    }
}
