//! Command line parsing and the commands themselves. The same code runs in
//! the command line tool (user mode, or as root) and in the service's workers.

use crate::config::{in_home, Config, Root, SkippedHome};
use crate::engine::*;
use crate::error::{Error, Kind, Result};
use serde::Serialize;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

pub const USAGE: &str = "usage: stateguard [OPTIONS] COMMAND [ARGS]

Commands:
  checkpoint [-m LABEL] [--empty]      record the current state as a new revision
  run [-m LABEL] -- COMMAND [ARGS]     checkpoint, run COMMAND, checkpoint again
  log [PATH...]                        revisions, newest first
  diff [REV [REV2]] [PATH...]          changes between revisions, or since the newest
  cat REV PATH                         a file's content at a revision
  restore REV [PATH...] [--to DIR]     make the tree (or PATHs) equal to REV
  undo [REV]                           revert what one revision changed
  status                               what is protected, and what is not
  prune                                apply retention now
  deployment sync|shutdown             follow the bootc deployments (run by the units)
  verify                               check the store
  serve                                run the service on its socket (system mode)

Options:
  --json            machine-readable output (where a command prints data)
  --root DIR        act on the protected tree DIR
  --user            user mode: your own configuration and store, no service
  --config FILE     user mode with this configuration file
  --system-config F system mode with this configuration file instead of /etc/stateguard
  --all             (checkpoint, prune, verify) every tree you may access
  --dry-run         (restore, undo) print the plan, change nothing
  --force           (undo) also revert paths that changed again later
  --to DIR          (restore) extract into DIR, touching nothing live
  --empty           (checkpoint) record a revision even if nothing changed
  --automatic       (checkpoint) nobody asked for it: do not copy by default
  -m, --message L   label for the revision
  -n N              (log) at most N revisions
  -q, --quiet       print nothing on success
  -V, --version";

#[derive(Debug, Default, Clone)]
pub struct Parsed {
    pub cmd: String,
    pub json: bool,
    pub user: bool,
    pub config: Option<PathBuf>,
    pub system_config: Option<PathBuf>,
    pub root: Option<PathBuf>,
    pub label: Option<String>,
    pub empty: bool,
    pub automatic: bool,
    pub dry_run: bool,
    pub force: bool,
    pub all: bool,
    pub quiet: bool,
    pub local: bool,
    pub socket: Option<PathBuf>,
    pub limit: Option<usize>,
    pub to: Option<PathBuf>,
    pub pos: Vec<OsString>,
    /// For `run`: the command after `--`.
    pub command: Vec<OsString>,
}

pub fn parse(args: &[OsString]) -> Result<Parsed> {
    let mut p = Parsed::default();
    let mut it = args.iter().peekable();
    let need = |it: &mut std::iter::Peekable<std::slice::Iter<OsString>>, opt: &str| -> Result<OsString> {
        it.next().cloned().ok_or_else(|| Error::usage(format!("{opt} needs a value")))
    };
    let mut only_pos = false;
    while let Some(a) = it.next() {
        let s = a.to_string_lossy().into_owned();
        if only_pos || !s.starts_with('-') || s == "-" {
            if p.cmd.is_empty() {
                p.cmd = s;
            } else {
                p.pos.push(a.clone());
            }
            continue;
        }
        if s == "--" {
            if p.cmd == "run" {
                p.command = it.by_ref().cloned().collect();
                break;
            }
            only_pos = true;
            continue;
        }
        let (key, inline) = match s.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k.to_string(), Some(OsString::from(v))),
            _ => (s.clone(), None),
        };
        let value =
            |it: &mut std::iter::Peekable<std::slice::Iter<OsString>>| -> Result<OsString> { inline.clone().map_or_else(|| need(it, &key), Ok) };
        match key.as_str() {
            "--json" => p.json = true,
            "--user" => p.user = true,
            "--local" => p.local = true,
            "--config" => {
                p.config = Some(PathBuf::from(value(&mut it)?));
                p.user = true;
            }
            "--socket" => p.socket = Some(PathBuf::from(value(&mut it)?)),
            "--system-config" => p.system_config = Some(PathBuf::from(value(&mut it)?)),
            "--root" => p.root = Some(PathBuf::from(value(&mut it)?)),
            "-m" | "--message" => p.label = Some(value(&mut it)?.to_string_lossy().into_owned()),
            "--empty" => p.empty = true,
            "--automatic" => p.automatic = true,
            "--dry-run" => p.dry_run = true,
            "-n" => {
                p.limit = Some(value(&mut it)?.to_string_lossy().parse().map_err(|_| Error::usage("-n needs a number"))?);
            }
            "--force" | "-f" => p.force = true,
            "--all" => p.all = true,
            "-q" | "--quiet" => p.quiet = true,
            "--to" => p.to = Some(PathBuf::from(value(&mut it)?)),
            "-V" | "--version" => p.cmd = "version".into(),
            "-h" | "--help" => p.cmd = "help".into(),
            _ => return Err(Error::usage(format!("unknown option {s}"))),
        }
    }
    if p.cmd.is_empty() {
        p.cmd = "help".into();
    }
    Ok(p)
}

