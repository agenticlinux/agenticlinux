//! Home directories are not covered by the shipped configuration. Each test builds
//! a system below a scratch directory: `Config::top` stands for `/`.

mod common;

use common::*;
use stateguard::cli::{execute, parse, Env};
use stateguard::config::{Config, RawRoot, Root, SkippedHome};
use stateguard::engine::Engine;
use stateguard::model::Interner;
use std::ffi::OsString;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

const VENDOR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/dist/usr/lib/stateguard/config.toml");

/// Under `var`, what stays covered.
const COVERED: &[&str] = &["opt/app", "srv/data", "usrlocal/tool", "lib/svc/state", "data/shared", "database"];

struct Sys {
    f: Fix,
    top: PathBuf,
    passwd: String,
    /// The home directories, by their real paths below `top`.
    homes: Vec<&'static str>,
}

/// `bootc`: `/home` and `/root` are symlinks into `/var`.
fn system(name: &str, bootc: bool) -> Sys {
    let f = Fix::new(name);
    let top = f.dir.join("sys");
    let (home, roothome) = if bootc { ("var/home", "var/roothome") } else { ("home", "root") };
    let homes: Vec<&'static str> =
        if bootc { vec!["var/home/alice", "var/roothome", "var/data/carol"] } else { vec!["home/alice", "root", "var/data/carol"] };
    for d in [home, roothome] {
        std::fs::create_dir_all(top.join(d)).unwrap();
    }
    if bootc {
        symlink("var/home", top.join("home")).unwrap();
        symlink("var/roothome", top.join("root")).unwrap();
    }
    for h in &homes {
        write(&top.join(h).join("notes"), "mine");
    }
    for p in COVERED {
        write(&top.join("var").join(p), "system");
    }
    let t = top.display();
    let passwd = format!(
        "root:x:0:0::{t}/root:/bin/bash\n\
         svc:x:990:990::{t}/var/lib/svc:/usr/sbin/nologin\n\
         alice:x:1000:1000::{t}/home/alice:/bin/bash\n\
         carol:x:1001:1001::{t}/var/data/carol:/bin/zsh\n\
         dave:x:1002:1002::{t}/srv/dave:/bin/bash\n"
    );
    write(&top.join("etc/passwd"), &passwd);
    Sys { f, top, passwd, homes }
}

fn write(p: &Path, data: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, data).unwrap();
}

impl Sys {
    fn cfg(&self) -> Config {
        let mut c = Config::load_files(&[PathBuf::from(VENDOR)]).unwrap();
        c.top = self.top.clone();
        c.state_dir = self.f.state.clone();
        c.roots[0].path = self.top.join("var").display().to_string();
        (c.min_free_percent, c.min_free_bytes) = (0, 0);
        c
    }

    fn roots(&self, c: &Config) -> (Vec<Root>, Vec<SkippedHome>) {
        c.system_roots_with(&self.passwd, &|_| None)
    }

    fn var_root(&self) -> Root {
        self.roots(&self.cfg()).0.remove(0)
    }

    fn engine(&self, root: Root) -> Engine {
        Engine::open(root, self.cfg(), true).unwrap()
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.top.join(rel)
    }

    fn homes_now(&self) -> Vec<std::collections::BTreeMap<String, Meta>> {
        self.homes.iter().map(|h| snapshot_tree(&self.p(h))).collect()
    }
}

/// The paths of the newest revision.
fn recorded(e: &Engine) -> Vec<String> {
    let st = e.store.state_at(e.store.head().unwrap(), &mut Interner::default()).unwrap();
    st.keys().map(|k| String::from_utf8_lossy(k).into_owned()).collect()
}

fn under(path: &str, dir: &str) -> bool {
    path == dir || path.starts_with(&format!("{dir}/"))
}

