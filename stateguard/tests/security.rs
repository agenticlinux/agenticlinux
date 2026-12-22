//! Path safety, and the service's authorisation boundary between users.

mod common;
use common::*;
use std::os::unix::fs::{symlink, MetadataExt};
use std::os::unix::process::CommandExt;
use std::process::Command;

#[test]
fn a_symlink_planted_where_a_directory_belongs_is_replaced_not_followed() {
    let f = Fix::new("link-static");
    let outside = f.dir.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    f.write("a/f", b"history");
    f.checkpoint("one");
    std::fs::remove_dir_all(f.p("a")).unwrap();
    symlink(&outside, f.p("a")).unwrap();
    f.sg_ok(&["restore", "1"]);
    assert!(std::fs::symlink_metadata(f.p("a")).unwrap().is_dir(), "the link is replaced by the directory");
    assert_eq!(f.read("a/f"), b"history");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "nothing was written through the link");
}

#[test]
fn a_symlink_swapped_in_while_a_restore_runs_does_not_redirect_it() {
    let f = Fix::new("link-race");
    let outside = f.dir.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    f.write("a/f", b"history");
    f.write("a/g", b"history g");
    f.checkpoint("one");
    std::fs::remove_file(f.p("a/f")).unwrap();
    std::fs::remove_file(f.p("a/g")).unwrap();
    f.checkpoint("two");
    let restore = f.paused(&["restore", "1"], "apply.put:a/f");
    // the attacker swaps the directory for a link to somewhere else
    std::fs::rename(f.p("a"), f.p("a.moved")).unwrap();
    symlink(&outside, f.p("a")).unwrap();
    let out = restore.resume();
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "a file was written outside the protected tree");
    assert!(!out.status.success(), "the swapped path must be reported as an error");
    assert!(String::from_utf8_lossy(&out.stderr).contains("a/f"), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(std::fs::symlink_metadata(f.p("a")).unwrap().file_type().is_symlink(), "the attacker's link is left as it is found");
}

// ---- the service ---------------------------------------------------------

struct Cleanup(Vec<std::path::PathBuf>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_dir_all(p);
        }
    }
}

fn require_root() -> bool {
    if unsafe { libc::geteuid() } == 0 {
        return true;
    }
    assert!(std::env::var_os("STATEGUARD_REQUIRE_ROOT_TESTS").is_none(), "root tests were required but the tests are not running as root");
    eprintln!("skipped: needs root (run through ci/test-filesystems.sh or sudo)");
    false
}

/// Run the client as `uid`, from `/` (the test directories may not be
/// reachable by that user), naming the tree with --root and files by absolute path.
fn client_binary() -> std::path::PathBuf {
    // The users have no access to the build directory, so they get a copy.
    static COPY: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    COPY.get_or_init(|| {
        let base = std::env::var_os("STATEGUARD_PUBLIC_DIR").map_or_else(|| std::path::PathBuf::from("/tmp"), std::path::PathBuf::from);
        let dir = base.join(format!("stateguard-test-{}", std::process::id()));
        // Exclusive: a directory somebody else made there is refused, not used.
        std::fs::create_dir(&dir).unwrap();
        chmod(&dir, 0o755);
        let bin = dir.join("stateguard");
        std::fs::copy(BIN, &bin).unwrap();
        chmod(&bin, 0o755);
        bin
    })
    .clone()
}

fn as_user(socket: &std::path::Path, uid: u32, tree: &std::path::Path, args: &[&str]) -> std::process::Output {
    let mut full: Vec<String> = vec![args[0].to_string(), "--root".into(), tree.display().to_string()];
    full.extend(args[1..].iter().map(|a| (*a).to_string()));
    Command::new(client_binary())
        .arg("--socket")
        .arg(socket)
        .args(&full)
        .current_dir("/")
        .uid(uid)
        .gid(uid)
        .env("HOME", "/nonexistent")
        .output()
        .unwrap()
}

/// Run `f` and report whether any file directly in `dir` was written meanwhile.
fn modifications_during<T>(dir: &std::path::Path, f: impl FnOnce() -> T) -> (T, bool) {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).unwrap();
    // SAFETY: path is a valid C string; the descriptor is closed below.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    assert!(fd >= 0);
    assert!(unsafe { libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_MODIFY) } >= 0);
    let r = f();
    let mut buf = [0u8; 4096];
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    unsafe { libc::close(fd) };
    (r, n > 0)
}

