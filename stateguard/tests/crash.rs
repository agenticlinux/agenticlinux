//! Kill the process at every failpoint in turn and check what is left.

mod common;
use common::*;
use std::collections::BTreeMap;
use std::os::unix::process::ExitStatusExt;

/// Run `args` with a kill at the n-th failpoint; `true` if it was killed.
fn run_killed(f: &Fix, args: &[&str], n: u64) -> bool {
    let o = f.sg_cmd(args).env("STATEGUARD_FAILPOINT", format!("*:{n}")).output().unwrap();
    match o.status.signal() {
        Some(9) => true,
        Some(s) => panic!("killed by signal {s}, not by a failpoint"),
        None => {
            assert!(o.status.success(), "{args:?} with failpoint {n}: {}", String::from_utf8_lossy(&o.stderr));
            false
        }
    }
}

fn content_of(t: &BTreeMap<String, Meta>, p: &str) -> Option<u64> {
    t.get(p).map(|m| m.content)
}

fn fixture(name: &str) -> (Fix, BTreeMap<String, Meta>) {
    let f = Fix::new(name);
    f.write("a.txt", b"alpha one");
    f.write("dir/b.txt", &vec![b'b'; 100_000]);
    f.write("dir/sub/c.txt", b"charlie");
    std::os::unix::fs::symlink("a.txt", f.p("link")).unwrap();
    std::fs::hard_link(f.p("a.txt"), f.p("dir/a-hard")).unwrap();
    f.checkpoint("one");
    let one = snapshot_tree(&f.root);
    (f, one)
}

fn damage(f: &Fix) {
    f.write("a.txt", b"alpha two, longer than before");
    std::fs::remove_dir_all(f.p("dir/sub")).unwrap();
    f.write("dir/b.txt", &vec![b'B'; 120_000]);
    f.write("new/n.txt", b"new");
    std::fs::remove_file(f.p("link")).unwrap();
}

/// Kill the operation at failpoint 1, 2, 3 ... until it completes; after each kill
/// `check` the wreckage, then repeat the operation.
fn sweep(
    name: &str,
    setup: impl Fn(&Fix),
    args: &[&str],
    check: impl Fn(&Fix, u64, &BTreeMap<String, Meta>),
    finish: impl Fn(&Fix, &BTreeMap<String, Meta>),
) {
    let mut crashes = 0;
    for n in 1..=3000 {
        let (f, one) = fixture(name);
        setup(&f);
        if !run_killed(&f, args, n) {
            finish(&f, &one);
            break;
        }
        crashes += 1;
        let v = f.sg(&["verify"]);
        assert!(
            v.status.success(),
            "failpoint {n}: the store is damaged: {}{}",
            String::from_utf8_lossy(&v.stdout),
            String::from_utf8_lossy(&v.stderr)
        );
        check(&f, n, &one);
        // it can be run again and then completes
        let o = f.sg(args);
        assert!(o.status.success() || o.status.code() == Some(3), "failpoint {n}: rerun failed: {}", String::from_utf8_lossy(&o.stderr));
        let v = f.sg(&["verify"]);
        assert!(v.status.success(), "failpoint {n}: store damaged after the rerun");
        eprintln!("rerun after failpoint {n} done");
        finish(&f, &one);
    }
    assert!(crashes >= 5, "only {crashes} failpoints were reached in {args:?}");
    eprintln!("{name}: survived a kill at each of {crashes} failpoints");
}

#[test]
fn killing_a_checkpoint_anywhere_leaves_a_consistent_store() {
    sweep(
        "crash-checkpoint",
        damage,
        &["checkpoint", "-m", "two"],
        |f, n, _| {
            let head = f.head();
            assert!(head == 1 || head == 2, "failpoint {n}: head is {head}");
        },
        |f, _| {
            let d = f.sg_ok(&["diff"]);
            assert!(d.trim().is_empty(), "history does not match the tree after a completed checkpoint: {d}");
        },
    );
}

