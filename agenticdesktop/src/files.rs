//! Per-user files: the instance lock, the log, the status and last-stop files and the control requests, in one private directory per account:
//! `/run/user/<uid>/agenticdesktop`, else `/tmp/agenticdesktop-<uid>`. It is created 0700, checked at every use and refused if wrong;
//! files in it are opened without following symlinks and must be regular files of ours.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct StateFiles {
    dir: PathBuf,
    user: String,
}

impl StateFiles {
    pub fn new(dir: PathBuf, user: &str) -> Self {
        Self {
            dir,
            user: sanitize(user),
        }
    }

    /// The directory and file names of the current account; nothing is touched until used.
    pub fn current() -> Self {
        Self::new(default_dir(), &account())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file(&self, suffix: &str) -> PathBuf {
        self.dir
            .join(format!("agenticdesktop-{}{suffix}", self.user))
    }

    pub fn lock(&self) -> PathBuf {
        self.file(".lock")
    }

    pub fn log(&self) -> PathBuf {
        self.file(".log")
    }

    pub fn status(&self) -> PathBuf {
        self.file("-status.json")
    }

    /// The pending request `word` (see `control.rs`).
    pub fn request(&self, word: &str) -> PathBuf {
        self.file(&format!("-{word}"))
    }

    /// Where the watcher moves a request to before it reads it.
    pub fn claimed(&self) -> PathBuf {
        self.file("-claimed")
    }

    /// How the last power off went; it outlives the app.
    pub fn last_stop(&self) -> PathBuf {
        self.file("-last-stop.json")
    }

    /// Creates the directory (mode 0700) if it is missing, then verifies it.
    pub fn prepare(&self) -> io::Result<()> {
        ensure_private_dir(&self.dir)
    }

    /// Verifies the directory without creating it.
    pub fn check(&self) -> io::Result<()> {
        verify_private_dir(&self.dir)
    }

    /// Opens a file of the directory for writing, after preparing and verifying it.
    pub fn open(&self, path: &Path, truncate: bool) -> io::Result<File> {
        self.prepare()?;
        private_file(path, truncate)
    }

    /// Writes a file of the directory, after preparing and verifying it.
    pub fn write(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        self.prepare()?;
        write_private(path, data)
    }

    /// Reads a file of the directory, after verifying it; it must be a regular file of the current user.
    pub fn read(&self, path: &Path) -> io::Result<String> {
        self.read_as(path, current_uid())
    }

    /// [`read`](Self::read) with the file's expected owner given, for tests.
    pub fn read_as(&self, path: &Path, owner: u32) -> io::Result<String> {
        self.check()?;
        read_regular(path, owner)
    }
}

fn sanitize(user: &str) -> String {
    user.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// The effective uid; on Windows, where uids mean nothing, 0.
#[cfg(unix)]
pub fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
pub fn current_uid() -> u32 {
    0
}

/// The account in file names: the uid, or on Windows the user name.
pub fn account() -> String {
    if cfg!(unix) {
        current_uid().to_string()
    } else {
        std::env::var("USERNAME").unwrap_or_default()
    }
}

/// `<temp dir>/agenticdesktop-<uid>`.
pub fn temp_subdir(temp: &Path, uid: u32) -> PathBuf {
    temp.join(format!("agenticdesktop-{uid}"))
}

/// Debug builds only, for the process tests: the state directory to use.
pub const STATE_DIR_ENV: &str = "AGENTICDESKTOP_STATE_DIR";

/// `<run_root>/<uid>/agenticdesktop` when that runtime directory is the
/// account's own, else `<tmp>/agenticdesktop-<uid>`. Reads no environment.
#[cfg(unix)]
pub fn account_dir(run_root: &Path, tmp: &Path, uid: u32) -> PathBuf {
    let runtime = run_root.join(uid.to_string());
    if runtime_usable(&runtime, uid) {
        runtime.join("agenticdesktop")
    } else {
        temp_subdir(tmp, uid)
    }
}

#[cfg(unix)]
fn default_dir() -> PathBuf {
    let hook = std::env::var_os(STATE_DIR_ENV).map(PathBuf::from);
    match hook.filter(|d| cfg!(debug_assertions) && d.is_absolute()) {
        Some(dir) => dir,
        None => account_dir(Path::new("/run/user"), Path::new("/tmp"), current_uid()),
    }
}

#[cfg(not(unix))]
fn default_dir() -> PathBuf {
    std::env::temp_dir()
}

/// A runtime directory is usable when it is a directory of `me`.
#[cfg(unix)]
fn runtime_usable(runtime: &Path, me: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(runtime).is_ok_and(|m| m.is_dir() && m.uid() == me)
}

/// What is wrong with a state directory, from what `lstat` says of it.
#[cfg(unix)]
pub fn dir_problem(is_dir: bool, owner: u32, mode: u32, me: u32) -> Option<String> {
    if !is_dir {
        return Some("is not a real directory (it is a symlink or another kind of file)".into());
    }
    if owner != me {
        return Some(format!("is owned by uid {owner}, not by uid {me}"));
    }
    if mode & 0o077 != 0 {
        return Some(format!(
            "has mode {:03o}, but it must have no group or other permissions",
            mode & 0o777
        ));
    }
    None
}

/// What is wrong with a file of the state directory, from what `fstat` says of it.
#[cfg(unix)]
pub fn file_problem(is_regular: bool, owner: u32, me: u32) -> Option<String> {
    if !is_regular {
        return Some("is not a regular file".into());
    }
    if owner != me {
        return Some(format!("is owned by uid {owner}, not by uid {me}"));
    }
    None
}

#[cfg(unix)]
fn refuse(path: &Path, problem: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("refusing to use {}: it {problem}", path.display()),
    )
}

/// Verifies `path` with lstat semantics: a symlink is not a directory.
#[cfg(unix)]
pub fn verify_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)?;
    match dir_problem(
        meta.file_type().is_dir(),
        meta.uid(),
        meta.mode(),
        current_uid(),
    ) {
        Some(problem) => Err(refuse(path, &problem)),
        None => Ok(()),
    }
}

