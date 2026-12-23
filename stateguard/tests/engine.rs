mod common;
use common::*;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, MetadataExt};
use std::process::Command;

fn wreck(f: &Fix) {
    std::fs::remove_dir_all(f.p("docs")).unwrap();
    std::fs::write(f.p("script.sh"), b"overwritten").unwrap();
    chmod(&f.p("script.sh"), 0o600);
    std::fs::remove_file(f.p("sparse.img")).unwrap();
    std::fs::remove_dir_all(f.p("unicode")).unwrap();
    std::fs::remove_file(f.p("zz-hard")).unwrap();
    std::fs::remove_file(f.p("dangling")).unwrap();
    f.write("new-file.txt", b"made after");
}

#[test]
fn every_entry_type_and_metadata_survive_a_restore() {
    let f = Fix::new("restore-all");
    populate(&f);
    let before = snapshot_tree(&f.root);
    assert!(before.values().any(|m| m.link_group.is_some()));
    assert!(before.values().any(|m| m.kind == "symlink"));
    let cp = f.checkpoint("first");
    assert_eq!(cp["revision"], 1);
    wreck(&f);
    let after_wreck = f.checkpoint("wreck");
    assert_eq!(after_wreck["revision"], 2);
    f.sg_ok(&["restore", "1"]);
    let restored = snapshot_tree(&f.root);
    assert_same_tree(&before, &restored);
    let md = std::fs::metadata(f.p("sparse.img")).unwrap();
    assert!(md.blocks() * 512 < (1 << 20), "sparse file was expanded: {} bytes allocated", md.blocks() * 512);
    assert_eq!(std::fs::metadata(f.p("docs/readme.txt")).unwrap().ino(), std::fs::metadata(f.p("zz-hard")).unwrap().ino());
    assert_eq!(std::fs::metadata(f.p("docs/readme.txt")).unwrap().nlink(), 3);
    // and the restore itself is a revision that can be undone
    let log: serde_json::Value = serde_json::from_str(&f.sg_ok(&["log", "--json"])).unwrap();
    assert!(log[0]["label"].as_str().unwrap().contains("restore of revision 1"), "{log}");
    f.sg_ok(&["verify"]);
}

#[test]
fn an_unchanged_tree_makes_no_revision_and_empty_can_be_forced() {
    let f = Fix::new("nochange");
    populate(&f);
    assert_eq!(f.checkpoint("a")["revision"], 1);
    std::thread::sleep(std::time::Duration::from_millis(50));
    let again = f.checkpoint("b");
    assert!(again["revision"].is_null(), "{again}");
    let o = f.sg_ok(&["checkpoint", "--empty", "--json", "-m", "forced"]);
    let v: serde_json::Value = serde_json::from_str(&o).unwrap();
    assert_eq!(v["revision"], 2);
    assert_eq!(f.head(), 2);
}

#[test]
fn diff_log_and_cat() {
    let f = Fix::new("diff-log-cat");
    f.write("a.txt", b"one");
    f.write("keep/b.txt", b"keep");
    f.checkpoint("one");
    f.write("a.txt", b"two!");
    f.write("c.txt", b"new");
    std::fs::remove_dir_all(f.p("keep")).unwrap();
    let live: serde_json::Value = serde_json::from_str(&f.sg_ok(&["diff", "--json"])).unwrap();
    let rows: Vec<(String, String)> =
        live["changes"].as_array().unwrap().iter().map(|c| (c["path"].as_str().unwrap().into(), c["status"].as_str().unwrap().into())).collect();
    assert!(rows.contains(&("a.txt".into(), "modified".into())), "{rows:?}");
    assert!(rows.contains(&("c.txt".into(), "added".into())));
    assert!(rows.contains(&("keep/b.txt".into(), "deleted".into())));
    assert_eq!(live["to"], "live");
    f.checkpoint("two");
    let two: serde_json::Value = serde_json::from_str(&f.sg_ok(&["diff", "1", "2", "--json"])).unwrap();
    assert_eq!(two["to"], 2);
    assert_eq!(f.sg_ok(&["log", "--json", "-n", "0"]).trim(), "[]");
    f.write("headnotes", b"a path, not a revision");
    assert!(f.sg_ok(&["diff", "headnotes"]).contains("A headnotes"));
    std::fs::remove_file(f.p("headnotes")).unwrap();
    let between = f.sg_ok(&["diff", "1", "2"]);
    assert!(between.contains("M a.txt"), "{between}");
    assert!(between.contains("D keep/b.txt"));
    assert_eq!(f.sg_ok(&["cat", "1", "a.txt"]), "one");
    assert_eq!(f.sg_ok(&["cat", "head", "a.txt"]), "two!");
    assert_eq!(f.sg_ok(&["cat", "1", "keep/b.txt"]), "keep");
    let only: serde_json::Value = serde_json::from_str(&f.sg_ok(&["log", "--json", "keep"])).unwrap();
    assert_eq!(only.as_array().unwrap().len(), 2, "revision 1 added keep, revision 2 deleted it");
    assert!(!f.sg(&["cat", "1", "nope"]).status.success());
    assert_eq!(f.sg(&["cat", "9", "a.txt"]).status.code(), Some(7));
}

#[test]
fn undo_one_change_set_and_undo_the_undo() {
    let f = Fix::new("undo");
    f.write("a.txt", b"original a");
    f.write("b/b.txt", b"original b");
    f.checkpoint("base");
    // "run" records what a command did
    let o =
        f.sg_cmd(&["run", "-m", "agent", "--", "sh", "-c", "rm -rf b; echo bad > a.txt; echo more > c.txt"]).current_dir(&f.root).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let revs: serde_json::Value = serde_json::from_str(&f.sg_ok(&["log", "--json"])).unwrap();
    assert_eq!(revs[0]["revision"], 2, "{revs}");
    assert!(revs[0]["label"].as_str().unwrap().contains("exit 0"));
    // something unrelated that must survive the undo
    f.write("unrelated.txt", b"stays");
    f.sg_ok(&["undo", "2"]);
    assert_eq!(f.read("a.txt"), b"original a");
    assert_eq!(f.read("b/b.txt"), b"original b");
    assert!(!f.p("c.txt").exists());
    assert_eq!(f.read("unrelated.txt"), b"stays");
    // undo the undo: the agent's changes come back
    let head = f.head();
    f.sg_ok(&["undo", &head.to_string()]);
    assert_eq!(f.read("a.txt"), b"bad\n");
    assert!(!f.p("b").exists());
    assert_eq!(f.read("c.txt"), b"more\n");
}

