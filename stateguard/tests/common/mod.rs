#![allow(dead_code)]
//! Shared helpers: a scratch directory on the filesystem under test, running the
//! binary, and comparing trees by content and metadata.

use stateguard::config::{Config, RawRoot, Root};
use stateguard::engine::{Ctx, Engine};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

pub const BIN: &str = env!("CARGO_BIN_EXE_stateguard");

/// A directory on the filesystem under test: `$STATEGUARD_TEST_DIR`, or the
/// target directory's scratch area.
pub fn scratch_base() -> PathBuf {
    std::env::var_os("STATEGUARD_TEST_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")))
}

pub struct Fix {
    pub dir: PathBuf,
    pub root: PathBuf,
    pub state: PathBuf,
    pub config: PathBuf,
}

impl Fix {
    pub fn new(name: &str) -> Fix {
        Fix::with_config(name, "")
    }

    pub fn with_config(name: &str, extra: &str) -> Fix {
        let dir = scratch_base().join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        let root = dir.join("tree");
        let state = dir.join("state");
        std::fs::create_dir_all(&root).unwrap();
        let config = dir.join("config.toml");
        let text = format!(
            "state_dir = \"{}\"\n{extra}\n[retention]\nmin_free_percent = 0\nmin_free_bytes = 0\nkeep_days = 0\n\n[[root]]\npath = \"{}\"\n",
            state.display(),
            root.display()
        );
        let text = if extra.contains("[retention]") {
            text.replace("[retention]\nmin_free_percent = 0\nmin_free_bytes = 0\nkeep_days = 0\n\n", "")
        } else {
            text
        };
        std::fs::write(&config, text).unwrap();
        Fix { dir, root, state, config }
    }

    pub fn cfg(&self) -> Config {
        Config::load_files(std::slice::from_ref(&self.config)).unwrap()
    }

    pub fn root_cfg(&self) -> Root {
        self.cfg().user_roots(unsafe { libc::getuid() }).remove(0)
    }

    pub fn engine(&self) -> Engine {
        Engine::open(self.root_cfg(), self.cfg(), true).unwrap()
    }

    pub fn ctx(&self) -> Ctx {
        Ctx::local()
    }

    pub fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    pub fn write(&self, rel: &str, data: &[u8]) {
        let p = self.p(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, data).unwrap();
    }

    pub fn read(&self, rel: &str) -> Vec<u8> {
        std::fs::read(self.p(rel)).unwrap()
    }

    pub fn sg_cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.current_dir(&self.root)
            .arg("--config")
            .arg(&self.config)
            .args(args)
            .env("HOME", &self.dir)
            .env_remove("STATEGUARD_FAILPOINT")
            .env_remove("STATEGUARD_PAUSE");
        c
    }

    pub fn sg(&self, args: &[&str]) -> Output {
        self.sg_cmd(args).output().unwrap()
    }

    pub fn sg_ok(&self, args: &[&str]) -> String {
        let o = self.sg(args);
        assert!(o.status.success(), "stateguard {args:?} failed: {}\n{}", String::from_utf8_lossy(&o.stderr), String::from_utf8_lossy(&o.stdout));
        String::from_utf8_lossy(&o.stdout).into_owned()
    }

    /// The newest revision number, from `log --json`.
    pub fn head(&self) -> u64 {
        let v: serde_json::Value = serde_json::from_str(&self.sg_ok(&["log", "--json", "-n", "1"])).unwrap();
        v[0]["revision"].as_u64().unwrap_or(0)
    }

    pub fn checkpoint(&self, label: &str) -> serde_json::Value {
        serde_json::from_str(&self.sg_ok(&["checkpoint", "--json", "-m", label])).unwrap()
    }

    /// The revision numbers in `log`, newest first.
    pub fn revisions(&self) -> Vec<u64> {
        let v: serde_json::Value = serde_json::from_str(&self.sg_ok(&["log", "--json"])).unwrap();
        v.as_array().unwrap().iter().map(|r| r["revision"].as_u64().unwrap()).collect()
    }

    /// The store of the only tree.
    pub fn store(&self) -> PathBuf {
        std::fs::read_dir(&self.state).unwrap().next().unwrap().unwrap().path()
    }

    /// Start `args` and wait until it has stopped at the failpoint `at`.
    pub fn paused(&self, args: &[&str], at: &str) -> Paused {
        let dir = self.dir.join("pause");
        std::fs::create_dir_all(&dir).unwrap();
        let file = at.replace('/', "_");
        let reached = dir.join(format!("{file}.reached"));
        let mut child = self
            .sg_cmd(args)
            .env("STATEGUARD_PAUSE", format!("{at}:{}", dir.display()))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // a slow machine may need minutes; stop waiting only when the command has ended without getting there
        let deadline = Instant::now() + Duration::from_secs(600);
        while !reached.exists() && child.try_wait().unwrap().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(reached.exists(), "{args:?} never reached {at}");
        Paused { child, go: dir.join(format!("{file}.go")) }
    }
}