#[test]
fn the_shipped_configuration_covers_no_home() {
    for bootc in [true, false] {
        let s = system(if bootc { "homes-bootc" } else { "homes-traditional" }, bootc);
        let (roots, skipped) = s.roots(&s.cfg());
        assert_eq!(roots.iter().map(|r| r.path.clone()).collect::<Vec<_>>(), [s.p("var")]);
        assert!(skipped.is_empty());
        let e = s.engine(roots[0].clone());
        e.checkpoint(&s.f.ctx(), "one", false).unwrap();
        let got = recorded(&e);
        for p in COVERED {
            assert!(got.iter().any(|g| g == p), "{p} is missing from {got:?}");
        }
        for h in s.homes.iter().filter_map(|h| h.strip_prefix("var/")) {
            assert!(!got.iter().any(|g| under(g, h)), "{h} was captured: {got:?}");
        }
        let status = e.status().unwrap();
        assert!(status.not_protected.contains_key("home directory: not covered"), "{:?}", status.not_protected);

        // `--root` of a home does not act on /var around it
        if bootc {
            let got = command(&s, &s.top, &["--root", &s.p("home/alice").display().to_string(), "checkpoint"]);
            assert!(got.as_ref().is_err_and(|m| m.contains("home directory, which is not covered")), "{got:?}");
            assert_eq!(e.store.head().unwrap(), 1, "nothing was recorded");
        }
    }
}

#[test]
fn turning_homes_on_adds_their_trees_and_leaves_roots_home_alone() {
    let s = system("homes-on", true);
    let ctx = s.f.ctx();
    // a revision taken with homes off, before there was a directory above carol's home
    std::fs::rename(s.p("var/data"), s.f.dir.join("data")).unwrap();
    s.engine(s.var_root()).checkpoint(&ctx, "off", false).unwrap();
    std::fs::rename(s.f.dir.join("data"), s.p("var/data")).unwrap();
    write(&s.p("var/srv/data"), "changed");

    let mut c = s.cfg();
    c.homes = true;
    let (roots, skipped) = s.roots(&c);
    let got: Vec<(PathBuf, u32)> = roots.iter().map(|r| (r.path.clone(), r.owner)).collect();
    assert_eq!(got, [(s.p("var"), 0), (s.p("var/home/alice"), 1000), (s.p("var/data/carol"), 1001)]);
    assert!(skipped.is_empty() && roots[1..].iter().all(|r| r.homes.is_empty()));
    let alice = s.engine(roots[1].clone());
    alice.checkpoint(&ctx, "one", false).unwrap();
    assert!(recorded(&alice).iter().any(|g| g == "notes"));

    // /var still leaves every home alone, root's too
    let var = s.engine(roots[0].clone());
    let homes = s.homes_now();
    let out = var.undo(&ctx, None, false, false).unwrap();
    assert_eq!(s.homes_now(), homes);
    assert!(out.errors.is_empty(), "{:?}", out.errors);
    assert_eq!(std::fs::read(s.p("var/srv/data")).unwrap(), b"system");
    assert!(!recorded(&var).iter().any(|g| under(g, "roothome")), "{:?}", recorded(&var));
    write(&s.p("var/data/shared"), "new");
    let out = var.restore(&ctx, 1, &[], None, false).unwrap();
    assert_eq!(s.homes_now(), homes);
    assert!(out.errors.is_empty(), "{:?}", out.errors);
    assert!(!s.p("var/data/shared").exists());
}

#[test]
fn a_tree_named_inside_a_home_is_covered() {
    let s = system("homes-named", true);
    let mut c = s.cfg();
    for p in ["home/alice/project", "root", "var/data/carol/work"] {
        write(&s.p(p).join("code"), "mine");
        c.roots.push(RawRoot { path: s.p(p).display().to_string(), ..Default::default() });
    }
    let (roots, _) = s.roots(&c);
    assert_eq!(roots.len(), 4);
    for r in &roots[1..] {
        assert!(r.homes.is_empty(), "{:?}", r.path);
        let e = s.engine(r.clone());
        e.checkpoint(&s.f.ctx(), "one", false).unwrap();
        assert!(recorded(&e).iter().any(|g| g == "code"), "{:?}", r.path);
    }
}

