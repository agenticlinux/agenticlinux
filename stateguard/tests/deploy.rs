//! Revisions that follow bootc deployments, fed recorded `bootc status` outputs,
//! and what bounds the disk history uses.

mod common;

use common::Fix;
use stateguard::config::Root;
use stateguard::deploy;
use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

macro_rules! recorded {
    ($name:literal) => {
        include_str!(concat!("bootc/", $name, ".json"))
    };
}

fn digest(n: u8) -> String {
    format!("sha256:{}", n.to_string().repeat(64))
}

/// A tree whose deployments are whatever `status.json` next to it says.
fn fix(name: &str, extra: &str) -> Fix {
    let status = common::scratch_base().join(format!("{name}-{}.status.json", std::process::id()));
    let config = format!("{extra}\n[capture]\nautomatic_copy = true\n[deployments]\nenabled = true\ncommand = [\"cat\", \"{}\"]\n", status.display());
    Fix::with_config(name, &config)
}

fn set_status(f: &Fix, json: &str) {
    let name = f.dir.file_name().unwrap().to_string_lossy();
    std::fs::write(f.dir.with_file_name(format!("{name}.status.json")), json).unwrap();
}

/// `(revision, label, deployment digest)`, oldest first.
fn log(f: &Fix) -> Vec<(u64, String, String)> {
    let v: serde_json::Value = serde_json::from_str(&f.sg_ok(&["log", "--json"])).unwrap();
    let mut rows: Vec<_> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let text = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
            (r["revision"].as_u64().unwrap(), text(&r["label"]), text(&r["deployment"]["digest"]))
        })
        .collect();
    rows.reverse();
    rows
}

fn row(n: u64, label: &str, d: u8) -> (u64, String, String) {
    (n, label.into(), digest(d))
}

fn boot(f: &Fix, status: &str) {
    set_status(f, status);
    f.sg_ok(&["deployment", "sync"]);
}

fn shut_down(f: &Fix, status: &str) {
    set_status(f, status);
    f.sg_ok(&["deployment", "shutdown"]);
}

fn contents(f: &Fix) -> Vec<u64> {
    let mut sizes = vec![];
    let mut dirs = vec![f.state.clone()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap().map(|e| e.unwrap()) {
            if e.file_type().unwrap().is_dir() {
                dirs.push(e.path());
            } else if e.path().components().any(|c| c.as_os_str() == "objects") {
                sizes.push(e.metadata().unwrap().len());
            }
        }
    }
    sizes
}

fn space(dir: &Path) -> (u64, u64) {
    assert!(Command::new("sync").arg("-f").arg(dir).status().unwrap().success());
    let out = Command::new("stat").args(["-f", "-c", "%b %a %S"]).arg(dir).output().unwrap();
    let n: Vec<u64> = String::from_utf8(out.stdout).unwrap().split_whitespace().map(|w| w.parse().unwrap()).collect();
    (n[0] * n[2], n[1] * n[2])
}

/// Bytes that no filesystem stores as holes or compresses.
fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed * 2 + 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

