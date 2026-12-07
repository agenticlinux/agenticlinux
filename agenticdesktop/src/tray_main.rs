//! agenticdesktop-tray: only the tray app; on Windows a GUI-subsystem program, so starting it opens no console.
//! It takes no arguments and prints nothing.

#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    agenticdesktop::run_tray(agenticdesktop::config::Config::from_env());
}