const HOMES_OFF: &str = "home directories are not covered ([homes] enabled = false)";

/// Everything a command needs to know about who is asking and where.
pub struct Env {
    pub cwd: PathBuf,
    pub ctx: Ctx,
    pub cfg: Config,
    /// The trees this caller may use.
    pub roots: Vec<Root>,
    /// Discovered homes of this caller that are left out (shared or network filesystem).
    pub skipped: Vec<SkippedHome>,
    pub system: bool,
}

/// Lexically normalise `p` against `cwd`; `..` may not climb above `/`.
pub fn absolute(cwd: &Path, p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let joined = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
    for c in joined.components() {
        match c {
            Component::RootDir => out.push("/"),
            Component::CurDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => out.push(n),
        }
    }
    out
}

/// `abs` relative to the resolved `root`, reached through symlinks above it but taken as
/// written below it; `None` when outside. File system access is checked as `ids`.
pub fn below_root(abs: &Path, root: &Path, ids: Option<(u32, u32)>) -> Option<PathBuf> {
    let comps: Vec<Component> = abs.components().collect();
    let mut prefix = PathBuf::new();
    for (i, c) in comps.iter().enumerate() {
        prefix.push(c);
        let join = |inside: &Path| {
            let mut out = inside.to_path_buf();
            out.extend(&comps[i + 1..]);
            out
        };
        if let Ok(inside) = prefix.strip_prefix(root) {
            return Some(join(inside));
        }
        if let Ok(real) = crate::sys::live_scope(ids, || std::fs::canonicalize(&prefix)) {
            if let Ok(inside) = real.strip_prefix(root) {
                return Some(join(inside));
            }
        }
    }
    None
}

impl Env {
    fn below(&self, abs: &Path, root: &Path) -> Option<PathBuf> {
        below_root(abs, root, self.ctx.ids)
    }

    fn root_containing(&self, path: &Path) -> Option<&Root> {
        self.roots.iter().filter(|r| self.below(path, &r.path).is_some()).max_by_key(|r| r.path.as_os_str().len())
    }

    fn skipped_containing(&self, path: &Path) -> Option<&SkippedHome> {
        self.skipped.iter().find(|s| self.below(path, &s.path).is_some())
    }

    fn not_inside(&self, path: &Path) -> Error {
        match self.skipped_containing(path) {
            Some(s) => Error::not_found(s.reason()),
            None => Error::denied(format!("{} is not inside a tree you may use", path.display())),
        }
    }

    /// The tree a command acts on: `--root`, or the one holding the first
    /// path, or the current directory, or the only one there is.
    fn pick_root(&self, p: &Parsed, hint: Option<&Path>) -> Result<&Root> {
        if let Some(r) = &p.root {
            let abs = absolute(&self.cwd, r);
            let tree = self.root_containing(&abs).ok_or_else(|| self.not_inside(&abs))?;
            // naming a home must not act on the tree around it
            if self.below(&abs, &tree.path).is_some_and(|rel| tree.leaves_out(rel.as_os_str().as_bytes())) {
                return Err(Error::not_found(in_home(&abs)));
            }
            return Ok(tree);
        }
        if let Some(h) = hint {
            // a path was named: it must be in a tree this caller may use
            return self.root_containing(h).ok_or_else(|| self.not_inside(h));
        }
        let tree = self.default_root()?;
        // standing in a home must not act on another tree unasked
        if self.in_left_out_home(tree) {
            let why = in_home(&self.cwd);
            return Err(Error::not_found(format!("{why}; `--root {}` acts on that tree", tree.path.display())));
        }
        Ok(tree)
    }

