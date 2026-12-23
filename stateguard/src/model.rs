//! What a revision records: one `Entry` per path, the `State` of a whole tree,
//! and the manifests that carry them.

use crate::codec::{seal, unseal, Dec, Enc};
use crate::error::{Error, Result};
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dir,
    File,
    Symlink,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Dir => "dir",
            Kind::File => "file",
            Kind::Symlink => "symlink",
        }
    }
    fn code(self) -> u8 {
        match self {
            Kind::Dir => 1,
            Kind::File => 2,
            Kind::Symlink => 3,
        }
    }
    fn from_code(c: u8) -> Result<Kind> {
        match c {
            1 => Ok(Kind::Dir),
            2 => Ok(Kind::File),
            3 => Ok(Kind::Symlink),
            _ => Err(Error::corrupt(format!("unknown entry type {c}"))),
        }
    }
}

pub type Xattrs = Rc<Vec<(Vec<u8>, Vec<u8>)>>;

/// A blob id: the revision that stored it and a sequence number within it.
pub fn blob_id(rev: u64, seq: u64) -> u64 {
    (rev << 32) | seq
}
pub fn blob_rev(id: u64) -> u64 {
    id >> 32
}
pub fn blob_seq(id: u64) -> u64 {
    id & 0xffff_ffff
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub kind: Kind,
    /// Permission and setuid/setgid/sticky bits.
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub mtime: (i64, u32),
    /// Size of a file's content; 0 for the other types.
    pub size: u64,
    /// Content of a non-empty regular file; 0 for none.
    pub blob: u64,
    pub target: Option<Box<[u8]>>,
    /// For a hard link: the path of the first link of the same inode.
    pub link: Option<Box<[u8]>>,
    pub xattrs: Option<Xattrs>,
    // What the live inode looked like when it was captured, to tell cheaply
    // whether it changed.
    pub ino: u64,
    pub ctime: (i64, u32),
    /// Modified so close to the scan that the stat data cannot be trusted.
    pub racy: bool,
    /// Scratch flag for the scan; never stored.
    pub seen: bool,
}

impl Entry {
    pub fn empty_dir() -> Entry {
        Entry {
            kind: Kind::Dir,
            mode: 0o755,
            uid: 0,
            gid: 0,
            mtime: (0, 0),
            size: 0,
            blob: 0,
            target: None,
            link: None,
            xattrs: None,
            ino: 0,
            ctime: (0, 0),
            racy: false,
            seen: false,
        }
    }

    pub fn xattr_list(&self) -> &[(Vec<u8>, Vec<u8>)] {
        self.xattrs.as_ref().map_or(&[], |x| x.as_slice())
    }

    /// Everything a restore must put back, ignoring the stat cache. The
    /// modification time of a directory counts only when `dir_mtime` is set.
    pub fn same_as(&self, o: &Entry, dir_mtime: bool) -> bool {
        self.same_but_blob(o, dir_mtime) && self.blob == o.blob
    }

    /// `same_as`, except that the content ids may differ.
    pub fn same_but_blob(&self, o: &Entry, dir_mtime: bool) -> bool {
        self.kind == o.kind
            && self.mode == o.mode
            && self.uid == o.uid
            && self.gid == o.gid
            && (self.kind == Kind::Dir && !dir_mtime || self.mtime == o.mtime)
            && self.size == o.size
            && self.target == o.target
            && self.link == o.link
            && self.xattr_list() == o.xattr_list()
    }

