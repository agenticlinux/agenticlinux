//! Put a live tree back to a wanted state: descriptor-relative, never following
//! symlinks, and files are renamed into place, never modified in place.

use crate::error::Result;
use crate::failpoint;
use crate::model::*;
use crate::store::Store;
use crate::sys::{self, Stat};
use std::collections::{BTreeSet, HashMap};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::rc::Rc;

#[derive(Debug, Default)]
pub struct Plan {
    /// Paths to delete, deepest first.
    pub removes: Vec<Vec<u8>>,
    /// Paths to create or bring to the given state, parents first.
    pub puts: Vec<(Vec<u8>, Entry)>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.removes.is_empty() && self.puts.is_empty()
    }
}

/// What has to happen to turn `live` into `target`.
pub fn make_plan(live: &State, target: &State) -> Plan {
    let mut plan = Plan::default();
    for c in diff_states(live, target) {
        match c.status {
            Status::Deleted => plan.removes.push(c.path.to_vec()),
            Status::Added => plan.puts.push((c.path.to_vec(), c.new.cloned().unwrap_or_else(Entry::empty_dir))),
            Status::Modified => {
                let (o, n) = (c.old.unwrap(), c.new.unwrap());
                if o.kind != n.kind {
                    plan.removes.push(c.path.to_vec());
                }
                plan.puts.push((c.path.to_vec(), n.clone()));
            }
        }
    }
    plan.removes.sort_by(|a, b| b.cmp(a));
    plan.puts.sort_by(|a, b| a.0.cmp(&b.0));
    plan
}

#[derive(Debug, Default)]
pub struct ApplyReport {
    pub removed: u64,
    pub written: u64,
    pub errors: Vec<(Vec<u8>, String)>,
    /// Content written per path, for the revision that records the restore.
    pub placed: HashMap<Vec<u8>, Entry>,
}

/// Most directory descriptors kept open at once, so a restore of a wide tree
/// does not run out of descriptors.
const MAX_CACHED_DIRS: usize = 32;

pub struct Applier<'a> {
    root: RawFd,
    store: Option<&'a Store>,
    dirs: HashMap<Vec<u8>, Rc<OwnedFd>>,
    tmp_seq: u64,
    report: ApplyReport,
    /// Whether FICLONE still looks possible from the store into the tree.
    clone_ok: bool,
    touched: BTreeSet<Vec<u8>>,
    /// Refuse to replace what is not as recorded (not wanted when extracting).
    guard: bool,
    /// The change time that our own steps gave a hard-linked inode, by `(dev, ino)`.
    ctimes: HashMap<(u64, u64), (i64, u32)>,
}

const CHANGED: &str = "changed since it was last recorded; left alone";

fn parent_of(path: &[u8]) -> (&[u8], &[u8]) {
    match path.iter().rposition(|&c| c == b'/') {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => (b"", path),
    }
}