#[test]
fn undo_reports_conflicts_and_force_overrides() {
    let f = Fix::new("undo-conflict");
    f.write("a.txt", b"v1");
    f.write("b.txt", b"b1");
    f.checkpoint("base");
    f.write("a.txt", b"v2 by the agent");
    f.write("b.txt", b"b2 by the agent");
    f.checkpoint("agent");
    f.write("a.txt", b"v3 by the user afterwards");
    f.checkpoint("user");
    let o = f.sg(&["undo", "2"]);
    assert_eq!(o.status.code(), Some(3), "conflict exit status; stderr: {}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("conflict: a.txt"));
    assert_eq!(f.read("a.txt"), b"v3 by the user afterwards", "the conflicting path is left alone");
    assert_eq!(f.read("b.txt"), b"b1", "the other path is reverted");
    let dry = f.sg(&["undo", "--dry-run", "2", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert!(v["dry_run"].as_bool().unwrap());
    f.write("b.txt", b"b3");
    f.checkpoint("more");
    let forced = f.sg(&["undo", "--force", "2"]);
    assert!(forced.status.success(), "{}", String::from_utf8_lossy(&forced.stderr));
    assert_eq!(f.read("a.txt"), b"v1");
    assert_eq!(f.read("b.txt"), b"b1");
}

#[test]
fn undo_default_takes_the_live_changes_first() {
    let f = Fix::new("undo-default");
    f.write("a.txt", b"checkpointed");
    f.checkpoint("base");
    f.write("a.txt", b"edited, not checkpointed");
    f.write("new.txt", b"new");
    let o = f.sg(&["undo"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(f.read("a.txt"), b"checkpointed");
    assert!(!f.p("new.txt").exists());
    // the edit is still in the history
    assert_eq!(f.sg_ok(&["cat", "2", "a.txt"]), "edited, not checkpointed");
}

#[test]
fn restore_to_a_directory_and_for_one_path() {
    let f = Fix::new("restore-to");
    populate(&f);
    f.checkpoint("base");
    let before = snapshot_tree(&f.root);
    wreck(&f);
    let out = f.dir.join("extracted");
    let live_before = snapshot_tree(&f.root);
    f.sg_ok(&["restore", "1", "--to", out.to_str().unwrap()]);
    assert_same_tree(&before, &snapshot_tree(&out));
    assert_same_tree(&live_before, &snapshot_tree(&f.root));
    assert_eq!(f.head(), 1, "extracting records nothing");
    // one path only, in place
    f.sg_ok(&["restore", "1", "docs/readme.txt"]);
    assert_eq!(f.read("docs/readme.txt"), b"hello\n");
    assert!(!f.p("sparse.img").exists(), "other paths stay as they are");
    let d = std::fs::metadata(f.p("docs")).unwrap();
    assert_eq!(d.mode() & 0o7777, 0o750, "its parent directory comes back with its mode");
}

#[test]
fn renames_deletes_and_type_changes() {
    let f = Fix::new("types");
    f.write("dir/x/y/z.txt", b"deep");
    f.write("dir/x/w.txt", b"w");
    f.write("was-file", b"i am a file");
    std::fs::create_dir_all(f.p("was-dir/sub")).unwrap();
    f.write("was-dir/sub/f", b"inside");
    f.write("tolink", b"target content");
    f.write("renamed-old/a", b"A");
    let base = snapshot_tree(&f.root);
    f.checkpoint("base");
    std::fs::remove_file(f.p("was-file")).unwrap();
    std::fs::create_dir(f.p("was-file")).unwrap();
    f.write("was-file/now-inside", b"x");
    std::fs::remove_dir_all(f.p("was-dir")).unwrap();
    f.write("was-dir", b"now a file");
    std::fs::remove_file(f.p("tolink")).unwrap();
    symlink("dir", f.p("tolink")).unwrap();
    std::fs::rename(f.p("renamed-old"), f.p("renamed-new")).unwrap();
    std::fs::remove_dir_all(f.p("dir/x")).unwrap();
    f.checkpoint("changes");
    f.sg_ok(&["restore", "1"]);
    assert_same_tree(&base, &snapshot_tree(&f.root));
    f.sg_ok(&["restore", "2"]);
    assert!(f.p("was-file").is_dir() && f.p("was-dir").is_file() && f.p("renamed-new/a").exists() && !f.p("dir/x").exists());
    assert_eq!(std::fs::read_link(f.p("tolink")).unwrap().as_os_str().as_bytes(), b"dir");
}

#[test]
fn a_file_larger_than_the_copy_buffers() {
    let f = Fix::new("big");
    let mut data = Vec::with_capacity(70 << 20);
    for i in 0..(70u64 << 20) / 8 {
        data.extend_from_slice(&(i.wrapping_mul(0x9e37_79b9_7f4a_7c15)).to_le_bytes());
    }
    f.write("big.bin", &data);
    let before = snapshot_tree(&f.root);
    f.checkpoint("big");
    std::fs::write(f.p("big.bin"), b"gone").unwrap();
    f.sg_ok(&["restore", "1"]);
    assert_same_tree(&before, &snapshot_tree(&f.root));
}

#[test]
fn exclusions_and_files_that_are_not_protected() {
    let f = Fix::with_config("excl", "exclude_extra = [\"*.tmpdata\", \"/**/secret-dir\"]\n");
    f.write("keep.txt", b"k");
    f.write(".cache/c", b"cached");
    f.write("proj/node.tmpdata", b"x");
    f.write("proj/secret-dir/s", b"s");
    f.write("tagged/CACHEDIR.TAG", b"Signature: 8a477f597d28d172789f06886806bc55\n# cache\n");
    f.write("tagged/data", b"d");
    f.write("proj/disk.qcow2", b"vm");
    std::os::unix::net::UnixListener::bind(f.p("sock")).unwrap();
    let fifo = std::ffi::CString::new(f.p("fifo").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
    f.checkpoint("base");
    let st: serde_json::Value = serde_json::from_str(&f.sg_ok(&["status", "--json"])).unwrap();
    let np = st[0]["not_protected"].as_object().unwrap();
    let keys: Vec<&String> = np.keys().collect();
    let has = |s: &str| keys.iter().any(|k| k.contains(s));
    assert!(has("excluded: .cache"), "{keys:?}");
    assert!(has("excluded: *.tmpdata"));
    assert!(has("secret-dir"));
    assert!(has("CACHEDIR.TAG"));
    assert!(has("special file (socket)"));
    assert!(has("special file (fifo)"));
    assert!(has("*.qcow2"));
    let text = f.sg_ok(&["status"]);
    assert!(text.contains("NOT protected"), "{text}");
    f.sg_ok(&["restore", "1", "--to", f.dir.join("out").to_str().unwrap()]);
    let got = snapshot_tree(&f.dir.join("out"));
    assert!(got.contains_key("keep.txt"));
    for gone in [".cache", "proj/node.tmpdata", "proj/secret-dir", "tagged", "sock", "fifo", "proj/disk.qcow2"] {
        assert!(!got.contains_key(gone), "{gone} should not be protected");
    }
}

#[test]
fn retention_keeps_the_newest_revisions_and_removes_their_content() {
    let f = Fix::with_config("retention", "[retention]\nkeep_count = 3\nmin_free_percent = 0\nmin_free_bytes = 0\nkeep_days = 0\n");
    for i in 1..=6 {
        f.write("f.txt", format!("version {i} {}", "x".repeat(10_000)).as_bytes());
        f.checkpoint(&format!("v{i}"));
    }
    assert_eq!(f.revisions(), [6, 5, 4]);
    assert!(f.sg(&["cat", "1", "f.txt"]).status.code() == Some(7), "pruned revision is gone");
    assert!(f.sg_ok(&["cat", "4", "f.txt"]).starts_with("version 4"));
    f.sg_ok(&["verify"]);
    let objs: Vec<_> = std::fs::read_dir(f.store().join("objects")).unwrap().collect();
    assert!(objs.len() <= 3, "content of dropped revisions is removed: {} object dirs", objs.len());
    // the oldest revision kept cannot be undone (its parent is gone), the others can
    assert!(!f.sg(&["undo", "4"]).status.success());
    assert!(f.sg(&["undo", "6"]).status.success());
}

#[test]
fn the_free_space_floor_prunes_oldest_first_and_never_the_newest() {
    // a floor that no filesystem can meet
    let f = Fix::with_config("floor", "[retention]\nmin_free_percent = 0\nmin_free_bytes = \"1000T\"\nkeep_days = 0\n");
    let sane = Fix::new("floor-sane");
    for i in 1..=4 {
        sane.write("f.txt", format!("v{i} {}", "y".repeat(50_000)).as_bytes());
        sane.checkpoint(&format!("v{i}"));
    }
    // reuse the store built under the sane config, but judge it by the impossible floor
    let store = sane.store();
    let mut cfg = f.cfg();
    cfg.state_dir = sane.state.clone();
    let mut root = cfg.user_roots(unsafe { libc::getuid() }).remove(0);
    root.path = sane.root.clone();
    root.store = store;
    let e = stateguard::engine::Engine::open(root, cfg, false).unwrap();
    sane.write("f.txt", b"v5");
    let err = e.checkpoint(&f.ctx(), "refused", false).unwrap_err();
    assert_eq!(err.kind, stateguard::error::Kind::NoSpace, "{}", err.msg);
    assert!(err.msg.contains("newest revision"), "{}", err.msg);
    let log = e.log(&[], None).unwrap();
    assert_eq!(log.len(), 1, "everything but the newest revision was pruned");
    assert_eq!(log[0].revision, 4);
    assert!(e.verify().unwrap().ok);
    assert_eq!(sane.read("f.txt"), b"v5");
}

#[test]
fn racy_timestamps_do_not_hide_a_change() {
    let f = Fix::new("racy");
    for i in 0..60 {
        let a = vec![b'a'; 4096];
        let b = vec![b'b'; 4096];
        f.write("f.bin", &a);
        f.sg_ok(&["checkpoint", "-q"]);
        // same size, written right away, mtime restored to the old value
        let md = std::fs::metadata(f.p("f.bin")).unwrap();
        std::fs::write(f.p("f.bin"), &b).unwrap();
        set_mtime(&f.p("f.bin"), md.mtime(), md.mtime_nsec());
        let o: serde_json::Value = serde_json::from_str(&f.sg_ok(&["checkpoint", "--json"])).unwrap();
        assert!(!o["revision"].is_null(), "iteration {i}: the rewrite was not noticed");
        assert_eq!(f.sg_ok(&["cat", "head", "f.bin"]).as_bytes(), &b[..]);
    }
}

#[test]
fn a_recorded_copy_not_reported_unstable_is_a_state_the_file_really_had() {
    let f = Fix::new("torn");
    let size = 6 << 20;
    let start = b'0';
    // the writer's sequence: each rewrite uses the value that follows the last one
    let step = |v: u8| v.wrapping_add(1) % 200 + 1;
    f.write("busy.bin", &vec![start; size]);
    f.write("other.txt", b"x");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let path = f.p("busy.bin");
    let s2 = stop.clone();
    let writer = std::thread::spawn(move || {
        use std::os::unix::fs::FileExt;
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        let mut v = start;
        while !s2.load(std::sync::atomic::Ordering::Relaxed) {
            v = step(v);
            // rewrite the file in two halves; between the two writes the file
            // really is "first half new, second half old"
            let half = vec![v; size / 2];
            file.write_all_at(&half, 0).unwrap();
            file.write_all_at(&half, (size / 2) as u64).unwrap();
        }
    });
    // only a clone is taken at one instant; a copy racing a write within a timestamp tick can be torn
    let cloned = probe_reflink(&f.dir);
    let mut unstable_seen = 0;
    for _ in 0..6 {
        let o: serde_json::Value = serde_json::from_str(&f.sg_ok(&["checkpoint", "--json"])).unwrap();
        let unstable = o["unstable"].as_array().unwrap().iter().any(|p| p == "busy.bin");
        unstable_seen += usize::from(unstable);
        if let Some(rev) = o["revision"].as_u64() {
            let data = f.sg_ok_bytes(&["cat", &rev.to_string(), "busy.bin"]);
            if !unstable && cloned {
                // a copy that is not reported is a state the file had at one instant:
                // both halves uniform, equal or the first one a step ahead of the second
                assert_eq!(data.len(), size, "revision {rev} has the wrong size");
                let (first, second) = (data[0], data[size - 1]);
                assert!(data[..size / 2].iter().all(|&b| b == first), "revision {rev}: first half is not uniform and was not reported");
                assert!(data[size / 2..].iter().all(|&b| b == second), "revision {rev}: second half is not uniform and was not reported");
                assert!(
                    first == second || first == step(second),
                    "revision {rev} holds a state the file never had ({first} then {second}) and was not reported"
                );
            }
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    writer.join().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(100));
    f.sg_ok(&["checkpoint", "-q"]);
    let final_disk = f.read("busy.bin");
    let recorded = f.sg_ok_bytes(&["cat", "head", "busy.bin"]);
    assert_eq!(recorded, final_disk, "once the file is quiet the history matches it");
    eprintln!("checkpoints that reported the busy file as unstable: {unstable_seen}");
}

#[test]
fn the_store_has_a_version_marker_and_unknown_versions_are_refused() {
    let f = Fix::new("version");
    f.write("a", b"a");
    f.checkpoint("x");
    let store = f.store();
    assert_eq!(std::fs::read_to_string(store.join("VERSION")).unwrap().trim(), "stateguard-store 1");
    std::fs::write(store.join("VERSION"), "stateguard-store 2\n").unwrap();
    let o = f.sg(&["log"]);
    assert_eq!(o.status.code(), Some(6));
    assert!(String::from_utf8_lossy(&o.stderr).contains("unsupported store format"));
}

#[test]
fn verify_finds_damage() {
    let f = Fix::new("verify");
    f.write("a", b"content of a");
    f.checkpoint("x");
    f.sg_ok(&["verify"]);
    let store = f.store();
    let rev = store.join("revs/0000000001.rev");
    let mut data = std::fs::read(&rev).unwrap();
    let n = data.len() / 2;
    data[n] ^= 0xff;
    std::fs::write(&rev, data).unwrap();
    let o = f.sg(&["verify"]);
    assert_eq!(o.status.code(), Some(6));
    assert!(String::from_utf8_lossy(&o.stdout).contains("DAMAGED"));
}

trait OkBytes {
    fn sg_ok_bytes(&self, args: &[&str]) -> Vec<u8>;
}
impl OkBytes for Fix {
    fn sg_ok_bytes(&self, args: &[&str]) -> Vec<u8> {
        let o = self.sg(args);
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        o.stdout
    }
}

#[test]
fn acls_and_extended_attributes_come_back() {
    if std::process::Command::new("setfacl").arg("--version").output().is_err() {
        assert!(std::env::var_os("STATEGUARD_REQUIRE_ACL_TESTS").is_none(), "setfacl is required but missing");
        eprintln!("skipped: setfacl is not installed");
        return;
    }
    let f = Fix::new("acl");
    f.write("a.txt", b"acl file");
    f.write("dir/x", b"x");
    let acl = |args: &[&str]| {
        let o = std::process::Command::new("setfacl").args(args).output().unwrap();
        assert!(o.status.success(), "setfacl {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    };
    // a named user entry and a default ACL; the filesystem under test must support them
    let probe = std::process::Command::new("setfacl").args(["-m", "u:65534:r"]).arg(f.p("a.txt")).output().unwrap();
    if !probe.status.success() {
        assert!(std::env::var_os("STATEGUARD_REQUIRE_ACL_TESTS").is_none(), "ACLs are required but not supported here");
        eprintln!("skipped: no ACL support on this filesystem");
        return;
    }
    acl(&["-m", "u:65534:rw,g:12345:r", f.p("a.txt").to_str().unwrap()]);
    acl(&["-d", "-m", "u:65534:rx", f.p("dir").to_str().unwrap()]);
    setxattr(&f.p("dir/x"), "user.k1", b"v1");
    setxattr(&f.p("dir/x"), "user.k2", &[0, 1, 2, 255]);
    let before = snapshot_tree(&f.root);
    assert!(before["a.txt"].xattrs.iter().any(|(k, _)| k == b"system.posix_acl_access"));
    assert!(before["dir"].xattrs.iter().any(|(k, _)| k == b"system.posix_acl_default"));
    f.checkpoint("base");
    std::fs::remove_dir_all(f.p("dir")).unwrap();
    std::fs::remove_file(f.p("a.txt")).unwrap();
    f.sg_ok(&["restore", "1"]);
    assert_same_tree(&before, &snapshot_tree(&f.root));
}

#[test]
fn the_size_limit_applies_to_copying_only() {
    let f = Fix::with_config("sizelimit", "[capture]\nmax_file_size = \"1M\"\n");
    let supported = probe_reflink(&f.dir);
    f.write("small.txt", b"small");
    f.write("large.bin", &vec![7u8; 3 << 20]);
    f.checkpoint("base");
    let st: serde_json::Value = serde_json::from_str(&f.sg_ok(&["status", "--json"])).unwrap();
    let limited = st[0]["not_protected"].as_object().unwrap().keys().any(|k| k.contains("size limit"));
    if supported {
        assert!(!limited, "a cloned file is never limited");
        assert_eq!(f.sg_ok(&["cat", "1", "large.bin"]).len(), 3 << 20);
    } else {
        assert!(limited, "{st}");
        assert!(!f.sg(&["cat", "1", "large.bin"]).status.success());
    }
    assert_eq!(f.sg_ok(&["cat", "1", "small.txt"]), "small");
}

#[test]
fn pruning_for_space_drops_only_as_many_old_revisions_as_needed() {
    let f = Fix::new("prune-space");
    let e = f.engine();
    // every revision overwrites a 256 KiB file with new content, so each old revision pins its own copy
    for i in 1..=6u8 {
        f.write("big.bin", &vec![i; 256 << 10]);
        e.checkpoint(&f.ctx(), &format!("v{i}"), false).unwrap();
    }
    let before = e.log(&[], None).unwrap();
    assert_eq!(before.len(), 6);
    // about 600 KiB wanted: the three oldest revisions pin 3 x 256 KiB (blocks round up)
    let out = e.prune_for_space(600 << 10).unwrap();
    let after = e.log(&[], None).unwrap();
    assert!(out.revisions_removed >= 2 && out.revisions_removed <= 4, "dropped {} revisions", out.revisions_removed);
    assert_eq!(after.first().unwrap().revision, 6, "the newest revision is never dropped");
    assert_eq!(after.len() as u64, 6 - out.revisions_removed);
    assert!(out.bytes_freed >= 512 << 10, "freed {} bytes", out.bytes_freed);
    assert!(e.verify().unwrap().ok);
    assert_eq!(f.sg_ok(&["cat", "head", "big.bin"]).len(), 256 << 10);
}

#[test]
fn concurrent_writers_take_turns_and_leave_a_consistent_store() {
    let f = Fix::new("writers");
    f.write("seed", b"seed");
    f.checkpoint("seed");
    let children: Vec<_> = (0..4)
        .map(|t| {
            f.write(&format!("t{t}/file"), format!("thread {t}").as_bytes());
            let mut c = f.sg_cmd(&["checkpoint", "-q"]);
            std::thread::spawn(move || {
                for _ in 0..5 {
                    let o = c.output().unwrap();
                    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
                }
            })
        })
        .collect();
    for (t, c) in children.into_iter().enumerate() {
        std::fs::write(f.p(&format!("t{t}/second")), b"later").unwrap();
        c.join().unwrap();
    }
    f.sg_ok(&["checkpoint", "-q"]);
    f.sg_ok(&["verify"]);
    assert!(f.sg_ok(&["diff"]).trim().is_empty());
}

#[test]
fn a_waiting_command_outlasts_the_limit_a_holder_would_have_exceeded() {
    use stateguard::store::{set_wait_notice, LockWait};
    use std::time::{Duration, Instant};
    let limit = Duration::from_millis(400);
    let f = Fix::new("lock-wait");
    f.write("a.txt", b"one");
    f.checkpoint("one");
    let holder = f.engine();
    let guard = holder.store.lock_write().unwrap();

    // With a limit set, the waiter gives up as the limit says
    let mut limited = f.engine();
    limited.store.set_lock_wait(LockWait { limit: Some(limit), notice_after: Duration::from_secs(3600) });
    let t = Instant::now();
    let err = limited.store.lock_write().err().expect("a limited wait must end in an error");
    assert_eq!(err.exit_code(), 8, "{}", err.msg);
    assert!(t.elapsed() >= limit);

    // Without one, it is still waiting when the holder has held the lock for several times that, tells the user once, and then gets the lock
    let (tx, rx) = std::sync::mpsc::channel();
    set_wait_notice(Some(Box::new(move |m| {
        let _ = tx.send(m.to_string());
    })));
    let mut patient = f.engine();
    patient.store.set_lock_wait(LockWait { limit: None, notice_after: Duration::from_millis(100) });
    let waiter = std::thread::spawn(move || patient.store.lock_write().map(|_| ()));
    let told = rx.recv_timeout(Duration::from_secs(600)).expect("the waiter says what it waits for");
    assert!(told.starts_with("stateguard: waiting for another stateguard command"), "{told}");
    std::thread::sleep(limit * 4);
    assert!(!waiter.is_finished(), "the waiter gave up while the lock was held");
    drop(guard);
    waiter.join().unwrap().expect("the waiter takes the lock once the holder lets go");
    assert!(rx.try_recv().is_err(), "the notice is given once");
    set_wait_notice(None);
}

#[test]
fn a_command_behind_a_long_writer_waits_and_keeps_its_output_clean() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let f = Fix::new("lock-wait-cli");
    f.write("a.txt", b"one");
    f.checkpoint("one");
    f.write("a.txt", b"two");
    let holder = f.engine();
    let guard = holder.store.lock_write().unwrap();
    let mut c = f.sg_cmd(&["checkpoint", "--json", "-m", "waited"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut err = BufReader::new(c.stderr.take().unwrap());
    let mut first = String::new();
    err.read_line(&mut first).unwrap();
    assert!(first.starts_with("stateguard: waiting for another stateguard command"), "{first}");
    assert!(c.try_wait().unwrap().is_none());
    drop(guard);
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut err, &mut rest).unwrap();
    assert_eq!(rest, "");
    let o = c.wait_with_output().unwrap();
    assert!(o.status.success());
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).expect("standard output is only the JSON");
    assert_eq!(v["revision"], 2);
}

#[test]
fn a_lock_timeout_from_the_environment_ends_the_wait_with_status_8() {
    let f = Fix::new("lock-timeout-env");
    f.write("a.txt", b"one");
    f.checkpoint("one");
    f.write("a.txt", b"two");
    let holder = f.engine();
    let _guard = holder.store.lock_write().unwrap();
    let o = f.sg_cmd(&["checkpoint", "-m", "x"]).env("STATEGUARD_LOCK_TIMEOUT", "1").output().unwrap();
    assert_eq!(o.status.code(), Some(8), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("another stateguard command is changing this store"));
    let o = f.sg_cmd(&["log"]).env("STATEGUARD_LOCK_TIMEOUT", "soon").output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn a_closed_standard_output_ends_a_command_quietly() {
    use std::os::fd::FromRawFd;
    use std::process::Stdio;
    let f = Fix::new("closed-stdout");
    f.write("a.txt", b"one");
    f.checkpoint("one");
    f.write("a.txt", b"two");
    f.write("b.txt", b"new");
    f.checkpoint("two");
    f.write("c.txt", b"live");
    let cases: [&[&str]; 8] = [&["status"], &["log"], &["diff", "1", "2"], &["diff"], &["cat", "1", "a.txt"], &["verify"], &["help"], &["version"]];
    for args in cases {
        // A pipe whose reading end is already closed: every write to it fails, as after `| head`
        let mut fds = [0; 2];
        // SAFETY: pipe2 fills two new descriptors, which are owned from here on.
        let (read, write) = unsafe {
            assert_eq!(libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC), 0);
            (std::os::fd::OwnedFd::from_raw_fd(fds[0]), std::os::fd::OwnedFd::from_raw_fd(fds[1]))
        };
        drop(read);
        let c = f.sg_cmd(args).stdout(Stdio::from(write)).stderr(Stdio::piped()).spawn().unwrap();
        let o = c.wait_with_output().unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stderr), "", "stateguard {args:?}");
        assert_eq!(o.status.code(), Some(141), "stateguard {args:?}");
    }
    // and the same through a real reader that stops after one line
    let sh = r#""$1" --config "$2" log | head -n 1 >/dev/null"#;
    let o = Command::new("sh").args(["-c", sh, "sh", BIN]).arg(&f.config).current_dir(&f.root).env("HOME", &f.dir).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stderr), "");
}

#[test]
fn keep_days_drops_old_revisions_but_never_the_newest() {
    use stateguard::model::{apply_delta, Entry, RevInfo, State};
    let f = Fix::with_config("keepdays", "[retention]\nkeep_days = 2\nkeep_count = 500\nmin_free_percent = 0\nmin_free_bytes = 0\n");
    let e = f.engine();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let mut state = State::new();
    // revisions made 10, 9 and 8 days ago, and one made now
    for (n, age_days) in [(1u64, 10i64), (2, 9), (3, 8), (4, 0)] {
        let delta = vec![(format!("f{n}").into_bytes(), Some(Entry::empty_dir()))];
        apply_delta(&mut state, &delta);
        let info = RevInfo { rev: n, time: (now - age_days * 86400, 0), label: format!("r{n}"), ..Default::default() };
        e.store.commit(&info, &delta, &state, 50).unwrap();
    }
    let mut notes = vec![];
    let out = e.apply_retention(&mut notes).unwrap();
    assert_eq!(out.revisions_removed, 3);
    let left: Vec<u64> = e.log(&[], None).unwrap().iter().map(|r| r.revision).collect();
    assert_eq!(left, [4]);
    assert!(e.verify().unwrap().ok);
}

const SMALL_HISTORY: &str = "[retention]\nkeep_count = 3\nmin_free_percent = 0\nmin_free_bytes = 0\nkeep_days = 0\n";

#[test]
fn restoring_the_oldest_kept_revision_survives_the_checkpoint_taken_first() {
    let f = Fix::with_config("restore-oldest", SMALL_HISTORY);
    for i in 1..=3 {
        f.write("f.txt", format!("version {i} {}", "x".repeat(10_000)).as_bytes());
        f.checkpoint(&format!("v{i}"));
    }
    f.write("f.txt", format!("live {}", "z".repeat(10_000)).as_bytes());
    f.write("other.txt", b"new");
    let out = f.sg(&["restore", "1"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(f.read("f.txt").starts_with(b"version 1"));
    assert!(!f.p("other.txt").exists());
    f.sg_ok(&["verify"]);
    let log: serde_json::Value = serde_json::from_str(&f.sg_ok(&["log", "--json"])).unwrap();
    assert_eq!(log.as_array().unwrap().len(), 3, "retention applies again once the restore is done");
}

#[test]
fn restoring_some_paths_and_undoing_an_old_revision_survive_the_checkpoint_taken_first() {
    let f = Fix::with_config("undo-oldest", SMALL_HISTORY);
    f.write("a.txt", b"a");
    f.checkpoint("one");
    f.write("b.txt", b"b");
    f.checkpoint("two");
    f.write("c.txt", b"c");
    f.checkpoint("three");
    f.write("live.txt", b"live");
    let out = f.sg(&["undo", "2"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!f.p("b.txt").exists());
    assert!(f.p("a.txt").exists() && f.p("c.txt").exists() && f.p("live.txt").exists());
    f.sg_ok(&["verify"]);
}

#[test]
fn undoing_the_newest_change_set_with_a_history_of_two() {
    let f = Fix::with_config("undo-two", "[retention]\nkeep_count = 2\nmin_free_percent = 0\nmin_free_bytes = 0\nkeep_days = 0\n");
    f.write("a.txt", b"a");
    f.checkpoint("one");
    f.write("b.txt", b"b");
    f.checkpoint("two");
    f.write("c.txt", b"c");
    let out = f.sg(&["undo"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!f.p("c.txt").exists());
    assert!(f.p("a.txt").exists() && f.p("b.txt").exists());
}

fn run_with(f: &Fix, script: &str) -> (String, i32) {
    let o = f.sg(&["run", "--", "sh", "-c", script]);
    (String::from_utf8_lossy(&o.stderr).into_owned(), o.status.code().unwrap_or(-1))
}

#[test]
fn run_names_the_one_revision_or_says_nothing_changed() {
    let f = Fix::new("run-one");
    f.write("a.txt", b"a");
    f.checkpoint("base");
    let (err, code) = run_with(&f, "echo x > new.txt");
    assert_eq!(code, 0);
    assert!(err.contains("revision 2 holds what") && err.contains(&format!("stateguard --config {} undo 2", f.config.display())), "{err}");
    let (err, _) = run_with(&f, "true");
    assert!(err.contains("changed nothing"), "{err}");
}

#[test]
fn run_says_so_when_another_checkpoint_ran_during_the_command() {
    let f = Fix::new("run-middle");
    f.write("a.txt", b"a");
    f.checkpoint("base");
    let script = format!("echo 1 > first.txt; '{BIN}' --config '{}' checkpoint -q; echo 2 > second.txt", f.config.display());
    let (err, code) = run_with(&f, &script);
    assert_eq!(code, 0, "{err}");
    assert!(!err.contains("changed nothing") && !err.contains("holds what"), "{err}");
    assert!(err.contains("revisions 2 to 3 hold what"), "{err}");
    assert!(err.contains("another checkpoint ran meanwhile"), "{err}");
    assert!(err.contains(" undo 3"), "{err}");
    assert!(err.contains(" restore 1"), "{err}");
    // the advice works: revision 1 is the tree as it was before the command
    f.sg_ok(&["restore", "1"]);
    assert!(!f.p("first.txt").exists() && !f.p("second.txt").exists() && f.p("a.txt").exists());
}

#[test]
fn run_with_a_checkpoint_in_the_middle_and_nothing_after_it() {
    let f = Fix::new("run-middle-last");
    f.write("a.txt", b"a");
    f.checkpoint("base");
    let script = format!("echo 1 > first.txt; '{BIN}' --config '{}' checkpoint -q", f.config.display());
    let (err, _) = run_with(&f, &script);
    assert!(err.contains("revision 2 holds what"), "{err}");
}

mod aliases {
    use super::*;
    use std::os::unix::fs::symlink;

    // /S/var/home/alice/project is the tree's place; /S/home is a symlink to var/home
    struct Alias {
        f: Fix,
        link: std::path::PathBuf,
        real: std::path::PathBuf,
    }

    fn setup(name: &str) -> Alias {
        let f = Fix::new(name);
        let top = f.dir.join("s");
        let real = top.join("var/home/alice");
        std::fs::create_dir_all(real.join("project")).unwrap();
        symlink("var/home", top.join("home")).unwrap();
        let cfg = format!("state_dir = \"{}\"\n[[root]]\npath = \"{}\"\n", f.state.display(), top.join("home/alice").display());
        std::fs::write(&f.config, cfg).unwrap();
        std::fs::write(real.join("project/a.txt"), b"hi").unwrap();
        std::fs::write(real.join("project/b.txt"), b"keep").unwrap();
        let link = top.join("home/alice");
        let a = Alias { f, link, real };
        let o = a.sg_in(&a.link.join("project"), &["checkpoint", "-m", "one"]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        std::fs::remove_file(a.real.join("project/a.txt")).unwrap();
        let o = a.sg_in(&a.link, &["checkpoint", "-m", "two"]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        a
    }

    impl Alias {
        fn sg_in(&self, cwd: &std::path::Path, args: &[&str]) -> std::process::Output {
            let mut c = self.f.sg_cmd(args);
            c.current_dir(cwd);
            c.output().unwrap()
        }
        fn ok(&self, args: &[&str]) -> String {
            let o = self.sg_in(&self.real, args);
            assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
            String::from_utf8_lossy(&o.stdout).into_owned()
        }
    }

    #[test]
    fn paths_find_their_tree_through_a_symlink_above_the_root_or_not() {
        let a = setup("alias-all");
        for base in [&a.link, &a.real] {
            let project = base.join("project");
            let file = project.join("a.txt");
            let (project, file) = (project.to_str().unwrap(), file.to_str().unwrap());
            assert!(a.ok(&["log", project]).contains("one"));
            assert_eq!(a.ok(&["cat", "1", file]), "hi");
            assert!(a.ok(&["diff", "1", "2", file]).contains("D project/a.txt"));
            a.ok(&["restore", "1", file]);
            assert_eq!(std::fs::read(a.real.join("project/a.txt")).unwrap(), b"hi");
            std::fs::remove_file(a.real.join("project/a.txt")).unwrap();
            a.ok(&["checkpoint", "-q"]);
        }
    }

    #[test]
    fn root_and_working_directory_find_the_tree_through_a_symlink() {
        let a = setup("alias-root");
        let o = a.sg_in(&a.real, &["--root", a.link.to_str().unwrap(), "log"]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let o = a.sg_in(&a.link.join("project"), &["log", "-n", "1"]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let o = a.sg_in(&a.f.dir, &["--root", a.link.join("project").to_str().unwrap(), "log"]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }

    #[test]
    fn a_symlink_inside_the_tree_is_not_followed() {
        let a = setup("alias-inside");
        let outside = a.f.dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("x.txt"), b"x").unwrap();
        symlink(&outside, a.real.join("project/out")).unwrap();
        a.ok(&["checkpoint", "-q"]);
        // named through the link inside the tree: taken as written, inside the tree
        let p = a.link.join("project/out/x.txt");
        let o = a.sg_in(&a.real, &["log", p.to_str().unwrap()]);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert!(String::from_utf8_lossy(&o.stdout).lines().count() <= 1, "no revision touched that path: {}", String::from_utf8_lossy(&o.stdout));
        // the same file named by its real place is outside every tree
        let p = outside.join("x.txt");
        let o = a.sg_in(&a.real, &["log", p.to_str().unwrap()]);
        assert_eq!(o.status.code(), Some(5), "{}", String::from_utf8_lossy(&o.stderr));
    }

    #[test]
    fn a_path_in_no_tree_is_refused() {
        let a = setup("alias-none");
        for p in [a.f.dir.join("elsewhere/f.txt"), a.f.dir.join("s/var/other/f.txt"), a.f.dir.join("s/home/bob/f.txt")] {
            let o = a.sg_in(&a.real, &["restore", "1", p.to_str().unwrap()]);
            assert_eq!(o.status.code(), Some(5), "{}", String::from_utf8_lossy(&o.stderr));
            assert!(String::from_utf8_lossy(&o.stderr).contains("is not inside a tree you may use"));
        }
    }
}

#[test]
fn an_undo_that_starts_while_a_prune_is_deciding_fails_before_it_records_anything() {
    let f = Fix::new("undo-prune-race");
    for i in 1..=5 {
        f.write("f.txt", format!("version {i}").as_bytes());
        f.checkpoint(&format!("v{i}"));
    }
    let text = std::fs::read_to_string(&f.config).unwrap();
    std::fs::write(&f.config, text.replace("[retention]\n", "[retention]\nkeep_count = 3\n")).unwrap();
    f.write("live.txt", b"unrecorded");
    let prune = f.paused(&["prune"], "prune.pins_read");
    let mut undo = f.sg_cmd(&["undo", "2"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let mut err = std::io::BufReader::new(undo.stderr.take().unwrap());
    let mut first = String::new();
    std::io::BufRead::read_line(&mut err, &mut first).unwrap();
    assert!(first.starts_with("stateguard: waiting for another stateguard command"), "{first}");
    assert!(prune.resume().status.success());
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut err, &mut rest).unwrap();
    let status = undo.wait().unwrap();
    let out = std::process::Output { status, stdout: Vec::new(), stderr: format!("{first}{rest}").into_bytes() };
    assert_eq!(out.status.code(), Some(7), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(f.head(), 5, "the failed undo recorded nothing");
}

#[test]
fn restore_leaves_alone_what_was_never_recorded() {
    let f = Fix::new("unrecorded");
    f.write("app.log", b"old");
    f.write("a.txt", b"one");
    f.checkpoint("one");
    let config = std::fs::read_to_string(&f.config).unwrap();
    std::fs::write(&f.config, format!("exclude_extra = [\"*.log\"]\n{config}")).unwrap();
    f.write("app.log", b"newer, in no revision");
    f.write("a.txt", b"two");
    let out = f.sg(&["restore", "1"]);
    assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stderr).contains("app.log: restore: changed since"));
    assert_eq!(f.read("app.log"), b"newer, in no revision");
    assert_eq!(f.read("a.txt"), b"one", "the rest is restored");
}

#[test]
fn a_file_written_during_a_restore_is_kept_and_checkpoints_wait() {
    let f = Fix::new("written-meanwhile");
    f.write("a.txt", b"one");
    f.checkpoint("one");
    f.write("a.txt", b"two");
    let restore = f.paused(&["restore", "1"], "apply.put:a.txt");
    f.write("a.txt", b"three, written while the restore runs");
    let mut other = f.sg_cmd(&["checkpoint", "-q"]).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let mut first = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(other.stderr.take().unwrap()), &mut first).unwrap();
    assert!(first.starts_with("stateguard: waiting for another stateguard command"), "{first}");
    let out = restore.resume();
    assert!(other.wait().unwrap().success());
    assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(f.read("a.txt"), b"three, written while the restore runs");
    assert_eq!(std::fs::read_dir(&f.root).unwrap().count(), 1, "no temporary file is left");
}

#[test]
fn undo_and_restore_handle_hard_links_whose_other_names_they_change() {
    let f = Fix::new("links");
    f.write("keep", b"k");
    f.checkpoint("empty");
    f.write("a", b"linked");
    std::fs::hard_link(f.p("a"), f.p("b")).unwrap();
    f.checkpoint("pair");
    let out = f.dir.join("out");
    f.sg_ok(&["restore", "2", "b", "--to", out.to_str().unwrap()]);
    assert_eq!(std::fs::read(out.join("b")).unwrap(), b"linked");
    f.sg_ok(&["undo", "2"]);
    assert!(!f.p("a").exists() && !f.p("b").exists());
    // two names of one file become two files again
    f.write("c", b"same");
    f.write("d", b"other");
    f.checkpoint("apart");
    let apart = snapshot_tree(&f.root);
    std::fs::remove_file(f.p("d")).unwrap();
    std::fs::hard_link(f.p("c"), f.p("d")).unwrap();
    f.sg_ok(&["restore", "head"]);
    assert_same_tree(&apart, &snapshot_tree(&f.root));
}

#[test]
fn a_file_named_like_a_temporary_one_is_data_unless_a_restore_was_interrupted() {
    let f = Fix::new("temp-name");
    f.write(".stateguard-tmp-1-2", b"mine");
    f.checkpoint("one");
    assert_eq!(f.sg_ok(&["cat", "1", ".stateguard-tmp-1-2"]), "mine");
    assert_eq!(f.read(".stateguard-tmp-1-2"), b"mine");
}

#[test]
fn a_file_cut_short_while_it_is_copied_does_not_stop_the_checkpoint() {
    let f = Fix::new("cut-short");
    f.write("a", &vec![1u8; 1 << 20]);
    let checkpoint = f.paused(&["checkpoint"], "capture.before_content");
    f.write("a", b"short");
    let out = checkpoint.resume();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(f.sg_ok(&["cat", "1", "a"]), "short");
}

#[test]
fn a_dry_run_undo_creates_nothing_and_extraction_may_not_overlap_the_tree() {
    let f = Fix::new("no-side-effects");
    f.write("a", b"a");
    assert_eq!(f.sg(&["undo", "--dry-run"]).status.code(), Some(7));
    assert!(!f.state.exists());
    f.checkpoint("one");
    for to in [f.root.join("sub"), f.dir.clone()] {
        assert_eq!(f.sg(&["restore", "1", "--to", to.to_str().unwrap()]).status.code(), Some(2), "{}", to.display());
    }
}

#[test]
fn a_store_is_never_captured_even_when_named_through_a_symlink() {
    let f = Fix::new("own-store");
    f.write("a", b"a");
    let link = f.dir.join("link");
    std::os::unix::fs::symlink(&f.root, &link).unwrap();
    let config = std::fs::read_to_string(&f.config).unwrap().replace(&f.state.display().to_string(), &link.join("state").display().to_string());
    std::fs::write(&f.config, config).unwrap();
    f.checkpoint("one");
    assert!(f.checkpoint("two")["revision"].is_null());
    assert!(f.sg_ok(&["status"]).contains("excluded: "));
}

#[test]
fn a_store_that_holds_another_tree_is_refused() {
    let f = Fix::new("foreign-store");
    f.write("a", b"a");
    f.checkpoint("one");
    std::fs::write(f.store().join("root"), "/somewhere/else").unwrap();
    let out = f.sg(&["checkpoint"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("holds the history of /somewhere/else"));
}