/// The service on a socket of its own, stopped on drop.
pub struct Service(Child);

impl Service {
    pub fn start(config: &Path, socket: &Path) -> Service {
        let mut s = Service(Command::new(BIN).arg("serve").arg("--socket").arg(socket).arg("--system-config").arg(config).spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(600);
        // the file exists before the service accepts and opens it to other users
        let ready = || UnixStream::connect(socket).is_ok() && socket.metadata().is_ok_and(|m| m.mode() & 0o777 == 0o666);
        while !ready() {
            assert!(s.0.try_wait().unwrap().is_none() && Instant::now() < deadline, "the service did not start");
            std::thread::sleep(Duration::from_millis(25));
        }
        s
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Paused {
    child: Child,
    go: PathBuf,
}

impl Paused {
    pub fn resume(self) -> Output {
        std::fs::write(self.go, "").unwrap();
        self.child.wait_with_output().unwrap()
    }
}

impl Drop for Fix {
    fn drop(&mut self) {
        if std::env::var_os("STATEGUARD_KEEP").is_none() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Meta {
    pub kind: String,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub mtime: (i64, i64),
    pub size: u64,
    pub target: Option<Vec<u8>>,
    pub xattrs: Vec<(Vec<u8>, Vec<u8>)>,
    pub content: u64,
    /// Paths sharing this inode, by the smallest path of the group.
    pub link_group: Option<String>,
    pub allocated_zero_ok: bool,
}

fn fnv(data: &[u8], mut h: u64) -> u64 {
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

pub fn xattrs_of(path: &Path) -> Vec<(Vec<u8>, Vec<u8>)> {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let mut out = vec![];
    // SAFETY: plain libc calls with valid buffers.
    unsafe {
        let n = libc::llistxattr(c.as_ptr(), std::ptr::null_mut(), 0);
        if n <= 0 {
            return out;
        }
        let mut buf = vec![0u8; n as usize];
        let m = libc::llistxattr(c.as_ptr(), buf.as_mut_ptr().cast(), buf.len());
        buf.truncate(m.max(0) as usize);
        for name in buf.split(|&b| b == 0).filter(|n| !n.is_empty()) {
            let cn = std::ffi::CString::new(name).unwrap();
            let sz = libc::lgetxattr(c.as_ptr(), cn.as_ptr(), std::ptr::null_mut(), 0);
            if sz < 0 {
                continue;
            }
            let mut v = vec![0u8; sz as usize];
            let r = libc::lgetxattr(c.as_ptr(), cn.as_ptr(), v.as_mut_ptr().cast(), v.len());
            v.truncate(r.max(0) as usize);
            out.push((name.to_vec(), v));
        }
    }
    out.sort();
    out
}

/// Everything about every entry under `root`, keyed by relative path.
pub fn snapshot_tree(root: &Path) -> BTreeMap<String, Meta> {
    let mut out = BTreeMap::new();
    let mut groups: BTreeMap<(u64, u64), String> = BTreeMap::new();
    walk(root, root, &mut out, &mut groups);
    out
}

fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Meta>, groups: &mut BTreeMap<(u64, u64), String>) {
    let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    names.sort();
    for n in names {
        let p = dir.join(&n);
        if n.as_bytes().starts_with(b".stateguard-tmp-") {
            continue;
        }
        let md = std::fs::symlink_metadata(&p).unwrap();
        let rel = display(p.strip_prefix(root).unwrap().as_os_str());
        let ft = md.file_type();
        let kind = if ft.is_dir() {
            "dir"
        } else if ft.is_symlink() {
            "symlink"
        } else if ft.is_file() {
            "file"
        } else {
            "special"
        };
        let mut content = 0;
        if ft.is_file() {
            content = fnv(&std::fs::read(&p).unwrap(), 0xcbf2_9ce4_8422_2325);
        }
        let link_group =
            if ft.is_file() && md.nlink() > 1 { Some(groups.entry((md.dev(), md.ino())).or_insert_with(|| rel.clone()).clone()) } else { None };
        out.insert(
            rel,
            Meta {
                kind: kind.into(),
                mode: md.mode() & 0o7777,
                uid: md.uid(),
                gid: md.gid(),
                mtime: if ft.is_dir() { (0, 0) } else { (md.mtime(), md.mtime_nsec()) },
                size: if ft.is_file() { md.size() } else { 0 },
                target: ft.is_symlink().then(|| std::fs::read_link(&p).unwrap().as_os_str().as_bytes().to_vec()),
                xattrs: xattrs_of(&p),
                content,
                link_group,
                allocated_zero_ok: false,
            },
        );
        if ft.is_dir() {
            walk(root, &p, out, groups);
        }
    }
}

pub fn display(s: &OsStr) -> String {
    stateguard::model::display_path(s.as_bytes())
}

/// Panic with a readable list of differences unless the trees are identical.
pub fn assert_same_tree(want: &BTreeMap<String, Meta>, got: &BTreeMap<String, Meta>) {
    let mut diffs = vec![];
    for (p, w) in want {
        match got.get(p) {
            None => diffs.push(format!("missing: {p}")),
            Some(g) if g != w => diffs.push(format!("differs: {p}\n   want {w:?}\n   got  {g:?}")),
            _ => {}
        }
    }
    for p in got.keys() {
        if !want.contains_key(p) {
            diffs.push(format!("unexpected: {p}"));
        }
    }
    assert!(diffs.is_empty(), "trees differ:\n{}", diffs.join("\n"));
}

pub fn set_mtime(p: &Path, sec: i64, nsec: i64) {
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
    let t = [libc::timespec { tv_sec: sec, tv_nsec: nsec }, libc::timespec { tv_sec: sec, tv_nsec: nsec }];
    // SAFETY: valid arguments.
    let r = unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), t.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
    assert_eq!(r, 0, "utimensat {}", p.display());
}

pub fn setxattr(p: &Path, name: &str, value: &[u8]) -> bool {
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
    let n = std::ffi::CString::new(name).unwrap();
    // SAFETY: valid arguments.
    unsafe { libc::lsetxattr(c.as_ptr(), n.as_ptr(), value.as_ptr().cast(), value.len(), 0) == 0 }
}

pub fn chmod(p: &Path, mode: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

pub fn mk_root(path: &Path, owner: u32) -> RawRoot {
    RawRoot { path: path.display().to_string(), owner: Some(owner), ..Default::default() }
}

/// Build a tree with one of everything.
pub fn populate(f: &Fix) {
    f.write("docs/readme.txt", b"hello\n");
    f.write("docs/deep/er/file.bin", &(0..=255u8).cycle().take(300_000).collect::<Vec<_>>());
    f.write("empty.txt", b"");
    f.write("script.sh", b"#!/bin/sh\necho hi\n");
    chmod(&f.p("script.sh"), 0o4755);
    chmod(&f.p("docs"), 0o750);
    symlink("readme.txt", f.p("docs/rel-link")).unwrap();
    symlink("/nonexistent/target", f.p("dangling")).unwrap();
    std::fs::hard_link(f.p("docs/readme.txt"), f.p("docs/readme-hard.txt")).unwrap();
    std::fs::hard_link(f.p("docs/readme.txt"), f.p("zz-hard")).unwrap();
    f.write("unicode/caf\u{e9} \u{1f980}.txt", b"unicode name");
    let raw = std::ffi::OsStr::from_bytes(b"bad\xff\xfename");
    std::fs::write(f.p("unicode").join(raw), b"not utf-8").unwrap();
    // a sparse file: 8 MiB apart, a few bytes at both ends
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut s = std::fs::File::create(f.p("sparse.img")).unwrap();
        s.write_all(b"head").unwrap();
        s.seek(SeekFrom::Start(8 << 20)).unwrap();
        s.write_all(b"tail").unwrap();
    }
    setxattr(&f.p("docs/readme.txt"), "user.note", b"important\0bytes");
    setxattr(&f.p("docs/rel-link"), "user.linkattr", b"x");
    set_mtime(&f.p("docs/readme.txt"), 1_600_000_000, 123_456_789);
    set_mtime(&f.p("docs/rel-link"), 1_600_000_001, 5);
    set_mtime(&f.p("empty.txt"), 1_500_000_000, 0);
    set_mtime(&f.p("sparse.img"), 1_500_000_007, 99);
    set_mtime(&f.p("docs"), 1_400_000_000, 1);
}

pub fn probe_reflink(dir: &std::path::Path) -> bool {
    let a = dir.join("probe-a");
    let b = dir.join("probe-b");
    std::fs::write(&a, vec![1u8; 8192]).unwrap();
    let (fa, fb) = (std::fs::File::open(&a).unwrap(), std::fs::File::create(&b).unwrap());
    use std::os::fd::AsRawFd;
    let r = stateguard::sys::ficlone(fb.as_raw_fd(), fa.as_raw_fd());
    let _ = std::fs::remove_file(a);
    let _ = std::fs::remove_file(b);
    r.is_ok()
}
