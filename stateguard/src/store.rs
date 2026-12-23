//! The on-disk history of one tree (layout: README.md). A revision exists once its
//! `.rev` is renamed into place, after all content it refers to is on disk.

use crate::error::{Context, Error, Kind, Result};
use crate::failpoint;
use crate::model::*;
use crate::sys::{self, Stat};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub const FORMAT: &str = "stateguard-store 1";

pub struct Store {
    pub dir: PathBuf,
    fd: OwnedFd,
    wait: LockWait,
    told: AtomicBool,
}

/// How long to wait for a lock: by default for ever, saying so after `notice_after`.
/// `STATEGUARD_LOCK_TIMEOUT=SECONDS` sets a limit (exit status 8).
#[derive(Clone, Copy, Debug)]
pub struct LockWait {
    pub limit: Option<Duration>,
    pub notice_after: Duration,
}

impl LockWait {
    pub fn from_env() -> Result<LockWait> {
        let limit = match std::env::var("STATEGUARD_LOCK_TIMEOUT") {
            Ok(v) => match v.trim().parse::<u64>() {
                Ok(0) => None,
                Ok(n) => Some(Duration::from_secs(n)),
                Err(_) => return Err(Error::usage(format!("STATEGUARD_LOCK_TIMEOUT={v:?}: expected a number of seconds"))),
            },
            Err(_) => None,
        };
        Ok(LockWait { limit, notice_after: Duration::from_secs(5) })
    }
}

type Notice = Box<dyn Fn(&str) + Send>;

static NOTICE: Mutex<Option<Notice>> = Mutex::new(None);

/// Where the message about waiting for a lock goes (default: standard error).
pub fn set_wait_notice(f: Option<Notice>) {
    *NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = f;
}

fn tell_waiting(msg: &str) {
    match NOTICE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(f) => f(msg),
        None => eprintln!("{msg}"),
    }
}

/// Held while writing: no other writer, and no pruning.
pub struct WriteGuard {
    _lock: OwnedFd,
    _gc: OwnedFd,
}

/// Held while pruning: no other writer and no readers.
pub struct PruneGuard {
    _lock: OwnedFd,
    _gc: OwnedFd,
}

/// Held while reading: no pruning.
pub struct ReadGuard {
    _gc: OwnedFd,
}

/// A revision an operation of some process still needs, in `pins/`; removed on drop.
pub struct PinGuard {
    path: PathBuf,
}

impl Drop for PinGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[derive(Default)]
pub struct CaptureStats {
    /// Per source device: does FICLONE work from it into the store?
    pub clone_works: HashMap<u64, bool>,
    pub cloned_files: u64,
    pub copied_files: u64,
    pub copied_bytes: u64,
}

fn rev_name(n: u64) -> String {
    format!("{n:010}.rev")
}
fn snap_name(n: u64) -> String {
    format!("{n:010}.snap")
}

fn number_of(name: &str, ext: &str) -> Option<u64> {
    let stem = name.strip_suffix(ext)?;
    (stem.len() == 10 && stem.bytes().all(|b| b.is_ascii_digit())).then(|| stem.parse().ok()).flatten()
}

impl Store {
    pub fn exists(dir: &Path) -> bool {
        dir.join("VERSION").exists()
    }

