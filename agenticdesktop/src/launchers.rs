//! `agenticdesktop launchers install|remove|status [DIR]`: puts `podman` and `openshell` launchers in a directory
//! (links on unix, copies on Windows). Only files of ours are replaced or removed.

use crate::launcher::{LAUNCHER_ENV, Tool};
use crate::tools::same_contents;
use std::path::{Path, PathBuf};

/// How a launcher is made, and what the file is called.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// A symbolic link to the program, else a copy of it.
    pub symlink: bool,
    pub suffix: &'static str,
}

impl Layout {
    pub fn native() -> Self {
        if cfg!(windows) {
            Self {
                symlink: false,
                suffix: ".exe",
            }
        } else {
            Self {
                symlink: true,
                suffix: "",
            }
        }
    }

    fn file(self, tool: Tool) -> String {
        format!("{}{}", tool.name(), self.suffix)
    }
}

/// What is at the launcher's path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Missing,
    /// One of ours; `current` if it is what an install would make now.
    Ours {
        current: bool,
    },
    /// Something else, described.
    Foreign(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Done {
    Created,
    Updated,
    Unchanged,
    Removed,
    Absent,
    /// Not ours: not touched.
    Refused(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub done: Done,
}

/// Only the launchers live in `~/.local/share/agenticdesktop/bin` on unix, so nothing there is another
/// program's and the directory can go ahead of everything else on `PATH`. On Windows: the directory of
/// the console program.
pub fn default_dir() -> Result<PathBuf, String> {
    if cfg!(windows) {
        let exe =
            crate::exes::console_exe().map_err(|e| format!("cannot find this program: {e}"))?;
        exe.parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "cannot find this program's directory".into())
    } else {
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".local/share/agenticdesktop/bin"))
            .ok_or_else(|| "HOME is not set: give a directory".into())
    }
}

/// The program the launchers are links or copies of: the real file, not a link to it.
pub fn program() -> Result<PathBuf, String> {
    let exe = crate::exes::console_exe().map_err(|e| format!("cannot find this program: {e}"))?;
    if cfg!(windows) {
        Ok(exe)
    } else {
        exe.canonicalize()
            .map_err(|e| format!("cannot resolve {}: {e}", exe.display()))
    }
}

fn is_program_name(path: &Path) -> bool {
    path.file_stem().is_some_and(|s| {
        s.to_string_lossy()
            .eq_ignore_ascii_case(crate::exes::CONSOLE)
    })
}

/// Whether a binary names the launcher variable; a script is the host's own wrapper.
fn mentions_launcher(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let needle = LAUNCHER_ENV.as_bytes();
    !bytes.starts_with(b"#!") && bytes.windows(needle.len()).any(|w| w == needle)
}

pub fn inspect(path: &Path, program: &Path, layout: Layout) -> Found {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Found::Missing;
    };
    if meta.file_type().is_symlink() {
        let Ok(link) = std::fs::read_link(path) else {
            return Found::Foreign("a link that cannot be read".into());
        };
        if !is_program_name(&link) {
            return Found::Foreign(format!("a link to {}", link.display()));
        }
        let resolved = path.canonicalize().ok();
        let current =
            layout.symlink && resolved.is_some() && resolved == program.canonicalize().ok();
        return Found::Ours { current };
    }
    if meta.is_file() {
        if same_contents(path, program) {
            return Found::Ours {
                current: !layout.symlink,
            };
        }
        if mentions_launcher(path) {
            return Found::Ours { current: false };
        }
        return Found::Foreign("another program".into());
    }
    Found::Foreign("something that is not a file".into())
}

#[cfg(unix)]
fn link(program: &Path, at: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(program, at)
}

#[cfg(not(unix))]
fn link(_program: &Path, _at: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("links are not made on this OS"))
}