#[test]
fn restore_and_undo_of_an_old_revision_do_nothing_to_a_home() {
    let s = system("homes-old-revision", true);
    let ctx = s.f.ctx();
    // a hard link whose first name, by which it is recorded, is in a home
    write(&s.p("var/roothome/linked"), "both");
    std::fs::hard_link(s.p("var/roothome/linked"), s.p("var/srv/linked")).unwrap();
    for h in &s.homes {
        write(&s.p(h).join("removed-later"), "old");
    }
    // as it was before: the same tree, with the homes in it
    let old = Root { homes: vec![], ..s.var_root() };
    let e = s.engine(old);
    e.checkpoint(&ctx, "old, one", false).unwrap();
    write(&s.p("var/opt/app"), "system, changed");
    for h in &s.homes {
        write(&s.p(h).join("notes"), "mine, second version");
        write(&s.p(h).join("sub/added"), "new");
    }
    e.checkpoint(&ctx, "old, two", false).unwrap();
    let in_history = |e: &Engine, h: &str| recorded(e).iter().any(|g| under(g, h));
    let homes_in_var = ["home/alice", "roothome", "data/carol"];
    assert!(homes_in_var.iter().all(|h| in_history(&e, h)));

    // upgraded; then the homes change and /var is damaged
    let e = s.engine(s.var_root());
    for h in &s.homes {
        write(&s.p(h).join("notes"), "mine, today");
        std::fs::remove_file(s.p(h).join("removed-later")).unwrap();
        write(&s.p(h).join("today"), "new");
    }
    std::fs::remove_file(s.p("var/srv/linked")).unwrap();
    write(&s.p("var/roothome/linked"), "today");
    std::fs::remove_file(s.p("var/opt/app")).unwrap();
    write(&s.p("var/srv/junk"), "junk");
    let homes = s.homes_now();

    let dry = e.restore(&ctx, 1, &[], None, true).unwrap();
    let e3 = e.checkpoint(&ctx, "after the upgrade", false).unwrap();
    assert!(!homes_in_var.iter().any(|h| in_history(&e, h)), "the homes left the history: {:?}", recorded(&e));
    let out = e.restore(&ctx, 1, &[], None, false).unwrap();
    for o in [&dry, &out] {
        for c in o.removed.iter().chain(&o.written) {
            assert!(!homes_in_var.iter().any(|h| under(&c.path, h)), "{}", c.path);
        }
    }
    assert!(out.errors.is_empty(), "{:?}", out.errors);
    assert_eq!(std::fs::read(s.p("var/opt/app")).unwrap(), b"system");
    assert!(!s.p("var/srv/junk").exists());
    assert_eq!(std::fs::read(s.p("var/srv/linked")).unwrap(), b"both");
    assert_eq!(s.homes_now(), homes);

    // the old change set, and the one in which the homes left the history
    for (rev, force) in [(2, true), (e3.revision.unwrap(), true)] {
        let out = e.undo(&ctx, Some(rev), false, force).unwrap();
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(s.homes_now(), homes, "undo {rev}");
    }
    e.restore(&ctx, 2, &[], None, false).unwrap();
    assert_eq!(std::fs::read(s.p("var/opt/app")).unwrap(), b"system, changed");
    assert_eq!(s.homes_now(), homes);

    // named explicitly: refused, but the old content can still be read elsewhere
    let why = e.restore(&ctx, 1, &[b"home/alice/notes".to_vec()], None, false).unwrap_err().msg;
    assert!(why.contains("home directory") && why.contains("--to"), "{why}");
    assert_eq!(s.homes_now(), homes);
    let to = s.f.dir.join("extracted");
    e.restore(&ctx, 1, &[b"home/alice/notes".to_vec()], Some(&to), false).unwrap();
    assert_eq!(std::fs::read(to.join("home/alice/notes")).unwrap(), b"mine");
}

