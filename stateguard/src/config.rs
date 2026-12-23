//! Configuration (TOML, read as README.md "Configuration" says) and the list of
//! protected roots.

use crate::error::{Error, Result};
use serde::Deserialize;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

pub const VENDOR_CONFIG: &str = "/usr/lib/stateguard/config.toml";
pub const VENDOR_CONFIG_DIR: &str = "/usr/lib/stateguard/config.d";
pub const ADMIN_CONFIG: &str = "/etc/stateguard/config.toml";
pub const ADMIN_CONFIG_DIR: &str = "/etc/stateguard/config.d";
pub const SYSTEM_STATE_DIR: &str = "/var/lib/stateguard";
pub const SOCKET_PATH: &str = "/run/stateguard/socket";
/// Where homes are by convention, below `Config::top`.
const HOME_DIRS: &[&str] = &["home", "var/home", "root", "var/roothome"];

/// Patterns excluded unless `exclude` is set in the configuration.
pub const DEFAULT_EXCLUDES: &[&str] = &[
    // the store, caches, trash and temporary files
    "/var/lib/stateguard",
    ".cache",
    "/var/cache",
    "/var/tmp",
    "/tmp",
    "/run",
    "/var/run",
    "/var/lock",
    ".local/share/Trash",
    ".Trash",
    ".Trash-*",
    // logs and crash dumps
    "/var/log",
    "/var/crash",
    "/var/spool/abrt",
    "/var/lib/systemd/coredump",
    "/var/lib/systemd/pstore",
    // systemd's own state that putting back would only confuse
    "/var/lib/systemd/catalog",
    "/var/lib/systemd/random-seed",
    "/var/lib/systemd/timers",
    "/var/lib/systemd/timesync",
    // container image and layer storage: rebuilt by pulling or building
    "/var/lib/containers",
    "/var/lib/docker/overlay2",
    "/var/lib/docker/image",
    "/var/lib/docker/buildkit",
    "/var/lib/docker/containerd",
    "/var/lib/docker/tmp",
    "/var/lib/docker/rootfs",
    "/var/lib/docker/network",
    "/var/lib/flatpak",
    ".local/share/containers/storage",
    ".local/share/docker",
    ".var/app/*/cache",
    // virtual machine disk images
    "/var/lib/libvirt/images",
    "*.qcow2",
    "*.vmdk",
    "*.vdi",
    "*.vhdx",
];

