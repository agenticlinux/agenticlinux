//! What the process-level tests share.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Writes an executable script.
pub fn script(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}