// where files can be cloned the limit does not apply and the link is captured again
#[test]
fn a_link_that_is_not_captured_again_keeps_its_content_without_its_primary() {
    // the primary leaves the tree with the homes, or is deleted
    for primary in ["var/roothome/linked", "var/opt/linked"] {
        let s = system("homes-link-kept", true);
        let ctx = s.f.ctx();
        write(&s.p(primary), "both");
        std::fs::hard_link(s.p(primary), s.p("var/srv/linked")).unwrap();
        s.engine(Root { homes: vec![], ..s.var_root() }).checkpoint(&ctx, "old", false).unwrap();
        if primary.starts_with("var/opt") {
            std::fs::remove_file(s.p(primary)).unwrap();
        }
        // upgraded, and the file is now too large to copy
        let mut c = s.cfg();
        c.max_file_size = 1;
        let e = Engine::open(s.var_root(), c, true).unwrap();
        let rev = e.checkpoint(&ctx, "after the upgrade", false).unwrap().revision.unwrap();
        let mut got = vec![];
        e.cat(rev, b"srv/linked", &mut got, &|_, _| true).unwrap();
        assert_eq!(got, b"both", "{primary}");
        std::fs::remove_file(s.p("var/srv/linked")).unwrap();
        e.restore(&ctx, rev, &[], None, false).unwrap();
        assert_eq!(std::fs::read(s.p("var/srv/linked")).unwrap(), b"both", "{primary}");
    }
}

/// The exit status or error message of a command run by root in `cwd`.
fn command(s: &Sys, cwd: &Path, args: &[&str]) -> Result<i32, String> {
    let (roots, skipped) = s.roots(&s.cfg());
    let env = Env { cwd: cwd.into(), ctx: s.f.ctx(), cfg: s.cfg(), roots, skipped, system: true };
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    execute(&parse(&args).unwrap(), &env, &mut vec![], &mut vec![]).map_err(|e| e.msg)
}

#[test]
fn a_command_run_from_a_home_does_not_pick_a_tree() {
    for bootc in [true, false] {
        let s = system(if bootc { "cwd-bootc" } else { "cwd-traditional" }, bootc);
        let var = s.p("var").display().to_string();
        let data = s.p("var/srv/data");
        let e = s.engine(s.var_root());
        e.checkpoint(&s.f.ctx(), "one", false).unwrap();
        write(&data, "changed");
        e.checkpoint(&s.f.ctx(), "two", false).unwrap();
        write(&data, "changed again");

        // on bootc the first two are symlinks into /var; dave's is in no tree
        std::fs::create_dir_all(s.p("srv/dave")).unwrap();
        for dir in ["home/alice", "root", "var/data/carol", "home", "srv/dave"] {
            let cwd = s.p(dir);
            for args in [&["undo"][..], &["restore", "1"], &["checkpoint"], &["log"], &["diff"], &["prune"], &["verify"]] {
                let got = command(&s, &cwd, args);
                let why = format!("is in a home directory, which is not covered; `--root {var}` acts on that tree");
                assert!(got.as_ref().is_err_and(|m| m.contains(&why)), "{dir} {args:?}: {got:?}");
            }
        }
        assert_eq!(e.store.head().unwrap(), 2);
        assert_eq!(std::fs::read(&data).unwrap(), b"changed again");

        let home = s.p("home/alice");
        let data_arg = data.display().to_string();
        for args in [&["status"][..], &["log", &data_arg], &["checkpoint", "--all"], &["log", "--root", &var]] {
            assert_eq!(command(&s, &home, args), Ok(0), "{args:?}");
        }
        assert_eq!(command(&s, &home, &["restore", "1", &data_arg]), Ok(0));
        assert_eq!(std::fs::read(&data).unwrap(), b"system");
        // elsewhere, in the tree or not, it is still picked
        for cwd in [s.p("var/srv"), s.top.clone()] {
            assert_eq!(command(&s, &cwd, &["checkpoint"]), Ok(0), "{cwd:?}");
        }
    }
}

#[test]
fn the_home_of_root_is_left_out_whatever_its_shell() {
    for shell in ["/usr/sbin/nologin", "/bin/false"] {
        let mut s = system("root-shell", false);
        s.passwd = format!("root:x:0:0::{}:{shell}\n", s.p("var/admin").display());
        write(&s.p("var/admin/notes"), "mine");
        let e = s.engine(s.var_root());
        e.checkpoint(&s.f.ctx(), "one", false).unwrap();
        let got = recorded(&e);
        assert!(!got.iter().any(|g| under(g, "admin")), "{shell}: {got:?}");
    }
}
