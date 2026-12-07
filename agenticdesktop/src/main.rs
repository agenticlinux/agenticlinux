//! agenticdesktop: the command line, and the tray app where it runs in this
//! process. On Windows this is a console-subsystem program (a terminal waits
//! for it and gets its output, exit code and stdin); with no command it starts
//! `agenticdesktop-tray.exe`, the GUI-subsystem tray program, and returns.

use agenticdesktop::cli::{self, Cmd, USAGE};
use agenticdesktop::config::Config;
use agenticdesktop::launcher;

fn main() {
    // Launcher mode when started as `podman` or `openshell` (link, copy or alias), before argument parsing.
    let mut argv = std::env::args_os();
    let argv0 = argv.next().unwrap_or_default();
    let hook = launcher::hook_from_env();
    if let Some(tool) = launcher::tool_from_invocation(&argv0.to_string_lossy(), hook.as_deref()) {
        std::process::exit(launcher::run(tool, argv.collect()));
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match cli::parse(&args) {
        Ok(cmd) => cmd,
        Err(e) => {
            eprintln!("agenticdesktop: {e}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    let cfg = Config::from_env();
    match cmd {
        Cmd::Tray => run_tray(cfg),
        other => std::process::exit(cli::run(other, cfg)),
    }
}

#[cfg(windows)]
fn run_tray(cfg: Config) {
    std::process::exit(cli::launch_tray(&cfg));
}

#[cfg(not(windows))]
fn run_tray(cfg: Config) {
    agenticdesktop::run_tray(cfg);
}