#[test]
fn users_see_and_change_only_their_own_trees_through_the_service() {
    if !require_root() {
        return;
    }
    let dir = scratch_base().join(format!("service-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let _cleanup = Cleanup(vec![dir.clone(), client_binary().parent().unwrap().to_path_buf()]);
    let (u1, u2) = (41001u32, 41002u32);
    let (t1, t2) = (dir.join("home1"), dir.join("home2"));
    for (t, u) in [(&t1, u1), (&t2, u2)] {
        std::fs::create_dir_all(t).unwrap();
        std::os::unix::fs::chown(t, Some(u), Some(u)).unwrap();
    }
    let state = dir.join("state");
    let config = dir.join("config.toml");
    std::fs::write(
        &config,
        format!(
            "state_dir = \"{}\"\n[retention]\nmin_free_percent = 0\nmin_free_bytes = 0\n[[root]]\npath = \"{}\"\nowner = {u1}\n[[root]]\npath = \"{}\"\nowner = {u2}\n",
            state.display(),
            t1.display(),
            t2.display()
        ),
    )
    .unwrap();
    let socket = client_binary().parent().unwrap().join("socket");
    let _svc = Service::start(&config, &socket);
    let chown = |p: &std::path::Path, u: u32| std::os::unix::fs::chown(p, Some(u), Some(u)).unwrap();
    // user 1 has files; so does a root-owned secret inside their tree
    std::fs::write(t1.join("mine.txt"), b"user one's data").unwrap();
    chown(&t1.join("mine.txt"), u1);
    std::fs::write(t1.join("root-secret"), b"root only").unwrap();
    chmod(&t1.join("root-secret"), 0o600);
    std::fs::create_dir(t1.join("rootdir")).unwrap();
    std::fs::write(t1.join("rootdir/x"), b"x").unwrap();
    std::fs::write(t2.join("theirs.txt"), b"user two's data").unwrap();
    chown(&t2.join("theirs.txt"), u2);
    // a world-readable root file behind a root-only directory, and one whose group class denies what others may do
    std::fs::create_dir(t1.join("private")).unwrap();
    chmod(&t1.join("private"), 0o700);
    std::fs::write(t1.join("private/file"), b"hidden").unwrap();
    chmod(&t1.join("private/file"), 0o644);
    std::fs::write(t1.join("groupfile"), b"group denied").unwrap();
    std::os::unix::fs::chown(t1.join("groupfile"), Some(0), Some(u1)).unwrap();
    chmod(&t1.join("groupfile"), 0o604);

    // the timer's checkpoint is root's, through the same binary
    let o = Command::new(BIN).args(["--local", "--system-config"]).arg(&config).args(["checkpoint", "--all", "--quiet"]).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));

    let st = as_user(&socket, u1, &t1, &["status", "--json"]);
    assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
    let v: serde_json::Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_eq!(v[0]["path"], t1.display().to_string());
    assert_eq!(v[0]["owner"], u1);
    // another user's history and files are out of reach, by root option and by path
    for args in [vec!["log"], vec!["cat", "1", "/MINE"], vec!["diff"]] {
        let args: Vec<String> = args.iter().map(|a| a.replace("/MINE", &t1.join("mine.txt").display().to_string())).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let o = as_user(&socket, u2, &t1, &args);
        assert_eq!(o.status.code(), Some(5), "{args:?}: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert!(!String::from_utf8_lossy(&o.stdout).contains("user one"));
    }
    // a user cannot read what the kernel would not let them read
    let o = as_user(&socket, u1, &t1, &["cat", "1", &t1.join("root-secret").display().to_string()]);
    assert_eq!(o.status.code(), Some(5), "{}", String::from_utf8_lossy(&o.stderr));
    for hidden in ["private/file", "groupfile"] {
        let o = as_user(&socket, u1, &t1, &["cat", "1", &t1.join(hidden).display().to_string()]);
        assert_eq!(o.status.code(), Some(5), "{hidden}: {}", String::from_utf8_lossy(&o.stderr));
        assert!(o.stdout.is_empty(), "{hidden} was disclosed");
    }
    let o = as_user(&socket, u1, &t1, &["cat", "1", &t1.join("mine.txt").display().to_string()]);
    assert_eq!(o.stdout, b"user one's data");
    let o = as_user(&socket, u1, &t1, &["restore", "1", &t2.join("theirs.txt").display().to_string()]);
    assert!(!o.status.success());
    assert_eq!(std::fs::read(t2.join("theirs.txt")).unwrap(), b"user two's data");
    // the store is closed to users: no listing, no deleting
    let store_parent = &state;
    let ls = Command::new("ls").arg(store_parent).uid(u1).gid(u1).output().unwrap();
    assert!(!ls.status.success(), "a user could list the state directory");
    let rm = Command::new("rm").arg("-rf").arg(store_parent).uid(u1).gid(u1).output().unwrap();
    assert!(!rm.status.success());
    assert!(state.exists());

    // a restore by a user is made with that user's rights
    std::fs::remove_file(t1.join("mine.txt")).unwrap();
    let o = as_user(&socket, u1, &t1, &["restore", "1", &t1.join("mine.txt").display().to_string()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let md = std::fs::metadata(t1.join("mine.txt")).unwrap();
    assert_eq!((md.uid(), std::fs::read(t1.join("mine.txt")).unwrap()), (u1, b"user one's data".to_vec()));
    // a root-owned file cannot be re-made by a user, and nothing half-made is left
    std::fs::remove_file(t1.join("root-secret")).unwrap();
    let (o, written) = modifications_during(&t1, || as_user(&socket, u1, &t1, &["restore", "1", &t1.join("root-secret").display().to_string()]));
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!t1.join("root-secret").exists());
    assert!(!written, "the root-only content was written to a file the user could open");
    // a directory the user may not write to stays closed to a restore on their behalf
    std::fs::remove_file(t1.join("rootdir/x")).unwrap();
    chmod(&t1.join("rootdir"), 0o755);
    let o = as_user(&socket, u1, &t1, &["restore", "1", &t1.join("rootdir/x").display().to_string()]);
    assert!(!o.status.success());
    assert!(!t1.join("rootdir/x").exists(), "the kernel must refuse a write the user could not make");
    // the user can checkpoint and undo inside their own tree
    std::fs::write(t1.join("mine.txt"), b"agent overwrote").unwrap();
    chown(&t1.join("mine.txt"), u1);
    let o = as_user(&socket, u1, &t1, &["checkpoint", "-m", "before the agent"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    std::fs::remove_file(t1.join("mine.txt")).unwrap();
    let o = as_user(&socket, u1, &t1, &["undo"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(std::fs::read(t1.join("mine.txt")).unwrap(), b"agent overwrote");
    assert_eq!(std::fs::metadata(t1.join("mine.txt")).unwrap().uid(), u1);
    // a file its owner made unreadable (mode 000) is still protected, and comes back as it was
    std::fs::write(t1.join("locked.txt"), b"mode 000 content").unwrap();
    chown(&t1.join("locked.txt"), u1);
    chmod(&t1.join("locked.txt"), 0o000);
    let o = as_user(&socket, u1, &t1, &["checkpoint", "-m", "locked"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    std::fs::remove_file(t1.join("locked.txt")).unwrap();
    let o = as_user(&socket, u1, &t1, &["restore", "head", &t1.join("locked.txt").display().to_string()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let md = std::fs::metadata(t1.join("locked.txt")).unwrap();
    assert_eq!((md.mode() & 0o7777, md.uid()), (0, u1));
    assert_eq!(std::fs::read(t1.join("locked.txt")).unwrap(), b"mode 000 content");
    let o = Command::new(BIN).args(["--local", "--system-config"]).arg(&config).args(["log", "--root"]).arg(&t2).output().unwrap();
    assert!(o.status.success());
}

#[test]
fn root_restores_owners_and_privileged_attributes() {
    if !require_root() {
        return;
    }
    let f = Fix::new("root-meta");
    let _cleanup = Cleanup(vec![f.dir.clone()]);
    f.write("owned.txt", b"owned by someone else");
    f.write("d/inner", b"x");
    std::os::unix::fs::chown(f.p("owned.txt"), Some(1234), Some(5678)).unwrap();
    std::os::unix::fs::chown(f.p("d"), Some(4321), Some(8765)).unwrap();
    chmod(&f.p("owned.txt"), 0o6750);
    let trusted = setxattr(&f.p("owned.txt"), "trusted.stateguard", b"root-only value");
    let before = snapshot_tree(&f.root);
    assert_eq!((before["owned.txt"].uid, before["owned.txt"].gid), (1234, 5678));
    f.checkpoint("base");
    std::fs::remove_file(f.p("owned.txt")).unwrap();
    std::fs::remove_dir_all(f.p("d")).unwrap();
    f.sg_ok(&["restore", "1"]);
    assert_same_tree(&before, &snapshot_tree(&f.root));
    if trusted {
        assert!(snapshot_tree(&f.root)["owned.txt"].xattrs.iter().any(|(k, _)| k == b"trusted.stateguard"));
    }
}
