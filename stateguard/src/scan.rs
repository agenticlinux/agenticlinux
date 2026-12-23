//! Walk a live tree and work out what changed since the newest revision,
//! capturing the content of new and modified files.

use crate::config::Root;
use crate::error::Result;
use crate::failpoint;
use crate::glob::Excludes;
use crate::model::*;
use crate::store::{CaptureStats, Store};
use crate::sys::{self, Stat};
use std::collections::{BTreeMap, HashMap};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};

/// Entries modified within this many seconds before a scan began are looked
/// at again by the next one, whatever their stat data says.
pub const RACY_WINDOW_SECS: i64 = 2;
const CAPTURE_ATTEMPTS: usize = 4;
/// Content marker for "differs from the history" in a scan that captures nothing.
pub const DIRTY: u64 = u64::MAX;
const REPORT_LIMIT: usize = 2000;
pub const TEMP_PREFIX: &[u8] = b".stateguard-tmp-";

/// Whether `name` is one of the temporary names a restore makes (`PREFIX<pid>-<n>`).
fn is_temp_name(name: &[u8]) -> bool {
    let Some(rest) = name.strip_prefix(TEMP_PREFIX) else { return false };
    let mut parts = rest.split(|&c| c == b'-');
    let digits = |p: Option<&[u8]>| p.is_some_and(|p| !p.is_empty() && p.iter().all(u8::is_ascii_digit));
    digits(parts.next()) && digits(parts.next()) && parts.next().is_none()
}
const CACHEDIR_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    Excluded(String),
    Special(&'static str),
    TooLarge(u64),
    OtherFilesystem,
    ProtectedSeparately,
    Home,
    Unreadable(String),
    BelowFloor,
    CacheDirTag,
    NoClone,
}

impl Reason {
    pub fn key(&self) -> String {
        match self {
            Reason::Excluded(p) => format!("excluded: {p}"),
            Reason::Special(t) => format!("special file ({t}): not captured"),
            Reason::TooLarge(_) => "over the size limit for copying".into(),
            Reason::OtherFilesystem => "on another filesystem".into(),
            Reason::ProtectedSeparately => "protected by its own root".into(),
            Reason::Home => "home directory: not covered".into(),
            Reason::Unreadable(e) => format!("unreadable: {e}"),
            Reason::BelowFloor => "copying it would go below the free-space floor".into(),
            Reason::CacheDirTag => "directory marked with CACHEDIR.TAG".into(),
            Reason::NoClone => "cannot be cloned, and automatic checkpoints do not copy".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Unprotected {
    pub path: Vec<u8>,
    pub reason: Reason,
}

#[derive(Default)]
pub struct ScanResult {
    /// Entries that differ from the history in a way a restore must undo.
    pub delta: Delta,
    /// Entries whose stat data or directory time changed but nothing else.
    pub refresh: Delta,
    pub added: u64,
    pub modified: u64,
    pub deleted: u64,
    pub unprotected: Vec<Unprotected>,
    /// Unprotected paths by reason key, all of them (`unprotected` is capped).
    pub unprotected_counts: BTreeMap<String, u64>,
    /// Files that kept changing while they were captured.
    pub unstable: Vec<Vec<u8>>,
    pub files: u64,
    pub refresh_bytes: u64,
    pub capture: CaptureStats,
}

pub struct Capture<'a> {
    pub store: &'a Store,
    pub rev: u64,
    /// Contents of paths just written by a restore: reused instead of captured.
    pub hints: &'a HashMap<Vec<u8>, Entry>,
    /// Bytes that copying may add before free space reaches the floor.
    pub copy_budget: u64,
    /// Store only what can be cloned.
    pub clone_only: bool,
    /// False: compare with the history but store nothing; changed files are `DIRTY`.
    pub capturing: bool,
}

pub struct ScanOpts<'a> {
    pub root: &'a Root,
    pub excludes: &'a Excludes,
    pub max_copy_size: u64,
    pub scan_start: (i64, u32),
    /// A restore did not finish, so its temporary files may still be there.
    pub interrupted: bool,
}

struct Scanner<'a, 'b> {
    o: &'a ScanOpts<'a>,
    head: &'a mut State,
    cap: Option<Capture<'b>>,
    seq: u64,
    root_dev: u64,
    links: HashMap<(u64, u64), (Vec<u8>, Entry)>,
    intern: Interner,
    out: ScanResult,
    root_abs: Vec<u8>,
}

/// Compare the tree under `root_fd` with `head`; the caller applies the returned delta.
/// Without `cap` nothing is stored and changed files are `DIRTY`.
pub fn scan(o: &ScanOpts, root_fd: RawFd, head: &mut State, cap: Option<Capture>) -> Result<ScanResult> {
    let st = sys::fstat(root_fd)?;
    let mut s = Scanner {
        o,
        head,
        cap,
        seq: 0,
        root_dev: st.st_dev as u64,
        links: HashMap::new(),
        intern: Interner::default(),
        out: ScanResult::default(),
        root_abs: o.root.path.as_os_str().as_encoded_bytes().to_vec(),
    };
    for e in s.head.values_mut() {
        e.seen = false;
    }
    s.visit_root(root_fd, &st)?;
    s.finish();
    Ok(s.out)
}

fn join(rel: &[u8], name: &[u8]) -> Vec<u8> {
    if rel.is_empty() {
        name.to_vec()
    } else {
        let mut v = rel.to_vec();
        v.push(b'/');
        v.extend_from_slice(name);
        v
    }
}

/// Whether the content cannot have changed between two looks at an open file.
fn unchanged(a: &Stat, b: &Stat) -> bool {
    a.st_size == b.st_size && mtime_of(a) == mtime_of(b) && ctime_of(a) == ctime_of(b)
}

fn mtime_of(st: &Stat) -> (i64, u32) {
    (st.st_mtime, st.st_mtime_nsec as u32)
}
fn ctime_of(st: &Stat) -> (i64, u32) {
    (st.st_ctime, st.st_ctime_nsec as u32)
}

impl Scanner<'_, '_> {
    fn note(&mut self, path: &[u8], reason: Reason) {
        *self.out.unprotected_counts.entry(reason.key()).or_default() += 1;
        if self.out.unprotected.len() < REPORT_LIMIT {
            self.out.unprotected.push(Unprotected { path: path.to_vec(), reason });
        }
    }