    /// Which aspects differ, for reports.
    pub fn differences(&self, o: &Entry) -> Vec<&'static str> {
        let mut d = vec![];
        if self.kind != o.kind {
            d.push("type");
            return d;
        }
        if self.blob != o.blob || self.size != o.size {
            d.push("content");
        }
        if self.target != o.target {
            d.push("target");
        }
        if self.link != o.link {
            d.push("link");
        }
        if self.mode != o.mode {
            d.push("mode");
        }
        if self.uid != o.uid || self.gid != o.gid {
            d.push("owner");
        }
        if self.kind != Kind::Dir && self.mtime != o.mtime {
            d.push("mtime");
        }
        if self.xattr_list() != o.xattr_list() {
            d.push("xattr");
        }
        d
    }

    fn encode(&self, e: &mut Enc) {
        e.u8(self.kind.code());
        let flags =
            u8::from(self.racy) | u8::from(self.target.is_some()) << 1 | u8::from(self.link.is_some()) << 2 | u8::from(self.xattrs.is_some()) << 3;
        e.u8(flags);
        e.var(u64::from(self.mode));
        e.var(u64::from(self.uid));
        e.var(u64::from(self.gid));
        e.int(self.mtime.0);
        e.var(u64::from(self.mtime.1));
        e.var(self.size);
        e.var(self.blob);
        e.var(self.ino);
        e.int(self.ctime.0);
        e.var(u64::from(self.ctime.1));
        if let Some(t) = &self.target {
            e.bytes(t);
        }
        if let Some(l) = &self.link {
            e.bytes(l);
        }
        if let Some(x) = &self.xattrs {
            e.var(x.len() as u64);
            for (k, v) in x.iter() {
                e.bytes(k);
                e.bytes(v);
            }
        }
    }

    fn decode(d: &mut Dec, intern: &mut Interner) -> Result<Entry> {
        let kind = Kind::from_code(d.u8()?)?;
        let flags = d.u8()?;
        let mut e = Entry::empty_dir();
        e.kind = kind;
        e.racy = flags & 1 != 0;
        e.mode = d.var()? as u32;
        e.uid = d.var()? as u32;
        e.gid = d.var()? as u32;
        e.mtime = (d.int()?, d.var()? as u32);
        e.size = d.var()?;
        e.blob = d.var()?;
        e.ino = d.var()?;
        e.ctime = (d.int()?, d.var()? as u32);
        if flags & 2 != 0 {
            e.target = Some(d.bytes()?.into());
        }
        if flags & 4 != 0 {
            e.link = Some(d.bytes()?.into());
        }
        if flags & 8 != 0 {
            let n = d.var()? as usize;
            let mut v = Vec::with_capacity(n.min(1024));
            for _ in 0..n {
                v.push((d.bytes()?.to_vec(), d.bytes()?.to_vec()));
            }
            e.xattrs = Some(intern.get(v));
        }
        Ok(e)
    }
}

/// Shares identical attribute sets (every file on a labelled system carries
/// the same few) so a million entries do not hold a million copies.
#[derive(Default)]
pub struct Interner(std::collections::HashMap<XattrList, Xattrs>);

type XattrList = Vec<(Vec<u8>, Vec<u8>)>;

impl Interner {
    pub fn get(&mut self, v: Vec<(Vec<u8>, Vec<u8>)>) -> Xattrs {
        if let Some(x) = self.0.get(&v) {
            return x.clone();
        }
        let x = Rc::new(v.clone());
        self.0.insert(v, x.clone());
        x
    }
}

/// All entries of a tree, by path relative to its root. The root itself is the
/// empty path. Sorted bytewise, so a directory's descendants are contiguous.
pub type State = BTreeMap<Vec<u8>, Entry>;

/// One path's change in a revision: the new entry, or `None` for a deletion.
pub type Delta = Vec<(Vec<u8>, Option<Entry>)>;

pub fn apply_delta(state: &mut State, delta: &Delta) {
    for (p, e) in delta {
        match e {
            Some(e) => {
                state.insert(p.clone(), e.clone());
            }
            None => {
                state.remove(p);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Added,
    Modified,
    Deleted,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Added => "added",
            Status::Modified => "modified",
            Status::Deleted => "deleted",
        }
    }
    pub fn letter(self) -> char {
        match self {
            Status::Added => 'A',
            Status::Modified => 'M',
            Status::Deleted => 'D',
        }
    }
}

pub struct Change<'a> {
    pub path: &'a [u8],
    pub status: Status,
    pub old: Option<&'a Entry>,
    pub new: Option<&'a Entry>,
}

impl Change<'_> {
    pub fn details(&self) -> Vec<&'static str> {
        match (self.old, self.new) {
            (Some(o), Some(n)) => n.differences(o),
            _ => vec![],
        }
    }
    pub fn kind(&self) -> Kind {
        self.new.or(self.old).map_or(Kind::File, |e| e.kind)
    }
}