/// Puts a launcher at `path` via a sibling file, so an old one is replaced in one step.
fn make(program: &Path, path: &Path, layout: Layout) -> std::io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = path.with_file_name(format!(".{name}.new"));
    let _ = std::fs::remove_file(&temp);
    let result = if layout.symlink {
        link(program, &temp)
    } else {
        std::fs::copy(program, &temp).map(drop)
    }
    .and_then(|()| std::fs::rename(&temp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Makes the launchers in `dir` (created if missing); refuses to replace anything not ours.
pub fn install(dir: &Path, program: &Path, layout: Layout) -> Result<Vec<Entry>, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(Tool::ALL
        .iter()
        .map(|&tool| {
            let path = dir.join(layout.file(tool));
            let done = match inspect(&path, program, layout) {
                Found::Foreign(what) => Done::Refused(what),
                Found::Ours { current: true } => Done::Unchanged,
                found => match make(program, &path, layout) {
                    Ok(()) if found == Found::Missing => Done::Created,
                    Ok(()) => Done::Updated,
                    Err(e) => Done::Failed(e.to_string()),
                },
            };
            Entry { path, done }
        })
        .collect())
}

/// Removes the launchers of ours from `dir`; what else is there is not touched.
pub fn remove(dir: &Path, program: &Path, layout: Layout) -> Vec<Entry> {
    Tool::ALL
        .iter()
        .map(|&tool| {
            let path = dir.join(layout.file(tool));
            let done = match inspect(&path, program, layout) {
                Found::Missing => Done::Absent,
                Found::Foreign(what) => Done::Refused(what),
                Found::Ours { .. } => match std::fs::remove_file(&path) {
                    Ok(()) => Done::Removed,
                    Err(e) => Done::Failed(e.to_string()),
                },
            };
            Entry { path, done }
        })
        .collect()
}

pub fn status(dir: &Path, program: &Path, layout: Layout) -> Vec<(PathBuf, Found)> {
    Tool::ALL
        .iter()
        .map(|&tool| {
            let path = dir.join(layout.file(tool));
            let found = inspect(&path, program, layout);
            (path, found)
        })
        .collect()
}

fn on_path(dir: &Path) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let want = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    std::env::split_paths(&path).any(|d| d == dir || d.canonicalize().is_ok_and(|d| d == want))
}

const BEGIN: &str = "# >>> agenticdesktop >>>";
const END: &str = "# <<< agenticdesktop <<<";

/// `text` with the block that puts `dir` first on `PATH`: the one already there replaced, else added at the end.
fn with_block(text: &str, dir: &str) -> Result<String, String> {
    let block = format!("{BEGIN}\nexport PATH=\"{dir}:$PATH\"\n{END}\n");
    let rest = without_block(text)?;
    let sep = if rest.is_empty() || rest.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    Ok(format!("{rest}{sep}{block}"))
}

/// `text` without our block. Markers that do not make exactly one block, in order, are an error:
/// guessing could cut what the user wrote between them.
fn without_block(text: &str) -> Result<String, String> {
    let (begins, ends) = (text.matches(BEGIN).count(), text.matches(END).count());
    if (begins, ends) == (0, 0) {
        return Ok(text.to_string());
    }
    match (text.find(BEGIN), text.find(END)) {
        (Some(a), Some(b)) if (begins, ends) == (1, 1) && a < b => {
            let after = &text[b + END.len()..];
            let after = after.strip_prefix('\n').unwrap_or(after);
            Ok(format!("{}{after}", &text[..a]))
        }
        _ => Err("its agenticdesktop markers are not one block: fix or remove them".into()),
    }
}

/// The shells' startup files that exist, and `~/.zshrc` on a Mac. They are read after `path_helper`,
/// which would put `/usr/local/bin` first again.
fn rc_files() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
    else {
        return Vec::new();
    };
    // zsh is the Mac's shell, whatever `SHELL` says here.
    let zsh = cfg!(target_os = "macos") || std::env::var("SHELL").is_ok_and(|s| s.ends_with("zsh"));
    [".zshrc", ".bashrc", ".bash_profile"]
        .into_iter()
        .map(|f| home.join(f))
        .filter(|p| p.exists() || (zsh && p.ends_with(".zshrc")))
        .collect()
}

/// Makes `dir` first on `PATH` in new shells (`install`), or stops doing it. Only our own block is touched.
pub fn set_path(dir: &Path, install: bool) -> Vec<(PathBuf, Result<bool, String>)> {
    let home = std::env::var("HOME").unwrap_or_default();
    let shown = dir.to_string_lossy().replacen(&home, "$HOME", 1);
    edit_files(rc_files(), &shown, install)
}

