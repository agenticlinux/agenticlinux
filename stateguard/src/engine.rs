//! The operations of one protected tree: checkpoint, log, diff, cat,
//! restore, undo, status, prune and verify.

use crate::apply::{self, make_plan, Plan};
use crate::config::{in_home, Config, Root};
use crate::deploy::Deployment;
use crate::error::{Error, Kind as ErrKind, Result};
use crate::failpoint;
use crate::glob::Excludes;
use crate::model::*;
use crate::scan::{self, Capture, ScanOpts, ScanResult, DIRTY as DIRTY_BLOB};
use crate::store::{PruneReport, Store};
use crate::sys;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;

/// Who is asking and with which file system identity the tree is accessed.
#[derive(Debug, Clone)]
pub struct Ctx {
    pub uid: u32,
    pub who: String,
    /// `Some` when a privileged service acts for a user: all access to the
    /// protected tree is checked by the kernel as this uid and gid.
    pub ids: Option<(u32, u32)>,
}

impl Ctx {
    pub fn local() -> Ctx {
        let uid = sys::getuid();
        Ctx { uid, who: user_name(uid), ids: None }
    }
}

pub fn user_name(uid: u32) -> String {
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    passwd
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            (f.len() > 2 && f[2].parse::<u32>().ok() == Some(uid)).then(|| f[0].to_string())
        })
        .next()
        .unwrap_or_else(|| format!("uid{uid}"))
}

pub struct Engine {
    pub root: Root,
    pub cfg: Config,
    pub store: Store,
    /// Set for a checkpoint nobody asked for, which does not copy by default.
    pub automatic: bool,
    /// The deployment the next revision belongs to, if not the booted one.
    pub tag: Option<Deployment>,
    /// Leave retention to a later command.
    pub defer_retention: bool,
}

