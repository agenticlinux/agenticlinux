//! Needs the filesystem to itself: it compares free space before and after, so it
//! lives in its own test binary (cargo runs those one after the other).

mod common;
use common::*;
use std::os::unix::ffi::OsStrExt;

fn free_bytes(dir: &std::path::Path) -> u64 {
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).unwrap();
    let mut v: libc::statvfs = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::statvfs(c.as_ptr(), &mut v) }, 0);
    v.f_bavail as u64 * v.f_frsize as u64
}

#[test]
fn on_a_reflink_filesystem_a_checkpoint_allocates_no_data() {
    let f = Fix::new("reflink");
    let supported = probe_reflink(&f.dir);
    // free space is only worth asserting on a filesystem nothing else writes to
    let dedicated = std::env::var_os("STATEGUARD_REQUIRE_REFLINK").is_some();
    assert!(supported || !dedicated, "this filesystem was expected to support reflink");
    let size = 96usize << 20;
    let mut data = vec![0u8; size];
    let mut x = 0x1234_5678_9abc_def0u64;
    for c in data.chunks_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        c.copy_from_slice(&x.to_le_bytes());
    }
    f.write("big.bin", &data);
    unsafe { libc::sync() };
    let before = free_bytes(&f.dir);
    let o = f.checkpoint("clone");
    unsafe { libc::sync() };
    let used = before.saturating_sub(free_bytes(&f.dir));
    let st: serde_json::Value = serde_json::from_str(&f.sg_ok(&["status", "--json"])).unwrap();
    eprintln!("checkpoint of a {} MiB file used {} KiB; capture method {}", size >> 20, used >> 10, st[0]["capture_method"]);
    if supported {
        assert_eq!(st[0]["capture_method"], "reflink");
        assert_eq!(o["copied_bytes"], 0);
        assert!(o["cloned_files"].as_u64().unwrap() >= 1);
        assert!(!dedicated || used < (8 << 20), "a reflink checkpoint of a {} MiB file allocated {} KiB", size >> 20, used >> 10);
        // restoring uses the clone too
        std::fs::remove_file(f.p("big.bin")).unwrap();
        unsafe { libc::sync() };
        let before = free_bytes(&f.dir);
        f.sg_ok(&["restore", "1"]);
        unsafe { libc::sync() };
        assert!(!dedicated || before.saturating_sub(free_bytes(&f.dir)) < (8 << 20), "restore copied data");
    } else {
        assert_eq!(st[0]["capture_method"], "copy");
        assert!(o["copied_bytes"].as_u64().unwrap() >= size as u64);
    }
}
