//! Where things live. With `LEGACY_NAME` in the vendor config, what a binary under that
//! former name wrote is still read, and what it needs after a rollback still written.

#[cfg(not(test))]
use std::sync::OnceLock;

pub const NAME: &str = "bootguard";

#[cfg(not(test))]
static LEGACY: OnceLock<Option<String>> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static ROOT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    static LEGACY: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// An absolute path on the running system. Unit tests redirect every one of
/// these into a scratch directory.
pub fn abs(path: &str) -> String {
    #[cfg(test)]
    if let Some(root) = ROOT.with(|r| r.borrow().clone()) {
        return format!("{root}{path}");
    }
    path.to_string()
}

/// The former name, if the image configured one. Fixed once per process.
pub fn legacy() -> Option<String> {
    #[cfg(not(test))]
    return LEGACY.get().cloned().flatten();
    #[cfg(test)]
    return LEGACY.with(|l| l.borrow().clone());
}

pub fn set_legacy(name: Option<String>) {
    #[cfg(not(test))]
    let _ = LEGACY.set(name);
    #[cfg(test)]
    LEGACY.with(|l| *l.borrow_mut() = name);
}

/// A name usable as a path component and in a GRUB comment.
pub fn is_valid_name(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('.') && s != NAME && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// The name that marks our block in `custom.cfg`: the former name when there is
/// one, so a former binary finds the block it wrote itself.
pub fn grub_block_name() -> String {
    legacy().unwrap_or_else(|| NAME.to_string())
}

/// Config and script directories, lowest priority first.
pub fn bases() -> Vec<String> {
    let old = legacy();
    let mut v = Vec::new();
    v.extend(old.iter().map(|x| abs(&format!("/usr/lib/{x}"))));
    v.push(abs(&format!("/usr/lib/{NAME}")));
    v.extend(old.iter().map(|x| abs(&format!("/etc/{x}"))));
    v.push(abs(&format!("/etc/{NAME}")));
    v
}

/// `at` for our name and then, if there is one, for the former name.
fn each_name(at: impl Fn(&str) -> String) -> Vec<String> {
    std::iter::once(NAME.to_string()).chain(legacy()).map(|n| at(&n)).collect()
}

/// State directories. The former one is created and written even when it does
/// not exist: an older image's binary reads only that one after a rollback.
pub fn state_dirs() -> Vec<String> {
    each_name(|n| abs(&format!("/var/lib/{n}")))
}

pub fn run_dir() -> String {
    abs(&format!("/run/{NAME}"))
}

/// Files that carry the notice of the last event, to remove on confirmation.
pub fn motd_files() -> Vec<String> {
    each_name(|n| abs(&format!("/etc/motd.d/{n}")))
}

/// Tool paths a staged image may carry.
pub fn tools() -> Vec<String> {
    each_name(|n| format!("/usr/bin/{n}"))
}

/// A scratch root for unit tests: every `abs` path lands inside it.
#[cfg(test)]
pub struct TestRoot(std::path::PathBuf);

#[cfg(test)]
impl TestRoot {
    pub fn new(tag: &str) -> TestRoot {
        let dir = std::env::temp_dir().join(format!("bg-root-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        ROOT.with(|r| *r.borrow_mut() = Some(dir.to_str().unwrap().to_string()));
        set_legacy(None);
        TestRoot(dir)
    }

    pub fn path(&self, p: &str) -> std::path::PathBuf {
        self.0.join(p.trim_start_matches('/'))
    }

    pub fn put(&self, p: &str, content: impl AsRef<[u8]>) {
        let f = self.path(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, content).unwrap();
    }

    pub fn put_exec(&self, p: &str) {
        use std::os::unix::fs::PermissionsExt;
        self.put(p, "#!/bin/sh\n");
        std::fs::set_permissions(self.path(p), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    pub fn get(&self, p: &str) -> Option<String> {
        std::fs::read_to_string(self.path(p)).ok()
    }
}

#[cfg(test)]
impl Drop for TestRoot {
    fn drop(&mut self) {
        ROOT.with(|r| *r.borrow_mut() = None);
        set_legacy(None);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["agenticlinux-bootguard", "old_name", "a.b"] {
            assert!(is_valid_name(ok), "{ok}");
        }
        for bad in ["", ".hidden", "a/b", "../x", "a b", "bootguard", "a\nb"] {
            assert!(!is_valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn locations_without_and_with_a_former_name() {
        let _root = TestRoot::new("paths");
        let plain =
            |v: Vec<String>| v.into_iter().map(|s| s.rsplit_once("bg-root-").unwrap().1.split_once('/').unwrap().1.to_string()).collect::<Vec<_>>();
        assert_eq!(plain(bases()), ["usr/lib/bootguard", "etc/bootguard"]);
        assert_eq!(tools(), ["/usr/bin/bootguard"]);
        assert_eq!(grub_block_name(), "bootguard");
        set_legacy(Some("old".into()));
        assert_eq!(plain(bases()), ["usr/lib/old", "usr/lib/bootguard", "etc/old", "etc/bootguard"]);
        assert_eq!(plain(state_dirs()), ["var/lib/bootguard", "var/lib/old"]);
        assert_eq!(plain(motd_files()), ["etc/motd.d/bootguard", "etc/motd.d/old"]);
        assert_eq!(tools(), ["/usr/bin/bootguard", "/usr/bin/old"]);
        assert_eq!(grub_block_name(), "old");
    }
}