/// Paths whose entries differ between `a` and `b`. A directory that differs
/// only in modification time is not a change.
pub fn diff_states<'a>(a: &'a State, b: &'a State) -> Vec<Change<'a>> {
    let mut out = vec![];
    let (mut ia, mut ib) = (a.iter().peekable(), b.iter().peekable());
    loop {
        match (ia.peek(), ib.peek()) {
            (None, None) => break,
            (Some(&(pa, ea)), None) => {
                out.push(Change { path: pa, status: Status::Deleted, old: Some(ea), new: None });
                ia.next();
            }
            (None, Some(&(pb, eb))) => {
                out.push(Change { path: pb, status: Status::Added, old: None, new: Some(eb) });
                ib.next();
            }
            (Some(&(pa, ea)), Some(&(pb, eb))) => match pa.cmp(pb) {
                std::cmp::Ordering::Less => {
                    out.push(Change { path: pa, status: Status::Deleted, old: Some(ea), new: None });
                    ia.next();
                }
                std::cmp::Ordering::Greater => {
                    out.push(Change { path: pb, status: Status::Added, old: None, new: Some(eb) });
                    ib.next();
                }
                std::cmp::Ordering::Equal => {
                    if !ea.same_as(eb, false) {
                        out.push(Change { path: pa, status: Status::Modified, old: Some(ea), new: Some(eb) });
                    }
                    ia.next();
                    ib.next();
                }
            },
        }
    }
    out
}

// ---- manifests ------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct RevInfo {
    pub rev: u64,
    pub time: (i64, u32),
    /// When the scan that produced the revision began; entries modified
    /// shortly before it are `racy`.
    pub scan_start: (i64, u32),
    pub label: String,
    pub who: String,
    pub uid: u32,
    pub added: u64,
    pub modified: u64,
    pub deleted: u64,
}

const REV_MAGIC: &[u8; 8] = b"SGREV001";
const SNAP_MAGIC: &[u8; 8] = b"SGSNP001";

pub fn encode_rev(info: &RevInfo, delta: &Delta) -> Vec<u8> {
    let mut e = Enc::new();
    e.var(info.rev);
    e.int(info.time.0);
    e.var(u64::from(info.time.1));
    e.int(info.scan_start.0);
    e.var(u64::from(info.scan_start.1));
    e.bytes(info.label.as_bytes());
    e.bytes(info.who.as_bytes());
    e.var(u64::from(info.uid));
    e.var(info.added);
    e.var(info.modified);
    e.var(info.deleted);
    e.var(delta.len() as u64);
    for (p, ent) in delta {
        e.bytes(p);
        match ent {
            Some(x) => {
                e.u8(1);
                x.encode(&mut e);
            }
            None => e.u8(0),
        }
    }
    seal(REV_MAGIC, &e.0)
}

pub fn decode_rev(data: &[u8], intern: &mut Interner) -> Result<(RevInfo, Delta)> {
    let body = unseal(REV_MAGIC, data, "revision")?;
    let mut d = Dec::new(body);
    let info = RevInfo {
        rev: d.var()?,
        time: (d.int()?, d.var()? as u32),
        scan_start: (d.int()?, d.var()? as u32),
        label: String::from_utf8_lossy(d.bytes()?).into_owned(),
        who: String::from_utf8_lossy(d.bytes()?).into_owned(),
        uid: d.var()? as u32,
        added: d.var()?,
        modified: d.var()?,
        deleted: d.var()?,
    };
    let n = d.var()? as usize;
    let mut delta = Vec::with_capacity(n.min(1 << 20));
    for _ in 0..n {
        let p = d.bytes()?.to_vec();
        let ent = match d.u8()? {
            1 => Some(Entry::decode(&mut d, intern)?),
            0 => None,
            x => return Err(Error::corrupt(format!("bad delta operation {x}"))),
        };
        delta.push((p, ent));
    }
    if !d.done() {
        return Err(Error::corrupt("trailing bytes in revision"));
    }
    Ok((info, delta))
}

pub fn encode_snap(rev: u64, state: &State) -> Vec<u8> {
    let mut e = Enc::new();
    e.var(rev);
    e.var(state.len() as u64);
    for (p, ent) in state {
        e.bytes(p);
        ent.encode(&mut e);
    }
    seal(SNAP_MAGIC, &e.0)
}