#[test]
fn the_next_deployment_is_read_from_each_recorded_status() {
    for (json, booted, next, known) in [
        (recorded!("first-boot"), 1, None, vec![1]),
        (recorded!("update-staged"), 1, Some(2), vec![1, 2]),
        (recorded!("after-update"), 2, None, vec![1, 2]),
        (recorded!("rollback-queued"), 2, Some(1), vec![1, 2]),
        (recorded!("second-update"), 3, None, vec![2, 3]),
        (recorded!("pinned"), 3, None, vec![1, 2, 3]),
    ] {
        let s = deploy::parse(json.as_bytes()).unwrap();
        assert_eq!(s.booted.digest, digest(booted));
        assert_eq!(s.next.map(|d| d.digest), next.map(digest));
        assert_eq!(s.known.into_iter().collect::<Vec<_>>(), known.into_iter().map(digest).collect::<Vec<_>>());
    }
    let downloaded = recorded!("update-staged").replace("\"downloadOnly\": false", "\"downloadOnly\": true");
    let s = deploy::parse(downloaded.as_bytes()).unwrap();
    assert!(s.next.is_none() && s.known.len() == 2);
    assert!(deploy::parse(b"<html>").is_err());
    assert!(deploy::parse(br#"{"status":{"booted":null}}"#).is_err());
    // a deployment that is there but cannot be named would otherwise count as gone
    for unnamed in [r#""rollback":{}"#, r#""otherDeployments":[{"pinned":true}]"#, r#""otherDeployments":{}"#] {
        let status = format!(r#"{{"status":{{"booted":{{"image":{{"imageDigest":"sha256:a"}}}},{unnamed}}}}}"#);
        assert!(deploy::parse(status.as_bytes()).is_err(), "{unnamed}");
    }
}

#[test]
fn a_revision_is_taken_when_leaving_a_deployment_and_names_it() {
    let f = fix("deploy-leave", "");
    f.write("data", b"one");
    boot(&f, recorded!("first-boot"));
    assert_eq!(log(&f), [row(1, "after boot", 1)]);
    boot(&f, recorded!("first-boot"));
    shut_down(&f, recorded!("first-boot"));
    assert_eq!(log(&f).len(), 1, "nothing in between");
    f.write("data", b"two");
    shut_down(&f, recorded!("update-staged"));
    boot(&f, recorded!("after-update"));
    assert_eq!(log(&f), [row(1, "after boot", 1), row(2, "leaving the deployment", 1)]);
    f.write("data", b"three");
    shut_down(&f, recorded!("rollback-queued"));
    boot(&f, recorded!("after-update").replace(&digest(2), &digest(3)).as_str());
    assert_eq!(log(&f).last().unwrap(), &row(3, "leaving the deployment", 2));
    let text = f.sg_ok(&["log"]);
    assert!(text.contains("deployment quay.io/example/os:latest 45.20261201.0 111111111111"), "{text}");
}

#[test]
fn a_move_without_the_shutdown_step_is_caught_up_after_boot() {
    let f = fix("deploy-catch-up", "");
    f.write("data", b"one");
    boot(&f, recorded!("first-boot"));
    f.write("data", b"two");
    boot(&f, recorded!("after-update"));
    assert_eq!(log(&f), [row(1, "after boot", 1), row(2, "after boot", 1)]);
    boot(&f, recorded!("after-update"));
    assert_eq!(log(&f).len(), 2);
}

#[test]
fn a_shutdown_checkpoint_that_takes_too_long_is_abandoned() {
    let f = fix("deploy-slow", "");
    f.write("data", b"one");
    boot(&f, recorded!("first-boot"));
    f.write("data", b"two, not yet recorded");
    let config = std::fs::read_to_string(&f.config).unwrap().replace("enabled = true\n", "enabled = true\nshutdown_timeout = 1\n");
    std::fs::write(&f.config, config).unwrap();
    set_status(&f, recorded!("update-staged"));
    let t = Instant::now();
    // stops halfway through storing content, and stays there
    let pause = format!("blob.before_rename:{}", f.dir.display());
    let status = f.sg_cmd(&["deployment", "shutdown"]).env("STATEGUARD_PAUSE", pause).status().unwrap();
    assert_eq!(status.signal(), Some(libc::SIGALRM));
    assert!(t.elapsed().as_secs() < 20, "{:?}", t.elapsed());
    assert_eq!(log(&f).len(), 1);
    boot(&f, recorded!("after-update"));
    assert_eq!(log(&f), [row(1, "after boot", 1), row(2, "after boot", 1)]);
    assert!(std::fs::read_dir(f.state.read_dir().unwrap().next().unwrap().unwrap().path().join("tmp")).unwrap().next().is_none());
    f.sg_ok(&["verify"]);
}

#[test]
fn revisions_and_their_content_go_when_bootc_drops_the_deployment() {
    const BIG: usize = 64 << 20;
    let f = fix("deploy-cleanup", "");
    f.write("big", &noise(BIG, 7));
    f.write("small", b"one");
    boot(&f, recorded!("first-boot"));
    shut_down(&f, recorded!("update-staged"));
    boot(&f, recorded!("after-update"));
    std::fs::remove_file(f.p("big")).unwrap();
    f.write("small", b"two");
    f.sg_ok(&["checkpoint", "-m", "by hand"]);
    shut_down(&f, recorded!("second-staged"));
    assert!(contents(&f).contains(&(BIG as u64)));
    let (_, before) = space(&f.dir);
    boot(&f, recorded!("second-update"));
    assert_eq!(log(&f), [row(3, "by hand", 2), row(4, "leaving the deployment", 2)]);
    assert!(!contents(&f).contains(&(BIG as u64)), "{:?}", contents(&f));
    if std::env::var_os("STATEGUARD_REQUIRE_REFLINK").is_some() {
        let grown = |after: u64| after.saturating_sub(before) > BIG as u64 * 9 / 10;
        let freed = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            grown(space(&f.dir).1)
        });
        assert!(freed, "free space did not grow back: {before} then {}", space(&f.dir).1);
    }
    f.sg_ok(&["verify"]);
    assert_eq!(f.sg(&["cat", "1", "small"]).status.code(), Some(7));
}

#[test]
fn a_dropped_deployment_between_kept_ones_leaves_no_content_behind() {
    let f = fix("deploy-middle", "");
    let write = |name: &str, seed| f.write(name, &noise(4096 + seed as usize, seed));
    write("stays", 1);
    boot(&f, recorded!("first-boot"));
    write("only-b", 2);
    set_status(&f, recorded!("after-update"));
    f.sg_ok(&["checkpoint", "-m", "b"]);
    std::fs::remove_file(f.p("only-b")).unwrap();
    write("later", 3);
    set_status(&f, &recorded!("pinned").replace(&digest(2), &digest(4)));
    f.sg_ok(&["checkpoint", "-m", "c"]);
    assert_eq!(log(&f), [row(1, "after boot", 1), row(3, "c", 3)]);
    let mut left = contents(&f);
    left.sort_unstable();
    assert_eq!(left, [4097, 4099]);
    f.sg_ok(&["verify"]);
    assert_eq!(f.sg_ok(&["diff", "1", "3"]).trim(), "A later");
    assert_eq!(f.sg(&["diff", "2", "3"]).status.code(), Some(7));
    f.sg_ok(&["undo", "3"]);
    assert!(!f.p("later").exists() && f.p("stays").exists());
}

#[test]
fn a_pinned_deployment_keeps_its_revisions() {
    let f = fix("deploy-pinned", "");
    f.write("data", b"one");
    boot(&f, recorded!("first-boot"));
    boot(&f, recorded!("pinned"));
    boot(&f, recorded!("pinned"));
    assert_eq!(log(&f), [row(1, "after boot", 1), row(2, "after boot", 1)]);
}

#[test]
fn nothing_is_dropped_when_the_deployments_cannot_be_told() {
    let f = fix("deploy-broken", "");
    f.write("data", b"one");
    boot(&f, recorded!("first-boot"));
    set_status(&f, recorded!("second-update"));
    f.write("data", b"two");
    let good = std::fs::read_to_string(&f.config).unwrap();
    set_status(&f, "not json {");
    let broken =
        [("garbage", good.clone()), ("failing", good.replace("[\"cat\", ", "[\"false\", ")), ("missing", good.replace("\"cat\"", "\"no-bootc\""))];
    for (what, config) in broken {
        std::fs::write(&f.config, config).unwrap();
        for args in [&["deployment", "sync"][..], &["deployment", "shutdown"]] {
            let o = f.sg(args);
            assert!(!o.status.success() && !o.stderr.is_empty(), "{what}: {args:?}");
        }
        let o = f.sg(&["prune"]);
        assert!(o.status.success(), "{what}");
        f.sg_ok(&["checkpoint", "--empty", "-m", what]);
        assert_eq!(log(&f)[0], row(1, "after boot", 1), "{what}");
    }
    assert_eq!(log(&f).len(), 4);
}

/// The /var patterns are absolute, so scan a stand-in tree as if it were /var.
#[test]
fn volatile_places_are_never_captured() {
    let var = [
        "tmp/x",
        "cache/x",
        "log/x",
        "log/journal/x",
        "crash/x",
        "spool/abrt/x",
        "lib/systemd/coredump/x",
        "lib/systemd/pstore/x",
        "lib/systemd/random-seed",
        "lib/systemd/timers/x",
    ];
    let f = Fix::new("volatile-var");
    for p in var.iter().chain(&["lib/app/keep", "lib/systemd/credential.secret", "spool/cron/keep"]) {
        f.write(p, b"x");
    }
    std::os::unix::fs::symlink("../run", f.p("run")).unwrap();
    std::os::unix::fs::symlink("../run/lock", f.p("lock")).unwrap();
    let store = f.engine().store;
    let root = Root { path: "/var".into(), ..f.root_cfg() };
    let excludes = stateguard::glob::Excludes::new(&root.exclude);
    let opts = stateguard::scan::ScanOpts { root: &root, excludes: &excludes, max_copy_size: 0, scan_start: (0, 0), interrupted: false };
    let dir = std::fs::File::open(&f.root).unwrap();
    let hints = HashMap::new();
    let cap = stateguard::scan::Capture { store: &store, rev: 1, hints: &hints, copy_budget: u64::MAX, clone_only: false, capturing: true };
    let res = stateguard::scan::scan(&opts, dir.as_raw_fd(), &mut Default::default(), Some(cap)).unwrap();
    let got: Vec<String> = res.delta.iter().map(|(p, _)| String::from_utf8_lossy(p).into_owned()).collect();
    let files: Vec<&str> = got.iter().map(String::as_str).filter(|p| p.ends_with("keep") || p.ends_with("/x") || p.ends_with("seed")).collect();
    assert_eq!(files, ["lib/app/keep", "spool/cron/keep"]);
    assert!(got.iter().any(|p| p == "lib/systemd/credential.secret"));
    assert!(!got.iter().any(|p| p == "run" || p == "lock"), "{got:?}");

    let f = Fix::new("volatile-home");
    for p in [".cache/x", ".local/share/Trash/files/x", ".Trash-1000/x", "project/keep"] {
        f.write(p, b"x");
    }
    f.checkpoint("home");
    for p in [".cache", ".local/share/Trash", ".Trash-1000"] {
        assert_eq!(f.sg(&["cat", "1", &format!("{p}/x")]).status.code(), Some(7), "{p}");
    }
    assert_eq!(f.sg_ok(&["cat", "1", "project/keep"]), "x");
    let status = f.sg_ok(&["status"]);
    assert!(status.contains("excluded: .cache") && status.contains("excluded: .Trash-*"), "{status}");
}

#[test]
fn automatic_checkpoints_copy_only_when_told_to() {
    let f = Fix::new("auto-copy");
    f.write("data", &noise(100_000, 3));
    let clones = Command::new("cp").arg("--reflink=always").arg(f.p("data")).arg(f.dir.join("clone")).output().unwrap().status.success();
    if std::env::var_os("STATEGUARD_REQUIRE_NO_CLONE").is_some() {
        assert!(!clones);
    }
    let out = f.sg(&["checkpoint", "--automatic", "--all"]);
    assert!(out.status.success());
    let status = f.sg_ok(&["status"]);
    if clones {
        assert_eq!(f.head(), 1);
        assert!(!status.contains("not captured automatically"), "{status}");
        return;
    }
    assert!(status.contains("not captured automatically") && status.contains("no revisions yet"), "{status}");
    let config = std::fs::read_to_string(&f.config).unwrap().replace("[retention]", "[capture]\nautomatic_copy = true\n[retention]");
    std::fs::write(&f.config, config).unwrap();
    f.sg_ok(&["checkpoint", "--automatic"]);
    assert_eq!(f.head(), 1);
}

/// Needs a small filesystem for 1% of it to be reachable: the loop filesystems
/// of ci/test-filesystems.sh.
#[test]
fn history_over_its_size_limit_loses_the_oldest_revisions() {
    let f = Fix::with_config("history-limit", "[retention]\nmin_free_percent = 0\nmin_free_bytes = 0\nkeep_days = 0\nmax_history_percent = 1");
    let (total, _) = space(&f.dir);
    if total > 8 << 30 {
        eprintln!("skipped: needs a filesystem of at most 8 GiB");
        return;
    }
    let size = (total / 150) as usize;
    for seed in 1..=3 {
        f.write("data", &noise(size, seed));
        f.checkpoint("write");
    }
    let rows = log(&f);
    assert!(rows.first().unwrap().0 > 1 && rows.last().unwrap().0 == 3, "{rows:?}");
    f.sg_ok(&["verify"]);
}

#[test]
fn the_service_can_ask_about_deployments() {
    // the peer and the service are both this user; only root needs no group switch
    if unsafe { libc::getuid() } != 0 {
        eprintln!("skipped: needs root");
        return;
    }
    let f = fix("deploy-service", "");
    f.write("data", b"x");
    set_status(&f, recorded!("first-boot"));
    let socket = std::env::temp_dir().join(format!("sg-dep-{}.sock", std::process::id()));
    let server = common::Service::start(&f.config, &socket);
    let (mut out, mut err) = (vec![], vec![]);
    let args = ["checkpoint".into()];
    let code = stateguard::service::call(&socket, &args, &f.root, &mut out, &mut err);
    drop(server);
    let _ = std::fs::remove_file(&socket);
    assert_eq!(code.unwrap(), 0, "{}", String::from_utf8_lossy(&err));
    assert_eq!(log(&f), [row(1, "checkpoint", 1)]);
}
