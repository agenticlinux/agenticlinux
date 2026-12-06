//! Finding the programs the app drives: vmmbox, the OpenSSH client, and the
//! host's own podman and openshell, if it has them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub const VMMBOX_INSTALL_HINT: &str = "install vmmbox: `brew install ericcurtin/tap/vmmbox`, or on Windows \
`scoop bucket add vmmbox https://github.com/ericcurtin/scoop-bucket` then `scoop install vmmbox`";

pub const PODMAN_INSTALL_HINT: &str = "install a podman client (https://podman.io/docs/installation): \
`brew install podman` on macOS, `dnf install podman` or `apt install podman` on Linux, \
`scoop install podman` on Windows";

pub const OPENSHELL_INSTALL_HINT: &str =
    "install the OpenShell CLI (https://github.com/NVIDIA/OpenShell)";

pub fn exe(name: &str, windows: bool) -> String {
    if windows {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// Whether `path` can be run: on unix it needs an execute bit, so a 0644 file earlier on `PATH` hides nothing.
pub fn is_runnable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    meta.is_file()
}

/// Everything `find_vmmbox` looks at, so the order is testable.
#[derive(Clone, Debug, Default)]
pub struct Search {
    /// `AGENTICDESKTOP_VMMBOX`.
    pub env_override: Option<PathBuf>,
    /// The directory of this executable, and of where its symlink points.
    pub exe_dirs: Vec<PathBuf>,
    pub path: Option<OsString>,
    /// The user's home (Scoop lives under it) and `SCOOP`, on Windows.
    pub home: Option<PathBuf>,
    pub scoop: Option<PathBuf>,
    pub windows: bool,
}

impl Search {
    pub fn current() -> Self {
        let exe = std::env::current_exe().ok();
        let resolved = exe.as_deref().and_then(|e| e.canonicalize().ok());
        let mut exe_dirs: Vec<PathBuf> = [exe.as_deref(), resolved.as_deref()]
            .into_iter()
            .flatten()
            .filter_map(Path::parent)
            .map(Path::to_path_buf)
            .collect();
        exe_dirs.dedup();
        Self {
            env_override: std::env::var_os("AGENTICDESKTOP_VMMBOX")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            exe_dirs,
            path: std::env::var_os("PATH"),
            home: std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(PathBuf::from),
            scoop: std::env::var_os("SCOOP").map(PathBuf::from),
            windows: cfg!(windows),
        }
    }

    /// The places to look, best first, after the override.
    pub fn candidates(&self, name: &str) -> Vec<PathBuf> {
        let file = exe(name, self.windows);
        let mut dirs: Vec<PathBuf> = self.exe_dirs.clone();
        if let Some(path) = &self.path {
            dirs.extend(std::env::split_paths(path));
        }
        for brew in [
            "/opt/homebrew/bin",
            "/home/linuxbrew/.linuxbrew/bin",
            "/usr/local/bin",
        ] {
            dirs.push(PathBuf::from(brew));
        }
        if self.windows {
            if let Some(scoop) = &self.scoop {
                dirs.push(scoop.join("shims"));
            }
            if let Some(home) = &self.home {
                dirs.push(home.join("scoop").join("shims"));
            }
            if let Some(data) = std::env::var_os("ProgramData") {
                dirs.push(PathBuf::from(data).join("scoop").join("shims"));
            }
        }
        dirs.into_iter().map(|d| d.join(&file)).collect()
    }
}

/// The vmmbox to run: `AGENTICDESKTOP_VMMBOX` (must exist if set), else next to this exe, on `PATH`, Homebrew, Scoop shims.
pub fn find_vmmbox(search: &Search) -> Result<PathBuf, String> {
    if let Some(p) = &search.env_override {
        return if is_runnable(p) {
            Ok(p.clone())
        } else {
            Err(format!(
                "AGENTICDESKTOP_VMMBOX is set to {}, which is not a program that can run",
                p.display()
            ))
        };
    }
    search
        .candidates("vmmbox")
        .into_iter()
        .find(|p| is_runnable(p))
        .ok_or_else(|| format!("vmmbox not found: {VMMBOX_INSTALL_HINT}"))
}

/// Where to look for ssh, best first. On Windows the system OpenSSH precedes `PATH`:
/// Git for Windows' MSYS ssh mis-parses the arguments.
pub fn tool_dirs(
    windows: bool,
    path: Option<OsString>,
    system_root: Option<OsString>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if windows {
        let root = system_root.unwrap_or_else(|| r"C:\Windows".into());
        dirs.push(PathBuf::from(root).join("System32").join("OpenSSH"));
    }
    if let Some(path) = path {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs
}

/// `name` in the system OpenSSH directory or on `PATH`.
pub fn find_on_path(name: &str, windows: bool) -> Option<PathBuf> {
    find_on_path_skipping(name, windows, &|_| false)
}

/// [`find_on_path`] that passes over every candidate `skip` says no to.
pub fn find_on_path_skipping(
    name: &str,
    windows: bool,
    skip: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let dirs = tool_dirs(
        windows,
        std::env::var_os("PATH"),
        std::env::var_os("SystemRoot"),
    );
    find_in_dirs(&exe(name, windows), &dirs, skip)
}

/// The first `file` in `dirs` that can run and that `skip` does not reject.
pub fn find_in_dirs(file: &str, dirs: &[PathBuf], skip: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    dirs.iter()
        .map(|d| d.join(file))
        .find(|p| is_runnable(p) && !skip(p))
}

/// The program a variable names (`none` is a host without one), else what `find` finds.
pub fn client_from_env_or(var: &str, find: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
    match std::env::var(var) {
        Ok(v) if v == "none" => None,
        Ok(v) if !v.is_empty() => Some(PathBuf::from(v)).filter(|p| p.is_file()),
        _ => find(),
    }
}

/// The host's podman client: `PATH`, the Homebrew prefixes, and the Windows installer's
/// directory. The launchers of this app (see `launcher.rs`) are not clients.
pub fn find_podman() -> Option<PathBuf> {
    find_podman_skipping(&launcher_filter())
}

pub fn find_openshell() -> Option<PathBuf> {
    find_openshell_skipping(&launcher_filter())
}

pub fn find_podman_skipping(skip: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    find_client("podman", &[r"C:\Program Files\RedHat\Podman"], skip)
}

pub fn find_openshell_skipping(skip: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    find_client("openshell", &[], skip)
}

fn launcher_filter() -> impl Fn(&Path) -> bool {
    let own = Own::current();
    move |candidate| is_launcher(candidate, &own)
}

fn find_client(name: &str, windows_dirs: &[&str], skip: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    if let Some(p) = find_on_path_skipping(name, cfg!(windows), skip) {
        return Some(p);
    }
    let mut search = Search::current();
    search.env_override = None;
    search.exe_dirs.clear();
    let mut candidates = search.candidates(name);
    if cfg!(windows) {
        candidates.extend(
            windows_dirs
                .iter()
                .map(|d| Path::new(d).join(exe(name, true))),
        );
    }
    candidates.into_iter().find(|p| is_runnable(p) && !skip(p))
}

/// This executable, as far as telling it from a host's own client goes.
#[derive(Clone, Debug, Default)]
pub struct Own {
    pub exe: PathBuf,
    /// `exe` with every link followed.
    pub resolved: Option<PathBuf>,
    /// The directories of `exe` and of `resolved`.
    pub dirs: Vec<PathBuf>,
    /// Windows: the launchers are copies that sit in this directory, so anything in it is one.
    pub windows: bool,
    /// Windows: running from an MSIX package, whose launchers are reached through execution aliases.
    pub packaged: bool,
}

impl Own {
    pub fn current() -> Self {
        Self::of(std::env::current_exe().unwrap_or_default(), cfg!(windows))
    }

    pub fn of(exe: PathBuf, windows: bool) -> Self {
        let resolved = exe.canonicalize().ok();
        let mut dirs: Vec<PathBuf> = [Some(&exe), resolved.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(|p| p.parent())
            .map(Path::to_path_buf)
            .collect();
        dirs.dedup();
        let packaged = windows && has_component(&exe, "WindowsApps");
        Self {
            exe,
            resolved,
            dirs,
            windows,
            packaged,
        }
    }
}

fn has_component(path: &Path, want: &str) -> bool {
    path.to_string_lossy()
        .split(['/', '\\'])
        .any(|c| c.eq_ignore_ascii_case(want))
}

fn same_dir(a: &Path, b: &Path, case_insensitive: bool) -> bool {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.trim_end_matches('/').to_string();
        if case_insensitive {
            s.to_lowercase()
        } else {
            s
        }
    };
    norm(a) == norm(b)
}

/// The per-user `WindowsApps` directory (MSIX execution aliases), recognised by location as they cannot be read.
fn in_store_alias_dir(candidate: &Path) -> bool {
    let parent = candidate
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"));
    parent.is_some_and(|p| p.to_lowercase().ends_with("/microsoft/windowsapps"))
}

/// Whether `candidate` is one of this program's launchers (a link to it, a copy of
/// it, or on Windows something in its directory) and not a host's own client.
pub fn is_launcher(candidate: &Path, own: &Own) -> bool {
    if own.windows {
        if candidate
            .parent()
            .is_some_and(|d| own.dirs.iter().any(|o| same_dir(d, o, true)))
        {
            return true;
        }
        if own.packaged && in_store_alias_dir(candidate) {
            return true;
        }
        if shim_target(candidate).is_some_and(|t| {
            t.parent()
                .is_some_and(|d| own.dirs.iter().any(|o| same_dir(d, o, true)))
                || is_copy_or_link(&t, own)
        }) {
            return true;
        }
    }
    is_copy_or_link(candidate, own)
}

fn is_copy_or_link(candidate: &Path, own: &Own) -> bool {
    if let (Ok(c), Some(o)) = (candidate.canonicalize(), &own.resolved)
        && &c == o
    {
        return true;
    }
    same_contents(candidate, &own.exe)
}

/// The program a Scoop shim (`podman.exe` next to `podman.shim`) runs.
fn shim_target(candidate: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(candidate.with_extension("shim")).ok()?;
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "path").then(|| PathBuf::from(value.trim().trim_matches('"')))
    })
}

