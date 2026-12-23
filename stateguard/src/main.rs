use stateguard::cli::{self, Env, Parsed};
use stateguard::config::Config;
use stateguard::engine::Ctx;
use stateguard::error::{Error, Kind, Result};
use stateguard::{config, service, sys};
use std::ffi::OsString;
use std::io::Write;
use std::process::Command;

/// What a command killed by SIGPIPE shows in a shell: 128 + 13.
const EXIT_CLOSED_STDOUT: i32 = 141;

/// Standard output that notes when the reader has gone away.
struct Stdout {
    inner: std::io::Stdout,
    closed: bool,
}

impl Stdout {
    fn note<T>(&mut self, r: std::io::Result<T>) -> std::io::Result<T> {
        if r.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe) {
            self.closed = true;
        }
        r
    }
}

impl Write for Stdout {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let r = self.inner.write(buf);
        self.note(r)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        let r = self.inner.flush();
        self.note(r)
    }
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let code = match real_main(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("stateguard: {}", e.msg);
            e.exit_code()
        }
    };
    std::process::exit(code);
}

fn real_main(args: &[OsString]) -> Result<i32> {
    let p = cli::parse(args)?;
    let mut out = Stdout { inner: std::io::stdout(), closed: false };
    let res = match p.cmd.as_str() {
        "help" => writeln!(out, "{}", cli::USAGE).map(|()| 0).map_err(Error::from),
        "version" => writeln!(out, "stateguard {}", env!("CARGO_PKG_VERSION")).map(|()| 0).map_err(Error::from),
        "serve" => service::serve(&p).map(|()| 0),
        "run" => run(&p),
        _ => dispatch(&p, args, &mut out, &mut std::io::stderr()),
    };
    let _ = out.flush();
    if out.closed {
        return Ok(EXIT_CLOSED_STDOUT);
    }
    res
}

fn user_mode_env(p: &Parsed) -> Result<Env> {
    let path = p.config.clone().unwrap_or_else(Config::user_config_path);
    let mut cfg = Config::load_files(std::slice::from_ref(&path))?;
    if !cfg.state_dir_set {
        cfg.state_dir = Config::user_state_dir();
    }
    let ctx = Ctx::local();
    let cwd = std::env::current_dir()?;
    let mut roots = cfg.user_roots(ctx.uid);
    if let Some(r) = &p.root {
        let abs = cli::absolute(&cwd, r);
        if !roots.iter().any(|x| cli::below_root(&abs, &x.path, ctx.ids).is_some()) {
            cfg.roots.push(config::RawRoot { path: abs.display().to_string(), ..Default::default() });
            roots = cfg.user_roots(ctx.uid);
        }
    }
    if roots.is_empty() {
        return Err(Error::not_found(format!(
            "no directory is protected: name one with --root DIR, or add `[[root]]` and `path = \"DIR\"` to {}",
            path.display()
        )));
    }
    Ok(Env { cwd, ctx, cfg, roots, skipped: vec![], system: false })
}

fn system_env(p: &Parsed) -> Result<Env> {
    let cfg = match &p.system_config {
        Some(f) => Config::load_files(std::slice::from_ref(f))?,
        None => Config::load_system()?,
    };
    let (roots, skipped) = cfg.system_roots();
    Ok(Env { cwd: std::env::current_dir()?, ctx: Ctx::local(), cfg, roots, skipped, system: true })
}

/// Run a command in whichever mode applies and write its output to `out`/`err`.
fn dispatch(p: &Parsed, args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let wants_user = p.user || std::env::var("STATEGUARD_MODE").is_ok_and(|v| v == "user");
    if wants_user {
        return cli::execute(p, &user_mode_env(p)?, out, err);
    }
    if sys::geteuid() == 0 || p.local {
        return cli::execute(p, &system_env(p)?, out, err);
    }
    let socket = service::socket_path(p);
    match service::call(&socket, args, &std::env::current_dir()?, out, err) {
        Err(e) if !socket.exists() && Config::user_config_path().exists() => {
            let _ = e;
            cli::execute(p, &user_mode_env(p)?, out, err)
        }
        r => r,
    }
}

fn base_flags(p: &Parsed) -> Vec<OsString> {
    let mut a: Vec<OsString> = vec![];
    if p.user && p.config.is_none() {
        a.push("--user".into());
    }
    if let Some(c) = &p.config {
        a.push("--config".into());
        a.push(c.clone().into());
    }
    if let Some(r) = &p.root {
        a.push("--root".into());
        a.push(r.clone().into());
    }
    if p.local {
        a.push("--local".into());
    }
    if let Some(c) = &p.system_config {
        a.push("--system-config".into());
        a.push(c.clone().into());
    }
    if let Some(s) = &p.socket {
        a.push("--socket".into());
        a.push(s.clone().into());
    }
    a
}

struct Cp {
    code: i32,
    revision: Option<u64>,
    head: Option<u64>,
    oldest: Option<u64>,
}

fn checkpoint_via(p: &Parsed, label: &str) -> Result<Cp> {
    let mut args: Vec<OsString> = vec!["checkpoint".into(), "-m".into(), label.into(), "--json".into()];
    args.extend(base_flags(p));
    let cp = cli::parse(&args)?;
    let mut out = Vec::new();
    let code = dispatch(&cp, &args, &mut out, &mut std::io::stderr())?;
    let v = serde_json::from_slice::<serde_json::Value>(&out).ok();
    let num = |k: &str| v.as_ref().and_then(|v| v.get(k)).and_then(serde_json::Value::as_u64);
    Ok(Cp { code, revision: num("revision"), head: num("head"), oldest: num("oldest") })
}

