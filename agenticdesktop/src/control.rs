//! How `agenticdesktop stop` and `restart` reach a running app: one request
//! file each in the private state directory (see `files.rs`), polled by the app.

use crate::engine::Handle;
use crate::files::{StateFiles, current_uid};
use std::fs::File;
use std::io;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Quit,
    Restart,
}

impl Request {
    /// Quit comes first: a pending Restart never hides it.
    const ALL: [Request; 2] = [Request::Quit, Request::Restart];

    fn word(self) -> &'static str {
        match self {
            Request::Quit => "quit",
            Request::Restart => "restart",
        }
    }
}

pub fn send(files: &StateFiles, request: Request) -> io::Result<()> {
    files.write(&files.request(request.word()), request.word().as_bytes())
}

/// Takes the pending request, if any.
pub fn take(files: &StateFiles) -> Option<Request> {
    take_as(files, current_uid())
}

/// [`take`] with the expected owner given, for tests. The file is renamed before
/// it is read, so a request published meanwhile stays pending; one that is not a
/// regular file of `owner` is dropped unread.
pub fn take_as(files: &StateFiles, owner: u32) -> Option<Request> {
    // A bad directory is left alone, and not logged at every poll.
    files.check().ok()?;
    Request::ALL
        .into_iter()
        .find(|&request| claim(files, request, owner))
}

/// Whether `request` was pending and valid; it is gone either way.
fn claim(files: &StateFiles, request: Request, owner: u32) -> bool {
    let claimed = files.claimed();
    if let Err(e) = std::fs::rename(files.request(request.word()), &claimed) {
        if e.kind() != io::ErrorKind::NotFound {
            discard(&claimed);
        }
        return false;
    }
    let text = files.read_as(&claimed, owner);
    discard(&claimed);
    match text {
        Ok(text) => text.trim() == request.word(),
        Err(e) => {
            crate::info!("ignoring a {} request: {e}", request.word());
            false
        }
    }
}

/// Removes a file, a link or a directory a request left behind.
fn discard(path: &std::path::Path) {
    if std::fs::remove_file(path).is_err() {
        let _ = std::fs::remove_dir_all(path);
    }
}

/// Between looks for a request: how late a `stop` or `restart` is taken. A look is two failed renames.
const WATCH_EVERY: Duration = Duration::from_millis(40);

/// Polls for requests until the engine is done, dropping any an earlier instance left.
pub fn watch(files: StateFiles, handle: Handle) -> io::Result<()> {
    if files.check().is_ok() {
        for request in Request::ALL {
            discard(&files.request(request.word()));
        }
        discard(&files.claimed());
    }
    std::thread::Builder::new()
        .name("control".into())
        .spawn(move || {
            while !handle.is_done() {
                match take(&files) {
                    Some(Request::Quit) => handle.quit(),
                    Some(Request::Restart) => handle.restart(),
                    None => {}
                }
                std::thread::sleep(WATCH_EVERY);
            }
        })
        .map(drop)
}

static LOCK: Mutex<Option<File>> = Mutex::new(None);

/// Takes the instance lock for the life of the process: `Ok(true)` when another instance holds it,
/// an error when it cannot be taken at all.
pub fn already_running(files: &StateFiles) -> io::Result<bool> {
    use std::fs::TryLockError;
    let file = files.open(&files.lock(), false)?;
    // `status` and `stop` hold the lock briefly to probe it; that is not another instance.
    for attempt in 0..10 {
        match file.try_lock() {
            Ok(()) => {
                *LOCK.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
                return Ok(false);
            }
            Err(TryLockError::Error(e)) => return Err(e),
            Err(TryLockError::WouldBlock) if attempt < 9 => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(TryLockError::WouldBlock) => {}
        }
    }
    Ok(true)
}