#[cfg(not(unix))]
pub fn verify_private_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Creates the private directory `path` (mode 0700) if missing and verifies it either way;
/// an existing directory is never changed.
#[cfg(unix)]
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    match std::fs::symlink_metadata(path) {
        Ok(_) => return verify_private_dir(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        }
        // Someone else made it first: it is checked, not trusted.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    verify_private_dir(path)
}

#[cfg(not(unix))]
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)
}

/// Opens `path` for writing, owner-only, without following a symlink, truncating if `truncate`;
/// on Unix the file must be a regular file of the current user.
pub fn private_file(path: &Path, truncate: bool) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = file.metadata()?;
        if let Some(problem) = file_problem(meta.is_file(), meta.uid(), current_uid()) {
            return Err(refuse(path, &problem));
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    if truncate {
        file.set_len(0)?;
    }
    Ok(file)
}

/// Reads a regular file that `owner` owns, opened without following a symlink or blocking on a FIFO,
/// and checked with fstat once open.
#[cfg(unix)]
pub fn read_regular(path: &Path, owner: u32) -> io::Result<String> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if let Some(problem) = file_problem(meta.is_file(), meta.uid(), owner) {
        return Err(refuse(path, &problem));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

#[cfg(not(unix))]
pub fn read_regular(path: &Path, _owner: u32) -> io::Result<String> {
    std::fs::read_to_string(path)
}

/// Writes `data` to `path` owner-only, through a rename so a reader never
/// sees half of it.
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let mut file = private_file(&tmp, true)?;
    file.write_all(data)?;
    drop(file);
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// A private scratch directory unique to this process and call, for tests.
#[cfg(test)]
pub fn scratch(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "agenticdesktop-test-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir
}

/// What the integration tests share, so a script written by a unit test is made the same way.
#[cfg(all(test, unix))]
#[path = "../tests/common/mod.rs"]
mod common;

/// Writes a script and makes it executable, for tests; it can be run at once (see `common::script`).
#[cfg(test)]
pub fn write_script(path: impl AsRef<Path>, text: &str) {
    #[cfg(unix)]
    common::script(path.as_ref(), text);
    #[cfg(not(unix))]
    std::fs::write(path, text).unwrap();
}

/// Holds the instance lock, as a running app does, for tests.
#[cfg(test)]
pub fn hold_lock(files: &StateFiles) -> File {
    let file = private_file(&files.lock(), false).unwrap();
    // A child another test thread forked but not yet exec'd still holds the descriptor for a moment.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while file.try_lock().is_err() {
        assert!(std::time::Instant::now() < until, "the lock was not free");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    file
}

/// Writes the status file of an app in `state` with process id `pid`, for tests.
#[cfg(test)]
pub fn write_status(files: &StateFiles, pid: u32, state: &str, restarts: u64) {
    let file = crate::model::StatusFile {
        pid,
        state: state.into(),
        label: state.into(),
        restarts,
        ..Default::default()
    };
    files
        .write(&files.status(), &serde_json::to_vec(&file).unwrap())
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_user_and_stay_in_the_dir() {
        let files = StateFiles::new(PathBuf::from("/t"), "e.curtin");
        assert_eq!(files.log(), PathBuf::from("/t/agenticdesktop-ecurtin.log"));
        assert_eq!(
            files.lock(),
            PathBuf::from("/t/agenticdesktop-ecurtin.lock")
        );
        assert!(
            files
                .status()
                .ends_with("agenticdesktop-ecurtin-status.json")
        );
        assert!(
            files
                .request("quit")
                .ends_with("agenticdesktop-ecurtin-quit")
        );
        assert!(files.claimed().ends_with("agenticdesktop-ecurtin-claimed"));
    }

    #[cfg(unix)]
    #[test]
    fn private_file_is_owner_only_and_refuses_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("priv");
        let (file, link) = (dir.join("f"), dir.join("l"));
        std::fs::write(&file, b"x").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        private_file(&file, true).unwrap();
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 0);
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(private_file(&link, true).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    mod unix {
        use super::super::*;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        fn mode(path: &Path) -> u32 {
            std::fs::symlink_metadata(path).unwrap().mode() & 0o777
        }

        #[test]
        fn the_directory_check_takes_only_a_private_directory_of_ours() {
            let me = 1000;
            assert_eq!(dir_problem(true, me, 0o040_700, me), None);
            assert_eq!(dir_problem(true, me, 0o500, me), None);
            assert!(dir_problem(false, me, 0o700, me).is_some());
            for bad in [0o755, 0o750, 0o705, 0o770, 0o777, 0o701, 0o710] {
                let p = dir_problem(true, me, bad, me).unwrap();
                assert!(p.contains("no group or other"), "{bad:o}: {p}");
            }
            // Another user's, even at 0700, and root's.
            for owner in [me + 1, 0] {
                let p = dir_problem(true, owner, 0o700, me).unwrap();
                assert!(p.contains("owned by uid"), "{p}");
            }
        }

        #[test]
        fn the_file_check_takes_only_a_regular_file_of_ours() {
            assert_eq!(file_problem(true, 5, 5), None);
            assert!(file_problem(false, 5, 5).unwrap().contains("regular"));
            assert!(file_problem(true, 6, 5).unwrap().contains("owned by uid 6"));
        }

        #[test]
        fn a_private_dir_is_created_0700_with_its_parents() {
            let base = scratch("mkdir");
            let dir = base.join("a/b/agenticdesktop");
            ensure_private_dir(&dir).unwrap();
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(std::fs::metadata(&dir).unwrap().uid(), current_uid());
            ensure_private_dir(&dir).unwrap();
            verify_private_dir(&dir).unwrap();
            assert_eq!(mode(&dir), 0o700);
            std::fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn an_existing_directory_that_others_can_open_is_refused_not_repaired() {
            let base = scratch("open-dir");
            for bad in [0o755, 0o750, 0o705] {
                let dir = base.join(format!("d{bad:o}"));
                std::fs::create_dir(&dir).unwrap();
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(bad)).unwrap();
                for result in [ensure_private_dir(&dir), verify_private_dir(&dir)] {
                    let e = result.unwrap_err();
                    assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
                    assert!(e.to_string().contains("no group or other"), "{e}");
                }
                assert_eq!(mode(&dir), bad);
            }
            std::fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn a_planted_symlink_is_refused_even_to_a_private_directory() {
            let base = scratch("symlink");
            let (real, link) = (base.join("real"), base.join("agenticdesktop"));
            ensure_private_dir(&real).unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            for result in [ensure_private_dir(&link), verify_private_dir(&link)] {
                let e = result.unwrap_err();
                assert!(e.to_string().contains("not a real directory"), "{e}");
            }
            // A dangling one is not created through either.
            let dangling = base.join("dangling");
            std::os::unix::fs::symlink(base.join("nowhere"), &dangling).unwrap();
            assert!(ensure_private_dir(&dangling).is_err());
            assert!(!base.join("nowhere").exists());
            std::fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn the_state_files_are_unusable_in_a_bad_directory() {
            let base = scratch("bad-dir");
            let dir = base.join("open");
            std::fs::create_dir(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            let files = StateFiles::new(dir.clone(), "u");
            assert!(files.prepare().is_err());
            assert!(files.check().is_err());
            assert!(files.write(&files.request("quit"), b"quit").is_err());
            assert!(files.open(&files.lock(), false).is_err());
            assert!(files.read(&files.status()).is_err());
            assert!(!files.request("quit").exists(), "nothing was written");
            std::fs::remove_dir_all(&base).unwrap();
        }

        #[test]
        fn a_file_is_read_only_when_it_is_a_regular_file_of_the_owner() {
            let dir = scratch("read");
            let me = current_uid();
            let file = dir.join("f");
            std::fs::write(&file, "quit").unwrap();
            assert_eq!(read_regular(&file, me).unwrap(), "quit");
            let e = read_regular(&file, me + 1).unwrap_err();
            assert!(e.to_string().contains("owned by uid"), "{e}");
            let link = dir.join("l");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert!(read_regular(&link, me).is_err());
            let sub = dir.join("sub");
            std::fs::create_dir(&sub).unwrap();
            let e = read_regular(&sub, me).unwrap_err();
            assert!(e.to_string().contains("regular file"), "{e}");
            let fifo = dir.join("fifo");
            let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
            // SAFETY: a valid NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            let e = read_regular(&fifo, me).unwrap_err();
            assert!(e.to_string().contains("regular file"), "{e}");
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn private_file_refuses_a_directory() {
            let dir = scratch("priv-kinds");
            let sub = dir.join("sub");
            std::fs::create_dir(&sub).unwrap();
            assert!(private_file(&sub, false).is_err());
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn the_account_dir_depends_on_the_uid_alone() {
            let (run, tmp) = (scratch("run-root"), scratch("tmp-root"));
            let me = current_uid();
            assert_eq!(account_dir(&run, &tmp, me), temp_subdir(&tmp, me));
            assert_ne!(account_dir(&run, &tmp, me), account_dir(&run, &tmp, me + 1));
            std::fs::create_dir(run.join(me.to_string())).unwrap();
            let want = run.join(me.to_string()).join("agenticdesktop");
            assert_eq!(account_dir(&run, &tmp, me), want);
            // Someone else's runtime directory is not trusted.
            assert_eq!(account_dir(&run, &tmp, me + 1), temp_subdir(&tmp, me + 1));
            assert!(
                StateFiles::current()
                    .lock()
                    .to_string_lossy()
                    .contains(&format!("agenticdesktop-{me}.lock"))
            );
            std::fs::remove_dir_all(&run).unwrap();
            std::fs::remove_dir_all(&tmp).unwrap();
        }

        #[test]
        fn a_runtime_dir_is_usable_when_it_is_a_directory_of_ours() {
            let dir = scratch("runtime");
            let me = current_uid();
            assert!(runtime_usable(&dir, me));
            assert!(!runtime_usable(&dir, me + 1));
            assert!(!runtime_usable(&dir.join("missing"), me));
            let file = dir.join("f");
            std::fs::write(&file, "").unwrap();
            assert!(!runtime_usable(&file, me));
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn write_private_replaces_the_file() {
        let dir = scratch("write");
        let path = dir.join("status");
        write_private(&path, b"one").unwrap();
        write_private(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