    fn default_root(&self) -> Result<&Root> {
        if let Some(r) = self.root_containing(&self.cwd) {
            return Ok(r);
        }
        if let Some(s) = self.skipped_containing(&self.cwd) {
            return Err(Error::not_found(s.reason()));
        }
        match self.roots.as_slice() {
            [only] => Ok(only),
            [] if !self.skipped.is_empty() => Err(Error::not_found(self.skipped[0].reason())),
            [] if self.system && !self.cfg.homes => Err(Error::not_found(format!("no protected tree is configured for you: {HOMES_OFF}"))),
            [] => Err(Error::not_found("no protected tree is configured for you")),
            many => Err(Error::usage(format!(
                "several trees are protected ({}); run this inside one, or use --root",
                many.iter().map(|r| r.path.display().to_string()).collect::<Vec<_>>().join(", ")
            ))),
        }
    }

    fn in_left_out_home(&self, tree: &Root) -> bool {
        let cwd = crate::sys::live_scope(self.ctx.ids, || std::fs::canonicalize(&self.cwd)).unwrap_or_else(|_| self.cwd.clone());
        if let Some(rel) = self.below(&cwd, &tree.path) {
            return tree.leaves_out(rel.as_os_str().as_bytes());
        }
        // outside the tree, as /home and /root are on a traditional layout
        self.system && self.cfg.left_out_homes(&self.cfg.passwd()).iter().any(|h| cwd.starts_with(h))
    }

    fn engine(&self, r: &Root, create: bool) -> Result<Engine> {
        Engine::open(r.clone(), self.cfg.clone(), create)
    }

    /// `path` as a root-relative byte string.
    fn rel(&self, r: &Root, path: &OsString) -> Result<Vec<u8>> {
        let abs = absolute(&self.cwd, Path::new(path));
        let rel = self.below(&abs, &r.path).ok_or_else(|| Error::usage(format!("{} is outside {}", abs.display(), r.path.display())))?;
        Ok(rel.as_os_str().as_bytes().to_vec())
    }

    fn rels(&self, r: &Root, paths: &[OsString]) -> Result<Vec<Vec<u8>>> {
        paths.iter().map(|p| self.rel(r, p)).collect()
    }

    fn targets(&self, p: &Parsed) -> Result<Vec<&Root>> {
        if p.all {
            return Ok(self.roots.iter().collect());
        }
        Ok(vec![self.pick_root(p, None)?])
    }
}

fn print_json<T: Serialize>(out: &mut dyn Write, v: &T) -> Result<()> {
    serde_json::to_writer_pretty(&mut *out, v).map_err(|e| Error::other(e.to_string()))?;
    out.write_all(b"\n")?;
    Ok(())
}