pub const DEFAULT_KEEP_COUNT: u64 = 500;
pub const DEFAULT_KEEP_DAYS: u64 = 30;
pub const DEFAULT_MIN_FREE_PERCENT: u64 = 5;
pub const DEFAULT_MIN_FREE_BYTES: u64 = 1 << 30;
pub const DEFAULT_SNAPSHOT_EVERY: u64 = 50;
pub const DEFAULT_MAX_HISTORY_PERCENT: u64 = 10;
pub const DEFAULT_SHUTDOWN_TIMEOUT: u64 = 120;
pub const DEFAULT_STATUS_COMMAND: &[&str] = &["bootc", "status", "--format=json"];

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawRetention {
    keep_count: Option<u64>,
    keep_days: Option<u64>,
    min_free_percent: Option<u64>,
    min_free_bytes: Option<toml::Value>,
    max_history_percent: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawDeployments {
    enabled: Option<bool>,
    command: Option<Vec<String>>,
    shutdown_timeout: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawCapture {
    max_file_size: Option<toml::Value>,
    snapshot_every: Option<u64>,
    automatic_copy: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawHomes {
    enabled: Option<bool>,
    min_uid: Option<u32>,
    max_uid: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RawRoot {
    pub path: String,
    pub owner: Option<u32>,
    pub exclude: Vec<String>,
    pub store: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Raw {
    retention: RawRetention,
    capture: RawCapture,
    homes: RawHomes,
    deployments: RawDeployments,
    exclude: Option<Vec<String>>,
    exclude_extra: Vec<String>,
    state_dir: Option<String>,
    root: Vec<RawRoot>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub keep_count: u64,
    pub keep_days: u64,
    pub min_free_percent: u64,
    pub min_free_bytes: u64,
    /// Largest file captured by copying; 0 for no limit. Cloned files are never limited.
    pub max_file_size: u64,
    pub snapshot_every: u64,
    /// History may keep this share of the filesystem alive; 0 for no limit.
    pub max_history_percent: u64,
    /// Whether automatic checkpoints may copy where they cannot clone.
    pub automatic_copy: bool,
    /// Whether revisions follow the deployments that `status_command` reports.
    pub deployments: bool,
    pub status_command: Vec<String>,
    pub shutdown_timeout: u64,
    /// The command's answer, asked once per process.
    pub deployment_status: std::rc::Rc<std::cell::OnceCell<std::result::Result<crate::deploy::Status, String>>>,
    pub exclude: Vec<String>,
    pub homes: bool,
    pub min_uid: u32,
    pub max_uid: u32,
    pub state_dir: PathBuf,
    /// Whether `state_dir` came from the configuration.
    pub state_dir_set: bool,
    pub roots: Vec<RawRoot>,
    /// Where `HOME_DIRS` and `etc/passwd` are looked up: `/` but in tests.
    pub top: PathBuf,
}

impl Default for Config {
    fn default() -> Config {
        Config::from_raw(Raw::default()).expect("defaults are valid")
    }
}

/// `"20G"`, `"512M"`, `"4096"`, or a bare integer.
pub fn parse_size(v: &toml::Value) -> Result<u64> {
    match v {
        toml::Value::Integer(i) if *i >= 0 => Ok(*i as u64),
        toml::Value::String(s) => parse_size_str(s),
        _ => Err(Error::usage("a size must be a number or a string such as \"2G\"")),
    }
}

pub fn parse_size_str(s: &str) -> Result<u64> {
    let t = s.trim();
    let (num, mult) = match t.chars().last() {
        Some('k' | 'K') => (&t[..t.len() - 1], 1u64 << 10),
        Some('m' | 'M') => (&t[..t.len() - 1], 1 << 20),
        Some('g' | 'G') => (&t[..t.len() - 1], 1 << 30),
        Some('t' | 'T') => (&t[..t.len() - 1], 1 << 40),
        _ => (t, 1),
    };
    num.trim().parse::<u64>().ok().and_then(|n| n.checked_mul(mult)).ok_or_else(|| Error::usage(format!("bad size {s:?}")))
}

impl Config {
    fn from_raw(r: Raw) -> Result<Config> {
        let size = |v: &Option<toml::Value>, d: u64| v.as_ref().map_or(Ok(d), parse_size);
        let mut exclude: Vec<String> = r.exclude.unwrap_or_else(|| DEFAULT_EXCLUDES.iter().map(|s| (*s).to_string()).collect());
        exclude.extend(r.exclude_extra);
        Ok(Config {
            keep_count: r.retention.keep_count.unwrap_or(DEFAULT_KEEP_COUNT).max(1),
            keep_days: r.retention.keep_days.unwrap_or(DEFAULT_KEEP_DAYS),
            min_free_percent: r.retention.min_free_percent.unwrap_or(DEFAULT_MIN_FREE_PERCENT).min(90),
            min_free_bytes: size(&r.retention.min_free_bytes, DEFAULT_MIN_FREE_BYTES)?,
            max_file_size: size(&r.capture.max_file_size, 0)?,
            snapshot_every: r.capture.snapshot_every.unwrap_or(DEFAULT_SNAPSHOT_EVERY).max(1),
            max_history_percent: r.retention.max_history_percent.unwrap_or(DEFAULT_MAX_HISTORY_PERCENT).min(100),
            automatic_copy: r.capture.automatic_copy.unwrap_or(false),
            deployments: r.deployments.enabled.unwrap_or(false),
            status_command: r.deployments.command.unwrap_or_else(|| DEFAULT_STATUS_COMMAND.iter().map(|s| (*s).to_string()).collect()),
            shutdown_timeout: r.deployments.shutdown_timeout.unwrap_or(DEFAULT_SHUTDOWN_TIMEOUT).clamp(1, 3600),
            deployment_status: Default::default(),
            exclude,
            homes: r.homes.enabled.unwrap_or(false),
            min_uid: r.homes.min_uid.unwrap_or(1000),
            max_uid: r.homes.max_uid.unwrap_or(59999),
            state_dir_set: r.state_dir.is_some(),
            state_dir: PathBuf::from(r.state_dir.unwrap_or_else(|| SYSTEM_STATE_DIR.into())),
            roots: r.root,
            top: PathBuf::from("/"),
        })
    }

    pub fn parse(text: &str) -> Result<Config> {
        let v: toml::Table = toml::from_str(text).map_err(|e| Error::usage(format!("configuration: {e}")))?;
        Config::from_table(v)
    }

    fn from_table(t: toml::Table) -> Result<Config> {
        let raw: Raw = toml::Value::Table(t).try_into().map_err(|e| Error::usage(format!("configuration: {e}")))?;
        Config::from_raw(raw)
    }

    /// Load and merge the given files; missing files are skipped.
    pub fn load_files(files: &[PathBuf]) -> Result<Config> {
        let mut merged = toml::Table::new();
        for f in files {
            let text = match std::fs::read_to_string(f) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::other(format!("cannot read {}: {e}", f.display()))),
            };
            let t: toml::Table = toml::from_str(&text).map_err(|e| Error::usage(format!("{}: {e}", f.display())))?;
            merge(&mut merged, t);
        }
        Config::from_table(merged)
    }

    pub fn load_system() -> Result<Config> {
        let drop_ins = |dir: &str| {
            let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
                .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "toml")).collect())
                .unwrap_or_default();
            found.sort();
            found
        };
        let mut files = vec![PathBuf::from(VENDOR_CONFIG)];
        files.extend(drop_ins(VENDOR_CONFIG_DIR));
        files.push(PathBuf::from(ADMIN_CONFIG));
        files.extend(drop_ins(ADMIN_CONFIG_DIR));
        Config::load_files(&files)
    }

    pub fn user_config_path() -> PathBuf {
        match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            Some(x) => PathBuf::from(x).join("stateguard/config.toml"),
            None => home_dir().join(".config/stateguard/config.toml"),
        }
    }

    pub fn user_state_dir() -> PathBuf {
        match std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
            Some(x) => PathBuf::from(x).join("stateguard"),
            None => home_dir().join(".local/state/stateguard"),
        }
    }

    pub fn deployment(&self) -> Result<crate::deploy::Status> {
        self.deployment_status.get_or_init(|| crate::deploy::query(&self.status_command).map_err(|e| e.msg)).clone().map_err(Error::other)
    }

    /// Free space below which the oldest revisions are pruned, for a
    /// filesystem of `total` bytes.
    pub fn floor(&self, total: u64) -> u64 {
        (total / 100 * self.min_free_percent).max(self.min_free_bytes)
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME").filter(|v| !v.is_empty()).map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

fn merge(into: &mut toml::Table, from: toml::Table) {
    for (k, v) in from {
        match (into.get_mut(&k), v) {
            (Some(toml::Value::Table(a)), toml::Value::Table(b)) => merge(a, b),
            (_, v) => {
                into.insert(k, v);
            }
        }
    }
}

// ---- roots ----------------------------------------------------------------

/// A protected directory tree with its own store.
#[derive(Debug, Clone)]
pub struct Root {
    /// Name of the store directory under the state directory.
    pub name: String,
    /// Canonical path of the tree.
    pub path: PathBuf,
    /// The user whose files these are; 0 for the system's.
    pub owner: u32,
    pub exclude: Vec<String>,
    pub store: PathBuf,
    /// Other roots that lie inside this one and are protected by their own store.
    pub nested: Vec<PathBuf>,
    /// Homes inside this tree, which are not part of it.
    pub homes: Vec<PathBuf>,
}

impl Root {
    /// Whether `rel`, a path below the tree, is in a home that the tree leaves out.
    pub fn leaves_out(&self, rel: &[u8]) -> bool {
        let abs = self.path.join(OsStr::from_bytes(rel));
        self.homes.iter().any(|h| abs.starts_with(h))
    }
}

/// A store name for `path` that no other path shares: `/` becomes `-`, and any
/// other byte but a letter, digit or `.` becomes `_xx` in hex.
fn store_name(owner: u32, path: &Path) -> String {
    let mut flat = String::new();
    let bytes = path.as_os_str().as_bytes();
    for &b in bytes.strip_prefix(b"/").unwrap_or(bytes) {
        match b {
            b'/' => flat.push('-'),
            b if b.is_ascii_alphanumeric() || b == b'.' => flat.push(b as char),
            b => flat.push_str(&format!("_{b:02x}")),
        }
    }
    // "_2f" is what no other path gives: its "/" turns into "-"
    format!("u{owner}-{}", if flat.is_empty() { "_2f" } else { &flat })
}

/// `path` with the symlinks of its existing part resolved, as a scan sees it.
fn resolved(path: &Path) -> PathBuf {
    for a in path.ancestors() {
        if let Ok(real) = std::fs::canonicalize(a) {
            return path.strip_prefix(a).ok().filter(|rest| !rest.as_os_str().is_empty()).map_or(real.clone(), |rest| real.join(rest));
        }
    }
    path.to_path_buf()
}

pub fn in_home(path: &Path) -> String {
    format!("{} is in a home directory, which is not covered", path.display())
}

/// As the scan sees it and as written.
fn spellings(p: PathBuf) -> [PathBuf; 2] {
    [resolved(&p), p]
}

/// `(name, uid, home, shell)` of the entries of /etc/passwd.
fn passwd_entries(passwd: &str) -> impl Iterator<Item = (&str, u32, &str, &str)> {
    passwd.lines().filter_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        if f.len() < 7 {
            return None;
        }
        Some((f[0], f[2].parse().ok()?, f[5], f[6]))
    })
}