/// Gives the instance lock back (startup failed after taking it).
pub fn release_lock() {
    *LOCK.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Whether a process with this id exists; one that cannot be asked about counts as alive.
#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 only checks that the process exists.
    unsafe {
        libc::kill(pid, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

#[cfg(windows)]
pub fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: plain Win32 calls; the handle is closed here.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code = 0u32;
        let known = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        !known || code == STILL_ACTIVE as u32
    }
}

/// Whether an app holds the lock right now (without taking it).
pub fn app_running(files: &StateFiles) -> bool {
    use std::fs::TryLockError;
    if files.check().is_err() {
        return false;
    }
    let Ok(file) = crate::files::private_file(&files.lock(), false) else {
        return false;
    };
    matches!(file.try_lock(), Err(TryLockError::WouldBlock))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::scratch;

    fn files(name: &str) -> (std::path::PathBuf, StateFiles) {
        let dir = scratch(name);
        (dir.clone(), StateFiles::new(dir, "t"))
    }

    #[test]
    fn a_request_is_taken_once() {
        let (dir, files) = files("control");
        assert_eq!(take(&files), None);
        send(&files, Request::Quit).unwrap();
        assert_eq!(take(&files), Some(Request::Quit));
        assert_eq!(take(&files), None);
        send(&files, Request::Restart).unwrap();
        assert_eq!(take(&files), Some(Request::Restart));
        std::fs::write(files.request("restart"), "bogus").unwrap();
        assert_eq!(take(&files), None);
        assert!(!files.request("restart").exists() && !files.claimed().exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_pending_restart_never_hides_a_quit() {
        let (dir, files) = files("control-order");
        send(&files, Request::Quit).unwrap();
        send(&files, Request::Restart).unwrap();
        assert_eq!(take(&files), Some(Request::Quit));
        assert_eq!(take(&files), Some(Request::Restart));
        assert_eq!(take(&files), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_leftover_claim_does_not_block_the_next_request() {
        let (dir, files) = files("control-claim");
        std::fs::write(files.claimed(), "quit").unwrap();
        send(&files, Request::Restart).unwrap();
        assert_eq!(take(&files), Some(Request::Restart));
        std::fs::remove_file(files.claimed()).ok();
        std::fs::create_dir(files.claimed()).unwrap();
        std::fs::write(files.claimed().join("x"), "").unwrap();
        send(&files, Request::Restart).unwrap();
        assert_eq!(
            take(&files),
            None,
            "the claim failed, and the leftover is dropped"
        );
        assert_eq!(take(&files), Some(Request::Restart));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_request_that_is_not_a_regular_file_of_ours_is_ignored_and_dropped() {
        let (dir, files) = files("control-reject");
        let me = current_uid();
        let path = files.request("quit");
        std::fs::write(&path, "quit").unwrap();
        assert_eq!(take_as(&files, me + 1), None);
        assert!(!path.exists(), "a rejected file is removed");
        let target = dir.join("elsewhere");
        std::fs::write(&target, "quit").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert_eq!(take(&files), None);
        assert!(!path.exists());
        assert!(target.exists(), "the link's target is left alone");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("quit"), "quit").unwrap();
        assert_eq!(take(&files), None);
        assert!(!path.exists());
        let fifo = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(take(&files), None);
        assert!(!path.exists());
        send(&files, Request::Quit).unwrap();
        assert_eq!(take_as(&files, me), Some(Request::Quit));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_taken_or_sent_through_a_directory_others_can_open() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, files) = files("control-open");
        send(&files, Request::Quit).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(take(&files), None);
        assert!(
            files.request("quit").exists(),
            "a bad directory is left alone"
        );
        assert!(send(&files, Request::Restart).is_err());
        assert!(!app_running(&files));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(take(&files), Some(Request::Quit));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_instance_lock_is_an_error_when_it_cannot_be_opened() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, files) = files("control-lock-error");
        std::fs::write(files.lock(), "").unwrap();
        std::fs::set_permissions(files.lock(), std::fs::Permissions::from_mode(0o400)).unwrap();
        // Root can open it anyway: only a failed open is the case under test.
        if files.open(&files.lock(), false).is_err() {
            assert!(already_running(&files).is_err());
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            already_running(&files).is_err(),
            "a bad directory is an error too"
        );
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_lock_is_per_files_and_exclusive() {
        let (dir, files) = files("lock");
        assert!(!app_running(&files));
        let held = crate::files::private_file(&files.lock(), false).unwrap();
        // A child another test thread forked but not yet exec'd still holds the descriptor for a moment.
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while held.try_lock().is_err() {
            assert!(std::time::Instant::now() < end, "the lock was not free");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app_running(&files));
        drop(held);
        while app_running(&files) {
            assert!(std::time::Instant::now() < end, "the lock was not released");
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
