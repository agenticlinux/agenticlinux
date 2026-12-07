//! The clipboard, through the platform's own command if it has one: wl-copy,
//! xclip or xsel (Linux), pbcopy (macOS), clip (Windows). No library, and
//! nothing breaks without one: the text is also in `status` and the log.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// The commands to try, best first, with their arguments.
pub fn candidates(wayland: bool) -> Vec<(&'static str, &'static [&'static str])> {
    if cfg!(target_os = "macos") {
        vec![("pbcopy", &[])]
    } else if cfg!(windows) {
        vec![("clip", &[])]
    } else if wayland {
        vec![
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ]
    } else {
        vec![
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
            ("wl-copy", &[]),
        ]
    }
}

/// Puts `text` on the clipboard; returns the command that did it.
pub fn copy(text: &str) -> Result<&'static str, String> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    for (name, args) in candidates(wayland) {
        let Some(exe) =
            crate::tools::find_on_path(name, cfg!(windows)).or_else(|| system_clip(name))
        else {
            continue;
        };
        let mut cmd = Command::new(exe);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::driver::no_window(&mut cmd);
        let Ok(mut child) = cmd.spawn() else { continue };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        // xclip and wl-copy stay behind to serve the selection; do not wait for them.
        if matches!(name, "wl-copy" | "xclip" | "xsel") {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(name);
        }
        if child.wait().is_ok_and(|s| s.success()) {
            return Ok(name);
        }
    }
    Err("no clipboard command found (wl-copy, xclip, xsel, pbcopy or clip)".into())
}

fn system_clip(name: &str) -> Option<PathBuf> {
    (name == "pbcopy")
        .then(|| PathBuf::from("/usr/bin/pbcopy"))
        .filter(|p| p.is_file())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn wayland_prefers_wl_copy_and_x11_xclip() {
        assert_eq!(candidates(true)[0].0, "wl-copy");
        assert_eq!(candidates(false)[0].0, "xclip");
        assert!(candidates(false).iter().any(|c| c.0 == "xsel"));
    }
}