/// What a tree last saw of the deployments, in `boot.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct BootRecord {
    /// The deployment that was booted.
    pub seen: Option<Deployment>,
    /// The digest of the deployment a checkpoint was taken on leaving.
    pub left: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Counts {
    pub added: u64,
    pub modified: u64,
    pub deleted: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CheckpointOut {
    pub root: String,
    /// The new revision, or null if nothing changed.
    pub revision: Option<u64>,
    pub head: u64,
    /// The oldest revision still kept, 0 if there is none.
    #[serde(default)]
    pub oldest: u64,
    pub changes: Counts,
    pub unprotected: u64,
    pub unstable: Vec<String>,
    pub cloned_files: u64,
    pub copied_files: u64,
    pub copied_bytes: u64,
    pub files: u64,
    pub notes: Vec<String>,
    pub seconds: f64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LogRow {
    pub revision: u64,
    pub time: String,
    pub time_unix: i64,
    pub label: String,
    pub who: String,
    pub added: u64,
    pub modified: u64,
    pub deleted: u64,
    #[serde(default)]
    pub deployment: Option<Deployment>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ChangeRow {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_hex: Option<String>,
    pub status: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub details: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DiffOut {
    pub root: String,
    pub from: u64,
    /// A revision number, or "live".
    pub to: serde_json::Value,
    pub changes: Vec<ChangeRow>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ActionOut {
    pub root: String,
    pub dry_run: bool,
    pub operation: String,
    pub revision: u64,
    /// The checkpoint taken before acting, if the live tree had changes.
    pub checkpoint_before: Option<u64>,
    /// The revision that records the result, if it changed anything.
    pub recorded: Option<u64>,
    pub removed: Vec<ChangeRow>,
    pub written: Vec<ChangeRow>,
    pub conflicts: Vec<ConflictRow>,
    pub errors: Vec<ConflictRow>,
    pub extracted_to: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ConflictRow {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UnprotectedRow {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RootStatus {
    /// False for a discovered home left out because of its filesystem.
    pub protected: bool,
    /// Set when `protected` is false: why, and how to opt in.
    pub not_protected_reason: Option<String>,
    pub path: String,
    pub owner: u32,
    pub store: String,
    pub filesystem: String,
    pub capture_method: String,
    pub revisions: u64,
    pub newest: Option<u64>,
    pub newest_time: Option<String>,
    pub oldest: Option<u64>,
    pub content_bytes: u64,
    pub content_allocated_bytes: u64,
    pub manifest_bytes: u64,
    pub free_bytes: u64,
    pub free_floor_bytes: u64,
    pub not_protected: BTreeMap<String, u64>,
    pub not_protected_examples: Vec<UnprotectedRow>,
    pub protected_by_other_roots: Vec<String>,
    pub last_scan: Option<String>,
    pub interrupted: Option<String>,
    /// Why automatic checkpoints leave this tree out, if they do.
    #[serde(default)]
    pub automatic_skip: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PruneOut {
    pub root: String,
    pub revisions_removed: u64,
    pub files_removed: u64,
    pub bytes_freed: u64,
    pub oldest: u64,
    pub newest: u64,
    pub reason: String,
}

impl PruneOut {
    fn add(&mut self, o: PruneOut) {
        self.revisions_removed += o.revisions_removed;
        self.files_removed += o.files_removed;
        self.bytes_freed += o.bytes_freed;
        self.oldest = o.oldest;
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct VerifyOut {
    pub root: String,
    pub ok: bool,
    pub revisions: u64,
    pub contents: u64,
    pub problems: Vec<String>,
}

pub fn iso_time(sec: i64) -> String {
    let days = sec.div_euclid(86400);
    let rem = sec.rem_euclid(86400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

pub fn change_row(c: &Change) -> ChangeRow {
    path_row(c.path, c.status.name(), c.kind().name(), c.details().iter().map(|s| (*s).to_string()).collect())
}

fn path_row(path: &[u8], status: &str, kind: &str, details: Vec<String>) -> ChangeRow {
    let valid = std::str::from_utf8(path).is_ok();
    ChangeRow { path: display_path(path), path_hex: (!valid).then(|| hex(path)), status: status.into(), kind: kind.into(), details }
}

fn under(path: &[u8], prefix: &[u8]) -> bool {
    prefix.is_empty() || path == prefix || (path.starts_with(prefix) && path.get(prefix.len()) == Some(&b'/'))
}

fn matches_any(path: &[u8], filters: &[Vec<u8>]) -> bool {
    filters.is_empty() || filters.iter().any(|f| under(path, f))
}

impl Engine {
    pub fn open(root: Root, cfg: Config, create: bool) -> Result<Engine> {
        let store = if Store::exists(&root.store) {
            let s = Store::open(&root.store)?;
            s.check_root(&root.path)?;
            s
        } else if create {
            Store::create(&root.store, &root.path)?
        } else {
            return Err(Error::not_found(format!("{} has no history yet; run `stateguard checkpoint` first", root.path.display())));
        };
        Ok(Engine { root, cfg, store, automatic: false, tag: None, defer_retention: false })
    }

    fn root_fd(&self) -> Result<std::os::fd::OwnedFd> {
        sys::open_path(self.root.path.as_os_str().as_encoded_bytes(), libc::O_RDONLY | libc::O_DIRECTORY)
            .map_err(|e| Error::new(ErrKind::Other, format!("cannot open {}: {e}", self.root.path.display())))
    }

    fn floor_and_avail(&self) -> Result<(u64, u64)> {
        let sp = sys::fs_space(self.store.raw_fd())?;
        Ok((self.cfg.floor(sp.total), sp.avail))
    }

    /// Keep free space above the floor by dropping the oldest revisions.
    /// Fails if even the newest revision alone does not leave room.
    fn ensure_space(&self, notes: &mut Vec<String>) -> Result<()> {
        let (floor, avail) = self.floor_and_avail()?;
        if avail >= floor {
            return Ok(());
        }
        let out = self.prune_for_space(floor - avail)?;
        notes.push(format!(
            "free space was {} MiB, below the floor of {} MiB: dropped {} old revision(s) and freed about {} MiB",
            avail >> 20,
            floor >> 20,
            out.revisions_removed,
            out.bytes_freed >> 20
        ));
        let (floor, avail) = self.floor_and_avail()?;
        if avail < floor {
            return Err(Error::new(
                ErrKind::NoSpace,
                format!(
                    "{}: only {} MiB free, below the floor of {} MiB, and the history is already down to its newest revision; nothing was recorded. Free some space or lower retention.min_free_*",
                    self.root.path.display(),
                    avail >> 20,
                    floor >> 20
                ),
            ));
        }
        Ok(())
    }

    // ---- checkpoint ------------------------------------------------------------

    pub fn checkpoint(&self, ctx: &Ctx, label: &str, force: bool) -> Result<CheckpointOut> {
        self.checkpoint_with(ctx, label, force, &HashMap::new()).map(|(o, _)| o)
    }

    /// Returns the output and the state of the tree as recorded (or as found,
    /// when nothing was worth a revision).
    pub fn checkpoint_with(&self, ctx: &Ctx, label: &str, force: bool, hints: &HashMap<Vec<u8>, Entry>) -> Result<(CheckpointOut, State)> {
        let t0 = std::time::Instant::now();
        let mut notes = vec![];
        if let Some(why) = self.automatic.then(|| self.automatic_skip()).flatten() {
            let head = self.store.head()?;
            notes.push(why);
            return Ok((self.summarize(&ScanResult::default(), head, notes, t0), State::new()));
        }
        self.ensure_space(&mut notes)?;
        let _w = self.store.lock_write()?;
        let interrupted = self.take_pending();
        notes.extend(interrupted.clone());
        let head = self.store.head()?;
        let mut intern = Interner::default();
        let mut state = self.store.state_at(head, &mut intern)?;
        let rev = head + 1;
        let scan_start = sys::now();
        let (floor, avail) = self.floor_and_avail()?;
        let clone_only = self.automatic && !self.cfg.automatic_copy;
        let cap = Capture { store: &self.store, rev, hints, copy_budget: avail.saturating_sub(floor), clone_only, capturing: true };
        let res = self.scan(ctx, &mut state, scan_start, interrupted.is_some(), cap)?;
        failpoint::hit("checkpoint.scanned");
        let changed = res.added + res.modified + res.deleted > 0;
        let mut out = self.summarize(&res, head, notes, t0);
        if !changed && !force {
            apply_delta(&mut state, &res.refresh);
            // Without a revision to carry them, refreshed entries are only kept by
            // rewriting the newest snapshot; worth it when re-reading them is not cheap.
            if (res.refresh_bytes >= (256 << 20) || res.refresh.len() >= 1000) && head > 0 {
                self.store.write_snapshot(head, &state)?;
            }
            self.write_scan_summary(&res)?;
            self.finish_pending();
            return Ok((out, state));
        }
        let mut delta = res.delta;
        delta.extend(res.refresh);
        delta.sort_by(|a, b| a.0.cmp(&b.0));
        let info = RevInfo {
            rev,
            time: sys::now(),
            scan_start,
            label: label.to_string(),
            who: ctx.who.clone(),
            uid: ctx.uid,
            added: res.added,
            modified: res.modified,
            deleted: res.deleted,
        };
        apply_delta(&mut state, &delta);
        if self.cfg.deployments {
            // before the revision exists, so that it never appears without its tag
            let booted = self.tag.clone().map_or_else(|| self.cfg.deployment().map(|s| s.booted), Ok);
            if let Err(e) = booted.and_then(|d| self.write_tags(&[rev], &d)) {
                out.notes.push(format!("revision {rev} is not tied to a deployment yet: {}", e.msg));
            }
        }
        self.store.commit(&info, &delta, &state, self.cfg.snapshot_every)?;
        out.revision = Some(rev);
        out.head = rev;
        self.finish_pending();
        // the revision exists by now: what fails from here on is only reported
        if let Err(e) = self.write_scan_summary_parts(&out, &res.unprotected, &res.unprotected_counts) {
            out.notes.push(format!("cannot write the scan summary: {}", e.msg));
        }
        drop(_w);
        if self.defer_retention {
            return Ok((out, state));
        }
        let mut n = vec![];
        if let Err(e) = self.apply_retention(&mut n) {
            out.notes.push(format!("retention: {}", e.msg));
        }
        out.notes.extend(n);
        out.oldest = self.oldest();
        Ok((out, state))
    }

    fn oldest(&self) -> u64 {
        self.store.revisions().ok().and_then(|r| r.first().copied()).unwrap_or(0)
    }

    /// Compare the live tree with `state`, with the file system rights of `ctx`.
    fn scan(&self, ctx: &Ctx, state: &mut State, scan_start: (i64, u32), interrupted: bool, cap: Capture) -> Result<ScanResult> {
        let excludes = Excludes::new(&self.root.exclude);
        let opts = ScanOpts { root: &self.root, excludes: &excludes, max_copy_size: self.cfg.max_file_size, scan_start, interrupted };
        let rfd = self.root_fd()?;
        sys::live_scope(ctx.ids, || scan::scan(&opts, rfd.as_raw_fd(), state, Some(cap)))
    }

    fn summarize(&self, res: &ScanResult, head: u64, notes: Vec<String>, t0: std::time::Instant) -> CheckpointOut {
        CheckpointOut {
            root: self.root.path.display().to_string(),
            revision: None,
            head,
            oldest: self.oldest(),
            changes: Counts { added: res.added, modified: res.modified, deleted: res.deleted },
            unprotected: res.unprotected_counts.values().sum(),
            unstable: res.unstable.iter().map(|p| display_path(p)).collect(),
            cloned_files: res.capture.cloned_files,
            copied_files: res.capture.copied_files,
            copied_bytes: res.capture.copied_bytes,
            files: res.files,
            notes,
            seconds: t0.elapsed().as_secs_f64(),
        }
    }

    fn write_scan_summary(&self, res: &ScanResult) -> Result<()> {
        self.write_scan_summary_parts(&self.summarize(res, 0, vec![], std::time::Instant::now()), &res.unprotected, &res.unprotected_counts)
    }

    fn write_scan_summary_parts(&self, out: &CheckpointOut, rows: &[scan::Unprotected], counts: &BTreeMap<String, u64>) -> Result<()> {
        #[derive(Serialize)]
        struct S<'a> {
            time: String,
            files: u64,
            counts: &'a BTreeMap<String, u64>,
            examples: Vec<UnprotectedRow>,
            cloned_files: u64,
            copied_files: u64,
            copied_bytes: u64,
        }
        let ex = rows.iter().take(200).map(|u| UnprotectedRow { path: display_path(&u.path), reason: u.reason.key() }).collect();
        let s = S {
            time: iso_time(sys::now().0),
            files: out.files,
            counts,
            examples: ex,
            cloned_files: out.cloned_files,
            copied_files: out.copied_files,
            copied_bytes: out.copied_bytes,
        };
        self.write_json("last-scan.json", &s)
    }

    fn write_json(&self, name: &str, value: &impl Serialize) -> Result<()> {
        let data = serde_json::to_vec(value).map_err(|e| Error::other(e.to_string()))?;
        self.store.write_file(name, &data)
    }

    // ---- interrupted operations --------------------------------------------------

    fn pending_path(&self) -> std::path::PathBuf {
        self.store.dir.join("pending")
    }

    fn begin_pending(&self, what: &str) -> Result<()> {
        self.store.write_file("pending", what.as_bytes())
    }

    fn take_pending(&self) -> Option<String> {
        std::fs::read_to_string(self.pending_path())
            .ok()
            .map(|s| format!("an earlier {s} did not finish; the tree was recorded as found (re-run the command to complete it)"))
    }

    fn finish_pending(&self) {
        let _ = std::fs::remove_file(self.pending_path());
    }

    // ---- reading history -----------------------------------------------------------

    pub fn parse_rev(&self, s: &str) -> Result<u64> {
        let head = self.store.head()?;
        let first = self.store.first()?;
        let n = if s == "head" || s == "latest" || s == "@" {
            head
        } else if let Some(k) = s.strip_prefix("head~").or_else(|| s.strip_prefix("@~")) {
            let k: usize = k.parse().map_err(|_| Error::usage(format!("bad revision {s:?}")))?;
            let kept = self.store.revisions()?;
            *kept.iter().rev().nth(k).ok_or_else(|| Error::not_found(format!("revision {s} does not exist")))?
        } else {
            s.parse().map_err(|_| Error::usage(format!("bad revision {s:?}: use a number, head, or head~N")))?
        };
        if n < first || n > head || n == 0 || self.store.dropped()?.contains(&n) {
            return Err(Error::not_found(if head == 0 {
                "there are no revisions yet".to_string()
            } else {
                format!("revision {n} does not exist (available: {first} to {head})")
            }));
        }
        Ok(n)
    }

    pub fn log(&self, filters: &[Vec<u8>], limit: Option<usize>) -> Result<Vec<LogRow>> {
        let _r = self.store.lock_read()?;
        let mut rows = vec![];
        let mut intern = Interner::default();
        let tags = self.tags().unwrap_or_default();
        let kept = self.store.revisions()?;
        for (i, &n) in kept.iter().enumerate().rev() {
            if limit.is_some_and(|l| rows.len() >= l) {
                break;
            }
            let (info, delta) = self.store.read_rev(n, &mut intern)?;
            if !filters.is_empty() {
                let touches = |d: &Delta| d.iter().any(|(p, _)| matches_any(p, filters));
                let mut touched = touches(&delta);
                // changes made in removed revisions show in the next one kept
                for m in i.checked_sub(1).map_or(n, |p| kept[p] + 1)..n {
                    touched = touched || touches(&self.store.read_rev(m, &mut intern)?.1);
                }
                if !touched {
                    continue;
                }
            }
            rows.push(LogRow {
                revision: n,
                time: iso_time(info.time.0),
                time_unix: info.time.0,
                label: info.label,
                who: info.who,
                added: info.added,
                modified: info.modified,
                deleted: info.deleted,
                deployment: tags.get(&n).cloned(),
            });
        }
        Ok(rows)
    }

    /// The tree as it is now, relative to `head` (entries that differ from
    /// the history have content `DIRTY`).
    fn live_view(&self, ctx: &Ctx, head: u64, intern: &mut Interner) -> Result<(State, State)> {
        let hs = self.store.state_at(head, intern)?;
        let mut work = hs.clone();
        let hints = HashMap::new();
        let cap = Capture { store: &self.store, rev: 0, hints: &hints, copy_budget: 0, clone_only: false, capturing: false };
        let res = self.scan(ctx, &mut work, sys::now(), self.pending_path().exists(), cap)?;
        let mut live = hs.clone();
        apply_delta(&mut live, &res.delta);
        apply_delta(&mut live, &res.refresh);
        Ok((hs, live))
    }

    pub fn diff(&self, ctx: &Ctx, a: Option<u64>, b: Option<u64>, filters: &[Vec<u8>]) -> Result<DiffOut> {
        let _r = self.store.lock_read()?;
        let mut intern = Interner::default();
        let head = self.store.head()?;
        if head == 0 {
            return Err(Error::not_found("there are no revisions yet"));
        }
        let (from, to, sa, sb) = match (a, b) {
            (None, _) => {
                let (hs, live) = self.live_view(ctx, head, &mut intern)?;
                (head, "live".into(), hs, live)
            }
            (Some(a), None) => {
                let (hs, live) = self.live_view(ctx, head, &mut intern)?;
                if a == head {
                    (a, "live".into(), hs, live)
                } else {
                    (a, "live".into(), self.store.state_at(a, &mut intern)?, live)
                }
            }
            (Some(a), Some(b)) => (a, serde_json::Value::from(b), self.store.state_at(a, &mut intern)?, self.store.state_at(b, &mut intern)?),
        };
        let changes = diff_states(&sa, &sb).iter().filter(|c| matches_any(c.path, filters)).map(change_row).collect();
        Ok(DiffOut { root: self.root.path.display().to_string(), from, to, changes })
    }

    /// Write a file of a revision to `out`; `may_access(entry, bit)` (4 read, 1 search)
    /// is asked about every parent directory and the file.
    pub fn cat(&self, rev: u64, path: &[u8], out: &mut dyn Write, may_access: &dyn Fn(&Entry, u32) -> bool) -> Result<()> {
        let _r = self.store.lock_read()?;
        let st = self.store.state_at(rev, &mut Interner::default())?;
        let e = st.get(path).ok_or_else(|| Error::not_found(format!("{} does not exist in revision {rev}", display_path(path))))?;
        let mut ancestors = std::iter::once(0).chain(path.iter().enumerate().filter(|(_, &c)| c == b'/').map(|(i, _)| i));
        let searchable = ancestors.all(|i| st.get(&path[..i]).is_none_or(|d| may_access(d, 0o1)));
        if !searchable || !may_access(e, 0o4) {
            return Err(Error::denied(format!("{}: permission denied", display_path(path))));
        }
        match e.kind {
            Kind::Dir => return Err(Error::usage(format!("{} is a directory", display_path(path)))),
            Kind::Symlink => {
                out.write_all(e.target.as_deref().unwrap_or(b""))?;
                out.write_all(b"\n")?;
            }
            Kind::File => {
                let src = e.link.as_deref().and_then(|p| st.get(p)).unwrap_or(e);
                if src.blob != 0 {
                    let fd = self.store.open_blob(src.blob)?;
                    let mut f = std::fs::File::from(fd);
                    std::io::copy(&mut f, out)?;
                }
            }
        }
        Ok(())
    }

    // ---- restore and undo -------------------------------------------------------------

    fn rows_for_plan(&self, plan: &Plan, live: &State) -> (Vec<ChangeRow>, Vec<ChangeRow>) {
        let removed = plan.removes.iter().map(|p| path_row(p, "removed", live.get(p).map_or("file", |e| e.kind.name()), vec![])).collect();
        let written = plan
            .puts
            .iter()
            .map(|(p, e)| {
                let d =
                    live.get(p).filter(|o| o.kind == e.kind).map(|o| e.differences(o).iter().map(|s| (*s).to_string()).collect()).unwrap_or_default();
                path_row(p, if live.contains_key(p) { "modified" } else { "added" }, e.kind.name(), d)
            })
            .collect();
        (removed, written)
    }

    fn action_out(&self, op: &str, rev: u64, dry: bool) -> ActionOut {
        ActionOut {
            root: self.root.path.display().to_string(),
            dry_run: dry,
            operation: op.into(),
            revision: rev,
            checkpoint_before: None,
            recorded: None,
            removed: vec![],
            written: vec![],
            conflicts: vec![],
            errors: vec![],
            extracted_to: None,
        }
    }

    /// Make the tree (or only `filters`) equal to its state at `rev`.
    pub fn restore(&self, ctx: &Ctx, rev: u64, filters: &[Vec<u8>], to: Option<&std::path::Path>, dry: bool) -> Result<ActionOut> {
        if dry {
            return self.restore_inner(ctx, rev, filters, to, dry);
        }
        self.pinned(rev, || self.restore_inner(ctx, rev, filters, to, dry))
    }

    fn restore_inner(&self, ctx: &Ctx, rev: u64, filters: &[Vec<u8>], to: Option<&std::path::Path>, dry: bool) -> Result<ActionOut> {
        if let Some(f) = filters.iter().find(|f| to.is_none() && self.root.leaves_out(f)) {
            let why = in_home(&self.root.path.join(std::ffi::OsStr::from_bytes(f)));
            return Err(Error::usage(format!("{why}; `--to DIR` extracts it elsewhere")));
        }
        let mut out = self.action_out("restore", rev, dry);
        let target_full = {
            let _r = self.store.lock_read()?;
            self.store.state_at(rev, &mut Interner::default())?
        };
        if let Some(dir) = to {
            return self.extract(ctx, &target_full, filters, dir, dry, out);
        }
        let mut live = if dry {
            self.live_view(ctx, self.store.head()?, &mut Interner::default())?.1
        } else {
            let (cp, st) = self.checkpoint_with(ctx, &format!("before restore of revision {rev}"), false, &HashMap::new())?;
            out.checkpoint_before = cp.revision;
            st
        };
        let mut target = live.clone();
        if filters.is_empty() {
            target = target_full.clone();
        } else {
            for f in filters {
                target.retain(|p, _| !under(p, f));
            }
            for (p, e) in target_full.iter().filter(|(p, _)| filters.iter().any(|f| under(p, f))) {
                target.insert(p.clone(), e.clone());
            }
            // a restored path needs its parent directories
            for f in filters {
                let mut cur = f.as_slice();
                while let Some(i) = cur.iter().rposition(|&c| c == b'/') {
                    cur = &cur[..i];
                    if !target.contains_key(cur) {
                        if let Some(e) = target_full.get(cur) {
                            target.insert(cur.to_vec(), e.clone());
                        }
                    }
                }
            }
        }
        // an older revision may hold homes: nothing is done to them
        for state in [&mut live, &mut target] {
            state.retain(|p, _| !self.root.leaves_out(p));
        }
        self.keep_home_parents(&mut target, &live);
        self.canonicalize(&mut target, &live);
        self.detach_orphan_links(&mut target, &live, &target_full);
        let plan = make_plan(&live, &target);
        let (rm, wr) = self.rows_for_plan(&plan, &live);
        out.removed = rm;
        out.written = wr;
        if dry || plan.is_empty() {
            return Ok(out);
        }
        self.run_plan(ctx, &format!("restore of revision {rev}"), &plan, &live, &target, &mut out)?;
        Ok(out)
    }

    fn run_plan(&self, ctx: &Ctx, label: &str, plan: &Plan, live: &State, target: &State, out: &mut ActionOut) -> Result<()> {
        let rfd = self.root_fd()?;
        let report = {
            // no checkpoint may record, or tidy up, a tree that is only half put back
            let _w = self.store.lock_write()?;
            self.begin_pending(label)?;
            failpoint::hit("action.begun");
            sys::live_scope(ctx.ids, || apply::execute(rfd.as_raw_fd(), Some(&self.store), plan, Some(live), target))?
        };
        failpoint::hit("action.applied");
        out.errors = report.errors.iter().map(|(p, m)| ConflictRow { path: display_path(p), reason: m.clone() }).collect();
        let (cp, _) = self.checkpoint_with(ctx, label, false, &report.placed)?;
        out.recorded = cp.revision;
        Ok(())
    }

    fn extract(&self, ctx: &Ctx, target: &State, filters: &[Vec<u8>], dir: &std::path::Path, dry: bool, mut out: ActionOut) -> Result<ActionOut> {
        let abs = std::path::absolute(dir)?;
        let above = sys::live_scope(ctx.ids, || std::fs::canonicalize(&abs)).is_ok_and(|real| self.root.path.starts_with(real));
        if above || crate::cli::below_root(&abs, &self.root.path, ctx.ids).is_some() {
            return Err(Error::usage(format!(
                "--to {} overlaps the protected tree {}; extract to another directory",
                dir.display(),
                self.root.path.display()
            )));
        }
        out.extracted_to = Some(dir.display().to_string());
        let mut sub = State::new();
        for (p, e) in target.iter().filter(|(p, _)| matches_any(p, filters)) {
            sub.insert(p.clone(), e.clone());
        }
        // The destination holds exactly the extracted paths, and the
        // directories above them, so make parents appear.
        for f in filters {
            let mut cur = f.as_slice();
            while let Some(i) = cur.iter().rposition(|&c| c == b'/') {
                cur = &cur[..i];
                if let Some(e) = target.get(cur) {
                    sub.insert(cur.to_vec(), e.clone());
                }
            }
        }
        if let Some(e) = target.get(b"".as_slice()) {
            sub.insert(Vec::new(), e.clone());
        }
        // a link whose first name was not selected gets the content itself
        self.detach_orphan_links(&mut sub, &State::new(), target);
        let plan = make_plan(&State::new(), &sub);
        let (rm, wr) = self.rows_for_plan(&plan, &State::new());
        out.removed = rm;
        out.written = wr;
        if dry {
            return Ok(out);
        }
        sys::live_scope(ctx.ids, || std::fs::create_dir_all(dir))?;
        let dfd = sys::live_scope(ctx.ids, || sys::open_path(dir.as_os_str().as_encoded_bytes(), libc::O_RDONLY | libc::O_DIRECTORY))?;
        let _r = self.store.lock_read()?;
        let report = sys::live_scope(ctx.ids, || apply::execute(dfd.as_raw_fd(), Some(&self.store), &plan, None, &sub))?;
        out.errors = report.errors.iter().map(|(p, m)| ConflictRow { path: display_path(p), reason: m.clone() }).collect();
        Ok(out)
    }

    /// Revert the changes of revision `rev` (default: the newest change set).
    pub fn undo(&self, ctx: &Ctx, rev: Option<u64>, dry: bool, force: bool) -> Result<ActionOut> {
        if dry {
            return self.undo_inner(ctx, rev, dry, force);
        }
        // what is undone is the change from the parent of `rev` to `rev`
        let of = match rev {
            Some(r) => r,
            None => self.store.head()?,
        };
        let pin = self.store.revisions()?.into_iter().rfind(|&n| n < of).unwrap_or(of);
        self.pinned(pin, || self.undo_inner(ctx, rev, dry, force))
    }

    fn undo_inner(&self, ctx: &Ctx, rev: Option<u64>, dry: bool, force: bool) -> Result<ActionOut> {
        let head0 = self.store.head()?;
        if head0 == 0 && !dry {
            return Err(Error::not_found("there are no revisions yet"));
        }
        let mut cp_before = None;
        let mut intern = Interner::default();
        let (rev_n, live, parent, after): (u64, State, State, State);
        match rev {
            Some(r) if dry => {
                let (_, lv) = self.live_view(ctx, head0, &mut intern)?;
                rev_n = r;
                live = lv;
                let _g = self.store.lock_read()?;
                after = self.store.state_at(r, &mut intern)?;
                parent = self.parent_state(r, &mut intern)?;
            }
            Some(r) => {
                (after, parent) = {
                    let _g = self.store.lock_read()?;
                    (self.store.state_at(r, &mut intern)?, self.parent_state(r, &mut intern)?)
                };
                let (cp, st) = self.checkpoint_with(ctx, &format!("before undo of revision {r}"), false, &HashMap::new())?;
                cp_before = cp.revision;
                rev_n = r;
                live = st;
            }
            None if dry => {
                // The live changes, if there are any, otherwise the newest revision.
                let (hs, lv) = self.live_view(ctx, head0, &mut intern)?;
                if diff_states(&hs, &lv).is_empty() {
                    rev_n = head0;
                    after = hs;
                    parent = self.parent_state(head0, &mut intern)?;
                } else {
                    rev_n = head0 + 1;
                    parent = hs;
                    after = lv.clone();
                }
                live = lv;
            }
            None => {
                let (cp, st) = self.checkpoint_with(ctx, "automatic checkpoint before undo", false, &HashMap::new())?;
                cp_before = cp.revision;
                rev_n = cp.revision.unwrap_or(cp.head);
                live = st;
                let _g = self.store.lock_read()?;
                after = self.store.state_at(rev_n, &mut intern)?;
                parent = self.parent_state(rev_n, &mut intern)?;
            }
        }
        let mut out = self.action_out("undo", rev_n, dry);
        out.checkpoint_before = cp_before;
        // The change set, and what each path should be afterwards.
        let mut changes = diff_states(&parent, &after);
        changes.retain(|c| !self.root.leaves_out(c.path));
        let mut target = live.clone();
        let mut conflicts = vec![];
        let mut skipped_dirs: Vec<Vec<u8>> = vec![];
        let removed_set: std::collections::HashSet<&[u8]> = changes.iter().filter(|c| c.new.is_none()).map(|c| c.path).collect();
        for c in &changes {
            let lv = live.get(c.path);
            let matches_after = match (lv, c.new) {
                (None, None) => true,
                (Some(l), Some(n)) => self.equivalent(l, &live, n, &after),
                _ => false,
            };
            let already_reverted = match (lv, c.old) {
                (None, None) => true,
                (Some(l), Some(o)) => self.equivalent(l, &live, o, &parent),
                _ => false,
            };
            if already_reverted {
                continue;
            }
            if !matches_after && !force {
                conflicts.push(ConflictRow { path: display_path(c.path), reason: "changed again after this revision".into() });
                continue;
            }
            match c.old {
                Some(o) => {
                    target.insert(c.path.to_vec(), o.clone());
                }
                None => {
                    target.remove(c.path);
                }
            }
        }
        // A directory can only go if everything below it goes too.
        for c in changes.iter().filter(|c| c.old.is_none() && c.kind() == Kind::Dir) {
            if !target.contains_key(c.path) {
                let mut prefix = c.path.to_vec();
                prefix.push(b'/');
                let blocked = target
                    .range(prefix.clone()..)
                    .take_while(|(k, _)| k.starts_with(&prefix))
                    .any(|(k, _)| !removed_set.contains(k.as_slice()) || target.contains_key(k));
                if blocked {
                    skipped_dirs.push(c.path.to_vec());
                }
            }
        }
        for d in &skipped_dirs {
            if let Some(e) = live.get(d) {
                target.insert(d.clone(), e.clone());
            }
            conflicts.push(ConflictRow { path: display_path(d), reason: "directory still holds files that are not part of this revision".into() });
        }
        self.keep_home_parents(&mut target, &live);
        self.canonicalize(&mut target, &live);
        self.detach_orphan_links(&mut target, &live, &parent);
        let plan = make_plan(&live, &target);
        let (rm, wr) = self.rows_for_plan(&plan, &live);
        out.removed = rm;
        out.written = wr;
        out.conflicts = conflicts;
        if !dry && !plan.is_empty() {
            self.run_plan(ctx, &format!("undo of revision {rev_n}"), &plan, &live, &target, &mut out)?;
        }
        Ok(out)
    }

    /// A directory above a left-out home cannot be removed, so no plan tries to.
    fn keep_home_parents(&self, target: &mut State, live: &State) {
        for home in self.root.homes.iter().filter(|h| h.symlink_metadata().is_ok()) {
            let Ok(rel) = home.strip_prefix(&self.root.path) else { continue };
            for dir in rel.ancestors().skip(1) {
                let dir = dir.as_os_str().as_bytes();
                if let Some(e) = live.get(dir) {
                    target.entry(dir.to_vec()).or_insert_with(|| e.clone());
                }
            }
        }
    }

    /// Where the primary of a hard link will not end up as `source` has it, the path gets
    /// its own copy of the content instead.
    fn detach_orphan_links(&self, target: &mut State, live: &State, source: &State) {
        let fix: Vec<Vec<u8>> = target
            .iter()
            .filter(|(p, e)| e.link.is_some() && live.get(*p).is_none_or(|l| !l.same_as(e, true)))
            .filter(|(_, e)| {
                let primary = e.link.as_deref().unwrap_or(b"");
                match (target.get(primary), source.get(primary)) {
                    (Some(t), Some(s)) => !self.equivalent(t, target, s, source),
                    _ => true,
                }
            })
            .map(|(p, _)| p.clone())
            .collect();
        for p in fix {
            let Some(link) = target.get(&p).and_then(|e| e.link.clone()) else { continue };
            let blob = source.get(link.as_ref()).map_or(0, |s| s.blob);
            if let Some(e) = target.get_mut(&p) {
                e.link = None;
                e.blob = blob;
            }
        }
    }

    /// Same entry, even if the content was captured twice under two ids or one
    /// of them is a hard link of a file whose content the other holds itself.
    fn equivalent(&self, a: &Entry, sa: &State, b: &Entry, sb: &State) -> bool {
        let norm = |e: &Entry, st: &State| {
            let mut n = e.clone();
            if let Some(l) = e.link.as_deref() {
                n.blob = st.get(l).map_or(0, |p| p.blob);
                n.link = None;
            }
            n
        };
        let (a, b) = (norm(a, sa), norm(b, sb));
        if a.same_as(&b, false) {
            return true;
        }
        if !a.same_but_blob(&b, false) || a.kind != Kind::File || a.blob == 0 || b.blob == 0 || a.blob == DIRTY_BLOB || b.blob == DIRTY_BLOB {
            return false;
        }
        match (self.store.open_blob(a.blob), self.store.open_blob(b.blob)) {
            (Ok(x), Ok(y)) => sys::same_content(x.as_raw_fd(), y.as_raw_fd(), a.size).unwrap_or(false),
            _ => false,
        }
    }

    /// Give `target` entries the content ids of the live entries they equal, so
    /// that a file whose content is already right is not rewritten.
    fn canonicalize(&self, target: &mut State, live: &State) {
        let paths: Vec<Vec<u8>> = target
            .iter()
            .filter(|(p, e)| {
                e.kind == Kind::File && e.blob != 0 && live.get(*p).is_some_and(|l| l.blob != e.blob && l.blob != 0 && l.same_but_blob(e, false))
            })
            .map(|(p, _)| p.clone())
            .collect();
        for p in paths {
            let (Some(l), Some(t)) = (live.get(&p), target.get(&p)) else { continue };
            if self.equivalent(l, live, t, target) {
                let b = l.blob;
                if let Some(t) = target.get_mut(&p) {
                    t.blob = b;
                }
            }
        }
    }

    fn parent_state(&self, rev: u64, intern: &mut Interner) -> Result<State> {
        let Some(parent) = self.store.revisions()?.into_iter().rfind(|&n| n < rev) else {
            return Err(Error::not_found(format!("revision {rev} is the oldest kept, so it cannot be undone")));
        };
        self.store.state_at(parent, intern)
    }

    // ---- retention ----------------------------------------------------------------------

    /// `new_first`, lowered so that a revision some process still needs stays.
    fn keep_pinned(&self, new_first: u64) -> Result<u64> {
        Ok(match self.store.min_pin()? {
            0 => new_first,
            pin => new_first.min(pin),
        })
    }

    /// Run `f` with revisions from `pin` on safe from pruning, by any process;
    /// once it is done, apply the retention that was held back.
    fn pinned<T>(&self, pin: u64, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let guard = {
            let _r = self.store.lock_read()?;
            self.store.pin(pin)?
        };
        let r = f();
        drop(guard);
        if r.is_ok() {
            let _ = self.apply_retention(&mut vec![]);
        }
        r
    }

    /// The deployment each revision belongs to.
    fn tags(&self) -> Result<BTreeMap<u64, Deployment>> {
        match std::fs::read(self.store.dir.join("deployments.json")) {
            Ok(d) => serde_json::from_slice(&d).map_err(|e| Error::corrupt(format!("deployments.json: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e.into()),
        }
    }

    /// Needs the write or prune lock.
    fn write_tags(&self, revs: &[u64], d: &Deployment) -> Result<()> {
        let mut tags = self.tags()?;
        let first = self.store.first()?;
        let dropped = self.store.dropped()?;
        tags.retain(|n, _| *n >= first && !dropped.contains(n));
        tags.extend(revs.iter().map(|&n| (n, d.clone())));
        self.write_json("deployments.json", &tags)
    }

    /// Tie the revisions that have no deployment to `d`.
    pub fn adopt(&self, d: &Deployment) -> Result<()> {
        let _w = self.store.lock_write()?;
        let tags = self.tags()?;
        let untagged: Vec<u64> = self.store.revisions()?.into_iter().filter(|n| !tags.contains_key(n)).collect();
        if !untagged.is_empty() {
            self.write_tags(&untagged, d)?;
        }
        Ok(())
    }

    pub fn boot_record(&self) -> BootRecord {
        std::fs::read(self.store.dir.join("boot.json")).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
    }

    pub fn write_boot_record(&self, r: &BootRecord) -> Result<()> {
        let _w = self.store.lock_write()?;
        self.write_json("boot.json", r)
    }

    /// Apply retention: by deployment, or by count and age; then the size limit.
    pub fn apply_retention(&self, notes: &mut Vec<String>) -> Result<PruneOut> {
        let mut out = if self.cfg.deployments { self.drop_old_deployments(notes)? } else { self.drop_old_revisions()? };
        if out.revisions_removed > 0 {
            notes.push(format!("retention dropped {} old revision(s)", out.revisions_removed));
        }
        let excess = self.over_limit()?;
        if excess > 0 {
            let o = self.prune_for_space(excess)?;
            if o.revisions_removed > 0 {
                notes.push(format!("history was over its size limit: dropped {} old revision(s)", o.revisions_removed));
            }
            out.add(o);
        }
        Ok(out)
    }

    fn pruned(&self, rep: Option<PruneReport>, reason: &str) -> Result<PruneOut> {
        let kept = self.store.revisions()?;
        let rep = rep.unwrap_or(PruneReport { revisions_removed: 0, files_removed: 0, bytes_freed: 0 });
        Ok(PruneOut {
            root: self.root.path.display().to_string(),
            revisions_removed: rep.revisions_removed,
            files_removed: rep.files_removed,
            bytes_freed: rep.bytes_freed,
            oldest: kept.first().copied().unwrap_or(0),
            newest: kept.last().copied().unwrap_or(0),
            reason: reason.into(),
        })
    }

    fn drop_old_deployments(&self, notes: &mut Vec<String>) -> Result<PruneOut> {
        let guard = self.store.lock_prune()?;
        // if the deployments are not known for certain, everything stays
        let status = match self.cfg.deployment() {
            Ok(s) => s,
            Err(e) => {
                notes.push(format!("cannot tell which deployments exist, so none of their revisions were dropped: {}", e.msg));
                return self.pruned(None, "deployments unknown");
            }
        };
        let tags = self.tags()?;
        let pin = self.store.min_pin()?;
        let gone: BTreeSet<u64> = self
            .store
            .revisions()?
            .into_iter()
            .filter(|n| (pin == 0 || *n < pin) && tags.get(n).is_some_and(|d| !status.known.contains(&d.digest)))
            .collect();
        let rep = self.store.drop_revisions(&gone, &guard)?;
        self.pruned(Some(rep), "deployments")
    }

    fn drop_old_revisions(&self) -> Result<PruneOut> {
        let guard = self.store.lock_prune()?;
        let revs = self.store.revisions()?;
        let (Some(&first), Some(&head)) = (revs.first(), revs.last()) else {
            return self.pruned(None, "nothing to prune");
        };
        let mut new_first = first;
        if revs.len() as u64 > self.cfg.keep_count {
            new_first = revs[revs.len() - self.cfg.keep_count as usize];
        }
        if self.cfg.keep_days > 0 {
            let cutoff = sys::now().0 - (self.cfg.keep_days as i64) * 86400;
            for &n in &revs {
                if n >= head || n < new_first {
                    continue;
                }
                if self.store.read_info(n)?.time.0 < cutoff {
                    new_first = n + 1;
                } else {
                    break;
                }
            }
        }
        let new_first = self.keep_pinned(new_first.min(head))?;
        failpoint::hit("prune.pins_read");
        let rep = self.store.drop_before(new_first, &guard)?;
        self.pruned(Some(rep), "retention")
    }

    /// The stores beside this one, itself included: they share the size limit.
    fn stores(&self) -> u64 {
        let beside = self.store.dir.parent().and_then(|d| std::fs::read_dir(d).ok());
        let n = beside.into_iter().flatten().flatten().filter(|e| Store::exists(&e.path())).count();
        n.max(1) as u64
    }

    /// Bytes by which the content only history keeps alive exceeds its limit.
    fn over_limit(&self) -> Result<u64> {
        if self.cfg.max_history_percent == 0 {
            return Ok(0);
        }
        let _r = self.store.lock_read()?;
        let limit = sys::fs_space(self.store.raw_fd())?.total / 100 * self.cfg.max_history_percent / self.stores();
        let mut used = self.store.disk_usage()?.content_allocated;
        if used <= limit {
            return Ok(0);
        }
        // a clone of a file that is still there takes no space of its own
        if self.probe_method() != "copy" {
            let head = self.store.state_at(self.store.head()?, &mut Interner::default())?;
            let live: BTreeSet<u64> = blobs_of(&head).collect();
            used = used.saturating_sub(live.iter().map(|&b| self.store.blob_disk_bytes(b)).sum());
        }
        Ok(used.saturating_sub(limit))
    }

    /// Drop the oldest revisions until about `need` bytes of content would be
    /// freed, never the newest.
    pub fn prune_for_space(&self, need: u64) -> Result<PruneOut> {
        let guard = self.store.lock_prune()?;
        let revs = self.store.revisions()?;
        let (Some(&first), Some(&head)) = (revs.first(), revs.last()) else {
            return self.pruned(None, "free-space floor");
        };
        let mut intern = Interner::default();
        // For each blob, the last revision whose state still holds it.
        let mut state = self.store.state_at(first, &mut intern)?;
        let mut refs: HashMap<u64, u32> = HashMap::new();
        let mut last_live: HashMap<u64, u64> = HashMap::new();
        for e in state.values().filter(|e| e.blob != 0) {
            *refs.entry(e.blob).or_default() += 1;
            last_live.insert(e.blob, first);
        }
        for n in first + 1..=head {
            let (_, delta) = self.store.read_rev(n, &mut intern)?;
            for (p, e) in &delta {
                if let Some(o) = state.get(p) {
                    if o.blob != 0 {
                        if let Some(c) = refs.get_mut(&o.blob) {
                            *c -= 1;
                        }
                    }
                }
                if let Some(e) = e {
                    if e.blob != 0 {
                        *refs.entry(e.blob).or_default() += 1;
                    }
                }
            }
            apply_delta(&mut state, &delta);
            for (b, c) in &refs {
                if *c > 0 {
                    last_live.insert(*b, n);
                }
            }
        }
        // dropping revisions before k frees the blobs whose last life is below k
        let mut by_death: BTreeMap<u64, u64> = BTreeMap::new();
        for (b, z) in &last_live {
            if *z < head {
                *by_death.entry(*z).or_default() += self.store.blob_disk_bytes(*b);
            }
        }
        let mut freed = 0;
        let mut new_first = first;
        for k in first + 1..=head {
            freed += by_death.get(&(k - 1)).copied().unwrap_or(0);
            new_first = k;
            if freed >= need {
                break;
            }
        }
        let new_first = self.keep_pinned(new_first)?;
        let rep = self.store.drop_before(new_first, &guard)?;
        self.pruned(Some(rep), "free-space floor")
    }

    pub fn prune(&self) -> Result<PruneOut> {
        let mut notes = vec![];
        let mut out = self.apply_retention(&mut notes)?;
        let (floor, avail) = self.floor_and_avail()?;
        if avail < floor {
            out.add(self.prune_for_space(floor - avail)?);
            out.reason = "retention and free-space floor".into();
        }
        Ok(out)
    }

    pub fn verify(&self) -> Result<VerifyOut> {
        let _r = self.store.lock_read()?;
        let v = self.store.verify()?;
        Ok(VerifyOut {
            root: self.root.path.display().to_string(),
            ok: v.problems.is_empty(),
            revisions: v.revisions,
            contents: v.contents,
            problems: v.problems,
        })
    }

    // ---- status ---------------------------------------------------------------------------

    pub fn status(&self) -> Result<RootStatus> {
        let _r = self.store.lock_read()?;
        let revs = self.store.revisions()?;
        let newest = revs.last().copied();
        let newest_time = match newest {
            Some(n) => Some(iso_time(self.store.read_info(n)?.time.0)),
            None => None,
        };
        let usage = self.store.disk_usage()?;
        let (floor, avail) = self.floor_and_avail()?;
        let rfd = self.root_fd()?;
        let fstype = sys::fs_type_name(rfd.as_raw_fd());
        #[derive(Deserialize, Default)]
        struct S {
            time: String,
            counts: BTreeMap<String, u64>,
            examples: Vec<UnprotectedRow>,
        }
        let last: Option<S> = std::fs::read(self.store.dir.join("last-scan.json")).ok().and_then(|d| serde_json::from_slice(&d).ok());
        Ok(RootStatus {
            protected: true,
            not_protected_reason: None,
            path: self.root.path.display().to_string(),
            owner: self.root.owner,
            store: self.store.dir.display().to_string(),
            filesystem: fstype,
            capture_method: self.probe_method(),
            revisions: revs.len() as u64,
            newest,
            newest_time,
            oldest: revs.first().copied(),
            content_bytes: usage.content_bytes,
            content_allocated_bytes: usage.content_allocated,
            manifest_bytes: usage.manifest_bytes,
            free_bytes: avail,
            free_floor_bytes: floor,
            not_protected: last.as_ref().map(|l| l.counts.clone()).unwrap_or_default(),
            not_protected_examples: last
                .as_ref()
                .map(|l| l.examples.iter().take(20).map(|u| UnprotectedRow { path: u.path.clone(), reason: u.reason.clone() }).collect())
                .unwrap_or_default(),
            protected_by_other_roots: self.root.nested.iter().map(|p| p.display().to_string()).collect(),
            last_scan: last.map(|l| l.time),
            interrupted: std::fs::read_to_string(self.pending_path()).ok(),
            automatic_skip: self.automatic_skip(),
        })
    }

    fn automatic_skip(&self) -> Option<String> {
        (!self.cfg.automatic_copy && self.probe_method() == "copy").then(|| {
            "not captured automatically: files here cannot be cloned (reflink) into the store; set capture.automatic_copy = true to have them copied"
                .to_string()
        })
    }

    /// Does cloning a file of the tree into the store work?
    fn probe_method(&self) -> String {
        let Ok(rfd) = self.root_fd() else { return "unknown".into() };
        let Ok(tmp) = sys::open_path(self.store.dir.join("tmp").as_os_str().as_encoded_bytes(), libc::O_RDONLY | libc::O_DIRECTORY) else {
            return "unknown".into();
        };
        let Ok(root_st) = sys::fstat(rfd.as_raw_fd()) else { return "unknown".into() };
        let excludes = Excludes::new(&self.root.exclude);
        let mut queue = vec![(rfd, Vec::new())];
        let mut seen = 0;
        // one file may refuse on its own (a swap file, say): try a few
        let mut refused = 0;
        while let Some((d, rel)) = queue.pop() {
            let Ok(mut names) = sys::readdir(d.as_raw_fd()) else { continue };
            names.sort();
            for n in names {
                seen += 1;
                if seen > 2000 || refused >= 8 {
                    queue.clear();
                    break;
                }
                let Ok(st) = sys::fstatat(d.as_raw_fd(), &n) else { continue };
                let mut child = rel.clone();
                if !child.is_empty() {
                    child.push(b'/');
                }
                child.extend_from_slice(&n);
                let abs = self.root.path.join(std::ffi::OsStr::from_bytes(&child));
                let abs = abs.as_os_str().as_encoded_bytes();
                if st.st_dev != root_st.st_dev || excludes.matches(abs, &child).is_some() || self.root.leaves_out(&child) {
                    continue;
                }
                if sys::is_dir(&st) {
                    if let Ok(c) = sys::opendir_at(d.as_raw_fd(), &n) {
                        queue.push((c, child));
                    }
                } else if sys::is_reg(&st) && st.st_size > 0 {
                    let Ok(src) = sys::openat(d.as_raw_fd(), &n, libc::O_RDONLY | libc::O_NOFOLLOW, 0) else { continue };
                    let name = format!("probe-{}", std::process::id());
                    let Ok(dst) = sys::openat(tmp.as_raw_fd(), name.as_bytes(), libc::O_RDWR | libc::O_CREAT | libc::O_EXCL, 0o600) else {
                        return "unknown".into();
                    };
                    let ok = sys::ficlone(dst.as_raw_fd(), src.as_raw_fd()).is_ok();
                    let _ = sys::unlinkat(tmp.as_raw_fd(), name.as_bytes(), false);
                    if ok {
                        return "reflink".into();
                    }
                    refused += 1;
                }
            }
        }
        if refused > 0 {
            "copy".into()
        } else {
            "unknown (no file to try)".into()
        }
    }
}