    pub fn create(dir: &Path, root: &Path) -> Result<Store> {
        let mk = |p: &Path| -> Result<()> {
            match std::fs::create_dir(p) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
                Err(e) => Err(Error::from(e)).map_err(|mut e| {
                    e.msg = format!("create {}: {}", p.display(), e.msg);
                    e
                }),
            }
        };
        if let Some(parent) = dir.parent() {
            let fresh = !parent.exists();
            std::fs::create_dir_all(parent).ctx(|| format!("create {}", parent.display()))?;
            if fresh {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        mk(dir)?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        for sub in ["revs", "snaps", "objects", "tmp"] {
            mk(&dir.join(sub))?;
        }
        std::fs::write(dir.join("root"), root.as_os_str().as_encoded_bytes()).ctx(|| "write root".into())?;
        let fd = sys::open_path(dir.as_os_str().as_encoded_bytes(), libc::O_RDONLY | libc::O_DIRECTORY)?;
        let s = Store { dir: dir.to_path_buf(), fd, wait: LockWait::from_env()?, told: AtomicBool::new(false) };
        s.write_atomic(".", "VERSION", format!("{FORMAT}\n").as_bytes())?;
        Ok(s)
    }

    pub fn open(dir: &Path) -> Result<Store> {
        let v = std::fs::read_to_string(dir.join("VERSION")).map_err(|e| {
            Error::new(
                if e.kind() == std::io::ErrorKind::NotFound { Kind::NotFound } else { Kind::Other },
                format!("{}: no store here ({e})", dir.display()),
            )
        })?;
        if v.trim() != FORMAT {
            return Err(Error::corrupt(format!("{}: unsupported store format {:?} (this program reads {FORMAT:?})", dir.display(), v.trim())));
        }
        let fd = sys::open_path(dir.as_os_str().as_encoded_bytes(), libc::O_RDONLY | libc::O_DIRECTORY)?;
        Ok(Store { dir: dir.to_path_buf(), fd, wait: LockWait::from_env()?, told: AtomicBool::new(false) })
    }

    /// Refuses a store that holds the history of another tree.
    pub fn check_root(&self, root: &Path) -> Result<()> {
        let recorded = std::fs::read(self.dir.join("root")).ctx(|| format!("read {}/root", self.dir.display()))?;
        if recorded == root.as_os_str().as_encoded_bytes() {
            return Ok(());
        }
        let other = String::from_utf8_lossy(&recorded);
        Err(Error::other(format!("{} holds the history of {other}, not of {}", self.dir.display(), root.display())))
    }

    pub fn raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    fn sub(&self, name: &str) -> Result<OwnedFd> {
        sys::openat(self.raw_fd(), name.as_bytes(), libc::O_RDONLY | libc::O_DIRECTORY, 0).ctx(|| format!("open {}/{name}", self.dir.display()))
    }

    // ---- locking -----------------------------------------------------------

    pub fn set_lock_wait(&mut self, wait: LockWait) {
        self.wait = wait;
    }

    fn lock_file(&self, name: &str, op: i32) -> Result<OwnedFd> {
        let fd = sys::openat(self.raw_fd(), name.as_bytes(), libc::O_RDWR | libc::O_CREAT, 0o600).ctx(|| format!("open lock {name}"))?;
        let notice = || {
            if !self.told.swap(true, Ordering::Relaxed) {
                tell_waiting(&format!("stateguard: waiting for another stateguard command that is using the store {}", self.dir.display()));
            }
        };
        sys::flock_wait(fd.as_raw_fd(), op, self.wait.limit, self.wait.notice_after, notice).map_err(|e| {
            if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
                let secs = self.wait.limit.map_or(0, |l| l.as_secs());
                Error::new(Kind::Busy, format!("{}: another stateguard command is changing this store (gave up after {secs} s)", self.dir.display()))
            } else {
                Error::from(e)
            }
        })?;
        Ok(fd)
    }

    pub fn lock_write(&self) -> Result<WriteGuard> {
        let lock = self.lock_file("lock", libc::LOCK_EX)?;
        let gc = self.lock_file("gc.lock", libc::LOCK_SH)?;
        let g = WriteGuard { _lock: lock, _gc: gc };
        self.clean_leftovers()?;
        Ok(g)
    }

    pub fn lock_prune(&self) -> Result<PruneGuard> {
        let lock = self.lock_file("lock", libc::LOCK_EX)?;
        let gc = self.lock_file("gc.lock", libc::LOCK_EX)?;
        let g = PruneGuard { _lock: lock, _gc: gc };
        self.clean_leftovers()?;
        Ok(g)
    }

