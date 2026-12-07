//! Windows ships `agenticdesktop.exe` (console subsystem, runs every command) and `agenticdesktop-tray.exe`
//! (GUI subsystem, runs only the tray, so no console window opens). They sit in one directory and find each other;
//! elsewhere there is one program and both resolve to it.

use std::path::{Path, PathBuf};

/// File stem of the command-line program.
pub const CONSOLE: &str = "agenticdesktop";
/// File stem of the tray-only program.
pub const TRAY: &str = "agenticdesktop-tray";

fn is_tray(exe: &Path) -> bool {
    exe.file_stem()
        .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case(TRAY))
}

/// `stem` in the directory of `exe`, with the same extension (`.exe` or none).
fn sibling(exe: &Path, stem: &str) -> PathBuf {
    let mut name = std::ffi::OsString::from(stem);
    if let Some(ext) = exe.extension() {
        name.push(".");
        name.push(ext);
    }
    exe.with_file_name(name)
}

/// The command-line program for the program at `exe`: the tray program's
/// sibling, else `exe` itself (the only program elsewhere, and a test binary).
pub fn console_of(exe: &Path) -> PathBuf {
    if is_tray(exe) {
        sibling(exe, CONSOLE)
    } else {
        exe.to_path_buf()
    }
}

/// The tray program for the program at `exe`: always the file next to it.
pub fn tray_of(exe: &Path) -> PathBuf {
    sibling(exe, TRAY)
}

/// The command-line program for the running one (what `daemon` and `shell` start with).
pub fn console_exe() -> std::io::Result<PathBuf> {
    std::env::current_exe().map(|e| console_of(&e))
}

/// The tray program next to the current one.
pub fn tray_exe() -> std::io::Result<PathBuf> {
    std::env::current_exe().map(|e| tray_of(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn the_tray_is_the_sibling_of_the_console_program() {
        assert_eq!(
            tray_of(&p("C:/Apps/agenticdesktop.exe")),
            p("C:/Apps/agenticdesktop-tray.exe")
        );
        assert_eq!(
            tray_of(&p("/opt/agenticdesktop/bin/agenticdesktop")),
            p("/opt/agenticdesktop/bin/agenticdesktop-tray")
        );
        assert_eq!(
            tray_of(&p("agenticdesktop.exe")),
            p("agenticdesktop-tray.exe")
        );
    }

    #[cfg(windows)]
    #[test]
    fn backslash_paths_work_on_windows() {
        assert_eq!(
            tray_of(&p(r"C:\Apps\agenticdesktop.exe")),
            p(r"C:\Apps\agenticdesktop-tray.exe")
        );
        assert_eq!(
            console_of(&p(r"C:\Apps\agenticdesktop-tray.exe")),
            p(r"C:\Apps\agenticdesktop.exe")
        );
    }

    #[test]
    fn the_tray_of_the_tray_is_itself() {
        let tray = p("/x/agenticdesktop-tray.exe");
        assert_eq!(tray_of(&tray), tray);
    }

    #[test]
    fn the_console_program_of_the_tray_is_its_sibling() {
        assert_eq!(
            console_of(&p("/x/agenticdesktop-tray.exe")),
            p("/x/agenticdesktop.exe")
        );
        assert_eq!(
            console_of(&p("/x/AgenticDesktop-Tray.EXE")),
            p("/x/agenticdesktop.EXE")
        );
        assert_eq!(console_of(&p("agenticdesktop-tray")), p("agenticdesktop"));
    }

    #[test]
    fn any_other_program_is_its_own_console_program() {
        for exe in [
            "/x/agenticdesktop.exe",
            "/x/agenticdesktop",
            "/x/deps/agenticdesktop-1a2b3c",
            "/x/my-agenticdesktop-tray.exe",
        ] {
            assert_eq!(console_of(&p(exe)), p(exe));
        }
    }

    #[test]
    fn the_current_program_resolves_to_a_path() {
        // A test binary is neither of the two: it is its own console program.
        assert_eq!(console_exe().unwrap(), std::env::current_exe().unwrap());
        let tray = tray_exe().unwrap();
        assert_eq!(tray.parent(), std::env::current_exe().unwrap().parent());
        assert!(
            tray.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(TRAY)
        );
    }
}