fn edit_files(
    files: Vec<PathBuf>,
    shown: &str,
    install: bool,
) -> Vec<(PathBuf, Result<bool, String>)> {
    files
        .into_iter()
        .map(|file| {
            // Unreadable (not UTF-8, say) is left alone: writing would drop what is there.
            let old = match std::fs::read_to_string(&file) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(e) => return (file, Err(format!("not read: {e}"))),
            };
            let new = if install {
                with_block(&old, shown)
            } else {
                without_block(&old)
            };
            let new = match new {
                Ok(new) => new,
                Err(e) => return (file, Err(e)),
            };
            let done = if new == old {
                Ok(false)
            } else {
                std::fs::write(&file, new)
                    .map(|()| true)
                    .map_err(|e| e.to_string())
            };
            (file, done)
        })
        .collect()
}

/// Makes the launchers in `dir` and puts it first on `PATH` (unix); returns the entries and what to say.
pub fn install_all(
    dir: &Path,
    program: &Path,
    layout: Layout,
) -> Result<(Vec<Entry>, String), String> {
    let entries = install(dir, program, layout)?;
    let mut said = render(&entries);
    if cfg!(unix) {
        said.push_str(&render_path(&set_path(dir, true)));
    }
    Ok((entries, said))
}

fn render_path(done: &[(PathBuf, Result<bool, String>)]) -> String {
    done.iter()
        .filter_map(|(file, r)| match r {
            Ok(true) => Some(format!("{}: PATH updated\n", file.display())),
            Ok(false) => None,
            Err(e) => Some(format!("{}: not updated: {e}\n", file.display())),
        })
        .collect()
}

fn describe(done: &Done) -> String {
    match done {
        Done::Created => "created".into(),
        Done::Updated => "updated (it was an older launcher of ours)".into(),
        Done::Unchanged => "already in place".into(),
        Done::Removed => "removed".into(),
        Done::Absent => "not there".into(),
        Done::Refused(what) => format!("left alone, it is {what} and not one of our launchers"),
        Done::Failed(e) => format!("failed: {e}"),
    }
}

/// The report of an install or a remove, one line per launcher.
pub fn render(entries: &[Entry]) -> String {
    entries
        .iter()
        .map(|e| format!("{}: {}\n", e.path.display(), describe(&e.done)))
        .collect()
}

pub fn render_status(found: &[(PathBuf, Found)], dir: &Path) -> String {
    let mut out = String::new();
    for (path, found) in found {
        let what = match found {
            Found::Missing => "not installed".to_string(),
            Found::Ours { current: true } => "launcher (current)".to_string(),
            Found::Ours { current: false } => {
                "launcher of ours, out of date (`agenticdesktop launchers install` renews it)"
                    .into()
            }
            Found::Foreign(what) => format!("{what}, not one of our launchers"),
        };
        out.push_str(&format!("{}: {what}\n", path.display()));
    }
    if !on_path(dir) {
        out.push_str(&format!("{} is not on PATH\n", dir.display()));
    }
    out
}

