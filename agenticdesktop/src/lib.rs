//! agenticdesktop: a host-side app that owns one AgenticLinux VM, run with vmmbox, and connects the host's podman and OpenShell to it.
//! Everything but the tray front-ends (`sni`, `tray`) lives here toolkit-free, so it runs and is tested without a display.

pub mod actions;
pub mod app;
pub mod apps;
pub mod cli;
pub mod config;
pub mod control;
pub mod driver;
pub mod engine;
pub mod exes;
pub mod files;
pub mod forward;
pub mod gate;
pub mod guest;
pub mod icon;
pub mod launcher;
pub mod launchers;
pub mod log;
pub mod model;
pub mod opening;
pub mod ping;
pub mod poweroff;
pub mod pull;
pub mod signals;
#[cfg(target_os = "linux")]
mod sni;
pub mod ssh;
pub mod status;
pub mod timeline;
pub mod tools;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod tray;
pub mod view;
pub mod webui;

/// Runs the tray app until it quits.
pub fn run_tray(cfg: config::Config) {
    #[cfg(target_os = "linux")]
    sni::run(cfg);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    tray::run(cfg);
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = cfg;
        eprintln!("agenticdesktop: no tray on this OS; use `agenticdesktop daemon`");
    }
}
