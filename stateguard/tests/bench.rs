//! Scale: SG_BENCH_FILES=N [SG_BENCH_BIG_GIB=G] cargo test --release --test bench --
//! --ignored --nocapture, on the filesystem of STATEGUARD_TEST_DIR.

mod common;
use common::*;
use std::time::Instant;

/// Run the binary and report (seconds, peak resident set in MiB, stdout).
fn timed(f: &Fix, args: &[&str]) -> (f64, u64, String) {
    use std::os::unix::process::ExitStatusExt;
    let t = Instant::now();
    let child = f.sg_cmd(args).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::inherit()).spawn().unwrap();
    let pid = child.id() as i32;
    // read stdout while waiting; wait4 gives the resource usage of the child
    let mut out = String::new();
    {
        use std::io::Read;
        let mut c = child;
        c.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        let mut status = 0;
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::wait4(pid, &mut status, 0, &mut ru) };
        assert_eq!(r, pid);
        assert!(std::process::ExitStatus::from_raw(status).success(), "{args:?} failed");
        std::mem::forget(c);
        (t.elapsed().as_secs_f64(), ru.ru_maxrss as u64 / 1024, out)
    }
}

#[test]
#[ignore]
fn scale() {
    let n: usize = std::env::var("SG_BENCH_FILES").ok().and_then(|v| v.parse().ok()).unwrap_or(200_000);
    let big: u64 = std::env::var("SG_BENCH_BIG_GIB").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let f = Fix::new("bench");
    let t = Instant::now();
    for i in 0..n {
        let d = f.p(&format!("d{:04}/s{:02}", i / 1000, (i / 10) % 100));
        if i % 10 == 0 {
            std::fs::create_dir_all(&d).unwrap();
        }
        std::fs::write(d.join(format!("f{i}.dat")), format!("file number {i}\n").repeat(5)).unwrap();
    }
    eprintln!("created {n} files in {:.1}s", t.elapsed().as_secs_f64());
    unsafe { libc::sync() };
    let (s, rss, _) = timed(&f, &["checkpoint", "-q"]);
    eprintln!("first checkpoint of {n} files: {s:.1}s, peak RSS {rss} MiB");
    let (s, rss, _) = timed(&f, &["checkpoint", "-q"]);
    eprintln!("second checkpoint, no change (files written just before the first one are looked at again): {s:.1}s, peak RSS {rss} MiB");
    let (s, rss, _) = timed(&f, &["checkpoint", "-q"]);
    eprintln!("third checkpoint, no change (warm cache): {s:.1}s, peak RSS {rss} MiB");
    for i in 0..n.min(8) {
        std::fs::write(f.p(&format!("d0000/s00/f{}.dat", i)), b"changed").unwrap();
    }
    std::fs::remove_file(f.p("d0001/s00/f1000.dat")).ok();
    std::fs::write(f.p("new-file"), b"new").unwrap();
    let (s, rss, out) = timed(&f, &["checkpoint", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    eprintln!("incremental checkpoint, 10 changes among {n} files (warm cache): {s:.1}s, peak RSS {rss} MiB; changes {}", v["changes"]);
    let (s, rss, _) = timed(&f, &["diff"]);
    eprintln!("diff against the live tree: {s:.1}s, peak RSS {rss} MiB");
    let (s, rss, _) = timed(&f, &["log", "-n", "5"]);
    eprintln!("log: {s:.1}s, peak RSS {rss} MiB");
    if big > 0 {
        let path = f.p("huge.img");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(big << 30).unwrap();
        use std::os::unix::fs::FileExt;
        file.write_all_at(b"start", 0).unwrap();
        file.write_all_at(b"end", (big << 30) - 3).unwrap();
        file.write_all_at(&vec![7u8; 64 << 20], (big << 29) as u64).unwrap();
        drop(file);
        unsafe { libc::sync() };
        let (s, rss, out) = timed(&f, &["checkpoint", "--json"]);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        eprintln!(
            "checkpoint of a {big} GiB sparse file: {s:.1}s, peak RSS {rss} MiB; cloned {} copied bytes {}",
            v["cloned_files"], v["copied_bytes"]
        );
    }
}