/// `(name, uid, home)` of the human users in /etc/passwd.
pub fn human_users(passwd: &str, min_uid: u32, max_uid: u32) -> Vec<(String, u32, PathBuf)> {
    let mut out = vec![];
    for (name, uid, home, shell) in passwd_entries(passwd) {
        if uid < min_uid || uid > max_uid || home.is_empty() || shell.ends_with("nologin") || shell.ends_with("/false") {
            continue;
        }
        out.push((name.to_string(), uid, PathBuf::from(home)));
    }
    out
}

/// A home directory found by `[homes]` discovery and left out because it is on
/// a shared or network filesystem.
#[derive(Debug, Clone)]
pub struct SkippedHome {
    pub path: PathBuf,
    pub owner: u32,
    /// The filesystem type in plain words.
    pub fstype: &'static str,
}

impl SkippedHome {
    /// Why the tree is not protected, and how to protect it anyway.
    pub fn reason(&self) -> String {
        format!(
            "{} is on a {} filesystem, which is shared with or served by another machine; \
             stateguard does not protect a discovered home there because a checkpoint would copy all of it \
             into the local store. To protect it anyway, add `[[root]]` with `path = \"{}\"` and `owner = {}` to {ADMIN_CONFIG}",
            self.path.display(),
            self.fstype,
            self.path.display(),
            self.owner
        )
    }
}

