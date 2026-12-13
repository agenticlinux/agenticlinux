//! Launcher mode: `podman` and `openshell` as copies, links or MSIX aliases of this program.
//! They run the VM's own tool while the app is Ready (`agenticdesktop podman ...`), whatever
//! else the host has by those names. See the README.

use crate::cli::Cmd;
use crate::config::Config;
use crate::tools::{self, Own, is_launcher};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Names a launcher file as ours: the binary holds this text, which `launchers install` looks for in a copy.
pub const LAUNCHER_ENV: &str = "AGENTICDESKTOP_LAUNCHER";

#[used]
static LAUNCHER_MARK: &str = LAUNCHER_ENV;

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

/// Runs the launcher for `tool`: the VM's own, while the app is Ready. Returns the exit code.
pub fn run(tool: Tool, args: Vec<std::ffi::OsString>) -> i32 {
    let cfg = Config::from_env();
    match app_state(&cfg.files) {
        AppState::Ready => {
            let args = args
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
        state => {
            eprintln!(
                "agenticdesktop is not running (state: {}). Start it from the tray, or run: agenticdesktop start",
                state.label()
            );
            1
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
    // New shells have the launchers' own directory first (the app sees to it), so a terminal opened
    // before that may not, and this process may not either.
    let mut dirs: Vec<PathBuf> = crate::launchers::default_dir().ok().into_iter().collect();
    dirs.extend(
        std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .unwrap_or_default(),
    );
    let first = tools::find_in_dirs(&file, &dirs, &|_| false);
    let launcher = tools::find_in_dirs(&file, &dirs, &|p| !is_launcher(p, &own));
    describe(tool, first.as_deref(), launcher.as_deref())
}

/// The `status` line for one tool: `first` on `PATH`, and our `launcher`.
pub fn describe(tool: Tool, first: Option<&Path>, launcher: Option<&Path>) -> LauncherInfo {
    let name = tool.name();
    let show = |p: &Path| p.display().to_string();
    let plain = match (launcher, first) {
        (Some(l), Some(f)) if f != l => format!(
            "launcher {}: runs the VM's {name} while the app is Ready; but {} comes first on PATH, so plain {name} is that one (new terminals have the launcher first)",
            show(l),
            show(f)
        ),
        (Some(l), _) => format!(
            "launcher {}: runs the VM's {name} while the app is Ready",
            show(l)
        ),
        (None, Some(f)) => format!(
            "launcher not installed: plain {name} is {} (`agenticdesktop launchers install` adds the launcher)",
            show(f)
        ),
        (None, None) => format!(
            "launcher not installed, and no {name} on PATH (`agenticdesktop launchers install` adds the launcher)"
        ),
    };
    LauncherInfo {
        installed: launcher.is_some(),
        path: first.map(show),
        plain,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{hold_lock, scratch, write_status};

    fn other(code: &str) -> AppState {
        AppState::Other(code.into())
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

    #[test]
    fn status_says_how_a_plain_command_resolves() {
        let l = PathBuf::from("/x/bin/podman");
        let f = PathBuf::from("/usr/local/bin/podman");
        let info = describe(Tool::Podman, Some(&l), Some(&l));
        assert!(info.installed);
        assert_eq!(info.path.as_deref(), Some("/x/bin/podman"));
        assert!(
            info.plain.contains("runs the VM's podman"),
            "{}",
            info.plain
        );
        let info = describe(Tool::Podman, Some(&f), Some(&l));
        assert!(info.installed);
        assert!(info.plain.contains("comes first on PATH"), "{}", info.plain);
        let info = describe(Tool::OpenShell, Some(&f), None);
        assert!(!info.installed);
        assert!(
            info.plain.starts_with("launcher not installed"),
            "{}",
            info.plain
        );
        let info = describe(Tool::Podman, None, None);
        assert!(info.plain.contains("no podman on PATH"), "{}", info.plain);
        assert!(info.path.is_none());
        for info in [
            describe(Tool::Podman, None, None),
            describe(Tool::Podman, Some(&l), Some(&l)),
        ] {
            assert!(!info.plain.contains('\u{2014}'));
        }
    }
}