    fn abs(&self, rel: &[u8]) -> Vec<u8> {
        let mut a = self.root_abs.clone();
        if !rel.is_empty() {
            if a.last() != Some(&b'/') {
                a.push(b'/');
            }
            a.extend_from_slice(rel);
        }
        a
    }

    /// Keep what the history says about a subtree we could not read.
    fn keep_subtree(&mut self, rel: &[u8]) {
        let mut prefix = rel.to_vec();
        if !rel.is_empty() {
            prefix.push(b'/');
        }
        for (_, e) in self.head.range_mut(prefix.clone()..).take_while(|(k, _)| k.starts_with(&prefix)) {
            e.seen = true;
        }
    }

    fn racy(&self, st: &Stat) -> bool {
        let limit = self.o.scan_start.0 - RACY_WINDOW_SECS;
        mtime_of(st).0 >= limit || ctime_of(st).0 >= limit
    }

    fn record(&mut self, rel: &[u8], mut e: Entry) {
        e.seen = true;
        let old = self.head.get(rel);
        match old {
            None => {
                self.out.added += 1;
                self.out.delta.push((rel.to_vec(), Some(e)));
            }
            Some(o) if !o.same_as(&e, false) => {
                self.out.modified += 1;
                self.out.delta.push((rel.to_vec(), Some(e)));
            }
            Some(o) => {
                let stat_same = o.ino == e.ino && o.ctime == e.ctime && o.racy == e.racy;
                if !o.same_as(&e, true) || !stat_same {
                    if o.size >= 1 << 20 {
                        self.out.refresh_bytes += o.size;
                    }
                    self.out.refresh.push((rel.to_vec(), Some(e)));
                }
            }
        }
        if let Some(o) = self.head.get_mut(rel) {
            o.seen = true;
        }
    }

    fn finish(&mut self) {
        for (p, e) in self.head.iter() {
            if !e.seen {
                self.out.deleted += 1;
                self.out.delta.push((p.clone(), None));
            }
        }
        self.out.delta.sort_by(|a, b| a.0.cmp(&b.0));
        // a hard link kept without a new capture takes the content when its primary leaves
        let orphans: Delta = self
            .head
            .iter()
            .filter(|(p, e)| e.seen && self.out.delta.binary_search_by(|d| d.0.cmp(p)).is_err())
            .filter_map(|(p, e)| {
                let primary = self.head.get(e.link.as_deref()?).filter(|o| !o.seen)?;
                Some((p.clone(), Some(Entry { link: None, blob: primary.blob, ..e.clone() })))
            })
            .collect();
        if !orphans.is_empty() {
            self.out.modified += orphans.len() as u64;
            self.out.delta.extend(orphans);
            self.out.delta.sort_by(|a, b| a.0.cmp(&b.0));
        }
        self.out.refresh.sort_by(|a, b| a.0.cmp(&b.0));
    }