    /// Keep revision `rev` and later from pruning, by any process, until the guard is dropped.
    pub fn pin(&self, rev: u64) -> Result<PinGuard> {
        let dir = self.dir.join("pins");
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(Error::from(e)),
        }
        let path = dir.join(format!("{}-{rev}", std::process::id()));
        std::fs::write(&path, format!("{rev}\n")).ctx(|| "write pin".into())?;
        Ok(PinGuard { path })
    }

    /// The oldest revision pinned by a live process (0: none). Pins of dead processes are removed.
    pub fn min_pin(&self) -> Result<u64> {
        let dir = self.dir.join("pins");
        let Ok(entries) = std::fs::read_dir(&dir) else { return Ok(0) };
        let mut min = 0;
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some((pid, rev)) = name.split_once('-').and_then(|(p, r)| Some((p.parse::<i32>().ok()?, r.parse::<u64>().ok()?))) else { continue };
            // SAFETY: signal 0 only checks that the process exists.
            let alive = unsafe { libc::kill(pid, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
            if !alive {
                let _ = std::fs::remove_file(e.path());
            } else if min == 0 || rev < min {
                min = rev;
            }
        }
        Ok(min)
    }

    pub fn lock_read(&self) -> Result<ReadGuard> {
        Ok(ReadGuard { _gc: self.lock_file("gc.lock", libc::LOCK_SH)? })
    }

    /// Remove what an interrupted writer left behind. Needs the write lock.
    fn clean_leftovers(&self) -> Result<()> {
        let tmp = self.sub("tmp")?;
        for n in sys::readdir(tmp.as_raw_fd())? {
            let _ = sys::unlinkat(tmp.as_raw_fd(), &n, false);
        }
        let head = self.head()?;
        let objs = self.sub("objects")?;
        for n in sys::readdir(objs.as_raw_fd())? {
            let rev = std::str::from_utf8(&n).ok().and_then(|s| s.parse::<u64>().ok());
            if rev.is_some_and(|r| r > head) {
                self.remove_object_dir(&n)?;
            }
        }
        Ok(())
    }

    fn remove_object_dir(&self, name: &[u8]) -> Result<()> {
        let objs = self.sub("objects")?;
        if let Ok(d) = sys::opendir_at(objs.as_raw_fd(), name) {
            for f in sys::readdir(d.as_raw_fd())? {
                let _ = sys::unlinkat(d.as_raw_fd(), &f, false);
            }
        }
        let _ = sys::unlinkat(objs.as_raw_fd(), name, true);
        Ok(())
    }

    // ---- files -------------------------------------------------------------

    fn write_atomic(&self, subdir: &str, name: &str, data: &[u8]) -> Result<()> {
        let d = if subdir == "." {
            sys::open_path(self.dir.as_os_str().as_encoded_bytes(), libc::O_RDONLY | libc::O_DIRECTORY)?
        } else {
            self.sub(subdir)?
        };
        let tmp = self.sub("tmp").or_else(|_| {
            std::fs::create_dir(self.dir.join("tmp")).ctx(|| "create tmp".into())?;
            self.sub("tmp")
        })?;
        let tname = format!("w{}-{}", std::process::id(), name);
        let f =
            sys::openat(tmp.as_raw_fd(), tname.as_bytes(), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600).ctx(|| format!("create {tname}"))?;
        sys::write_all(f.as_raw_fd(), data).ctx(|| format!("write {name}"))?;
        sys::fsync(f.as_raw_fd()).ctx(|| format!("sync {name}"))?;
        sys::renameat(tmp.as_raw_fd(), tname.as_bytes(), d.as_raw_fd(), name.as_bytes()).ctx(|| format!("rename {name}"))?;
        sys::fsync(d.as_raw_fd()).ctx(|| format!("sync directory of {name}"))?;
        Ok(())
    }

    /// Replace a file at the top of the store.
    pub fn write_file(&self, name: &str, data: &[u8]) -> Result<()> {
        self.write_atomic(".", name, data)
    }

    /// The revisions at or after `first` that retention has removed. Their
    /// manifests stay, to rebuild later revisions from; their content does not.
    pub fn dropped(&self) -> Result<BTreeSet<u64>> {
        match std::fs::read_to_string(self.dir.join("dropped")) {
            Ok(s) => s.lines().map(|l| l.parse().map_err(|_| Error::corrupt("bad `dropped` file"))).collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
            Err(e) => Err(Error::from(e)),
        }
    }

    fn read_file(&self, subdir: &str, name: &str) -> Result<Vec<u8>> {
        let d = self.sub(subdir)?;
        let f = sys::openat(d.as_raw_fd(), name.as_bytes(), libc::O_RDONLY, 0).map_err(|e| {
            let k = if e.raw_os_error() == Some(libc::ENOENT) { Kind::NotFound } else { Kind::Other };
            Error::new(k, format!("{}/{subdir}/{name}: {e}", self.dir.display()))
        })?;
        Ok(sys::read_all_at(f.as_raw_fd(), usize::MAX >> 1)?)
    }

    fn numbers(&self, subdir: &str, ext: &str) -> Result<Vec<u64>> {
        let d = self.sub(subdir)?;
        let mut v: Vec<u64> = sys::readdir(d.as_raw_fd())?.iter().filter_map(|n| number_of(std::str::from_utf8(n).ok()?, ext)).collect();
        v.sort_unstable();
        Ok(v)
    }

    // ---- revisions ---------------------------------------------------------

    pub fn first(&self) -> Result<u64> {
        match std::fs::read_to_string(self.dir.join("first")) {
            Ok(s) => s.trim().parse().map_err(|_| Error::corrupt("bad `first` file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(1),
            Err(e) => Err(Error::from(e)),
        }
    }

    /// Newest revision, 0 if there is none.
    pub fn head(&self) -> Result<u64> {
        Ok(self.numbers("revs", ".rev")?.last().copied().unwrap_or(0))
    }

    /// Revisions available, oldest first.
    pub fn revisions(&self) -> Result<Vec<u64>> {
        let first = self.first()?;
        let dropped = self.dropped()?;
        Ok(self.numbers("revs", ".rev")?.into_iter().filter(|&n| n >= first && !dropped.contains(&n)).collect())
    }

    pub fn read_rev(&self, n: u64, intern: &mut Interner) -> Result<(RevInfo, Delta)> {
        let data = self.read_file("revs", &rev_name(n))?;
        let (info, delta) = decode_rev(&data, intern).map_err(|e| Error::new(e.kind, format!("revision {n}: {}", e.msg)))?;
        if info.rev != n {
            return Err(Error::corrupt(format!("revision file {n} holds revision {}", info.rev)));
        }
        Ok((info, delta))
    }

    pub fn read_info(&self, n: u64) -> Result<RevInfo> {
        Ok(self.read_rev(n, &mut Interner::default())?.0)
    }

    pub fn read_snap(&self, n: u64, intern: &mut Interner) -> Result<State> {
        let data = self.read_file("snaps", &snap_name(n))?;
        let (rev, st) = decode_snap(&data, intern).map_err(|e| Error::new(e.kind, format!("snapshot {n}: {}", e.msg)))?;
        if rev != n {
            return Err(Error::corrupt(format!("snapshot file {n} holds revision {rev}")));
        }
        Ok(st)
    }

    /// The tree as it was after revision `rev`; revision 0 is the empty tree.
    pub fn state_at(&self, rev: u64, intern: &mut Interner) -> Result<State> {
        if rev == 0 {
            return Ok(State::new());
        }
        let first = self.first()?;
        if rev < first || rev > self.head()? {
            return Err(Error::not_found(format!("revision {rev} is not available (available: {first} to {})", self.head()?)));
        }
        let snaps = self.numbers("snaps", ".snap")?;
        let base = snaps.iter().rev().find(|&&s| s <= rev && s >= first).copied();
        let (mut state, from) = match base {
            Some(b) => (self.read_snap(b, intern)?, b + 1),
            None if first == 1 => (State::new(), 1),
            None => return Err(Error::corrupt(format!("no snapshot at revision {first}, the oldest available"))),
        };
        for n in from..=rev {
            let (_, delta) = self.read_rev(n, intern)?;
            apply_delta(&mut state, &delta);
        }
        Ok(state)
    }

    /// Store revision `info.rev`, whose content is already in `objects`; `state` is the
    /// tree after it, for the snapshot.
    pub fn commit(&self, info: &RevInfo, delta: &Delta, state: &State, snapshot_every: u64) -> Result<()> {
        let n = info.rev;
        sys::syncfs(self.raw_fd()).ctx(|| "sync the store".into())?;
        failpoint::hit("commit.before_rev");
        self.write_atomic("revs", &rev_name(n), &encode_rev(info, delta))?;
        failpoint::hit("commit.after_rev");
        if n % snapshot_every == 0 || n == self.first()? {
            // only a shortcut: the revision exists, and can be rebuilt without it
            if let Err(e) = self.write_snapshot(n, state) {
                eprintln!("stateguard: no snapshot of revision {n}: {}", e.msg);
            }
        }
        Ok(())
    }

    pub fn write_snapshot(&self, n: u64, state: &State) -> Result<()> {
        failpoint::hit("commit.before_snap");
        self.write_atomic("snaps", &snap_name(n), &encode_snap(n, state))?;
        failpoint::hit("commit.after_snap");
        Ok(())
    }

    // ---- content -----------------------------------------------------------

    fn object_path(&self, id: u64) -> (String, String) {
        (format!("{:08}", blob_rev(id)), format!("{:x}", blob_seq(id)))
    }

    pub fn open_blob(&self, id: u64) -> Result<OwnedFd> {
        sys::store_scope(|| self.open_blob_inner(id))
    }

    fn open_blob_inner(&self, id: u64) -> Result<OwnedFd> {
        let (d, f) = self.object_path(id);
        let objs = self.sub("objects")?;
        let dir = sys::opendir_at(objs.as_raw_fd(), d.as_bytes()).ctx(|| format!("content {d}/{f} is missing from the store"))?;
        sys::openat(dir.as_raw_fd(), f.as_bytes(), libc::O_RDONLY | libc::O_NOFOLLOW, 0).ctx(|| format!("content {d}/{f} is missing from the store"))
    }

    /// Clone, or else copy, the content of `src` into the store; `None`, storing nothing,
    /// if it would have to copy more than `copy_limit` bytes.
    pub fn capture_blob(&self, src: RawFd, st: &Stat, rev: u64, seq: u64, copy_limit: u64, stats: &mut CaptureStats) -> Result<Option<u64>> {
        sys::store_scope(|| self.capture_blob_inner(src, st, rev, seq, copy_limit, stats))
    }

    fn capture_blob_inner(&self, src: RawFd, st: &Stat, rev: u64, seq: u64, copy_limit: u64, stats: &mut CaptureStats) -> Result<Option<u64>> {
        let tmp = self.sub("tmp")?;
        let name = format!("b{rev}-{seq}");
        let dst =
            sys::openat(tmp.as_raw_fd(), name.as_bytes(), libc::O_RDWR | libc::O_CREAT | libc::O_EXCL, 0o600).ctx(|| "create content file".into())?;
        let dev = st.st_dev as u64;
        let mut cloned = false;
        // one file that cannot be cloned says nothing about the next when copying is off
        if copy_limit == 0 || stats.clone_works.get(&dev) != Some(&false) {
            match sys::ficlone(dst.as_raw_fd(), src) {
                Ok(()) => {
                    stats.clone_works.insert(dev, true);
                    cloned = true;
                }
                Err(e) => {
                    let unsupported = matches!(
                        e.raw_os_error(),
                        Some(libc::EXDEV | libc::EOPNOTSUPP | libc::ENOTTY | libc::EINVAL | libc::ENOSYS | libc::EPERM | libc::EBADF)
                    );
                    if !unsupported {
                        let _ = sys::unlinkat(tmp.as_raw_fd(), name.as_bytes(), false);
                        return Err(Error::from(e));
                    }
                    stats.clone_works.insert(dev, false);
                }
            }
        }
        if cloned {
            stats.cloned_files += 1;
        } else {
            if st.st_size as u64 > copy_limit {
                let _ = sys::unlinkat(tmp.as_raw_fd(), name.as_bytes(), false);
                return Ok(None);
            }
            if let Err(e) = sys::copy_sparse(src, dst.as_raw_fd(), st.st_size as u64) {
                let _ = sys::unlinkat(tmp.as_raw_fd(), name.as_bytes(), false);
                return Err(Error::from(e));
            }
            stats.copied_files += 1;
            stats.copied_bytes += st.st_size as u64;
        }
        failpoint::hit("blob.before_rename");
        let (d, f) = self.object_path(blob_id(rev, seq));
        let objs = self.sub("objects")?;
        let _ = sys::mkdirat(objs.as_raw_fd(), d.as_bytes(), 0o700);
        let dir = sys::opendir_at(objs.as_raw_fd(), d.as_bytes()).ctx(|| "open content directory".into())?;
        sys::renameat(tmp.as_raw_fd(), name.as_bytes(), dir.as_raw_fd(), f.as_bytes()).ctx(|| "store content".into())?;
        Ok(Some(blob_id(rev, seq)))
    }

    /// Delete content that `keep` does not list. Needs the exclusive gc lock.
    /// Returns `(files, bytes)` removed.
    pub fn collect_garbage(&self, keep: &HashSet<u64>) -> Result<(u64, u64)> {
        let objs = self.sub("objects")?;
        let (mut files, mut bytes) = (0, 0);
        for dname in sys::readdir(objs.as_raw_fd())? {
            let Some(rev) = std::str::from_utf8(&dname).ok().and_then(|s| s.parse::<u64>().ok()) else { continue };
            let Ok(dir) = sys::opendir_at(objs.as_raw_fd(), &dname) else { continue };
            let mut left = 0;
            for f in sys::readdir(dir.as_raw_fd())? {
                let seq = std::str::from_utf8(&f).ok().and_then(|s| u64::from_str_radix(s, 16).ok());
                if seq.is_some_and(|s| keep.contains(&blob_id(rev, s))) {
                    left += 1;
                    continue;
                }
                if let Ok(st) = sys::fstatat(dir.as_raw_fd(), &f) {
                    bytes += st.st_blocks as u64 * 512;
                }
                sys::unlinkat(dir.as_raw_fd(), &f, false).ctx(|| "remove unreferenced content".into())?;
                files += 1;
            }
            if left == 0 {
                let _ = sys::unlinkat(objs.as_raw_fd(), &dname, true);
            }
        }
        Ok((files, bytes))
    }

    pub fn blob_disk_bytes(&self, id: u64) -> u64 {
        let (d, f) = self.object_path(id);
        let p = self.dir.join("objects").join(d).join(f);
        std::fs::metadata(p).map_or(0, |m| std::os::unix::fs::MetadataExt::blocks(&m) * 512)
    }

    // ---- retention ---------------------------------------------------------

    /// Make `new_first` the oldest revision and delete what only older
    /// revisions needed.
    pub fn drop_before(&self, new_first: u64, _g: &PruneGuard) -> Result<PruneReport> {
        let mut intern = Interner::default();
        let first = self.first()?;
        let head = self.head()?;
        let mut report = PruneReport { revisions_removed: 0, files_removed: 0, bytes_freed: 0 };
        let kept = self.revisions()?;
        let new_first = kept.iter().copied().find(|&n| n >= new_first).unwrap_or(new_first);
        if new_first > first && new_first <= head {
            let state = self.state_at(new_first, &mut intern)?;
            if !self.numbers("snaps", ".snap")?.contains(&new_first) {
                self.write_snapshot(new_first, &state)?;
            }
            failpoint::hit("prune.before_first");
            self.write_atomic(".", "first", format!("{new_first}\n").as_bytes())?;
            failpoint::hit("prune.after_first");
            report.revisions_removed = kept.iter().filter(|&&n| n < new_first).count() as u64;
        }
        let first_now = self.first()?;
        self.remove_old_files(first_now)?;
        failpoint::hit("prune.before_gc");
        let keep = self.referenced(first_now, &mut intern)?;
        let (files, bytes) = self.collect_garbage(&keep)?;
        report.files_removed = files;
        report.bytes_freed = bytes;
        if files > 0 {
            // deleted content is free space only once the filesystem has let go of it
            sys::syncfs(self.raw_fd()).ctx(|| "sync the store".into())?;
        }
        Ok(report)
    }

    /// Remove any set of revisions but the newest, and the content only they refer to.
    pub fn drop_revisions(&self, gone: &BTreeSet<u64>, g: &PruneGuard) -> Result<PruneReport> {
        let kept = self.revisions()?;
        let head = self.head()?;
        let gone: BTreeSet<u64> = kept.iter().copied().filter(|n| gone.contains(n) && *n != head).collect();
        if gone.is_empty() {
            return Ok(PruneReport { revisions_removed: 0, files_removed: 0, bytes_freed: 0 });
        }
        let Some(oldest) = kept.iter().copied().find(|n| !gone.contains(n)) else {
            return Err(Error::corrupt("no revision left to keep"));
        };
        let mut dropped = self.dropped()?;
        dropped.extend(&gone);
        // the revisions before the oldest one left go away entirely
        let first = self.first()?;
        if oldest > first {
            let state = self.state_at(oldest, &mut Interner::default())?;
            if !self.numbers("snaps", ".snap")?.contains(&oldest) {
                self.write_snapshot(oldest, &state)?;
            }
        }
        // `first` before `dropped`: in between, nothing removed comes back
        if oldest > first {
            self.write_file("first", format!("{oldest}\n").as_bytes())?;
        }
        dropped.retain(|&n| n > oldest);
        let text: String = dropped.iter().map(|n| format!("{n}\n")).collect();
        self.write_file("dropped", text.as_bytes())?;
        let mut report = self.drop_before(oldest, g)?;
        report.revisions_removed = gone.len() as u64;
        Ok(report)
    }

    fn remove_old_files(&self, first: u64) -> Result<()> {
        for (sub, ext) in [("revs", ".rev"), ("snaps", ".snap")] {
            let d = self.sub(sub)?;
            for n in self.numbers(sub, ext)? {
                if n < first {
                    let name = if ext == ".rev" { rev_name(n) } else { snap_name(n) };
                    sys::unlinkat(d.as_raw_fd(), name.as_bytes(), false).ctx(|| format!("remove {name}"))?;
                    failpoint::hit("prune.remove_old");
                }
            }
            sys::fsync(d.as_raw_fd())?;
        }
        Ok(())
    }

    /// Every blob the kept revisions from `first` on can need.
    pub fn referenced(&self, first: u64, intern: &mut Interner) -> Result<HashSet<u64>> {
        let head = self.head()?;
        let mut keep = HashSet::new();
        if head == 0 {
            return Ok(keep);
        }
        let dropped = self.dropped()?;
        let mut state = self.state_at(first, intern)?;
        keep.extend(blobs_of(&state));
        // paths changed since the last kept revision
        let mut changed: HashSet<Vec<u8>> = HashSet::new();
        for n in first + 1..=head {
            let (_, delta) = self.read_rev(n, intern)?;
            changed.extend(delta.iter().map(|(p, _)| p.clone()));
            apply_delta(&mut state, &delta);
            if !dropped.contains(&n) {
                keep.extend(changed.drain().filter_map(|p| state.get(&p)).map(|e| e.blob).filter(|&b| b != 0));
            }
        }
        Ok(keep)
    }

    pub fn disk_usage(&self) -> Result<StoreUsage> {
        let mut u = StoreUsage::default();
        let objs = self.sub("objects")?;
        for d in sys::readdir(objs.as_raw_fd())? {
            let Ok(dir) = sys::opendir_at(objs.as_raw_fd(), &d) else { continue };
            for f in sys::readdir(dir.as_raw_fd())? {
                if let Ok(st) = sys::fstatat(dir.as_raw_fd(), &f) {
                    u.content_files += 1;
                    u.content_bytes += st.st_size as u64;
                    u.content_allocated += st.st_blocks as u64 * 512;
                }
            }
        }
        for (sub, _) in [("revs", ""), ("snaps", "")] {
            let d = self.sub(sub)?;
            for f in sys::readdir(d.as_raw_fd())? {
                if let Ok(st) = sys::fstatat(d.as_raw_fd(), &f) {
                    u.manifest_bytes += st.st_size as u64;
                }
            }
        }
        Ok(u)
    }

    /// Check everything the store claims to hold. Returns the problems found.
    pub fn verify(&self) -> Result<VerifyReport> {
        let mut intern = Interner::default();
        let mut problems = vec![];
        let first = self.first()?;
        let revs = self.numbers("revs", ".rev")?;
        let head = revs.last().copied().unwrap_or(0);
        let mut checked = 0;
        for n in first..=head {
            if !revs.contains(&n) {
                problems.push(format!("revision {n} is missing"));
            }
        }
        for n in self.numbers("snaps", ".snap")? {
            if let Err(e) = self.read_snap(n, &mut intern) {
                problems.push(e.msg);
            }
        }
        let mut sizes: HashMap<u64, u64> = HashMap::new();
        for n in first..=head {
            if !revs.contains(&n) {
                continue;
            }
            match self.read_rev(n, &mut intern) {
                Ok((_, delta)) => {
                    checked += 1;
                    for (_, e) in delta.iter() {
                        if let Some(e) = e {
                            if e.blob != 0 {
                                sizes.insert(e.blob, e.size);
                            }
                        }
                    }
                }
                Err(e) => problems.push(e.msg),
            }
        }
        if first > 1 {
            match self.read_snap(first, &mut intern) {
                Ok(s) => {
                    for e in s.values().filter(|e| e.blob != 0) {
                        sizes.insert(e.blob, e.size);
                    }
                }
                Err(e) => problems.push(format!("oldest revision {first} has no usable snapshot: {}", e.msg)),
            }
        }
        // content that only removed revisions had is gone on purpose
        if let Ok(keep) = self.referenced(first, &mut intern) {
            sizes.retain(|id, _| keep.contains(id));
        }
        for (id, size) in &sizes {
            let (d, f) = self.object_path(*id);
            match std::fs::symlink_metadata(self.dir.join("objects").join(&d).join(&f)) {
                Ok(m) if m.is_file() && m.len() == *size => {}
                Ok(m) => problems.push(format!("content {d}/{f} has {} bytes, expected {size}", m.len())),
                Err(_) => problems.push(format!("content {d}/{f} is missing")),
            }
        }
        if head > 0 && problems.is_empty() {
            if let Err(e) = self.state_at(head, &mut intern) {
                problems.push(e.msg);
            }
        }
        Ok(VerifyReport { revisions: checked, contents: sizes.len() as u64, problems })
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct StoreUsage {
    pub content_files: u64,
    pub content_bytes: u64,
    pub content_allocated: u64,
    pub manifest_bytes: u64,
}

#[derive(Debug)]
pub struct PruneReport {
    pub revisions_removed: u64,
    pub files_removed: u64,
    pub bytes_freed: u64,
}

#[derive(Debug)]
pub struct VerifyReport {
    pub revisions: u64,
    pub contents: u64,
    pub problems: Vec<String>,
}