/// The name of a shared or network filesystem type, from the `f_type` that
/// statfs reports (magic numbers from linux/magic.h); `None` for any other.
pub fn shared_fs_name(f_type: u64) -> Option<&'static str> {
    match f_type {
        0x6573_5546 => Some("FUSE (for example virtiofs or sshfs)"),
        0x0102_1997 => Some("9p"),
        0x6969 => Some("NFS"),
        0x517B | 0xFE53_4D42 => Some("SMB"),
        0xFF53_4D42 => Some("CIFS"),
        0x00c3_6400 => Some("Ceph"),
        0x5346_414F | 0x6B41_4653 => Some("AFS"),
        _ => None,
    }
}

impl Config {
    /// The configured roots plus, with `homes.enabled`, every home; homes left out for
    /// being on a shared or network filesystem are returned second.
    pub fn system_roots(&self) -> (Vec<Root>, Vec<SkippedHome>) {
        self.system_roots_with(&self.passwd(), &|p| crate::sys::fs_magic(p))
    }

    pub fn passwd(&self) -> String {
        std::fs::read_to_string(self.top.join("etc/passwd")).unwrap_or_default()
    }

    /// `system_roots` with the passwd text and the filesystem lookup supplied.
    pub fn system_roots_with(&self, passwd: &str, fs_magic: &dyn Fn(&Path) -> Option<u64>) -> (Vec<Root>, Vec<SkippedHome>) {
        let mut wanted: Vec<(PathBuf, u32, Vec<String>, Option<String>)> =
            self.roots.iter().map(|r| (PathBuf::from(&r.path), r.owner.unwrap_or(0), r.exclude.clone(), r.store.clone())).collect();
        let explicit: Vec<PathBuf> = wanted.iter().filter_map(|w| std::fs::canonicalize(&w.0).ok()).collect();
        let mut skipped: Vec<SkippedHome> = vec![];
        if self.homes {
            for (_, uid, home) in human_users(passwd, self.min_uid, self.max_uid) {
                if let Ok(canon) = std::fs::canonicalize(&home) {
                    if canon.is_dir() && !explicit.contains(&canon) {
                        if let Some(fstype) = fs_magic(&canon).and_then(shared_fs_name) {
                            if !skipped.iter().any(|s| s.path == canon) {
                                skipped.push(SkippedHome { path: canon, owner: uid, fstype });
                            }
                            continue;
                        }
                    }
                }
                wanted.push((home, uid, vec![], None));
            }
        }
        let mut roots = self.finish_roots(wanted, &self.state_dir);
        self.leave_out_homes(passwd, &mut roots);
        (roots, skipped)
    }