    fn xattrs_fd(&mut self, fd: RawFd) -> Option<Xattrs> {
        let names = sys::flistxattr(fd).ok()?;
        let mut v = vec![];
        for n in names {
            if let Ok(val) = sys::fgetxattr(fd, &n) {
                v.push((n, val));
            }
        }
        v.sort();
        (!v.is_empty()).then(|| self.intern.get(v))
    }

    fn xattrs_link(&mut self, dir: RawFd, name: &[u8]) -> Option<Xattrs> {
        let names = sys::llistxattr_at(dir, name).ok()?;
        let mut v = vec![];
        for n in names {
            if let Ok(val) = sys::lgetxattr_at(dir, name, &n) {
                v.push((n, val));
            }
        }
        v.sort();
        (!v.is_empty()).then(|| self.intern.get(v))
    }

    fn base_entry(&self, kind: Kind, st: &Stat) -> Entry {
        let mut e = Entry::empty_dir();
        e.kind = kind;
        e.mode = st.st_mode & 0o7777;
        e.uid = st.st_uid;
        e.gid = st.st_gid;
        e.mtime = mtime_of(st);
        e.ino = st.st_ino as u64;
        e.ctime = ctime_of(st);
        e
    }

    fn visit_root(&mut self, root_fd: RawFd, st: &Stat) -> Result<()> {
        let mut e = self.base_entry(Kind::Dir, st);
        e.xattrs = self.xattrs_fd(root_fd);
        self.record(b"", e);
        let dup = sys::openat(root_fd, b".", libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        self.scan_dir(&dup, b"")
    }

    fn scan_dir(&mut self, dir: &OwnedFd, rel: &[u8]) -> Result<()> {
        let mut names = match sys::readdir(dir.as_raw_fd()) {
            Ok(n) => n,
            Err(e) => {
                self.note(rel, Reason::Unreadable(e.to_string()));
                self.keep_subtree(rel);
                return Ok(());
            }
        };
        names.sort();
        for name in names {
            let child = join(rel, &name);
            if failpoint::enabled() {
                failpoint::hit("scan.entry");
            }
            self.visit(dir.as_raw_fd(), &name, &child)?;
        }
        Ok(())
    }

    fn visit(&mut self, dir: RawFd, name: &[u8], rel: &[u8]) -> Result<()> {
        if self.o.interrupted && is_temp_name(name) {
            // left behind by a restore that was interrupted: not user data
            if self.cap.as_ref().is_some_and(|c| c.capturing) {
                if let Ok(st) = sys::fstatat(dir, name) {
                    let _ = sys::unlinkat(dir, name, sys::is_dir(&st));
                }
            }
            return Ok(());
        }
        let abs = self.abs(rel);
        if let Some(p) = self.o.excludes.matches(&abs, rel) {
            let p = p.to_string();
            self.note(rel, Reason::Excluded(p));
            return Ok(());
        }
        if self.o.root.nested.iter().any(|n| n.as_os_str().as_encoded_bytes() == abs.as_slice()) {
            self.note(rel, Reason::ProtectedSeparately);
            return Ok(());
        }
        if self.o.root.homes.iter().any(|h| h.as_os_str().as_encoded_bytes() == abs.as_slice()) {
            self.note(rel, Reason::Home);
            return Ok(());
        }
        let st = match sys::fstatat(dir, name) {
            Ok(s) => s,
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
            Err(e) => {
                self.note(rel, Reason::Unreadable(e.to_string()));
                self.keep_one(rel);
                return Ok(());
            }
        };
        match st.st_mode & libc::S_IFMT {
            libc::S_IFDIR => self.visit_dir(dir, name, rel, &st),
            libc::S_IFREG => self.visit_file(dir, name, rel, &st),
            libc::S_IFLNK => {
                self.visit_symlink(dir, name, rel, &st);
                Ok(())
            }
            t => {
                let kind = match t {
                    libc::S_IFSOCK => "socket",
                    libc::S_IFIFO => "fifo",
                    libc::S_IFCHR => "character device",
                    _ => "block device",
                };
                self.note(rel, Reason::Special(kind));
                Ok(())
            }
        }
    }

    fn keep_one(&mut self, rel: &[u8]) {
        if let Some(o) = self.head.get_mut(rel) {
            o.seen = true;
        }
        self.keep_subtree(rel);
    }

    fn visit_dir(&mut self, dir: RawFd, name: &[u8], rel: &[u8], st: &Stat) -> Result<()> {
        let fd = match sys::open_for_capture(dir, name, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW, st.st_uid) {
            Ok(fd) => fd,
            Err(e) => {
                self.note(rel, Reason::Unreadable(e.to_string()));
                self.keep_one(rel);
                return Ok(());
            }
        };
        if has_cachedir_tag(fd.as_raw_fd()) {
            self.note(rel, Reason::CacheDirTag);
            return Ok(());
        }
        let mut e = self.base_entry(Kind::Dir, st);
        match self.head.get(rel) {
            Some(o) if o.kind == Kind::Dir && o.ino == e.ino && o.ctime == e.ctime && o.mtime == e.mtime => e.xattrs = o.xattrs.clone(),
            _ => e.xattrs = self.xattrs_fd(fd.as_raw_fd()),
        }
        self.record(rel, e);
        if st.st_dev as u64 != self.root_dev {
            self.note(rel, Reason::OtherFilesystem);
            return Ok(());
        }
        self.scan_dir(&fd, rel)
    }

    fn visit_symlink(&mut self, dir: RawFd, name: &[u8], rel: &[u8], st: &Stat) {
        let mut e = self.base_entry(Kind::Symlink, st);
        if let Some(o) = self.head.get(rel) {
            if o.kind == Kind::Symlink && o.ino == e.ino && o.ctime == e.ctime && o.mtime == e.mtime && !o.racy {
                let o = o.clone();
                self.record(rel, o);
                return;
            }
        }
        match sys::readlinkat(dir, name) {
            Ok(t) => e.target = Some(t.into()),
            Err(err) => {
                self.note(rel, Reason::Unreadable(err.to_string()));
                self.keep_one(rel);
                return;
            }
        }
        e.xattrs = self.xattrs_link(dir, name);
        e.racy = self.racy(st);
        e.size = 0;
        self.record(rel, e);
    }

    fn visit_file(&mut self, dir: RawFd, name: &[u8], rel: &[u8], st: &Stat) -> Result<()> {
        self.out.files += 1;
        let key = (st.st_dev as u64, st.st_ino as u64);
        if st.st_nlink > 1 {
            if let Some((primary, pe)) = self.links.get(&key) {
                let mut e = pe.clone();
                e.link = Some(primary.clone().into());
                e.blob = 0;
                self.record(rel, e);
                return Ok(());
            }
        }
        let old = self.head.get(rel).cloned();
        let same_stat = |o: &Entry| {
            o.kind == Kind::File
                && o.ino == st.st_ino as u64
                && o.ctime == ctime_of(st)
                && o.mtime == mtime_of(st)
                && o.size == st.st_size as u64
                && o.mode == st.st_mode & 0o7777
                && o.uid == st.st_uid
                && o.gid == st.st_gid
                && !o.racy
                && o.link.is_none()
        };
        if let Some(o) = old.as_ref().filter(|o| same_stat(o)) {
            let o = o.clone();
            if st.st_nlink > 1 {
                self.links.insert(key, (rel.to_vec(), o.clone()));
            }
            self.record(rel, o);
            return Ok(());
        }
        let Some(mut e) = self.capture_file(dir, name, rel, st, old.as_ref())? else { return Ok(()) };
        e.link = None;
        if st.st_nlink > 1 {
            self.links.insert(key, (rel.to_vec(), e.clone()));
        }
        self.record(rel, e);
        Ok(())
    }

    /// Read a file's metadata and, when a store is attached, its content.
    /// `None`: the file was skipped (reason noted) and its history kept.
    fn capture_file(&mut self, dir: RawFd, name: &[u8], rel: &[u8], lst: &Stat, old: Option<&Entry>) -> Result<Option<Entry>> {
        let mut last = None;
        for attempt in 0..CAPTURE_ATTEMPTS {
            let fd = match sys::open_for_capture(dir, name, libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NOATIME | libc::O_NONBLOCK, lst.st_uid)
                .or_else(|e| {
                    if e.raw_os_error() == Some(libc::EPERM) {
                        sys::open_for_capture(dir, name, libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK, lst.st_uid)
                    } else {
                        Err(e)
                    }
                }) {
                Ok(fd) => fd,
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
                Err(e) => {
                    self.note(rel, Reason::Unreadable(e.to_string()));
                    self.keep_one(rel);
                    return Ok(None);
                }
            };
            let st1 = sys::fstat(fd.as_raw_fd())?;
            if !sys::is_reg(&st1) || st1.st_ino != lst.st_ino {
                // replaced between the stat and the open: look again
                if attempt + 1 == CAPTURE_ATTEMPTS {
                    break;
                }
                continue;
            }
            let mut e = self.base_entry(Kind::File, &st1);
            e.size = st1.st_size as u64;
            e.xattrs = self.xattrs_fd(fd.as_raw_fd());
            e.racy = self.racy(&st1);
            let size = e.size;
            if size > 0 {
                failpoint::hit("capture.before_content");
                match self.content(fd.as_raw_fd(), &st1, rel, old) {
                    Ok(Content::Blob(b)) => e.blob = b,
                    Ok(Content::Skipped(r)) => {
                        self.note(rel, r);
                        self.keep_one(rel);
                        return Ok(None);
                    }
                    // a file cut short while it is copied: look again
                    Err(_) if !unchanged(&st1, &sys::fstat(fd.as_raw_fd())?) => continue,
                    Err(e) => return Err(e),
                }
            }
            if unchanged(&st1, &sys::fstat(fd.as_raw_fd())?) {
                return Ok(Some(e));
            }
            // changed while we read it: whatever was captured may be torn
            e.racy = true;
            last = Some(e);
        }
        match last {
            Some(mut e) => {
                self.out.unstable.push(rel.to_vec());
                e.racy = true;
                Ok(Some(e))
            }
            None => {
                self.note(rel, Reason::Unreadable("kept changing or was replaced while being read".into()));
                self.keep_one(rel);
                Ok(None)
            }
        }
    }

    fn content(&mut self, fd: RawFd, st: &Stat, rel: &[u8], old: Option<&Entry>) -> Result<Content> {
        let Some(cap) = self.cap.as_mut() else { return Ok(Content::Blob(DIRTY)) };
        let size = st.st_size as u64;
        let capturing = cap.capturing;
        if let Some(h) = cap.hints.get(rel) {
            if h.blob != 0 && h.size == size && h.mtime == mtime_of(st) && h.mode == st.st_mode & 0o7777 && h.uid == st.st_uid && h.gid == st.st_gid {
                // the fields can match while the bytes differ (same length, mtime put back)
                if let Ok(b) = cap.store.open_blob(h.blob) {
                    if sys::same_content(fd, b.as_raw_fd(), size)? {
                        return Ok(Content::Blob(h.blob));
                    }
                }
            }
        }
        if let Some(o) = old {
            if o.kind == Kind::File && o.blob != 0 && o.size == size {
                if let Ok(b) = cap.store.open_blob(o.blob) {
                    if sys::same_content(fd, b.as_raw_fd(), size)? {
                        return Ok(Content::Blob(o.blob));
                    }
                }
            }
        }
        if !capturing {
            return Ok(Content::Blob(DIRTY));
        }
        self.seq += 1;
        let max = if self.o.max_copy_size > 0 { self.o.max_copy_size } else { u64::MAX };
        let clone_only = cap.clone_only;
        let limit = if clone_only { 0 } else { max.min(cap.copy_budget) };
        let before = self.out.capture.copied_bytes;
        let id = cap.store.capture_blob(fd, st, cap.rev, self.seq, limit, &mut self.out.capture).map_err(|mut e| {
            e.msg = format!("capture {}: {}", display_path(rel), e.msg);
            e
        })?;
        let Some(id) = id else {
            let why = match () {
                () if clone_only => Reason::NoClone,
                () if size > max => Reason::TooLarge(size),
                () => Reason::BelowFloor,
            };
            return Ok(Content::Skipped(why));
        };
        cap.copy_budget -= self.out.capture.copied_bytes - before;
        Ok(Content::Blob(id))
    }
}

enum Content {
    Blob(u64),
    Skipped(Reason),
}

fn has_cachedir_tag(dir: RawFd) -> bool {
    let Ok(fd) = sys::openat(dir, b"CACHEDIR.TAG", libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK, 0) else { return false };
    let mut buf = [0u8; 43];
    // SAFETY: buf is valid for its length.
    let n = unsafe { libc::pread(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
    n == buf.len() as isize && buf == CACHEDIR_SIGNATURE[..43]
}

#[cfg(test)]
mod tests {
    use super::is_temp_name;

    #[test]
    fn only_names_a_restore_makes_are_temporary() {
        assert!(is_temp_name(b".stateguard-tmp-123-4"));
        assert!(!is_temp_name(b".stateguard-tmp-notes"));
        assert!(!is_temp_name(b".stateguard-tmp-1-2-3"));
        assert!(!is_temp_name(b".stateguard-tmp-"));
    }
}
