//! System mode. Request: a JSON line `{"argv","cwd"}`; reply: frames `kind:u8 len:u32le
//! data` (1 stdout, 2 stderr, 3 exit status, last). The caller is the socket peer.

use crate::cli::{self, Env, Parsed};
use crate::config::Config;
use crate::engine::{user_name, Ctx};
use crate::error::{Error, Kind, Result};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
struct Request {
    argv: Vec<Vec<u8>>,
    cwd: Vec<u8>,
}

struct Framed<'a> {
    kind: u8,
    sock: &'a UnixStream,
}

impl Write for Framed<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for chunk in buf.chunks(1 << 20) {
            let mut s = self.sock;
            s.write_all(&[self.kind])?;
            s.write_all(&(chunk.len() as u32).to_le_bytes())?;
            s.write_all(chunk)?;
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Send `argv` to the service and replay its output. Returns the exit status.
pub fn call(socket: &Path, args: &[OsString], cwd: &Path, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let mut s = UnixStream::connect(socket)
        .map_err(|e| Error::new(Kind::Other, format!("cannot reach the stateguard service at {}: {e}", socket.display())))?;
    let req = Request { argv: args.iter().map(|a| a.as_bytes().to_vec()).collect(), cwd: cwd.as_os_str().as_bytes().to_vec() };
    let mut line = serde_json::to_vec(&req).map_err(|e| Error::other(e.to_string()))?;
    line.push(b'\n');
    s.write_all(&line)?;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let mut head = [0u8; 5];
        s.read_exact(&mut head).map_err(|e| Error::other(format!("the service closed the connection: {e}")))?;
        let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if buf.len() < len {
            buf.resize(len, 0);
        }
        s.read_exact(&mut buf[..len])?;
        match head[0] {
            1 => out.write_all(&buf[..len])?,
            2 => err.write_all(&buf[..len])?,
            3 if len == 4 => return Ok(i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])),
            _ => return Err(Error::other("bad reply from the service")),
        }
    }
}

pub fn socket_path(p: &Parsed) -> PathBuf {
    p.socket.clone().or_else(|| std::env::var_os("STATEGUARD_SOCKET").map(PathBuf::from)).unwrap_or_else(|| PathBuf::from(crate::config::SOCKET_PATH))
}

/// The configuration of a running service: given with `--config` for tests,
/// the system files otherwise.
fn load_config(path: &Option<PathBuf>) -> Result<Config> {
    match path {
        Some(f) => Config::load_files(std::slice::from_ref(f)),
        None => Config::load_system(),
    }
}

/// Listen on the socket systemd passes us, or on `--socket`.
pub fn serve(p: &Parsed) -> Result<()> {
    let listener = match std::env::var("LISTEN_FDS").ok().and_then(|n| n.parse::<i32>().ok()).filter(|&n| n >= 1) {
        // SAFETY: systemd hands us the descriptor at 3 for this purpose.
        Some(_) if std::env::var("LISTEN_PID").ok().and_then(|v| v.parse().ok()) == Some(std::process::id()) => unsafe {
            UnixListener::from_raw_fd(3)
        },
        _ => {
            let path = socket_path(p);
            if let Some(d) = path.parent() {
                std::fs::create_dir_all(d)?;
            }
            let _ = std::fs::remove_file(&path);
            let l = UnixListener::bind(&path)?;
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
            l
        }
    };
    // SAFETY: children are not waited for; the kernel reaps them.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        // SAFETY: the process is single-threaded, so fork is safe.
        match unsafe { libc::fork() } {
            0 => {
                drop(listener);
                // SAFETY: a command this worker runs has to be waited for.
                unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
                let code = match handle(&conn, &p.system_config) {
                    Ok(()) => 0,
                    Err(e) => {
                        eprintln!("stateguard: {e}");
                        1
                    }
                };
                // SAFETY: leave without running the parent's destructors.
                unsafe { libc::_exit(code) };
            }
            -1 => eprintln!("stateguard: fork failed: {}", std::io::Error::last_os_error()),
            _ => {}
        }
    }
    Ok(())
}

fn handle(conn: &UnixStream, config: &Option<PathBuf>) -> Result<()> {
    let (uid, gid, _pid) = crate::sys::peer_credentials(conn.as_raw_fd())?;
    conn.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
    let mut line = String::new();
    BufReader::new(conn.take(1 << 20)).read_line(&mut line)?;
    conn.set_read_timeout(None)?;
    // A client that stops reading must not hold the store's read lock for ever.
    conn.set_write_timeout(Some(std::time::Duration::from_secs(60)))?;
    let mut out = Framed { kind: 1, sock: conn };
    let mut err = Framed { kind: 2, sock: conn };
    let notice_sock = conn.try_clone()?;
    crate::store::set_wait_notice(Some(Box::new(move |msg| {
        let _ = writeln!(Framed { kind: 2, sock: &notice_sock }, "{msg}");
    })));
    let code = match run_request(&line, uid, gid, config, &mut out, &mut err) {
        Ok(c) => c,
        Err(e) => {
            let _ = writeln!(err, "stateguard: {}", e.msg);
            e.exit_code()
        }
    };
    // A client that has gone away (a closed pipe on its side) is not an error here
    let mut s = conn;
    let _ = s.write_all(&[3, 4, 0, 0, 0]).and_then(|()| s.write_all(&code.to_le_bytes()));
    Ok(())
}

fn run_request(line: &str, uid: u32, gid: u32, config: &Option<PathBuf>, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32> {
    let req: Request = serde_json::from_str(line).map_err(|e| Error::usage(format!("bad request: {e}")))?;
    let args: Vec<OsString> = req.argv.into_iter().map(OsString::from_vec).collect();
    let p = cli::parse(&args)?;
    if matches!(p.cmd.as_str(), "serve" | "run" | "help" | "version") || p.user {
        return Err(Error::usage(format!("`{}` is not served", p.cmd)));
    }
    let cwd = PathBuf::from(OsString::from_vec(req.cwd));
    if !cwd.is_absolute() {
        return Err(Error::usage("the working directory must be absolute"));
    }
    let cfg = load_config(config)?;
    let (mut roots, mut skipped) = cfg.system_roots();
    let ids = (uid != 0).then_some((uid, gid));
    if uid != 0 {
        roots.retain(|r| r.owner == uid);
        skipped.retain(|s| s.owner == uid);
        let name = user_name(uid);
        crate::sys::set_groups(&crate::sys::group_list(&name, gid)?)?;
    }
    let ctx = Ctx { uid, who: user_name(uid), ids };
    let env = Env { cwd, ctx, cfg, roots, skipped, system: true };
    cli::execute(&p, &env, out, err)
}