/// Whether two files are regular files with the same bytes.
pub fn same_contents(a: &Path, b: &Path) -> bool {
    use std::io::Read;
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if !ma.is_file() || !mb.is_file() || ma.len() != mb.len() {
        return false;
    }
    let (Ok(fa), Ok(fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else {
        return false;
    };
    let (mut fa, mut fb) = (std::io::BufReader::new(fa), std::io::BufReader::new(fb));
    let (mut x, mut y) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let n = match fa.read(&mut x) {
            Ok(n) => n,
            Err(_) => return false,
        };
        if n == 0 {
            return true;
        }
        if fb.read_exact(&mut y[..n]).is_err() || x[..n] != y[..n] {
            return false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::scratch;

    fn touch(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        crate::files::write_script(&p, "");
        p
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_run_does_not_hide_one_that_can() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("not-runnable");
        let early = touch(&root.join("early"), "vmmbox");
        std::fs::set_permissions(&early, std::fs::Permissions::from_mode(0o644)).unwrap();
        let later = touch(&root.join("later"), "vmmbox");
        let s = Search {
            path: Some(std::env::join_paths([root.join("early"), root.join("later")]).unwrap()),
            ..Default::default()
        };
        assert!(!is_runnable(&early) && is_runnable(&later));
        assert_eq!(find_vmmbox(&s).unwrap(), later);
        let dirs = [root.join("early"), root.join("later")];
        assert_eq!(
            find_in_dirs("vmmbox", &dirs, &|_| false),
            Some(later.clone())
        );
        // An explicit override that cannot run is reported, not replaced.
        let s = Search {
            env_override: Some(early),
            path: s.path,
            ..Default::default()
        };
        assert!(find_vmmbox(&s).unwrap_err().contains("can run"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_override_wins_and_must_exist() {
        let root = scratch("override");
        let mine = touch(&root.join("mine"), "vmmbox");
        let on_path = touch(&root.join("bin"), "vmmbox");
        let mut s = Search {
            env_override: Some(mine.clone()),
            path: Some(root.join("bin").into_os_string()),
            ..Default::default()
        };
        assert_eq!(find_vmmbox(&s).unwrap(), mine);
        s.env_override = Some(root.join("missing"));
        assert!(
            find_vmmbox(&s)
                .unwrap_err()
                .contains("AGENTICDESKTOP_VMMBOX")
        );
        s.env_override = None;
        assert_eq!(find_vmmbox(&s).unwrap(), on_path);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn next_to_the_app_beats_path() {
        let root = scratch("beside");
        let beside = touch(&root.join("app"), "vmmbox");
        touch(&root.join("bin"), "vmmbox");
        let s = Search {
            exe_dirs: vec![root.join("app")],
            path: Some(root.join("bin").into_os_string()),
            ..Default::default()
        };
        assert_eq!(find_vmmbox(&s).unwrap(), beside);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn homebrew_and_scoop_are_searched_last() {
        let s = Search {
            path: Some("/usr/bin".into()),
            ..Default::default()
        };
        let c = s.candidates("vmmbox");
        assert_eq!(c[0], PathBuf::from("/usr/bin/vmmbox"));
        assert!(c.contains(&PathBuf::from("/opt/homebrew/bin/vmmbox")));
        assert!(c.contains(&PathBuf::from("/home/linuxbrew/.linuxbrew/bin/vmmbox")));
        assert!(c.contains(&PathBuf::from("/usr/local/bin/vmmbox")));

        let w = Search {
            windows: true,
            home: Some(PathBuf::from("C:/Users/e")),
            scoop: Some(PathBuf::from("D:/scoop")),
            ..Default::default()
        };
        let c = w.candidates("vmmbox");
        assert!(c.contains(&PathBuf::from("D:/scoop/shims/vmmbox.exe")));
        assert!(c.contains(&PathBuf::from("C:/Users/e/scoop/shims/vmmbox.exe")));
    }

    #[test]
    fn missing_says_how_to_install() {
        let s = Search {
            path: Some("/nonexistent-dir".into()),
            ..Default::default()
        };
        if let Err(e) = find_vmmbox(&s) {
            assert!(e.contains("brew install ericcurtin/tap/vmmbox"));
            assert!(e.contains("scoop bucket add vmmbox"));
        }
    }

    #[test]
    fn windows_prefers_its_own_openssh() {
        let path = Some(std::env::join_paths(["/git/usr/bin", "/other"]).unwrap());
        let dirs = tool_dirs(true, path, Some(r"D:\Win".into()));
        assert_eq!(
            dirs[0],
            PathBuf::from(r"D:\Win").join("System32").join("OpenSSH")
        );
        assert_eq!(
            &dirs[1..],
            [PathBuf::from("/git/usr/bin"), PathBuf::from("/other")]
        );
        assert_eq!(
            tool_dirs(true, None, None),
            [PathBuf::from(r"C:\Windows")
                .join("System32")
                .join("OpenSSH")]
        );
        let path = Some(std::env::join_paths(["/usr/bin"]).unwrap());
        assert_eq!(
            tool_dirs(false, path, Some("ignored".into())),
            [PathBuf::from("/usr/bin")]
        );
    }

    fn own_in(dir: &Path, windows: bool) -> Own {
        let exe = dir.join("app").join("agenticdesktop");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"the program bytes").unwrap();
        Own::of(exe, windows)
    }

    #[test]
    fn find_in_dirs_passes_over_what_skip_rejects() {
        let root = scratch("find-skip");
        let a = touch(&root.join("a"), "podman");
        let b = touch(&root.join("b"), "podman");
        let dirs = [root.join("a"), root.join("none"), root.join("b")];
        assert_eq!(find_in_dirs("podman", &dirs, &|_| false), Some(a.clone()));
        assert_eq!(find_in_dirs("podman", &dirs, &|p| p == a), Some(b.clone()));
        assert_eq!(find_in_dirs("podman", &dirs, &|_| true), None);
        assert_eq!(find_in_dirs("openshell", &dirs, &|_| false), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_this_program_is_a_launcher_and_another_podman_is_not() {
        let root = scratch("own-link");
        let own = own_in(&root, false);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(&own.exe, bin.join("podman")).unwrap();
        // A link to a link to it.
        std::os::unix::fs::symlink(bin.join("podman"), bin.join("again")).unwrap();
        let real = touch(&root.join("usr"), "podman");
        assert!(is_launcher(&bin.join("podman"), &own));
        assert!(is_launcher(&bin.join("again"), &own));
        assert!(!is_launcher(&real, &own));
        assert!(!is_launcher(&root.join("missing"), &own));
        // A real client next to the program is a launcher only on Windows.
        let beside = touch(&root.join("app"), "podman");
        assert!(!is_launcher(&beside, &own));
        let win = Own {
            windows: true,
            ..own.clone()
        };
        assert!(is_launcher(&beside, &win));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_copy_of_this_program_is_a_launcher() {
        let root = scratch("own-copy");
        let own = own_in(&root, false);
        let copy = root.join("bin").join("podman");
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::copy(&own.exe, &copy).unwrap();
        assert!(is_launcher(&copy, &own));
        // Same length, other bytes: a host's own client.
        std::fs::write(&copy, b"THE PROGRAM BYTES").unwrap();
        assert!(!is_launcher(&copy, &own));
        std::fs::write(&copy, b"short").unwrap();
        assert!(!is_launcher(&copy, &own));
        assert!(same_contents(&own.exe, &own.exe));
        assert!(!same_contents(&own.exe, &root));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn on_windows_a_scoop_shim_of_a_launcher_is_one_and_one_of_a_real_client_is_not() {
        let root = scratch("own-shim");
        let own = own_in(&root, true);
        let shims = root.join("shims");
        std::fs::create_dir_all(&shims).unwrap();
        let ours = touch(&shims, "podman.exe");
        std::fs::write(
            shims.join("podman.shim"),
            format!(
                "path = \"{}\"\r\nargs = \n",
                own.exe.with_file_name("podman.exe").display()
            ),
        )
        .unwrap();
        let theirs = touch(&shims, "openshell.exe");
        std::fs::write(
            shims.join("openshell.shim"),
            "path = \"C:\\tools\\openshell\\openshell.exe\"\n",
        )
        .unwrap();
        assert!(is_launcher(&ours, &own));
        assert!(!is_launcher(&theirs, &own));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn on_windows_the_execution_alias_of_a_package_is_a_launcher() {
        let alias = Path::new("C:/Users/e/AppData/Local/Microsoft/WindowsApps/podman.exe");
        assert!(in_store_alias_dir(alias));
        assert!(!in_store_alias_dir(Path::new(
            "C:/Program Files/RedHat/Podman/podman.exe"
        )));
        let packaged = Own::of(
            PathBuf::from("C:/Program Files/WindowsApps/pkg_1.0_x64__id/agenticdesktop.exe"),
            true,
        );
        assert!(packaged.packaged);
        assert!(is_launcher(alias, &packaged));
        let scoop = Own::of(
            PathBuf::from("C:/scoop/apps/agenticdesktop/current/agenticdesktop.exe"),
            true,
        );
        assert!(!scoop.packaged);
        assert!(!is_launcher(alias, &scoop));
        assert!(!has_component(
            Path::new("/a/NotWindowsApps/b"),
            "WindowsApps"
        ));
    }

    #[test]
    fn directories_compare_without_regard_to_separators_and_case_on_windows() {
        assert!(same_dir(
            Path::new(r"C:\Apps\AgenticDesktop"),
            Path::new("c:/apps/agenticdesktop/"),
            true
        ));
        assert!(!same_dir(Path::new("/A"), Path::new("/a"), false));
    }

    #[test]
    fn a_variable_names_the_client_or_says_there_is_none() {
        let root = scratch("client-env");
        let mine = touch(&root, "mine");
        let var = "AGENTICDESKTOP_TEST_CLIENT_ENV";
        let found = || Some(PathBuf::from("/found"));
        // SAFETY: a variable of this test alone; nothing else reads it.
        unsafe {
            std::env::remove_var(var);
            assert_eq!(client_from_env_or(var, found), found());
            std::env::set_var(var, "");
            assert_eq!(client_from_env_or(var, found), found());
            std::env::set_var(var, "none");
            assert_eq!(client_from_env_or(var, found), None);
            std::env::set_var(var, &mine);
            assert_eq!(client_from_env_or(var, found), Some(mine));
            std::env::set_var(var, root.join("missing"));
            assert_eq!(client_from_env_or(var, found), None);
            std::env::remove_var(var);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