    fn home_dirs(&self) -> Vec<PathBuf> {
        HOME_DIRS.iter().flat_map(|d| spellings(self.top.join(d))).collect()
    }

    /// The homes that no surrounding tree covers.
    pub fn left_out_homes(&self, passwd: &str) -> Vec<PathBuf> {
        // root whatever its shell
        let root = passwd_entries(passwd).filter(|u| u.1 == 0).map(|u| PathBuf::from(u.2));
        let users = root.chain(human_users(passwd, self.min_uid, self.max_uid).into_iter().map(|u| u.2));
        let mut homes = self.home_dirs();
        homes.extend(users.filter(|h| h.is_absolute()).flat_map(spellings).filter(|h| h.parent().is_some()));
        homes
    }

    fn leave_out_homes(&self, passwd: &str, roots: &mut [Root]) {
        let (dirs, homes) = (self.home_dirs(), self.left_out_homes(passwd));
        for r in roots {
            // a tree named inside one of these is covered whole
            if !dirs.iter().any(|d| r.path.starts_with(d)) {
                r.homes = homes.iter().filter(|h| h.starts_with(&r.path) && !r.path.starts_with(h)).cloned().collect();
            }
        }
    }

    /// The roots of a user-mode configuration, all owned by the caller.
    pub fn user_roots(&self, uid: u32) -> Vec<Root> {
        let wanted = self.roots.iter().map(|r| (PathBuf::from(&r.path), uid, r.exclude.clone(), r.store.clone())).collect();
        self.finish_roots(wanted, &self.state_dir)
    }