impl<'a> Applier<'a> {
    pub fn new(root: RawFd, store: Option<&'a Store>) -> Applier<'a> {
        Applier {
            root,
            store,
            dirs: HashMap::new(),
            tmp_seq: 0,
            report: ApplyReport::default(),
            clone_ok: true,
            touched: BTreeSet::new(),
            guard: false,
            ctimes: HashMap::new(),
        }
    }

    pub fn into_report(self) -> ApplyReport {
        self.report
    }

    /// Open (and cache) the directory `rel` below the root, walking one
    /// component at a time without following symlinks.
    fn dir(&mut self, rel: &[u8]) -> io::Result<Rc<OwnedFd>> {
        if let Some(d) = self.dirs.get(rel) {
            return Ok(d.clone());
        }
        let fd = if rel.is_empty() {
            Rc::new(sys::openat(self.root, b".", libc::O_RDONLY | libc::O_DIRECTORY, 0)?)
        } else {
            let (parent, name) = parent_of(rel);
            let p = self.dir(parent)?;
            Rc::new(sys::opendir_at(p.as_raw_fd(), name)?)
        };
        if self.dirs.len() >= MAX_CACHED_DIRS {
            self.dirs.clear();
        }
        self.dirs.insert(rel.to_vec(), fd.clone());
        Ok(fd)
    }

    fn forget_dirs_under(&mut self, rel: &[u8]) {
        let mut prefix = rel.to_vec();
        prefix.push(b'/');
        self.dirs.retain(|k, _| k != rel && !k.starts_with(&prefix));
    }

    fn tmp_name(&mut self) -> Vec<u8> {
        self.tmp_seq += 1;
        format!("{}{}-{}", String::from_utf8_lossy(crate::scan::TEMP_PREFIX), std::process::id(), self.tmp_seq).into_bytes()
    }

    fn fail(&mut self, path: &[u8], what: &str, e: &io::Error) {
        self.report.errors.push((path.to_vec(), format!("{what}: {e}")));
    }

    // ---- what may be replaced -------------------------------------------------

    /// Does the live inode no longer look like what the history recorded for it?
    fn changed(&self, e: &Entry, st: &Stat) -> bool {
        if e.ino == 0 {
            return false;
        }
        let ctime = self.ctimes.get(&(st.st_dev as u64, st.st_ino as u64)).copied().unwrap_or(e.ctime);
        e.ino != st.st_ino as u64 || ctime != (st.st_ctime, st.st_ctime_nsec as u32) && e.kind != Kind::Dir
    }

    /// Fails if `name` holds something that was changed or never recorded.
    fn may_replace(&self, dir: RawFd, name: &[u8], old: Option<&Entry>) -> io::Result<()> {
        if !self.guard {
            return Ok(());
        }
        match sys::fstatat(dir, name) {
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(()),
            Err(e) => Err(e),
            Ok(st) if old.is_some_and(|o| !self.changed(o, &st)) => Ok(()),
            Ok(_) => Err(io::Error::other(CHANGED)),
        }
    }

    /// Run a step that changes the inode at `name`, and remember the change
    /// time it leaves on the inode's other hard links.
    fn step(&mut self, dir: RawFd, name: &[u8], f: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let linked =
            sys::open_nofollow_path(dir, name).ok().filter(|fd| sys::fstat(fd.as_raw_fd()).is_ok_and(|s| s.st_nlink > 1 && !sys::is_dir(&s)));
        f()?;
        if let Some(st) = linked.and_then(|fd| sys::fstat(fd.as_raw_fd()).ok()) {
            self.ctimes.insert((st.st_dev as u64, st.st_ino as u64), (st.st_ctime, st.st_ctime_nsec as u32));
        }
        Ok(())
    }

    // ---- removal -------------------------------------------------------------

    pub fn remove(&mut self, path: &[u8], expect: Option<&Entry>) {
        if failpoint::enabled() {
            failpoint::hit(&format!("apply.remove:{}", display_path(path)));
        }
        failpoint::hit("apply.remove");
        let (parent, name) = parent_of(path);
        let r = (|| -> io::Result<()> {
            let d = self.dir(parent)?;
            let st = match sys::fstatat(d.as_raw_fd(), name) {
                Ok(s) => s,
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
                Err(e) => return Err(e),
            };
            if expect.is_some_and(|e| self.changed(e, &st)) {
                return Err(io::Error::other(CHANGED));
            }
            self.step(d.as_raw_fd(), name, || sys::unlinkat(d.as_raw_fd(), name, sys::is_dir(&st)))
        })();
        self.forget_dirs_under(path);
        match r {
            Ok(()) => {
                self.report.removed += 1;
                self.touched.insert(parent.to_vec());
            }
            Err(e) => self.fail(path, "remove", &e),
        }
    }

    // ---- creation --------------------------------------------------------------

    pub fn put(&mut self, path: &[u8], e: &Entry, old: Option<&Entry>) {
        if failpoint::enabled() {
            failpoint::hit(&format!("apply.put:{}", display_path(path)));
        }
        failpoint::hit("apply.put");
        let (parent, name) = parent_of(path);
        let r = match e.kind {
            Kind::Dir => self.put_dir(parent, name, path, e),
            Kind::Symlink => self.put_symlink(parent, name, e, old),
            Kind::File if e.link.is_some() => Ok(()),
            Kind::File => self.put_file(parent, name, e, old),
        };
        match r {
            Ok(()) => {
                self.report.written += 1;
                self.touched.insert(parent.to_vec());
                self.report.placed.insert(path.to_vec(), e.clone());
            }
            Err(err) => self.fail(path, "restore", &err),
        }
    }

    fn put_dir(&mut self, parent: &[u8], name: &[u8], path: &[u8], e: &Entry) -> io::Result<()> {
        let d = self.dir(parent)?;
        match sys::fstatat(d.as_raw_fd(), name) {
            Ok(st) if sys::is_dir(&st) => Ok(()),
            Ok(_) => Err(io::Error::from_raw_os_error(libc::EEXIST)),
            Err(err) if err.raw_os_error() == Some(libc::ENOENT) => {
                // built beside its name with owner and mode, so an interruption leaves no
                // directory that only looks finished
                let tmp = self.tmp_name();
                sys::mkdirat(d.as_raw_fd(), &tmp, 0o700)?;
                let r = (|| -> io::Result<()> {
                    let fd = sys::opendir_at(d.as_raw_fd(), &tmp)?;
                    sys::fchown(fd.as_raw_fd(), e.uid, e.gid)?;
                    set_xattrs_fd(fd.as_raw_fd(), e.xattr_list())?;
                    sys::fchmod(fd.as_raw_fd(), e.mode | 0o700)?;
                    failpoint::hit("apply.before_rename");
                    sys::renameat(d.as_raw_fd(), &tmp, d.as_raw_fd(), name)
                })();
                if r.is_err() {
                    let _ = sys::unlinkat(d.as_raw_fd(), &tmp, true);
                }
                self.forget_dirs_under(path);
                r
            }
            Err(err) => Err(err),
        }
    }

    fn put_symlink(&mut self, parent: &[u8], name: &[u8], e: &Entry, old: Option<&Entry>) -> io::Result<()> {
        let d = self.dir(parent)?;
        let tmp = self.tmp_name();
        let target = e.target.as_deref().unwrap_or(b"");
        sys::symlinkat(target, d.as_raw_fd(), &tmp)?;
        let r = (|| {
            sys::fchownat(d.as_raw_fd(), &tmp, e.uid, e.gid)?;
            set_xattrs_link(d.as_raw_fd(), &tmp, e.xattr_list())?;
            sys::utimensat(d.as_raw_fd(), &tmp, e.mtime.0, e.mtime.1)?;
            failpoint::hit("apply.before_rename");
            self.may_replace(d.as_raw_fd(), name, old)?;
            self.step(d.as_raw_fd(), name, || sys::renameat(d.as_raw_fd(), &tmp, d.as_raw_fd(), name))
        })();
        if r.is_err() {
            let _ = sys::unlinkat(d.as_raw_fd(), &tmp, false);
        }
        r
    }

    fn put_file(&mut self, parent: &[u8], name: &[u8], e: &Entry, old: Option<&Entry>) -> io::Result<()> {
        let d = self.dir(parent)?;
        // Same content already there: only the metadata needs fixing.
        if let Some(o) = old {
            if o.kind == Kind::File && o.blob == e.blob && o.size == e.size && o.link.is_none() {
                self.may_replace(d.as_raw_fd(), name, old)?;
                return self.step(d.as_raw_fd(), name, || set_meta_in_place(d.as_raw_fd(), name, e, sys::is_reg));
            }
        }
        let tmp = self.tmp_name();
        let f = sys::openat(d.as_raw_fd(), &tmp, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW, 0o600)?;
        let r = (|| -> io::Result<()> {
            // Change the owner before any content is written, so a refused
            // owner leaves no readable copy behind.
            sys::fchown(f.as_raw_fd(), e.uid, e.gid)?;
            if e.blob != 0 {
                let store = self.store.ok_or_else(|| io::Error::other("no store to read content from"))?;
                let blob = sys::store_scope(|| store.open_blob(e.blob)).map_err(|er| io::Error::other(er.msg))?;
                let mut done = false;
                if self.clone_ok {
                    match sys::ficlone(f.as_raw_fd(), blob.as_raw_fd()) {
                        Ok(()) => done = true,
                        Err(er)
                            if matches!(
                                er.raw_os_error(),
                                Some(libc::EXDEV | libc::EOPNOTSUPP | libc::ENOTTY | libc::EINVAL | libc::EPERM | libc::EBADF)
                            ) =>
                        {
                            self.clone_ok = false
                        }
                        Err(er) => return Err(er),
                    }
                }
                if !done {
                    sys::copy_sparse(blob.as_raw_fd(), f.as_raw_fd(), e.size)?;
                }
            }
            set_meta_fd(f.as_raw_fd(), e)?;
            sys::fsync(f.as_raw_fd())?;
            failpoint::hit("apply.before_rename");
            // last, so that as little as possible can happen between this and the rename
            self.may_replace(d.as_raw_fd(), name, old)?;
            self.step(d.as_raw_fd(), name, || sys::renameat(d.as_raw_fd(), &tmp, d.as_raw_fd(), name))
        })();
        if r.is_err() {
            let _ = sys::unlinkat(d.as_raw_fd(), &tmp, false);
        }
        r
    }

    /// Re-create a hard link to `primary` at `path`.
    pub fn link(&mut self, path: &[u8], primary: &[u8], old: Option<&Entry>) {
        if failpoint::enabled() {
            failpoint::hit(&format!("apply.link:{}", display_path(path)));
        }
        let (parent, name) = parent_of(path);
        let (pparent, pname) = parent_of(primary);
        let r = (|| -> io::Result<()> {
            let d = self.dir(parent)?;
            let pd = self.dir(pparent)?;
            if let (Ok(a), Ok(b)) = (sys::fstatat(d.as_raw_fd(), name), sys::fstatat(pd.as_raw_fd(), pname)) {
                if a.st_ino == b.st_ino && a.st_dev == b.st_dev {
                    return Ok(());
                }
            }
            self.may_replace(d.as_raw_fd(), name, old)?;
            let tmp = self.tmp_name();
            sys::linkat(pd.as_raw_fd(), pname, d.as_raw_fd(), &tmp)?;
            self.step(d.as_raw_fd(), name, || sys::renameat(d.as_raw_fd(), &tmp, d.as_raw_fd(), name)).inspect_err(|_| {
                let _ = sys::unlinkat(d.as_raw_fd(), &tmp, false);
            })
        })();
        match r {
            Ok(()) => {
                self.report.written += 1;
                self.touched.insert(parent.to_vec());
            }
            Err(e) => self.fail(path, "hard link", &e),
        }
    }

    /// Set owner, attributes, mode and times of directories, deepest first,
    /// and the modification time of directories whose entries changed.
    pub fn finish_dirs(&mut self, target: &State, dir_puts: &[(Vec<u8>, Entry)]) {
        let mut all: BTreeSet<Vec<u8>> = self.touched.clone();
        let full: BTreeSet<&Vec<u8>> = dir_puts.iter().map(|(p, _)| p).collect();
        all.extend(dir_puts.iter().map(|(p, _)| p.clone()));
        for path in all.iter().rev() {
            let Some(t) = target.get(path) else { continue };
            if t.kind != Kind::Dir {
                continue;
            }
            let (parent, name) = parent_of(path);
            let r = (|| -> io::Result<()> {
                let d = self.dir(parent)?;
                if path.is_empty() {
                    let fd = sys::openat(self.root, b".", libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
                    return finish_dir_fd(&fd, t, full.contains(path));
                }
                let fd = sys::opendir_at(d.as_raw_fd(), name)?;
                finish_dir_fd(&fd, t, full.contains(path))
            })();
            if let Err(e) = r {
                self.fail(path, "directory attributes", &e);
            }
        }
    }
}

fn finish_dir_fd(fd: &OwnedFd, t: &Entry, full: bool) -> io::Result<()> {
    if full {
        let st = sys::fstat(fd.as_raw_fd())?;
        if (st.st_uid, st.st_gid) != (t.uid, t.gid) {
            sys::fchown(fd.as_raw_fd(), t.uid, t.gid)?;
        }
        set_xattrs_fd(fd.as_raw_fd(), t.xattr_list())?;
        sys::fchmod(fd.as_raw_fd(), t.mode)?;
    }
    sys::futimens(fd.as_raw_fd(), t.mtime.0, t.mtime.1)
}

fn set_meta_fd(fd: RawFd, e: &Entry) -> io::Result<()> {
    set_xattrs_fd(fd, e.xattr_list())?;
    sys::fchmod(fd, e.mode)?;
    sys::futimens(fd, e.mtime.0, e.mtime.1)
}

/// Fix the metadata of an existing file in place (its content is right).
fn set_meta_in_place(dir: RawFd, name: &[u8], e: &Entry, is_kind: fn(&Stat) -> bool) -> io::Result<()> {
    let p = sys::open_nofollow_path(dir, name)?;
    let st = sys::fstat(p.as_raw_fd())?;
    if !is_kind(&st) {
        return Err(io::Error::other("changed type while it was being restored"));
    }
    let path = sys::proc_fd_path(p.as_raw_fd());
    if st.st_uid != e.uid || st.st_gid != e.gid {
        sys::fchownat(dir, name, e.uid, e.gid)?;
    }
    set_xattrs_path(&path, e.xattr_list())?;
    sys::chmod_path(&path, e.mode)?;
    sys::utimens_path(&path, e.mtime.0, e.mtime.1)
}

type XattrList = [(Vec<u8>, Vec<u8>)];

/// Make the attributes `have` exactly `wanted`; the first failure to set one is returned.
fn sync_xattrs(
    have: Vec<Vec<u8>>,
    wanted: &XattrList,
    set: impl Fn(&[u8], &[u8]) -> io::Result<()>,
    remove: impl Fn(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut first_err = None;
    for (k, v) in wanted {
        if let Err(e) = set(k, v) {
            first_err.get_or_insert(e);
        }
    }
    for k in have {
        if !wanted.iter().any(|(w, _)| *w == k) {
            let _ = remove(&k);
        }
    }
    first_err.map_or(Ok(()), Err)
}

fn set_xattrs_fd(fd: RawFd, wanted: &XattrList) -> io::Result<()> {
    let have = sys::flistxattr(fd).unwrap_or_default();
    sync_xattrs(have, wanted, |k, v| sys::fsetxattr(fd, k, v), |k| sys::fremovexattr(fd, k))
}

fn set_xattrs_path(path: &[u8], wanted: &XattrList) -> io::Result<()> {
    let have = sys::listxattr_path(path).unwrap_or_default();
    let set = |k: &[u8], v: &[u8]| match sys::getxattr_path(path, k) {
        Ok(old) if old == v => Ok(()),
        _ => sys::setxattr_path(path, k, v),
    };
    sync_xattrs(have, wanted, set, |k| sys::removexattr_path(path, k))
}

fn set_xattrs_link(dir: RawFd, name: &[u8], wanted: &XattrList) -> io::Result<()> {
    let have = sys::llistxattr_at(dir, name).unwrap_or_default();
    sync_xattrs(have, wanted, |k, v| sys::lsetxattr_at(dir, name, k, v), |k| sys::lremovexattr_at(dir, name, k))
}

/// Execute `plan`, turning `live` into `target`; `live` is `None` when
/// extracting elsewhere. Individual failures are collected, not fatal.
pub fn execute(root: RawFd, store: Option<&Store>, plan: &Plan, live: Option<&State>, target: &State) -> Result<ApplyReport> {
    let mut a = Applier::new(root, store);
    a.guard = live.is_some();
    let old = |p: &[u8]| live.and_then(|l| l.get(p));
    for p in &plan.removes {
        a.remove(p, old(p));
    }
    let mut dir_puts = vec![];
    let mut links = vec![];
    let planned: std::collections::HashSet<&Vec<u8>> = plan.puts.iter().map(|(p, _)| p).collect();
    // A file replaced by a new inode leaves its other hard links on the old one.
    let replaced: std::collections::HashSet<&[u8]> =
        plan.puts.iter().filter(|(_, e)| e.kind == Kind::File && e.link.is_none()).map(|(p, _)| p.as_slice()).collect();
    if !replaced.is_empty() {
        for (p, e) in target.iter() {
            if e.kind == Kind::File && e.link.as_deref().is_some_and(|l| replaced.contains(l)) && !planned.contains(p) {
                links.push((p.clone(), e.clone()));
            }
        }
    }
    for (p, e) in &plan.puts {
        if e.link.is_some() && e.kind == Kind::File {
            links.push((p.clone(), e.clone()));
            continue;
        }
        if e.kind == Kind::Dir {
            dir_puts.push((p.clone(), e.clone()));
        }
        if !p.is_empty() {
            a.put(p, e, old(p));
        }
    }
    failpoint::hit("apply.before_links");
    for (p, e) in &links {
        if let Some(primary) = e.link.as_deref() {
            if a.report.errors.iter().any(|(path, _)| path == primary) {
                a.fail(p, "hard link", &io::Error::other("its primary was not restored"));
            } else {
                a.link(p, primary, old(p));
            }
        }
    }
    failpoint::hit("apply.before_dirs");
    a.finish_dirs(target, &dir_puts);
    Ok(a.into_report())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_directory_descriptors_stay_bounded() {
        let base = std::env::temp_dir().join(format!("stateguard-dircache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let n = MAX_CACHED_DIRS * 3;
        for i in 0..n {
            std::fs::create_dir_all(base.join(format!("d{i}/sub"))).unwrap();
        }
        let root = sys::open_path(base.as_os_str().as_encoded_bytes(), libc::O_RDONLY | libc::O_DIRECTORY).unwrap();
        let mut a = Applier::new(root.as_raw_fd(), None);
        for i in 0..n {
            a.dir(format!("d{i}/sub").as_bytes()).unwrap();
            assert!(a.dirs.len() <= MAX_CACHED_DIRS);
        }
        std::fs::remove_dir_all(&base).unwrap();
    }
}