#[test]
fn killing_the_very_first_checkpoint_is_harmless() {
    let mut crashes = 0;
    for n in 1..=2000 {
        let f = Fix::new("crash-first");
        f.write("x/y.txt", b"y");
        f.write("z.txt", b"z");
        if !run_killed(&f, &["checkpoint"], n) {
            break;
        }
        crashes += 1;
        f.sg_ok(&["checkpoint"]);
        assert!(f.sg_ok(&["diff"]).trim().is_empty());
        f.sg_ok(&["verify"]);
        assert!(f.sg_ok(&["cat", "head", "z.txt"]) == "z");
    }
    assert!(crashes >= 3);
}

fn restore_like(name: &str, args: &[&str]) {
    let record_damage = args[0] == "undo";
    let before_content: std::cell::RefCell<BTreeMap<String, Meta>> = Default::default();
    sweep(
        name,
        |f| {
            damage(f);
            if record_damage {
                f.checkpoint("damage");
            }
            *before_content.borrow_mut() = snapshot_tree(&f.root);
        },
        args,
        |f, n, one| {
            // every file is either as it was before or as the target has it, never a mixture
            let before = before_content.borrow();
            let live = snapshot_tree(&f.root);
            for (p, m) in &live {
                if m.kind != "file" {
                    continue;
                }
                let ok = Some(m.content) == content_of(&before, p) || Some(m.content) == content_of(one, p);
                assert!(ok, "failpoint {n}: {p} holds neither its old nor its new content");
            }
        },
        |f, one| {
            assert_same_tree(one, &snapshot_tree(&f.root));
        },
    );
}

#[test]
fn killing_a_restore_anywhere_leaves_files_old_or_new_and_it_can_be_repeated() {
    restore_like("crash-restore", &["restore", "1"]);
}

#[test]
fn killing_an_undo_anywhere_leaves_files_old_or_new_and_it_can_be_repeated() {
    restore_like("crash-undo", &["undo", "2"]);
}

#[test]
fn a_finished_restore_equals_the_revision_exactly() {
    let (f, one) = fixture("crash-final");
    damage(&f);
    f.checkpoint("damage");
    // interrupted partway, then completed
    assert!(run_killed(&f, &["restore", "1"], 6), "the restore was not interrupted");
    f.sg_ok(&["restore", "1"]);
    assert_same_tree(&one, &snapshot_tree(&f.root));
    let status = f.sg_ok(&["status"]);
    assert!(!status.contains("did not finish"), "{status}");
}

#[test]
fn killing_prune_anywhere_leaves_a_readable_history() {
    let mut crashes = 0;
    for n in 1..=1000 {
        let f = Fix::with_config("crash-prune", "[retention]\nkeep_count = 3\nmin_free_percent = 0\nmin_free_bytes = 0\nkeep_days = 0\n");
        // build six revisions under a generous count, then prune with keep_count = 3
        let cfg = std::fs::read_to_string(&f.config).unwrap();
        std::fs::write(&f.config, cfg.replace("keep_count = 3", "keep_count = 500")).unwrap();
        for i in 1..=6 {
            f.write("f.txt", format!("v{i} {}", "z".repeat(20_000)).as_bytes());
            f.write(&format!("only-{i}"), format!("only in {i}").as_bytes());
            f.checkpoint(&format!("v{i}"));
        }
        std::fs::write(&f.config, cfg).unwrap();
        if !run_killed(&f, &["prune"], n) {
            f.sg_ok(&["verify"]);
            assert_eq!(f.revisions(), [6, 5, 4]);
            break;
        }
        crashes += 1;
        f.sg_ok(&["verify"]);
        let revs = f.revisions();
        assert!(revs.contains(&6), "failpoint {n}: the newest revision is gone: {revs:?}");
        for r in &revs {
            let o = f.sg_ok(&["cat", &r.to_string(), "f.txt"]);
            assert!(o.starts_with(&format!("v{r} ")), "failpoint {n}: revision {r} reads wrongly");
        }
        f.sg_ok(&["prune"]);
        assert_eq!(f.revisions().len(), 3, "failpoint {n}");
        f.sg_ok(&["verify"]);
    }
    assert!(crashes >= 4, "only {crashes} failpoints reached");
}