    fn finish_roots(&self, wanted: Vec<(PathBuf, u32, Vec<String>, Option<String>)>, state_dir: &Path) -> Vec<Root> {
        let mut roots: Vec<Root> = vec![];
        for (path, owner, extra, store) in wanted {
            let Ok(canon) = std::fs::canonicalize(&path) else { continue };
            if !canon.is_dir() || roots.iter().any(|r| r.path == canon) {
                continue;
            }
            let name = store_name(owner, &canon);
            let mut exclude = self.exclude.clone();
            exclude.extend(extra);
            let store = store.map_or_else(|| state_dir.join(&name), PathBuf::from);
            // No store is part of a tree, wherever it is.
            exclude.extend([state_dir, &store].map(|d| crate::glob::escape(&resolved(d).to_string_lossy())));
            roots.push(Root { name, path: canon, owner, exclude, store, nested: vec![], homes: vec![] });
        }
        let paths: Vec<PathBuf> = roots.iter().map(|r| r.path.clone()).collect();
        for r in &mut roots {
            r.nested = paths.iter().filter(|p| **p != r.path && p.starts_with(&r.path)).cloned().collect();
        }
        roots
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_names_tell_paths_apart() {
        let a = store_name(1000, Path::new("/srv/a-b"));
        let b = store_name(1000, Path::new("/srv/a/b"));
        assert_ne!(a, b);
        assert_eq!(b, "u1000-srv-a-b");
        assert_ne!(store_name(0, Path::new("/")), store_name(1000, Path::new("/")));
        assert_ne!(store_name(0, Path::new("/")), store_name(0, Path::new("/root")));
    }

    #[test]
    fn defaults_and_merge() {
        let c = Config::default();
        assert_eq!(c.keep_count, DEFAULT_KEEP_COUNT);
        assert!(c.exclude.iter().any(|p| p == ".cache"));
        let dir = std::env::temp_dir().join(format!("sg-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.toml"), "[retention]\nkeep_count = 5\nkeep_days = 9\n[homes]\nenabled = true\n").unwrap();
        std::fs::write(dir.join("b.toml"), "[retention]\nkeep_count = 7\nmin_free_bytes = \"3G\"\nexclude_extra = []\n").unwrap();
        let c = Config::load_files(&[dir.join("a.toml"), dir.join("b.toml"), dir.join("missing.toml")]);
        assert!(c.is_err(), "exclude_extra is a top-level key, not a retention key");
        std::fs::write(dir.join("b.toml"), "exclude_extra = [\"x\"]\n[retention]\nkeep_count = 7\nmin_free_bytes = \"3G\"\n").unwrap();
        let c = Config::load_files(&[dir.join("a.toml"), dir.join("b.toml")]).unwrap();
        assert_eq!((c.keep_count, c.keep_days, c.min_free_bytes), (7, 9, 3 << 30));
        assert!(c.homes && c.exclude.contains(&"x".to_string()));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size_str("2G").unwrap(), 2 << 30);
        assert_eq!(parse_size_str(" 10 M").unwrap(), 10 << 20);
        assert_eq!(parse_size_str("77").unwrap(), 77);
        assert!(parse_size_str("x").is_err());
    }

    #[test]
    fn floor_is_the_larger_of_percent_and_bytes() {
        let c = Config::default();
        assert_eq!(c.floor(100 << 30), 5 << 30);
        assert_eq!(c.floor(1 << 30), 1 << 30);
    }

    #[test]
    fn human_users_skips_system_accounts() {
        let p = "root:x:0:0::/root:/bin/bash\nalice:x:1000:1000::/home/alice:/bin/bash\nsvc:x:1001:1001::/srv:/usr/sbin/nologin\nnobody:x:65534:65534::/:/sbin/nologin\nbob:x:1002:1002::/home/bob:/bin/zsh\n";
        let u = human_users(p, 1000, 59999);
        assert_eq!(u.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["alice", "bob"]);
    }

