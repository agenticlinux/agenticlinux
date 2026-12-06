//! Opening a terminal that runs `agenticdesktop shell`: the tray's left click.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    Mac,
    Windows,
}

impl Os {
    pub const CURRENT: Os = if cfg!(target_os = "macos") {
        Os::Mac
    } else if cfg!(windows) {
        Os::Windows
    } else {
        Os::Linux
    };
}

/// The command (program and arguments) that opens a terminal running
/// `<exe> shell`, or `None` if the host has no terminal we know. `which` finds
/// a program by name; `script` is where macOS's `.command` file goes.
pub fn command(
    os: Os,
    exe: &Path,
    which: &dyn Fn(&str) -> Option<PathBuf>,
    script: &Path,
) -> Option<Vec<String>> {
    let exe_s = exe.to_string_lossy().into_owned();
    let s = |p: PathBuf| p.to_string_lossy().into_owned();
    match os {
        Os::Linux => {
            // The first of these that exists. They differ in how they take the command.
            if let Some(t) = which("x-terminal-emulator") {
                return Some(vec![s(t), "-e".into(), exe_s, "shell".into()]);
            }
            if let Some(t) = which("konsole") {
                return Some(vec![s(t), "-e".into(), exe_s, "shell".into()]);
            }
            if let Some(t) = which("gnome-terminal") {
                return Some(vec![s(t), "--".into(), exe_s, "shell".into()]);
            }
            if let Some(t) = which("xterm") {
                return Some(vec![s(t), "-e".into(), exe_s, "shell".into()]);
            }
            None
        }
        // Terminal.app opens a .command file in a new window and runs it.
        Os::Mac => Some(vec![
            "/usr/bin/open".into(),
            "-a".into(),
            "Terminal".into(),
            s(script.to_path_buf()),
        ]),
        Os::Windows => {
            if let Some(wt) = which("wt") {
                return Some(vec![s(wt), exe_s, "shell".into()]);
            }
            Some(vec![
                "cmd".into(),
                "/c".into(),
                "start".into(),
                String::new(),
                "cmd".into(),
                "/k".into(),
                format!("\"{exe_s}\" shell"),
            ])
        }
    }
}

/// The `.command` file macOS opens in Terminal.app.
pub fn mac_script(exe: &Path) -> String {
    let quoted = exe.to_string_lossy().replace('\'', "'\\''");
    format!("#!/bin/sh\nexec '{quoted}' shell\n")
}

/// Opens the terminal; returns what was run, for the log.
pub fn open() -> Result<String, String> {
    let exe = crate::exes::console_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    let script = std::env::temp_dir().join(format!(
        "agenticdesktop-shell-{}.command",
        std::process::id()
    ));
    if Os::CURRENT == Os::Mac {
        std::fs::write(&script, mac_script(&exe))
            .map_err(|e| format!("cannot write {}: {e}", script.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700));
        }
    }
    let which = |name: &str| crate::tools::find_on_path(name, cfg!(windows));
    let argv = command(Os::CURRENT, &exe, &which, &script)
        .ok_or("no terminal found (tried x-terminal-emulator, konsole, gnome-terminal, xterm)")?;
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    cmd.spawn()
        .map_err(|e| format!("could not run {}: {e}", argv[0]))?;
    Ok(argv.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only(names: &'static [&'static str]) -> impl Fn(&str) -> Option<PathBuf> {
        move |n| {
            names
                .contains(&n)
                .then(|| PathBuf::from(format!("/bin/{n}")))
        }
    }

    #[test]
    fn linux_picks_the_first_terminal_it_has() {
        let exe = Path::new("/opt/ad/agenticdesktop");
        let any = command(
            Os::Linux,
            exe,
            &only(&["xterm", "konsole", "x-terminal-emulator"]),
            Path::new(""),
        )
        .unwrap();
        assert_eq!(
            any,
            [
                "/bin/x-terminal-emulator",
                "-e",
                "/opt/ad/agenticdesktop",
                "shell"
            ]
        );
        let k = command(Os::Linux, exe, &only(&["xterm", "konsole"]), Path::new("")).unwrap();
        assert_eq!(k[0], "/bin/konsole");
        let g = command(
            Os::Linux,
            exe,
            &only(&["gnome-terminal", "xterm"]),
            Path::new(""),
        )
        .unwrap();
        assert_eq!(
            g,
            [
                "/bin/gnome-terminal",
                "--",
                "/opt/ad/agenticdesktop",
                "shell"
            ]
        );
        let x = command(Os::Linux, exe, &only(&["xterm"]), Path::new("")).unwrap();
        assert_eq!(x[0], "/bin/xterm");
        assert!(command(Os::Linux, exe, &only(&[]), Path::new("")).is_none());
    }

    #[test]
    fn macos_opens_a_command_file_in_terminal_app() {
        let c = command(
            Os::Mac,
            Path::new("/Applications/a.app/x"),
            &only(&[]),
            Path::new("/tmp/s.command"),
        )
        .unwrap();
        assert_eq!(c, ["/usr/bin/open", "-a", "Terminal", "/tmp/s.command"]);
        let script = mac_script(Path::new(
            "/Applications/Agentic Desktop.app/Contents/MacOS/agenticdesktop",
        ));
        assert!(script.contains(
            "exec '/Applications/Agentic Desktop.app/Contents/MacOS/agenticdesktop' shell"
        ));
        assert!(mac_script(Path::new("/it's")).contains(r"'/it'\''s'"));
    }

    #[test]
    fn windows_prefers_windows_terminal_then_cmd() {
        let exe = Path::new(r"C:\Apps\agenticdesktop.exe");
        let wt = command(Os::Windows, exe, &only(&["wt"]), Path::new("")).unwrap();
        assert_eq!(wt, ["/bin/wt", r"C:\Apps\agenticdesktop.exe", "shell"]);
        let cmd = command(Os::Windows, exe, &only(&[]), Path::new("")).unwrap();
        assert_eq!(cmd[0], "cmd");
        assert!(
            cmd.last()
                .unwrap()
                .contains(r#""C:\Apps\agenticdesktop.exe" shell"#)
        );
    }
}