pub fn decode_snap(data: &[u8], intern: &mut Interner) -> Result<(u64, State)> {
    let body = unseal(SNAP_MAGIC, data, "snapshot")?;
    let mut d = Dec::new(body);
    let rev = d.var()?;
    let n = d.var()? as usize;
    let mut st = State::new();
    for _ in 0..n {
        let p = d.bytes()?.to_vec();
        let ent = Entry::decode(&mut d, intern)?;
        st.insert(p, ent);
    }
    if !d.done() {
        return Err(Error::corrupt("trailing bytes in snapshot"));
    }
    Ok((rev, st))
}

/// Every blob a state refers to.
pub fn blobs_of(state: &State) -> impl Iterator<Item = u64> + '_ {
    state.values().map(|e| e.blob).filter(|&b| b != 0)
}

/// Render a path for people: printable UTF-8 as is, everything else escaped.
pub fn display_path(p: &[u8]) -> String {
    let mut out = String::new();
    let mut rest = p;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                push_escaped(&mut out, s);
                break;
            }
            Err(e) => {
                let (good, bad) = rest.split_at(e.valid_up_to());
                push_escaped(&mut out, std::str::from_utf8(good).unwrap_or(""));
                let n = e.error_len().unwrap_or(bad.len());
                for b in &bad[..n] {
                    out.push_str(&format!("\\x{b:02x}"));
                }
                rest = &bad[n..];
            }
        }
    }
    out
}

fn push_escaped(out: &mut String, s: &str) {
    for c in s.chars() {
        if c == '\\' {
            out.push_str("\\\\");
        } else if c.is_control() {
            out.push_str(&format!("\\x{:02x}", c as u32));
        } else {
            out.push(c);
        }
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(blob: u64) -> Entry {
        let mut e = Entry::empty_dir();
        e.kind = Kind::File;
        e.blob = blob;
        e.size = 3;
        e.xattrs = Some(Rc::new(vec![(b"security.selinux".to_vec(), b"x:y\0".to_vec())]));
        e.target = None;
        e
    }

    #[test]
    fn manifest_roundtrip() {
        let info = RevInfo { rev: 7, label: "l\u{e9}".into(), who: "w".into(), added: 1, ..Default::default() };
        let delta: Delta = vec![(b"a".to_vec(), Some(file(5))), (b"b\xff".to_vec(), None)];
        let bytes = encode_rev(&info, &delta);
        let (i2, d2) = decode_rev(&bytes, &mut Interner::default()).unwrap();
        assert_eq!(i2.rev, 7);
        assert_eq!(i2.label, "l\u{e9}");
        assert_eq!(d2.len(), 2);
        assert!(d2[0].1.as_ref().unwrap().same_as(&file(5), true));
        assert!(d2[1].1.is_none());
        let mut st = State::new();
        apply_delta(&mut st, &delta);
        let snap = encode_snap(7, &st);
        let (r, s2) = decode_snap(&snap, &mut Interner::default()).unwrap();
        assert_eq!((r, s2.len()), (7, 1));
    }

    #[test]
    fn diff_ignores_directory_mtime() {
        let mut a = State::new();
        let mut b = State::new();
        a.insert(b"d".to_vec(), Entry::empty_dir());
        let mut d2 = Entry::empty_dir();
        d2.mtime = (5, 0);
        b.insert(b"d".to_vec(), d2);
        assert!(diff_states(&a, &b).is_empty());
        b.get_mut(b"d".as_slice()).unwrap().mode = 0o700;
        let c = diff_states(&a, &b);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].details(), ["mode"]);
        b.insert(b"e".to_vec(), file(1));
        a.insert(b"f".to_vec(), file(2));
        let s: Vec<_> = diff_states(&a, &b).iter().map(|c| c.status.letter()).collect();
        assert_eq!(s, ['M', 'A', 'D']);
    }

    #[test]
    fn display_escapes() {
        assert_eq!(display_path("ok \u{e9}".as_bytes()), "ok \u{e9}");
        assert_eq!(display_path(b"a\xffb\n"), "a\\xffb\\x0a");
    }
}