/// What `run` says once the checkpoint after the command is done.
#[derive(Debug, PartialEq, Eq)]
enum After {
    Failed(String),
    Nothing,
    One(u64),
    Several {
        first: u64,
        last: u64,
    },
    /// Retention has removed the state before the command, so there is no undo.
    Pruned(u64),
}

/// `before` is the newest revision after the first checkpoint, when known.
fn after_command(res: &Result<Cp>, before: Option<u64>) -> After {
    let cp = match res {
        Err(e) => return After::Failed(e.msg.clone()),
        Ok(cp) if cp.code != 0 => return After::Failed(format!("the checkpoint exited with status {}", cp.code)),
        Ok(cp) => cp,
    };
    match (before, cp.head.or(cp.revision)) {
        (Some(b), Some(h)) => match h.saturating_sub(b) {
            0 => After::Nothing,
            _ if cp.oldest.is_some_and(|o| o > b) => After::Pruned(h),
            1 => After::One(h),
            _ => After::Several { first: b + 1, last: h },
        },
        _ => cp.revision.map_or(After::Nothing, After::One),
    }
}

/// `arg` as a shell takes it.
fn quoted(arg: &OsString) -> String {
    let s = arg.to_string_lossy();
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "_./=:-".contains(c)) {
        s.into_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn run(p: &Parsed) -> Result<i32> {
    let Some(prog) = p.command.first() else { return Err(Error::usage("usage: stateguard run [-m LABEL] -- COMMAND [ARGS...]")) };
    let cmdline = p.command.iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ");
    let label = p.label.clone().unwrap_or_else(|| cmdline.clone());
    let mut before = None;
    match checkpoint_via(p, &format!("before: {label}")) {
        Ok(cp) if cp.code == 0 => before = cp.head.or(cp.revision),
        Ok(cp) if !p.force => return Ok(cp.code),
        Err(e) if !p.force => return Err(e),
        _ => eprintln!("stateguard: continuing without a checkpoint (--force)"),
    }
    let status =
        Command::new(prog).args(&p.command[1..]).status().map_err(|e| Error::new(Kind::Other, format!("{}: {e}", prog.to_string_lossy())))?;
    let code = status.code().unwrap_or_else(|| {
        use std::os::unix::process::ExitStatusExt;
        128 + status.signal().unwrap_or(0)
    });
    // the advice must reach the same history
    let sg = std::iter::once("stateguard".to_string()).chain(base_flags(p).iter().map(quoted)).collect::<Vec<_>>().join(" ");
    match after_command(&checkpoint_via(p, &format!("{label} (exit {code})")), before) {
        After::Failed(why) => eprintln!("stateguard: the checkpoint after the command failed: {why}"),
        _ if p.quiet => {}
        After::Nothing => eprintln!("stateguard: `{cmdline}` changed nothing under the protected tree"),
        After::One(n) => eprintln!("stateguard: revision {n} holds what `{cmdline}` changed; undo it with: {sg} undo {n}"),
        After::Several { first, last } => eprintln!(
            "stateguard: revisions {first} to {last} hold what `{cmdline}` changed, because another checkpoint ran meanwhile; \
             `{sg} undo {last}` reverts only the last part; `{sg} restore {}` puts the tree back as it was before the command",
            first - 1
        ),
        After::Pruned(n) => {
            eprintln!(
                "stateguard: `{cmdline}` is recorded up to revision {n}, but retention has already removed the state before it: it cannot be undone"
            )
        }
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cp(code: i32, revision: Option<u64>, head: Option<u64>) -> Result<Cp> {
        Ok(Cp { code, revision, head, oldest: Some(1) })
    }

    #[test]
    fn no_undo_is_offered_once_the_state_before_the_command_is_gone() {
        let res = Ok(Cp { code: 0, revision: Some(5), head: Some(5), oldest: Some(5) });
        assert_eq!(after_command(&res, Some(4)), After::Pruned(5));
        assert_eq!(after_command(&res, Some(5)), After::Nothing);
    }

    #[test]
    fn a_failed_checkpoint_is_never_reported_as_no_change() {
        assert_eq!(after_command(&cp(1, None, None), Some(3)), After::Failed("the checkpoint exited with status 1".into()));
        assert_eq!(after_command(&cp(5, None, Some(3)), Some(3)), After::Failed("the checkpoint exited with status 5".into()));
        assert_eq!(after_command(&Err(Error::other("boom")), Some(3)), After::Failed("boom".into()));
    }

    #[test]
    fn the_message_depends_on_how_many_revisions_the_command_spanned() {
        assert_eq!(after_command(&cp(0, None, Some(3)), Some(3)), After::Nothing);
        assert_eq!(after_command(&cp(0, Some(4), Some(4)), Some(3)), After::One(4));
        assert_eq!(after_command(&cp(0, None, Some(4)), Some(3)), After::One(4));
        assert_eq!(after_command(&cp(0, Some(5), Some(5)), Some(3)), After::Several { first: 4, last: 5 });
        assert_eq!(after_command(&cp(0, None, Some(6)), Some(3)), After::Several { first: 4, last: 6 });
    }

    #[test]
    fn without_a_first_checkpoint_the_new_revision_is_all_there_is() {
        assert_eq!(after_command(&cp(0, Some(4), Some(4)), None), After::One(4));
        assert_eq!(after_command(&cp(0, None, Some(4)), None), After::Nothing);
    }
}