    #[test]
    fn nested_roots_are_found() {
        let d = std::env::temp_dir().join(format!("sg-roots-{}", std::process::id()));
        std::fs::create_dir_all(d.join("home/alice")).unwrap();
        let mut c = Config::default();
        let d = std::fs::canonicalize(&d).unwrap();
        c.roots = vec![
            RawRoot { path: d.to_string_lossy().into(), owner: Some(0), ..Default::default() },
            RawRoot { path: d.join("home/alice").to_string_lossy().into(), owner: Some(1000), ..Default::default() },
        ];
        let (r, skipped) = c.system_roots_with("", &|_| None);
        assert!(skipped.is_empty());
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].nested, vec![d.join("home/alice")]);
        assert!(r[1].nested.is_empty());
        assert_ne!(r[0].name, r[1].name);
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn shared_filesystems_are_recognised() {
        // values from linux/magic.h
        for (magic, name) in [
            (0x6573_5546, "FUSE"),
            (0x0102_1997, "9p"),
            (0x6969, "NFS"),
            (0x517B, "SMB"),
            (0xFE53_4D42, "SMB"),
            (0xFF53_4D42, "CIFS"),
            (0x00c3_6400, "Ceph"),
            (0x5346_414F, "AFS"),
            (0x6B41_4653, "AFS"),
        ] {
            assert!(shared_fs_name(magic).is_some_and(|n| n.starts_with(name)), "{magic:#x}");
        }
        for local in [0x5846_5342, 0x9123_683e, 0xef53, 0xca45_1a4e, 0x0102_1994, 0x794c_7630, 0x2fc1_2fc1] {
            assert_eq!(shared_fs_name(local), None, "{local:#x}");
        }
    }

    const FUSE: u64 = 0x6573_5546;
    const XFS: u64 = 0x5846_5342;

    fn homes_fixture(tag: &str) -> (PathBuf, String) {
        let d = std::env::temp_dir().join(format!("sg-homes-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        std::fs::create_dir_all(d.join("alice")).unwrap();
        std::fs::create_dir_all(d.join("bob")).unwrap();
        let d = std::fs::canonicalize(&d).unwrap();
        let passwd = format!("alice:x:1000:1000::{0}/alice:/bin/bash\nbob:x:1001:1001::{0}/bob:/bin/bash\n", d.display());
        (d, passwd)
    }

    #[test]
    fn discovered_home_on_a_shared_filesystem_is_left_out_and_reported() {
        let (d, passwd) = homes_fixture("skip");
        let c = Config { homes: true, ..Default::default() };
        let alice = d.join("alice");
        let (roots, skipped) = c.system_roots_with(&passwd, &|p| Some(if p == alice { FUSE } else { XFS }));
        assert_eq!(roots.iter().map(|r| r.path.clone()).collect::<Vec<_>>(), vec![d.join("bob")]);
        assert_eq!(skipped.len(), 1);
        assert_eq!((skipped[0].path.clone(), skipped[0].owner), (alice.clone(), 1000));
        let why = skipped[0].reason();
        assert!(why.contains("FUSE") && why.contains("[[root]]") && why.contains(ADMIN_CONFIG), "{why}");
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn explicit_root_on_a_shared_filesystem_is_kept() {
        let (d, passwd) = homes_fixture("keep");
        let mut c = Config { homes: true, ..Default::default() };
        let alice = d.join("alice");
        c.roots = vec![RawRoot { path: alice.to_string_lossy().into(), owner: Some(1000), ..Default::default() }];
        let (roots, skipped) = c.system_roots_with(&passwd, &|_| Some(FUSE));
        assert_eq!(roots.iter().map(|r| r.path.clone()).collect::<Vec<_>>(), vec![alice]);
        assert_eq!(roots[0].owner, 1000);
        assert_eq!(skipped.iter().map(|s| s.path.clone()).collect::<Vec<_>>(), vec![d.join("bob")]);
        std::fs::remove_dir_all(d).ok();
    }
}