fn size(n: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

fn change_line(c: &ChangeRow) -> String {
    let letter = match c.status.as_str() {
        "added" => 'A',
        "deleted" | "removed" => 'D',
        _ => 'M',
    };
    let ty = if c.kind == "dir" { "/" } else { "" };
    if c.details.is_empty() {
        format!("{letter} {}{ty}", c.path)
    } else {
        format!("{letter} {}{ty}  ({})", c.path, c.details.join(", "))
    }
}

/// Run a command (anything except `run`, `serve`, `version`, `help`).
/// Returns the exit status.
pub fn execute(p: &Parsed, env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    match p.cmd.as_str() {
        "checkpoint" => cmd_checkpoint(p, env, out, err),
        "log" => cmd_log(p, env, out),
        "diff" => cmd_diff(p, env, out),
        "cat" => cmd_cat(p, env, out),
        "restore" => cmd_restore(p, env, out, err),
        "undo" => cmd_undo(p, env, out, err),
        "status" => cmd_status(p, env, out),
        "prune" => cmd_prune(p, env, out, err),
        "deployment" => cmd_deployment(p, env, out, err),
        "verify" => cmd_verify(p, env, out, err),
        other => Err(Error::usage(format!("unknown command {other:?}; see --help"))),
    }
}

/// Run `f` on each targeted tree. With `--all` a failure does not stop the others, and
/// unless `create`, trees without history are passed over.
fn each_target<T>(p: &Parsed, env: &Env, create: bool, err: &mut dyn Write, f: impl Fn(Engine) -> Result<T>) -> Result<(Vec<T>, i32)> {
    let (mut rows, mut status) = (vec![], 0);
    for r in env.targets(p)? {
        let opened = env.engine(r, create);
        if p.all && !create && matches!(&opened, Err(e) if e.kind == Kind::NotFound) {
            continue;
        }
        match opened.and_then(&f) {
            Ok(row) => rows.push(row),
            Err(e) if p.all => {
                writeln!(err, "stateguard: {}: {}", r.path.display(), e.msg)?;
                status = status.max(e.exit_code());
            }
            Err(e) => return Err(e),
        }
    }
    Ok((rows, status))
}

fn cmd_checkpoint(p: &Parsed, env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let label = p.label.clone().unwrap_or_else(|| "checkpoint".into());
    let (results, status) = each_target(p, env, true, err, |mut e| {
        e.automatic = p.automatic;
        e.checkpoint(&env.ctx, &label, p.empty)
    })?;
    // warnings go to standard error, with --json too
    for o in &results {
        for n in &o.notes {
            writeln!(err, "stateguard: {}: {n}", o.root)?;
        }
        for u in &o.unstable {
            writeln!(err, "stateguard: {}: {u} kept changing while it was read; it will be looked at again next time", o.root)?;
        }
    }
    if p.json {
        if p.all {
            print_json(out, &results)?;
        } else if let Some(r) = results.first() {
            print_json(out, r)?;
        }
        return Ok(status);
    }
    for o in results.iter().filter(|_| !p.quiet) {
        match o.revision {
            Some(n) => {
                writeln!(out, "revision {n}: {} added, {} modified, {} deleted ({})", o.changes.added, o.changes.modified, o.changes.deleted, o.root)?
            }
            None => writeln!(out, "no changes since revision {} ({})", o.head, o.root)?,
        }
    }
    Ok(status)
}

fn cmd_log(p: &Parsed, env: &Env, out: &mut dyn Write) -> Result<i32> {
    let hint = p.pos.first().map(|h| absolute(&env.cwd, Path::new(h)));
    let r = env.pick_root(p, hint.as_deref())?;
    let e = env.engine(r, false)?;
    let filters = env.rels(r, &p.pos)?;
    let rows = e.log(&filters, p.limit)?;
    if p.json {
        print_json(out, &rows)?;
        return Ok(0);
    }
    writeln!(out, "{:>6}  {:<20}  {:<10}  {:>16}  LABEL", "REV", "TIME (UTC)", "BY", "+ADDED ~MOD -DEL")?;
    for r in rows {
        writeln!(
            out,
            "{:>6}  {:<20}  {:<10}  {:>16}  {}",
            r.revision,
            r.time,
            r.who,
            format!("+{} ~{} -{}", r.added, r.modified, r.deleted),
            r.label
        )?;
        if let Some(d) = &r.deployment {
            writeln!(out, "{:>8}deployment {d}", "")?;
        }
    }
    Ok(0)
}

/// Whether an argument of `diff` is a revision rather than a path.
fn is_rev(s: &str) -> bool {
    let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    number(s) || matches!(s, "head" | "latest" | "@") || s.strip_prefix("head~").or_else(|| s.strip_prefix("@~")).is_some_and(number)
}

fn rev_args(e: &Engine, pos: &[OsString]) -> Result<(Vec<Option<u64>>, usize)> {
    let mut revs = vec![];
    let mut used = 0;
    for a in pos.iter().take(2) {
        let s = a.to_string_lossy();
        if is_rev(&s) {
            revs.push(Some(e.parse_rev(&s)?));
            used += 1;
        } else {
            break;
        }
    }
    Ok((revs, used))
}

fn cmd_diff(p: &Parsed, env: &Env, out: &mut dyn Write) -> Result<i32> {
    let hint = p.pos.iter().find(|a| a.as_bytes().contains(&b'/')).map(|h| absolute(&env.cwd, Path::new(h)));
    let r = env.pick_root(p, hint.as_deref())?;
    let e = env.engine(r, false)?;
    let (revs, used) = rev_args(&e, &p.pos)?;
    let filters = env.rels(r, &p.pos[used..])?;
    let d = e.diff(&env.ctx, revs.first().copied().flatten(), revs.get(1).copied().flatten(), &filters)?;
    if p.json {
        print_json(out, &d)?;
        return Ok(0);
    }
    for c in &d.changes {
        writeln!(out, "{}", change_line(c))?;
    }
    Ok(0)
}

/// Whether `uid` (in `groups`) holds `bit` on a recorded entry, by the most specific
/// class as the kernel does. An owner passes: they could `chmod` it.
fn mode_allows(uid: u32, groups: &[u32], en: &crate::model::Entry, bit: u32) -> bool {
    if uid == 0 || en.uid == uid {
        return true;
    }
    // an ACL can take away what the mode bits seem to give
    if en.xattr_list().iter().any(|(k, _)| k == b"system.posix_acl_access") {
        return false;
    }
    let class = if groups.contains(&en.gid) { en.mode >> 3 } else { en.mode };
    class & bit != 0
}

fn cmd_cat(p: &Parsed, env: &Env, out: &mut dyn Write) -> Result<i32> {
    let [rev, path] = p.pos.as_slice() else { return Err(Error::usage("usage: stateguard cat REV PATH")) };
    let abs = absolute(&env.cwd, Path::new(path));
    let r = env.pick_root(p, Some(&abs))?;
    let e = env.engine(r, false)?;
    let n = e.parse_rev(&rev.to_string_lossy())?;
    let rel = env.rel(r, path)?;
    let uid = env.ctx.uid;
    let groups = match env.ctx.ids {
        Some((_, gid)) => crate::sys::group_list(&env.ctx.who, gid)?,
        None => vec![],
    };
    let unrestricted = env.ctx.ids.is_none();
    let may_access = move |en: &crate::model::Entry, bit: u32| unrestricted || mode_allows(uid, &groups, en, bit);
    e.cat(n, &rel, out, &may_access)?;
    Ok(0)
}

fn action_report(p: &Parsed, o: &ActionOut, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    if p.json {
        print_json(out, o)?;
    } else {
        if let Some(n) = o.checkpoint_before {
            writeln!(err, "stateguard: recorded the current state as revision {n} first")?;
        }
        let verb = if o.dry_run { "would " } else { "" };
        for c in &o.removed {
            writeln!(out, "{verb}remove {}", change_line(c).split_once(' ').map_or("", |x| x.1))?;
        }
        for c in &o.written {
            writeln!(out, "{verb}{} {}", if c.status == "added" { "create" } else { "restore" }, change_line(c).split_once(' ').map_or("", |x| x.1))?;
        }
        for c in &o.conflicts {
            writeln!(err, "conflict: {}: {}", c.path, c.reason)?;
        }
        for c in &o.errors {
            writeln!(err, "error: {}: {}", c.path, c.reason)?;
        }
        if !p.quiet {
            if o.dry_run {
                writeln!(out, "{} path(s) to remove, {} to write; nothing was changed", o.removed.len(), o.written.len())?;
            } else if let Some(d) = &o.extracted_to {
                writeln!(out, "extracted revision {} to {d}", o.revision)?;
            } else {
                match o.recorded {
                    Some(n) => writeln!(out, "{} of revision {} done; recorded as revision {n}", o.operation, o.revision)?,
                    None => writeln!(out, "{}: nothing needed to change", o.operation)?,
                }
            }
        }
    }
    Ok(if !o.errors.is_empty() {
        1
    } else if !o.conflicts.is_empty() {
        Error::new(Kind::Conflict, "").exit_code()
    } else {
        0
    })
}

fn cmd_restore(p: &Parsed, env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let Some((rev, paths)) = p.pos.split_first() else { return Err(Error::usage("usage: stateguard restore REV [PATH...] [--to DIR]")) };
    let hint = paths.first().map(|h| absolute(&env.cwd, Path::new(h)));
    let r = env.pick_root(p, hint.as_deref())?;
    let e = env.engine(r, false)?;
    let n = e.parse_rev(&rev.to_string_lossy())?;
    let filters = env.rels(r, paths)?;
    let to = p.to.as_ref().map(|t| absolute(&env.cwd, t));
    let o = e.restore(&env.ctx, n, &filters, to.as_deref(), p.dry_run)?;
    action_report(p, &o, out, err)
}

fn cmd_undo(p: &Parsed, env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let r = env.pick_root(p, None)?;
    let e = env.engine(r, false)?;
    let rev = match p.pos.first() {
        Some(a) => Some(e.parse_rev(&a.to_string_lossy())?),
        None => None,
    };
    let o = e.undo(&env.ctx, rev, p.dry_run, p.force)?;
    action_report(p, &o, out, err)
}

fn cmd_status(p: &Parsed, env: &Env, out: &mut dyn Write) -> Result<i32> {
    let mut all = vec![];
    let roots: Vec<&Root> = if p.root.is_some() { vec![env.pick_root(p, None)?] } else { env.roots.iter().collect() };
    for r in roots {
        match env.engine(r, false) {
            Ok(e) => all.push(e.status()?),
            Err(e) if e.kind == Kind::NotFound => all.push(empty_status(r)),
            Err(e) => return Err(e),
        }
    }
    if p.root.is_none() {
        all.extend(env.skipped.iter().map(unprotected_status));
    }
    if p.json {
        print_json(out, &all)?;
        return Ok(0);
    }
    if all.is_empty() {
        writeln!(out, "nothing is protected for you")?;
    }
    for s in &all {
        writeln!(out, "{} (owner uid {})", s.path, s.owner)?;
        if let Some(why) = &s.not_protected_reason {
            writeln!(out, "  NOT PROTECTED: {why}")?;
            continue;
        }
        writeln!(out, "  filesystem {}, capture by {}", s.filesystem, s.capture_method)?;
        if let Some(why) = &s.automatic_skip {
            writeln!(out, "  {why}")?;
        }
        match s.newest {
            Some(n) => writeln!(
                out,
                "  newest revision {n} at {}, {} revision(s) kept from {}",
                s.newest_time.as_deref().unwrap_or("?"),
                s.revisions,
                s.oldest.unwrap_or(0)
            )?,
            None => writeln!(out, "  no revisions yet")?,
        }
        writeln!(
            out,
            "  history uses {} of content ({} allocated) and {} of manifests",
            size(s.content_bytes),
            size(s.content_allocated_bytes),
            size(s.manifest_bytes)
        )?;
        writeln!(out, "  {} free; history is trimmed when free space falls below {}", size(s.free_bytes), size(s.free_floor_bytes))?;
        if let Some(i) = &s.interrupted {
            writeln!(out, "  an earlier {i} did not finish; re-run it")?;
        }
        for n in &s.protected_by_other_roots {
            writeln!(out, "  not in this history, protected by its own: {n}")?;
        }
        if s.not_protected.is_empty() {
            writeln!(out, "  not protected: nothing found at the last scan{}", s.last_scan.as_ref().map_or(String::new(), |t| format!(" ({t})")))?;
        } else {
            writeln!(out, "  NOT protected at the last scan ({}):", s.last_scan.as_deref().unwrap_or("?"))?;
            for (reason, n) in &s.not_protected {
                writeln!(out, "    {n:>8}  {reason}")?;
            }
            for u in s.not_protected_examples.iter().take(5) {
                writeln!(out, "      e.g. {}  ({})", u.path, u.reason)?;
            }
        }
    }
    if env.system && !env.cfg.homes {
        writeln!(out, "{HOMES_OFF}, unless a tree above is one or is inside one")?;
    }
    Ok(0)
}

fn unprotected_status(s: &SkippedHome) -> RootStatus {
    RootStatus {
        owner: s.owner,
        filesystem: s.fstype.into(),
        capture_method: "none".into(),
        protected: false,
        not_protected_reason: Some(s.reason()),
        ..blank_status(&s.path, String::new(), vec![], s.owner)
    }
}

fn empty_status(r: &Root) -> RootStatus {
    blank_status(&r.path, r.store.display().to_string(), r.nested.iter().map(|p| p.display().to_string()).collect(), r.owner)
}

fn blank_status(path: &Path, store: String, nested: Vec<String>, owner: u32) -> RootStatus {
    RootStatus {
        protected: true,
        not_protected_reason: None,
        path: path.display().to_string(),
        owner,
        store,
        filesystem: "unknown".into(),
        capture_method: "unknown until the first checkpoint".into(),
        revisions: 0,
        newest: None,
        newest_time: None,
        oldest: None,
        content_bytes: 0,
        content_allocated_bytes: 0,
        manifest_bytes: 0,
        free_bytes: 0,
        free_floor_bytes: 0,
        not_protected: Default::default(),
        not_protected_examples: vec![],
        protected_by_other_roots: nested,
        last_scan: None,
        interrupted: None,
        automatic_skip: None,
    }
}

fn cmd_prune(p: &Parsed, env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let (rows, status) = each_target(p, env, false, err, |e| e.prune())?;
    if p.json {
        print_json(out, &rows)?;
    } else if !p.quiet {
        for o in rows {
            writeln!(
                out,
                "{}: removed {} revision(s) and {} content file(s), freed {}; kept revisions {} to {}",
                o.root,
                o.revisions_removed,
                o.files_removed,
                size(o.bytes_freed),
                o.oldest,
                o.newest
            )?;
        }
    }
    Ok(status)
}

/// `sync` runs after boot, `shutdown` when the system goes down.
fn cmd_deployment(p: &Parsed, env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let leaving = match p.pos.first().map(|a| a.as_bytes()) {
        Some(b"sync") => false,
        Some(b"shutdown") => true,
        _ => return Err(Error::usage("usage: stateguard deployment sync|shutdown")),
    };
    if env.ctx.ids.is_some() {
        return Err(Error::denied("only root may do this"));
    }
    if !env.cfg.deployments {
        return Ok(0);
    }
    if leaving {
        // the store stays sound if killed; the next command removes what was unfinished
        // SAFETY: the default action of SIGALRM ends the process.
        unsafe { libc::alarm(env.cfg.shutdown_timeout as u32) };
    }
    let status = env.cfg.deployment()?;
    if leaving && status.next.is_none() {
        return Ok(0);
    }
    let booted = status.booted;
    let mut code = 0;
    for r in &env.roots {
        let mut follow = || -> Result<()> {
            let mut e = env.engine(r, true)?;
            e.automatic = true;
            let record = e.boot_record();
            let tag = if leaving {
                e.defer_retention = true;
                booted.clone()
            } else {
                e.adopt(&booted)?;
                let mut notes = vec![];
                e.apply_retention(&mut notes)?;
                for n in notes {
                    writeln!(err, "stateguard: {}: {n}", r.path.display())?;
                }
                let missed = record.seen.as_ref().is_some_and(|s| s.digest != booted.digest && record.left.as_ref() != Some(&s.digest));
                if !missed && record.seen.is_some() && e.store.head()? > 0 {
                    return e.write_boot_record(&BootRecord { seen: Some(booted.clone()), left: None });
                }
                // the data is what the deployment before this one left
                record.seen.filter(|_| missed).unwrap_or_else(|| booted.clone())
            };
            e.tag = Some(tag.clone());
            let label = if leaving { "leaving the deployment" } else { "after boot" };
            let o = e.checkpoint(&env.ctx, label, true)?;
            for n in &o.notes {
                writeln!(err, "stateguard: {}: {n}", o.root)?;
            }
            if let (Some(n), false) = (o.revision, p.quiet) {
                writeln!(out, "revision {n}: {label}, {tag} ({})", o.root)?;
            }
            let left = (leaving && o.revision.is_some()).then(|| booted.digest.clone());
            e.write_boot_record(&BootRecord { seen: Some(booted.clone()), left })
        };
        if let Err(e) = follow() {
            writeln!(err, "stateguard: {}: {}", r.path.display(), e.msg)?;
            code = code.max(e.exit_code());
        }
    }
    Ok(code)
}

fn cmd_verify(p: &Parsed, env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let (rows, status) = each_target(p, env, false, err, |e| e.verify())?;
    let ok = rows.iter().all(|v| v.ok);
    if p.json {
        print_json(out, &rows)?;
    } else {
        for v in &rows {
            if v.ok {
                writeln!(out, "{}: ok ({} revision(s), {} content file(s) checked)", v.root, v.revisions, v.contents)?;
            } else {
                writeln!(out, "{}: DAMAGED", v.root)?;
                for pr in &v.problems {
                    writeln!(out, "  {pr}")?;
                }
            }
        }
    }
    Ok(if ok { status } else { Error::corrupt("").exit_code() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_with_skipped_home(tag: &str) -> Env {
        let home = std::env::temp_dir().join(format!("sg-cli-skip-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let home = std::fs::canonicalize(home).unwrap();
        Env {
            cwd: home.clone(),
            ctx: Ctx::local(),
            cfg: Config::default(),
            roots: vec![],
            skipped: vec![SkippedHome { path: home, owner: 1000, fstype: "FUSE (for example virtiofs or sshfs)" }],
            system: true,
        }
    }

    fn run(env: &Env, args: &[&str]) -> (Result<i32>, String) {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (mut out, mut err) = (vec![], vec![]);
        let r = execute(&parse(&args).unwrap(), env, &mut out, &mut err);
        (r, String::from_utf8(out).unwrap())
    }

    #[test]
    fn mode_allows_uses_only_the_most_specific_class() {
        let en = |uid, gid, mode| crate::model::Entry { uid, gid, mode, ..crate::model::Entry::empty_dir() };
        // other-read does not help a member of the file's group
        assert!(!mode_allows(1000, &[1000, 50], &en(0, 50, 0o604), 4));
        assert!(mode_allows(1000, &[1000], &en(0, 50, 0o604), 4));
        assert!(mode_allows(1000, &[1000, 50], &en(0, 50, 0o640), 4));
        // a directory closed to others cannot be searched
        assert!(!mode_allows(1000, &[1000], &en(0, 0, 0o700), 1));
        assert!(mode_allows(1000, &[1000], &en(0, 0, 0o755), 1));
        let mut acl = en(0, 0, 0o644);
        acl.xattrs = Some(std::rc::Rc::new(vec![(b"system.posix_acl_access".to_vec(), vec![])]));
        assert!(!mode_allows(1000, &[1000], &acl, 4), "an ACL may deny what the mode allows");
        // the owner and root pass whatever the mode
        assert!(mode_allows(1000, &[1000], &en(1000, 1000, 0o000), 4));
        assert!(mode_allows(0, &[], &en(1000, 1000, 0o000), 4));
    }

    #[test]
    fn status_lists_a_skipped_home_as_not_protected() {
        let env = env_with_skipped_home("status");
        let (r, text) = run(&env, &["status"]);
        assert_eq!(r.unwrap(), 0);
        assert!(text.contains("NOT PROTECTED") && text.contains("FUSE") && text.contains("[[root]]"), "{text}");
        let (_, json) = run(&env, &["status", "--json"]);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v[0]["protected"], false);
        assert!(v[0]["not_protected_reason"].as_str().unwrap().contains("FUSE"));
        std::fs::remove_dir_all(&env.cwd).ok();
    }

    #[test]
    fn status_says_that_homes_are_not_covered() {
        let mut env = env_with_skipped_home("homes-off");
        env.skipped.clear();
        let (_, text) = run(&env, &["status"]);
        assert!(text.contains("nothing is protected for you") && text.contains(HOMES_OFF), "{text}");
        let (r, _) = run(&env, &["checkpoint"]);
        assert!(r.unwrap_err().msg.contains(HOMES_OFF));
        env.cfg.homes = true;
        let (_, text) = run(&env, &["status"]);
        assert!(!text.contains(HOMES_OFF), "{text}");
        std::fs::remove_dir_all(&env.cwd).ok();
    }

    #[test]
    fn commands_in_a_skipped_home_explain_why_and_checkpoint_all_skips_it() {
        let env = env_with_skipped_home("checkpoint");
        let (r, _) = run(&env, &["checkpoint"]);
        let e = r.unwrap_err();
        assert_eq!(e.kind, Kind::NotFound);
        assert!(e.msg.contains("FUSE") && e.msg.contains("[[root]]"), "{}", e.msg);
        let (r, _) = run(&env, &["checkpoint", "--all"]);
        assert_eq!(r.unwrap(), 0);
        std::fs::remove_dir_all(&env.cwd).ok();
    }
}