fn failed(entries: &[Entry]) -> bool {
    entries
        .iter()
        .any(|e| matches!(e.done, Done::Refused(_) | Done::Failed(_)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Remove,
    Status,
}

/// The command: returns the exit code.
pub fn run(action: Action, dir: Option<PathBuf>) -> i32 {
    let go = || -> Result<i32, String> {
        let packaged = dir.is_none() && crate::tools::Own::current().packaged;
        let dir = match dir {
            Some(d) => d,
            None => default_dir()?,
        };
        let program = program()?;
        let layout = Layout::native();
        Ok(match action {
            Action::Install => {
                let (entries, said) = install_all(&dir, &program, layout)?;
                print!("{said}");
                if !on_path(&dir) {
                    println!(
                        "{} is not on PATH here yet: new terminals have it first",
                        dir.display()
                    );
                }
                println!(
                    "Plain podman and openshell now go to AgenticDesktop's VM while the app is running, and are the host's own otherwise."
                );
                if failed(&entries) {
                    eprintln!("agenticdesktop: some launchers were not made (see above)");
                    1
                } else {
                    0
                }
            }
            Action::Remove => {
                let entries = remove(&dir, &program, layout);
                print!("{}", render(&entries));
                if cfg!(unix) {
                    print!("{}", render_path(&set_path(&dir, false)));
                }
                i32::from(entries.iter().any(|e| matches!(e.done, Done::Failed(_))))
            }
            Action::Status => {
                if packaged {
                    println!(
                        "agenticdesktop, podman and openshell are the execution aliases of this package (one extension, all three start agenticdesktop.exe); there are no launcher files to list"
                    );
                } else {
                    print!("{}", render_status(&status(&dir, &program, layout), &dir));
                }
                let argv0 = std::env::args_os().next().unwrap_or_default();
                print!(
                    "{}",
                    crate::launcher::render_invocation(
                        &argv0.to_string_lossy(),
                        crate::launcher::hook_from_env().as_deref()
                    )
                );
                0
            }
        })
    };
    match go() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("agenticdesktop: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_startup_file_that_cannot_be_read_is_left_as_it_is() {
        let dir = crate::files::scratch("rc-bytes");
        let (bad, new) = (dir.join("bad"), dir.join("new"));
        std::fs::write(&bad, b"alias x=\xff\xfe\n").unwrap();
        let done = edit_files(vec![bad.clone(), new.clone()], "$HOME/b", true);
        assert!(done[0].1.is_err());
        assert_eq!(std::fs::read(&bad).unwrap(), b"alias x=\xff\xfe\n");
        assert_eq!(done[1].1, Ok(true), "a missing file is made");
        assert!(std::fs::read_to_string(&new).unwrap().contains(BEGIN));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_path_block_is_added_once_replaced_and_removed_without_touching_the_rest() {
        let rc = "export A=1\nalias ll='ls -l'";
        let with = with_block(rc, "$HOME/x/bin").unwrap();
        assert!(with.starts_with("export A=1\nalias ll='ls -l'\n# >>> agenticdesktop >>>\n"));
        assert!(with.ends_with("export PATH=\"$HOME/x/bin:$PATH\"\n# <<< agenticdesktop <<<\n"));
        assert_eq!(
            with_block(&with, "$HOME/x/bin").unwrap(),
            with,
            "idempotent"
        );
        let moved = with_block(&with, "$HOME/y/bin").unwrap();
        assert_eq!(moved.matches(BEGIN).count(), 1);
        assert!(moved.contains("$HOME/y/bin") && !moved.contains("$HOME/x/bin"));
        assert_eq!(without_block(&with).unwrap(), format!("{rc}\n"));
        assert_eq!(without_block("export A=1\n").unwrap(), "export A=1\n");
        assert_eq!(
            with_block("", "d").unwrap(),
            "# >>> agenticdesktop >>>\nexport PATH=\"d:$PATH\"\n# <<< agenticdesktop <<<\n"
        );
        // Text after the block stays too.
        let after = format!("{with}export B=2\n");
        assert_eq!(
            without_block(&after).unwrap(),
            format!("{rc}\nexport B=2\n")
        );
    }

    #[test]
    fn markers_that_are_not_one_block_are_an_error_and_cut_nothing() {
        for text in [
            format!("{BEGIN}\nexport KEEP=1\n"),
            format!("export KEEP=1\n{END}\n"),
            format!("{END}\nexport KEEP=1\n{BEGIN}\n"),
            format!("{BEGIN}\n{END}\n{BEGIN}\nexport KEEP=1\n{END}\n"),
        ] {
            assert!(with_block(&text, "d").is_err(), "{text}");
            assert!(without_block(&text).is_err(), "{text}");
        }
    }

    use super::*;
    use crate::files::scratch;

    /// A stand-in for the program: its bytes name the launcher variable, as the real one's do.
    fn program_in(dir: &Path) -> PathBuf {
        let path = dir.join("agenticdesktop");
        std::fs::write(&path, format!("program {LAUNCHER_ENV} 1.0")).unwrap();
        path
    }

    const COPY: Layout = Layout {
        symlink: false,
        suffix: "",
    };
    #[cfg(unix)]
    const LINK: Layout = Layout {
        symlink: true,
        suffix: "",
    };

    fn done(entries: &[Entry]) -> Vec<Done> {
        entries.iter().map(|e| e.done.clone()).collect()
    }

    #[cfg(unix)]
    #[test]
    fn links_are_made_once_and_point_at_the_program() {
        let root = scratch("launchers-link");
        let program = program_in(&root).canonicalize().unwrap();
        let dir = root.join("bin");
        let first = install(&dir, &program, LINK).unwrap();
        assert_eq!(done(&first), [Done::Created, Done::Created]);
        for name in ["podman", "openshell"] {
            assert_eq!(
                std::fs::read_link(dir.join(name)).unwrap(),
                program,
                "{name}"
            );
        }
        let again = install(&dir, &program, LINK).unwrap();
        assert_eq!(done(&again), [Done::Unchanged, Done::Unchanged]);
        let found = status(&dir, &program, LINK);
        assert!(
            found
                .iter()
                .all(|(_, f)| *f == Found::Ours { current: true })
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_program_that_moved_is_ours_and_is_renewed() {
        let root = scratch("launchers-moved");
        let old = root.join("old");
        std::fs::create_dir_all(&old).unwrap();
        let old_program = program_in(&old).canonicalize().unwrap();
        let dir = root.join("bin");
        install(&dir, &old_program, LINK).unwrap();
        std::fs::remove_dir_all(&old).unwrap();
        let program = program_in(&root).canonicalize().unwrap();
        assert_eq!(
            status(&dir, &program, LINK)[0].1,
            Found::Ours { current: false }
        );
        let renewed = install(&dir, &program, LINK).unwrap();
        assert_eq!(done(&renewed), [Done::Updated, Done::Updated]);
        assert_eq!(std::fs::read_link(dir.join("podman")).unwrap(), program);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_relative_link_to_the_program_is_ours() {
        let root = scratch("launchers-relative");
        let program = program_in(&root);
        std::os::unix::fs::symlink("agenticdesktop", root.join("podman")).unwrap();
        assert_eq!(
            inspect(&root.join("podman"), &program, LINK),
            Found::Ours { current: true }
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn what_is_not_ours_is_neither_replaced_nor_removed() {
        let root = scratch("launchers-foreign");
        let program = program_in(&root).canonicalize().unwrap();
        let dir = root.join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        // The host's podman, a file, and an openshell that is a link to it.
        std::fs::write(dir.join("podman"), "#!/bin/sh\necho real podman\n").unwrap();
        std::fs::write(root.join("real-openshell"), "real").unwrap();
        std::os::unix::fs::symlink(root.join("real-openshell"), dir.join("openshell")).unwrap();
        let entries = install(&dir, &program, LINK).unwrap();
        assert!(matches!(entries[0].done, Done::Refused(_)), "{entries:?}");
        assert!(matches!(entries[1].done, Done::Refused(_)), "{entries:?}");
        assert!(failed(&entries));
        assert_eq!(
            std::fs::read_to_string(dir.join("podman")).unwrap(),
            "#!/bin/sh\necho real podman\n"
        );
        assert_eq!(
            std::fs::read_link(dir.join("openshell")).unwrap(),
            root.join("real-openshell")
        );
        let text = render(&entries);
        assert!(text.contains("left alone"), "{text}");
        let removed = remove(&dir, &program, LINK);
        assert!(removed.iter().all(|e| matches!(e.done, Done::Refused(_))));
        assert!(dir.join("podman").exists());
        assert!(dir.join("openshell").exists());
        // A directory of that name is not ours either.
        std::fs::remove_file(dir.join("openshell")).unwrap();
        std::fs::create_dir(dir.join("openshell")).unwrap();
        assert!(matches!(
            install(&dir, &program, LINK).unwrap()[1].done,
            Done::Refused(_)
        ));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn remove_takes_away_ours_only() {
        let root = scratch("launchers-remove");
        let program = program_in(&root).canonicalize().unwrap();
        let dir = root.join("bin");
        install(&dir, &program, LINK).unwrap();
        std::fs::write(dir.join("other"), "x").unwrap();
        let removed = remove(&dir, &program, LINK);
        assert_eq!(done(&removed), [Done::Removed, Done::Removed]);
        assert!(!dir.join("podman").exists());
        assert!(dir.join("other").exists());
        assert_eq!(
            done(&remove(&dir, &program, LINK)),
            [Done::Absent, Done::Absent]
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn copies_are_made_renewed_and_removed() {
        let root = scratch("launchers-copy");
        let program = program_in(&root);
        let dir = root.join("bin");
        let first = install(&dir, &program, COPY).unwrap();
        assert_eq!(done(&first), [Done::Created, Done::Created]);
        assert!(same_contents(&dir.join("podman"), &program));
        assert_eq!(
            done(&install(&dir, &program, COPY).unwrap()),
            [Done::Unchanged, Done::Unchanged]
        );
        // The program is upgraded: the old copies still mention the variable, so they are ours.
        std::fs::write(&program, format!("newer {LAUNCHER_ENV} 2.0")).unwrap();
        assert_eq!(
            status(&dir, &program, COPY)[1].1,
            Found::Ours { current: false }
        );
        assert_eq!(
            done(&install(&dir, &program, COPY).unwrap()),
            [Done::Updated, Done::Updated]
        );
        assert!(same_contents(&dir.join("openshell"), &program));
        assert_eq!(
            done(&remove(&dir, &program, COPY)),
            [Done::Removed, Done::Removed]
        );
        assert!(!dir.join("podman").exists());
        assert!(
            std::fs::read_dir(&dir).unwrap().next().is_none(),
            "no temporary file is left"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_host_wrapper_script_that_names_the_variable_is_not_ours() {
        let root = scratch("launchers-wrapper");
        let program = program_in(&root);
        let dir = root.join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        let wrapper = format!("#!/bin/sh\nunset {LAUNCHER_ENV}\nexec /usr/bin/podman \"$@\"\n");
        std::fs::write(dir.join("podman"), &wrapper).unwrap();
        assert!(matches!(
            status(&dir, &program, COPY)[0].1,
            Found::Foreign(_)
        ));
        assert!(matches!(
            install(&dir, &program, COPY).unwrap()[0].done,
            Done::Refused(_)
        ));
        assert!(matches!(
            remove(&dir, &program, COPY)[0].done,
            Done::Refused(_)
        ));
        assert_eq!(
            std::fs::read_to_string(dir.join("podman")).unwrap(),
            wrapper
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_copy_that_is_not_ours_is_refused() {
        let root = scratch("launchers-copy-foreign");
        let program = program_in(&root);
        let dir = root.join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("podman"), "MZ the real podman").unwrap();
        let entries = install(&dir, &program, COPY).unwrap();
        assert!(matches!(entries[0].done, Done::Refused(_)));
        assert_eq!(entries[1].done, Done::Created);
        assert_eq!(
            std::fs::read_to_string(dir.join("podman")).unwrap(),
            "MZ the real podman"
        );
        assert!(failed(&entries));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn exe_suffixed_names_are_used_where_the_layout_says() {
        let root = scratch("launchers-exe");
        let program = program_in(&root);
        let layout = Layout {
            symlink: false,
            suffix: ".exe",
        };
        let entries = install(&root.join("bin"), &program, layout).unwrap();
        assert!(entries[0].path.ends_with("podman.exe"));
        assert!(entries[1].path.ends_with("openshell.exe"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_native_layout_matches_the_os() {
        let native = Layout::native();
        assert_eq!(native.symlink, cfg!(unix));
        assert_eq!(native.suffix, if cfg!(windows) { ".exe" } else { "" });
    }

    #[test]
    fn the_status_text_says_what_each_one_is() {
        let root = scratch("launchers-status");
        let program = program_in(&root);
        let dir = root.join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("openshell"), "host's own").unwrap();
        install(&dir, &program, COPY).unwrap();
        let text = render_status(&status(&dir, &program, COPY), &dir);
        assert!(text.contains("podman: launcher (current)"), "{text}");
        assert!(text.contains("not one of our launchers"), "{text}");
        assert!(text.contains("is not on PATH"), "{text}");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
