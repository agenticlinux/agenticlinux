//! What the process-level tests share.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Writes an executable script that can be run at once, by this process or by any program it starts.
///
/// Not by writing `path` here: a file this process has open for writing makes `exec` fail with
/// ETXTBSY ("Text file busy"), and while another test thread forks, the child has a copy of that
/// descriptor until it execs, so the file stays busy for a moment after it is closed here. The text
/// goes to a file nothing runs, and `cp`, a process of its own, writes `path` and has exited when
/// this returns: no process of this test has `path` open for writing, ever.
pub fn script(path: &Path, text: &str) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let source = std::env::temp_dir().join(format!(
        "agenticdesktop-script-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&source, text).unwrap();
    let copied = Command::new("cp").arg(&source).arg(path).output().unwrap();
    std::fs::remove_file(&source).unwrap();
    assert!(
        copied.status.success(),
        "cp to {}: {}",
        path.display(),
        String::from_utf8_lossy(&copied.stderr)
    );
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}
