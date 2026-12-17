//! A supervised `ssh -N -L` child, restarted with backoff when it dies and at once when the target changes.
//! Stopping kills the child and waits, so the local socket is gone when `stop` returns.

use crate::driver::no_window;
use crate::files::private_file;
use crate::model::Target;
use crate::ssh::{Endpoint, Forward, forward_args};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LinkState {
    /// No target: the VM is down.
    Idle,
    /// ssh runs but the local end is not bound yet, or it is backing off.
    Connecting,
    Up,
}

pub struct Timing {
    /// A child that lived this long was healthy: the backoff starts over.
    pub healthy_after: Duration,
    pub backoff: Duration,
    pub backoff_max: Duration,
    /// Between looks at whether the local end is bound, until it is: ssh binds it within a
    /// connection's time, and a stat or a refused connect costs next to nothing.
    pub connect_poll: Duration,
}

struct Control {
    target: Option<Target>,
    stop: bool,
    state: LinkState,
    /// How many times ssh has been started, for tests and the log.
    spawned: u32,
}

struct Shared {
    control: Mutex<Control>,
    wake: Condvar,
}

pub struct Forwarder {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Forwarder {
    /// Starts supervising: `make` builds the `-L` for a target, `on_state` hears the link go up or down, ssh stderr goes to `log`.
    pub fn spawn(
        name: &'static str,
        ssh: PathBuf,
        make: impl Fn(&Target) -> Forward + Send + 'static,
        timing: Timing,
        log: Option<PathBuf>,
        on_state: impl Fn(LinkState) + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            control: Mutex::new(Control {
                target: None,
                stop: false,
                state: LinkState::Idle,
                spawned: 0,
            }),
            wake: Condvar::new(),
        });
        let worker = Worker {
            name,
            ssh,
            make: Box::new(make),
            timing,
            log,
            shared: shared.clone(),
            on_state: Box::new(on_state),
        };
        let thread = std::thread::Builder::new()
            .name(format!("forward-{name}"))
            .spawn(move || worker.run())
            .ok();
        Self { shared, thread }
    }

    /// Where to forward to; `None` stops. The same target again changes nothing.
    pub fn set_target(&self, target: Option<Target>) {
        let mut c = self.shared.control.lock().unwrap();
        if c.target != target {
            c.target = target;
            self.shared.wake.notify_all();
        }
    }

    pub fn state(&self) -> LinkState {
        self.shared.control.lock().unwrap().state
    }

    pub fn spawned(&self) -> u32 {
        self.shared.control.lock().unwrap().spawned
    }

    /// Kills the child and ends the supervisor, waiting for both.
    pub fn stop(&mut self) {
        {
            let mut c = self.shared.control.lock().unwrap();
            c.stop = true;
            self.shared.wake.notify_all();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Worker {
    name: &'static str,
    ssh: PathBuf,
    make: Box<dyn Fn(&Target) -> Forward + Send>,
    timing: Timing,
    log: Option<PathBuf>,
    shared: Arc<Shared>,
    on_state: Box<dyn Fn(LinkState) + Send>,
}

enum Wait {
    Stop,
    Changed,
    Timeout,
}

impl Worker {
    fn set_state(&self, state: LinkState) {
        {
            let mut c = self.shared.control.lock().unwrap();
            if c.state == state {
                return;
            }
            c.state = state;
        }
        (self.on_state)(state);
    }

    /// Waits up to `limit` for a stop or for the target to differ from `current`.
    fn wait(&self, current: &Option<Target>, limit: Duration) -> Wait {
        let deadline = Instant::now() + limit;
        let mut c = self.shared.control.lock().unwrap();
        loop {
            if c.stop {
                return Wait::Stop;
            }
            if &c.target != current {
                return Wait::Changed;
            }
            let now = Instant::now();
            if now >= deadline {
                return Wait::Timeout;
            }
            c = self.shared.wake.wait_timeout(c, deadline - now).unwrap().0;
        }
    }

    /// Waits out `backoff` (doubled, or reset if the target changed); false when stopped.
    fn back_off(&self, current: &Option<Target>, backoff: &mut Duration) -> bool {
        match self.wait(current, *backoff) {
            Wait::Stop => return false,
            Wait::Changed => *backoff = self.timing.backoff,
            Wait::Timeout => *backoff = (*backoff * 2).min(self.timing.backoff_max),
        }
        true
    }

    fn spawn_ssh(&self, target: &Target, forward: &Forward) -> std::io::Result<Child> {
        // ssh unlinks a stale socket itself; a plain file in the way is handled here.
        if let Endpoint::Unix(path) = &forward.local {
            let path = std::path::Path::new(path);
            if let Some(dir) = path.parent() {
                // A directory owned or openable by another user is an error, not something to chmod.
                crate::files::ensure_private_dir(dir)?;
            }
            // A socket left by a killed app would pass for the new forward being bound.
            #[cfg(unix)]
            if std::fs::symlink_metadata(path).is_ok_and(|m| {
                use std::os::unix::fs::FileTypeExt;
                m.file_type().is_socket()
            }) {
                let _ = std::fs::remove_file(path);
            }
        }
        let mut cmd = Command::new(&self.ssh);
        cmd.args(forward_args(target, forward))
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        match self.log.as_ref().and_then(|p| private_file(p, false).ok()) {
            Some(mut f) => {
                use std::io::Seek;
                let _ = f.seek(std::io::SeekFrom::End(0));
                cmd.stderr(f);
            }
            None => {
                cmd.stderr(Stdio::null());
            }
        }
        no_window(&mut cmd);
        crate::driver::spawn(&mut cmd)
    }

    /// Whether the local end answers (a socket file, or a TCP listener).
    fn bound(forward: &Forward) -> bool {
        match &forward.local {
            Endpoint::Unix(path) => std::path::Path::new(path).exists(),
            Endpoint::Tcp(host, port) => format!("{host}:{port}")
                .parse::<SocketAddr>()
                .is_ok_and(|a| TcpStream::connect_timeout(&a, Duration::from_millis(300)).is_ok()),
        }
    }

    fn run(self) {
        let mut backoff = self.timing.backoff;
        loop {
            if self.shared.control.lock().unwrap().target.is_none() {
                self.set_state(LinkState::Idle);
            }
            let target = {
                let mut c = self.shared.control.lock().unwrap();
                while !c.stop && c.target.is_none() {
                    c = self.shared.wake.wait(c).unwrap();
                }
                if c.stop {
                    break;
                }
                c.target.clone()
            };
            let Some(target) = target else { continue };
            let current = Some(target.clone());
            self.set_state(LinkState::Connecting);

            let forward = (self.make)(&target);
            let started = Instant::now();
            let child = self.spawn_ssh(&target, &forward);
            self.shared.control.lock().unwrap().spawned += 1;
            let mut child = match child {
                Ok(c) => c,
                Err(e) => {
                    crate::info!("{}: could not run {}: {e}", self.name, self.ssh.display());
                    if !self.back_off(&current, &mut backoff) {
                        break;
                    }
                    continue;
                }
            };
            crate::info!(
                "{}: forwarding to {}@{}:{} (ssh pid {})",
                self.name,
                target.user,
                target.host,
                target.port,
                child.id()
            );

            let mut stopping = false;
            let mut up = false;
            loop {
                let poll = if up {
                    Duration::from_millis(100)
                } else {
                    self.timing.connect_poll
                };
                match self.wait(&current, poll) {
                    Wait::Stop => {
                        stopping = true;
                        break;
                    }
                    Wait::Changed => break,
                    Wait::Timeout => {}
                }
                match child.try_wait() {
                    Ok(Some(status)) => {
                        crate::info!("{}: ssh exited ({status})", self.name);
                        break;
                    }
                    Err(_) => break,
                    Ok(None) => {}
                }
                // ssh holds the local end until it exits, so once bound it stays so.
                up = up || Self::bound(&forward);
                self.set_state(if up {
                    LinkState::Up
                } else {
                    LinkState::Connecting
                });
            }
            let _ = child.kill();
            let _ = child.wait();
            self.set_state(LinkState::Connecting);
            if let Endpoint::Unix(path) = &forward.local {
                let _ = std::fs::remove_file(path);
            }
            if stopping {
                break;
            }
            if started.elapsed() >= self.timing.healthy_after {
                backoff = self.timing.backoff;
            }
            let changed = {
                let c = self.shared.control.lock().unwrap();
                c.target != current
            };
            if changed {
                backoff = self.timing.backoff;
                continue;
            }
            if !self.back_off(&current, &mut backoff) {
                break;
            }
        }
        self.set_state(LinkState::Idle);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::files::scratch;

    fn target(port: u16) -> Target {
        Target {
            host: "127.0.0.1".into(),
            port,
            user: "eric".into(),
            uid: 1000,
            key: PathBuf::from("/k"),
            known_hosts: PathBuf::from("/h"),
        }
    }

    fn timing() -> Timing {
        Timing {
            healthy_after: Duration::from_secs(60),
            backoff: Duration::from_millis(20),
            backoff_max: Duration::from_millis(80),
            connect_poll: Duration::from_millis(5),
        }
    }

    /// A fake ssh that logs its arguments, creates the socket file named by `-L`, then sleeps.
    fn fake_ssh(dir: &std::path::Path, body: &str) -> PathBuf {
        let p = dir.join("ssh");
        crate::files::write_script(
            &p,
            &format!(
                "#!/bin/sh\necho \"$*\" >> \"{}/calls\"\n{body}\n",
                dir.display()
            ),
        );
        p
    }

    fn calls(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    fn until(what: &str, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn unix_forward(dir: &std::path::Path) -> impl Fn(&Target) -> Forward + Send + 'static + use<> {
        let local = dir.join("sock/podman.sock").to_string_lossy().into_owned();
        move |t: &Target| Forward {
            local: Endpoint::Unix(local.clone()),
            remote: Endpoint::Unix(t.podman_socket()),
        }
    }

    const BIND: &str = r#"for a in "$@"; do case $a in /*:/*) s=${a%%:*}; : > "$s";; esac; done
exec sleep 30"#;

    #[test]
    fn it_starts_when_there_is_a_target_and_stops_without_one() {
        let dir = scratch("fwd-basic");
        let ssh = fake_ssh(&dir, BIND);
        let mut f = Forwarder::spawn("podman", ssh, unix_forward(&dir), timing(), None, |_| {});
        assert_eq!(f.state(), LinkState::Idle);
        f.set_target(Some(target(40001)));
        until("up", || f.state() == LinkState::Up);
        assert!(dir.join("sock/podman.sock").exists());
        assert!(calls(&dir)[0].contains("-p 40001"));
        f.set_target(None);
        until("idle", || !dir.join("sock/podman.sock").exists());
        f.stop();
        assert_eq!(f.state(), LinkState::Idle);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_socket_left_by_a_killed_app_is_not_taken_for_the_new_forward() {
        let dir = scratch("fwd-stale");
        // A short path: a unix socket's name is limited to about a hundred bytes.
        let short = PathBuf::from(format!("/tmp/agd-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&short);
        std::fs::create_dir_all(&short).unwrap();
        std::fs::set_permissions(&short, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let sock = short.join("podman.sock");
        drop(std::os::unix::net::UnixListener::bind(&sock).unwrap());
        assert!(sock.exists());
        // This ssh binds late: until then the forward is not up.
        let ssh = fake_ssh(&dir, &format!("sleep 0.4\n{BIND}"));
        let local = sock.to_string_lossy().into_owned();
        let make = move |t: &Target| Forward {
            local: Endpoint::Unix(local.clone()),
            remote: Endpoint::Unix(t.podman_socket()),
        };
        let mut f = Forwarder::spawn("podman", ssh, make, timing(), None, |_| {});
        f.set_target(Some(target(40001)));
        until("ssh started", || !calls(&dir).is_empty());
        assert_ne!(f.state(), LinkState::Up, "the stale file was removed");
        until("up", || f.state() == LinkState::Up);
        f.stop();
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&short).unwrap();
    }

    #[test]
    fn a_new_ssh_port_restarts_the_forward() {
        let dir = scratch("fwd-port");
        let ssh = fake_ssh(&dir, BIND);
        let mut f = Forwarder::spawn("podman", ssh, unix_forward(&dir), timing(), None, |_| {});
        f.set_target(Some(target(40001)));
        until("first", || calls(&dir).len() == 1);
        f.set_target(Some(target(40002)));
        until("second", || calls(&dir).len() == 2);
        let c = calls(&dir);
        assert!(
            c[0].contains("-p 40001") && c[1].contains("-p 40002"),
            "{c:?}"
        );
        f.set_target(Some(target(40002)));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(calls(&dir).len(), 2);
        f.stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_dying_ssh_is_restarted_with_backoff() {
        let dir = scratch("fwd-die");
        let ssh = fake_ssh(&dir, "exit 255");
        let mut f = Forwarder::spawn("openshell", ssh, unix_forward(&dir), timing(), None, |_| {});
        f.set_target(Some(target(40001)));
        until("three starts", || calls(&dir).len() >= 3);
        assert_ne!(f.state(), LinkState::Up);
        f.stop();
        let n = calls(&dir).len();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(calls(&dir).len(), n, "no restarts after stop");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stop_kills_the_child() {
        let dir = scratch("fwd-kill");
        let ssh = fake_ssh(
            &dir,
            &format!("echo $$ > \"{}/pid\"\n{BIND}", dir.display()),
        );
        let mut f = Forwarder::spawn("podman", ssh, unix_forward(&dir), timing(), None, |_| {});
        f.set_target(Some(target(40001)));
        until("pid", || {
            dir.join("pid").exists() && f.state() == LinkState::Up
        });
        let pid: i32 = std::fs::read_to_string(dir.join("pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        f.stop();
        // SAFETY: signal 0 only probes for the process.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!alive, "ssh is gone once stop returns");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_ssh_does_not_spin_or_panic() {
        let dir = scratch("fwd-missing");
        let mut f = Forwarder::spawn(
            "podman",
            dir.join("no-ssh"),
            unix_forward(&dir),
            timing(),
            None,
            |_| {},
        );
        f.set_target(Some(target(1)));
        std::thread::sleep(Duration::from_millis(150));
        assert_ne!(f.state(), LinkState::Up);
        f.stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
