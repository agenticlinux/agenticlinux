//! Lifecycle engine: boot or adopt the VM, provision the guest, forward podman and OpenShell, watch, power off on Quit.
//! Runs on one thread and sees the world only through `Driver` and `Tools`, so tests use a fake vmmbox.

use crate::apps::WebApp;
use crate::config::Config;
use crate::driver::{self, Cancel, Driver, Output};
use crate::forward::{Forwarder, LinkState, Timing as FwdTiming};
use crate::guest::{self, Stage};
use crate::info;
use crate::model::{OpenShellStatus, PodmanStatus, Progress, Snapshot, State, VmInfo};
use crate::ping;
use crate::poweroff;
use crate::ssh::{Endpoint, Forward};
use crate::timeline::{Kind, Timeline};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// How long one ask of the podman API gets on the host side.
const PING_TIMEOUT: Duration = Duration::from_secs(10);

/// Told whenever the snapshot changes, and once when the engine is done.
pub trait Observer: Send + Sync {
    fn changed(&self, snapshot: &Snapshot);
    fn done(&self) {}
}

/// The host programs the integrations use; `None` is a program the host lacks.
#[derive(Clone, Debug, Default)]
pub struct Tools {
    pub ssh: Option<PathBuf>,
}

impl Tools {
    /// The host's ssh; `AGENTICDESKTOP_SSH` overrides the search, or `none` for no program.
    pub fn discover() -> Self {
        Self {
            ssh: crate::tools::client_from_env_or("AGENTICDESKTOP_SSH", crate::ssh::find_ssh),
        }
    }
}

pub type Discover = Box<dyn Fn() -> Tools + Send + Sync>;

/// What was learned about the guest's podman is about one boot.
fn forget_podman_health(s: &mut Snapshot) {
    s.podman.answering = None;
    s.podman.answer_reason.clear();
}

#[derive(Debug)]
enum Command {
    Quit,
    Restart,
}

#[derive(Debug)]
enum Interrupt {
    Quit,
    Restart,
    /// The VM stopped or was restarted by someone else.
    Gone,
    Failed(String),
}

type Step<T> = Result<T, Interrupt>;

impl From<Command> for Interrupt {
    fn from(c: Command) -> Self {
        match c {
            Command::Quit => Interrupt::Quit,
            Command::Restart => Interrupt::Restart,
        }
    }
}

struct Forwarders {
    podman: Option<Forwarder>,
    openshell: Forwarder,
    web: Vec<Forwarder>,
}

struct Inner {
    cfg: Config,
    driver: Arc<dyn Driver>,
    observers: Vec<Arc<dyn Observer>>,
    snap: Mutex<Snapshot>,
    /// Held from commit until observers are told, so they hear changes in order.
    publish: Mutex<()>,
    cancel: Cancel,
    tx: Sender<Command>,
    quitting: AtomicBool,
    stopped: AtomicBool,
    done: AtomicBool,
    forwarders: Mutex<Option<Forwarders>>,
    /// The phases of the cycle under way, for what the forwarders' threads see.
    timeline: Mutex<Option<Timeline>>,
    /// A podman socket is forwarded to the host, so both ends count for `forwarders_ready`.
    podman_link: AtomicBool,
}

impl Inner {
    fn update(&self, f: impl FnOnce(&mut Snapshot)) {
        // Not held while observers run (they may call back), but ordering holds across threads.
        let _publishing = self.publish.lock().unwrap_or_else(|e| e.into_inner());
        let snap = {
            let mut s = self.snap.lock().unwrap();
            let before = s.clone();
            f(&mut s);
            if *s == before {
                return;
            }
            s.clone()
        };
        for o in &self.observers {
            o.changed(&snap);
        }
    }

    fn set_state(&self, state: State, detail: &str) {
        info!(
            "state: {}",
            crate::model::with_detail(&state.label(), detail)
        );
        self.update(|s| {
            if s.state != state {
                s.progress = None;
            }
            s.state = state;
            s.detail = detail.to_string();
        });
    }

    fn set_progress(&self, progress: Option<Progress>) {
        self.update(|s| s.progress = progress);
    }

    /// A forwarder's link changed: records it and marks the timeline, before the new state can be
    /// read, so whatever acts on a link being up (the probes, and so Ready) finds its marks.
    fn link_changed(&self, f: impl FnOnce(&mut Snapshot)) {
        self.update(|s| {
            f(s);
            self.mark_links(s);
        });
    }

    fn mark_links(&self, s: &Snapshot) {
        let (podman, gateway) = (s.podman.socket_up, s.openshell.forward_up);
        if let Some(tl) = self.timeline.lock().unwrap().as_ref() {
            if podman || gateway {
                tl.mark("ssh_ok");
            }
            if gateway && (podman || !self.podman_link.load(Ordering::SeqCst)) {
                tl.mark("forwarders_ready");
            }
        }
    }
}

/// What the front-ends and the control thread hold.
#[derive(Clone)]
pub struct Handle(Arc<Inner>);

impl Handle {
    pub fn snapshot(&self) -> Snapshot {
        self.0.snap.lock().unwrap().clone()
    }

    pub fn config(&self) -> &Config {
        &self.0.cfg
    }

    /// Quit: stop the forwarders, power the VM off, exit. Safe to call again; `is_done` tells when finished.
    pub fn quit(&self) {
        if !self.0.quitting.swap(true, Ordering::SeqCst) {
            info!("quit requested");
            self.0.cancel.cancel();
            let _ = self.0.tx.send(Command::Quit);
        }
    }

    pub fn restart(&self) {
        if !self.0.quitting.load(Ordering::SeqCst) {
            let _ = self.0.tx.send(Command::Restart);
        }
    }

    pub fn is_done(&self) -> bool {
        self.0.done.load(Ordering::SeqCst)
    }

    /// Runs `app`'s script and returns its output. Blocks until the UI listens, the first time for
    /// minutes; `on_line` gets its progress (see `opening`).
    pub fn start_web_app(
        &self,
        app: WebApp,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<String, String> {
        let snap = self.snapshot();
        if snap.state != State::Ready {
            return Err("the VM is not ready".into());
        }
        // `vmmbox run` must name the image the VM was made from.
        let image = self.0.cfg.for_vm(snap.vm.as_ref()).image;
        let script = app.open_script();
        let out = self
            .0
            .driver
            .exec_watched(&image, &["bash", "-c", &script], &self.0.cancel, on_line)
            .map_err(|e| e.to_string())?;
        if out.ok() {
            Ok(out.stdout)
        } else {
            Err(out.reason())
        }
    }
}

pub struct Engine {
    /// The settings for the VM that exists: its own image, unless one was named (see `Config::for_vm`).
    eff: RefCell<Config>,
    /// When the start under way began: a restart's request, else the cycle's own beginning.
    origin: Cell<Option<Instant>>,
    /// The guest is the desktop image: its gateway is started by `provision.sh`, so its forward needs no more guest scripts.
    fast: Cell<bool>,
    inner: Arc<Inner>,
    rx: Receiver<Command>,
    discover: Discover,
    /// Units still running with the old environment and owed a restart, kept across failed provisioning and new boots.
    restart_podman: Cell<bool>,
    restart_openshell: Cell<bool>,
    /// Why the gateway did not come up in the last configuration, if it did not.
    gateway_problem: RefCell<String>,
    /// The VM was powered off by this engine and not booted since, so Quit has nothing to stop.
    known_off: Cell<bool>,
    /// A restart's power off took this long (until the VM was off), for the start that follows it.
    restart_took: Cell<Option<Duration>>,
}

impl Engine {
    pub fn new(
        cfg: Config,
        driver: Arc<dyn Driver>,
        discover: Discover,
        observers: Vec<Arc<dyn Observer>>,
    ) -> (Engine, Handle) {
        let (tx, rx) = channel();
        let mut first = Snapshot::new();
        first.last_stop = poweroff::load(&cfg.files);
        let inner = Arc::new(Inner {
            cfg,
            driver,
            observers,
            snap: Mutex::new(first),
            publish: Mutex::new(()),
            cancel: Cancel::default(),
            tx,
            quitting: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            done: AtomicBool::new(false),
            forwarders: Mutex::new(None),
            timeline: Mutex::new(None),
            podman_link: AtomicBool::new(false),
        });
        let eff = RefCell::new(inner.cfg.clone());
        (
            Engine {
                eff,
                origin: Cell::new(None),
                fast: Cell::new(false),
                inner: inner.clone(),
                rx,
                discover,
                restart_podman: Cell::new(false),
                restart_openshell: Cell::new(false),
                gateway_problem: RefCell::new(String::new()),
                known_off: Cell::new(false),
                restart_took: Cell::new(None),
            },
            Handle(inner),
        )
    }

    /// Runs until Quit; returns whether the VM is off.
    pub fn run(self) -> bool {
        let mut failures = 0u32;
        // A restart that did not go through, for the next pass.
        let mut again = None;
        loop {
            let step = match again.take() {
                Some(why) => Err(why),
                None => self.cycle(),
            };
            match step {
                Ok(()) => {}
                Err(Interrupt::Quit) => break,
                Err(Interrupt::Restart) => {
                    failures = 0;
                    if self.restart_pass(&mut again) {
                        break;
                    }
                }
                Err(Interrupt::Gone) => {
                    self.set_targets(None);
                    self.inner.update(forget_podman_health);
                    self.inner
                        .set_state(State::Starting, "the VM stopped or was restarted");
                    if let Some(c) = self.sleep(Duration::from_millis(500)) {
                        if matches!(c, Command::Quit) {
                            break;
                        }
                        if self.restart_pass(&mut again) {
                            break;
                        }
                    }
                }
                Err(Interrupt::Failed(msg)) => {
                    failures += 1;
                    info!("failed: {msg}");
                    self.set_targets(None);
                    self.inner.set_state(State::Error(msg), "");
                    let t = &self.inner.cfg.timing;
                    let wait = (t.retry * 2u32.saturating_pow(failures - 1)).min(t.retry_max);
                    match self.sleep(wait) {
                        Some(Command::Quit) => break,
                        Some(Command::Restart) => {
                            failures = 0;
                            if self.restart_pass(&mut again) {
                                break;
                            }
                        }
                        None => {}
                    }
                }
            }
            if self.inner.quitting.load(Ordering::SeqCst) {
                break;
            }
        }
        self.shutdown()
    }

    /// A restart; one that failed is left in `again`. True on Quit.
    fn restart_pass(&self, again: &mut Option<Interrupt>) -> bool {
        match self.restart_vm() {
            Ok(()) => false,
            Err(Interrupt::Quit) => true,
            Err(other) => {
                *again = Some(other);
                false
            }
        }
    }

    /// Waits up to `limit`, or until a command arrives.
    fn sleep(&self, limit: Duration) -> Option<Command> {
        if self.inner.quitting.load(Ordering::SeqCst) {
            return Some(Command::Quit);
        }
        match self.rx.recv_timeout(limit) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Command::Quit),
        }
    }

    fn poll(&self) -> Step<()> {
        if self.inner.quitting.load(Ordering::SeqCst) {
            return Err(Interrupt::Quit);
        }
        match self.rx.try_recv() {
            Ok(c) => Err(c.into()),
            Err(_) => Ok(()),
        }
    }

    fn drv<T>(&self, r: Result<T, driver::Error>) -> Step<T> {
        r.map_err(|e| match e {
            driver::Error::Cancelled => Interrupt::Quit,
            other => Interrupt::Failed(other.to_string()),
        })
    }

    fn find_vm(&self) -> Step<Option<VmInfo>> {
        self.poll()?;
        let vms = self.drv(self.inner.driver.ps(&self.inner.cancel))?;
        Ok(vms.into_iter().find(|v| v.name == self.inner.cfg.vm_name()))
    }

    fn running_vm(&self) -> Step<VmInfo> {
        match self.find_vm()? {
            Some(vm) if vm.is_running() => Ok(vm),
            _ => Err(Interrupt::Failed(
                "vmmbox started the VM but it is not running".into(),
            )),
        }
    }

    fn boot_vm(&self, existed: bool) -> Step<VmInfo> {
        self.poll()?;
        self.known_off.set(false);
        let inner = &self.inner;
        let eff = self.eff.borrow().clone();
        // The desktop image is pulled once: a VM made from one that is there is only Starting.
        let pulling =
            !existed && (!eff.fast() || inner.driver.has_image(&eff.full_image()) != Some(true));
        inner.set_state(
            if pulling {
                State::Pulling
            } else {
                State::Starting
            },
            "",
        );
        let _download = pulling.then(|| {
            let inner = inner.clone();
            crate::pull::watch(&eff.full_image(), move |p| {
                inner.update(|s| {
                    if s.state == State::Pulling {
                        s.progress = Some(p);
                    }
                })
            })
        });
        let mut progress = |line: &str| {
            info!("vmmbox: {line}");
            let starting = line.starts_with("Starting")
                || line.starts_with("Creating VM")
                || line.starts_with("Waiting for");
            let snap_state = inner.snap.lock().unwrap().state.clone();
            if starting && snap_state != State::Starting {
                if snap_state == State::Pulling
                    && let Some(tl) = inner.timeline.lock().unwrap().as_ref()
                {
                    tl.mark("pulled");
                }
                inner.set_state(State::Starting, "");
            } else if snap_state == State::Pulling {
                inner.update(|s| s.detail = crate::model::one_line(line));
            }
        };
        self.drv(inner.driver.boot(&eff.image, &inner.cancel, &mut progress))?;
        self.running_vm()
    }

    /// Runs a script in the guest, retrying while ssh cannot connect (fresh boot).
    fn guest(&self, script: &str) -> Step<Output> {
        let cfg = &self.inner.cfg;
        let image = self.eff.borrow().image.clone();
        let mut attempt = 0;
        loop {
            self.poll()?;
            let out = self.drv(self.inner.driver.exec(
                &image,
                &["bash", "-c", script],
                &self.inner.cancel,
            ))?;
            if out.code != 255 || attempt >= cfg.timing.ssh_retries {
                return Ok(out);
            }
            attempt += 1;
            if let Some(c) = self.sleep(cfg.timing.ssh_wait) {
                return Err(c.into());
            }
        }
    }

    /// Waits out a `stage_poll`, sampling every `stage_sample` how much of the image's layers the guest
    /// holds: that share is the progress. `layers` is asked for until the registry answers.
    fn watch_stage(&self, layers: &mut Option<guest::Layers>) -> Step<()> {
        let timing = &self.inner.cfg.timing;
        let until = Instant::now() + timing.stage_poll;
        let mut asked = false;
        loop {
            let out = self.guest(&guest::sample_script())?;
            let sample = guest::parse_sample(&out.stdout);
            if out.ok() {
                if layers.is_none() && !asked && !sample.image.is_empty() {
                    asked = true;
                    let out = self.guest(&guest::layers_script(&sample.image))?;
                    *layers = guest::Layers::parse(&out.stdout);
                }
                if let Some(layers) = layers {
                    self.inner.set_progress(Some(layers.progress(&sample.have)));
                }
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            if let Some(c) = self.sleep(left.min(timing.stage_sample)) {
                return Err(c.into());
            }
        }
    }

    /// Waits until the guest runs the full OS, or has it staged.
    fn await_os(&self, vm: &VmInfo) -> Step<Stage> {
        let mut idle_polls = 0;
        let mut kicked = false;
        let mut layers = None;
        loop {
            let out = self.guest(&guest::probe_script())?;
            if !out.ok() {
                return Err(Interrupt::Failed(format!(
                    "could not look at the VM: {}",
                    out.reason()
                )));
            }
            let stage = guest::stage_outcome(&guest::parse_probe(&out.stdout));
            match stage {
                Stage::Pending { detail, idle } => {
                    self.inner.set_state(State::Staging, &detail);
                    // Stage service not running and nothing staged: cloud-final normally starts it within seconds, else start it.
                    idle_polls = if idle { idle_polls + 1 } else { 0 };
                    if idle_polls >= 2 && !kicked {
                        info!(
                            "the stage service is not running and nothing is staged: starting it"
                        );
                        let out = self.guest(&guest::kick_script())?;
                        if !out.ok() {
                            // Not kicked: the retry starts it again.
                            return Err(Interrupt::Failed(format!(
                                "could not start the stage service in the VM: {}",
                                out.reason()
                            )));
                        }
                        kicked = true;
                    }
                    self.watch_stage(&mut layers)?;
                    match self.find_vm()? {
                        Some(now) if now.is_running() && now.boot_id() == vm.boot_id() => {}
                        _ => return Err(Interrupt::Gone),
                    }
                }
                Stage::Failed(why) => {
                    // The service gave up: start it again; the error stays up until it runs.
                    info!("{why}: starting the stage service again");
                    let _ = self.guest(&guest::kick_script())?;
                    return Err(Interrupt::Failed(why));
                }
                done => return Ok(done),
            }
        }
    }

    /// One pass from vmmbox's state to Ready, then watching. Only returns an interruption.
    fn cycle(&self) -> Step<()> {
        let inner = &self.inner;
        let origin = self.origin.take().unwrap_or_else(Instant::now);
        self.known_off.set(false);
        inner.update(forget_podman_health);
        inner.set_state(State::Checking, "");
        let found = self.find_vm()?;
        let cfg = inner.cfg.for_vm(found.as_ref());
        if cfg.image != inner.cfg.image {
            info!(
                "the VM was made from {}: it keeps that image (AGENTICDESKTOP_IMAGE names another)",
                cfg.image
            );
        }
        let fast = cfg.fast();
        *self.eff.borrow_mut() = cfg;
        self.fast.set(fast);
        let kind = match &found {
            _ if !fast => Kind::Legacy,
            Some(vm) if vm.is_running() => Kind::Adopted,
            Some(_) => Kind::Warm,
            None => Kind::Cold,
        };
        let tl = Timeline::new(origin, kind);
        *inner.timeline.lock().unwrap() = Some(tl.clone());
        // Forwards kept up from an earlier cycle raise no change to mark.
        inner.mark_links(&inner.snap.lock().unwrap());
        if let Some(took) = self.restart_took.take() {
            tl.mark_at("power_off", took);
        }
        tl.mark("vm_found");
        let step = if fast {
            self.cycle_fast(&tl, found)
        } else {
            self.cycle_legacy(&tl, found)
        };
        *inner.timeline.lock().unwrap() = None;
        step
    }

    /// The running VM, adopted or booted (it may be stopped or missing), and published.
    fn vm_up(&self, found: Option<VmInfo>, tl: &Timeline) -> Step<VmInfo> {
        let vm = match found {
            Some(vm) if vm.is_running() => {
                info!(
                    "adopting the running VM (pid {:?}, ssh port {:?})",
                    vm.pid, vm.ssh_port
                );
                vm
            }
            other => self.boot_vm(other.is_some())?,
        };
        tl.mark("vm_up");
        self.inner.update(|s| s.vm = Some(vm.clone()));
        Ok(vm)
    }

    /// The old image: stages the full OS, restarts into it, then provisions the guest over ssh.
    fn cycle_legacy(&self, tl: &Timeline, found: Option<VmInfo>) -> Step<()> {
        let inner = &self.inner;
        let mut vm = self.vm_up(found, tl)?;

        let mut reboots = 0;
        loop {
            match self.await_os(&vm)? {
                Stage::Full => break,
                _ => {
                    if reboots >= 2 {
                        return Err(Interrupt::Failed(
                            "the VM still runs the cloud image after booting the staged OS twice"
                                .into(),
                        ));
                    }
                    reboots += 1;
                    inner.set_state(State::Starting, "restarting the VM to boot the full OS");
                    self.stop_and_wait()?;
                    vm = self.boot_vm(true)?;
                    inner.update(|s| s.vm = Some(vm.clone()));
                }
            }
        }

        // Another process can replace the VM during setup; don't wire the host to, or publish Ready for, a gone boot.
        self.configure()?;
        self.still_booted(&vm)?;
        self.integrate(&vm)?;
        self.still_booted(&vm)?;
        // Ready needs the guest's podman and the gateway (which needs podman) to answer.
        self.await_podman(&vm)?;
        tl.mark("podman_answers");
        self.require_gateway()?;
        tl.mark("gateway_answers");
        self.still_booted(&vm)?;
        self.set_ready(tl);
        self.monitor(&vm)
    }

    /// The desktop image: the host's forwards and one run of the image's `provision.sh` over ssh, then asking
    /// both podman and the gateway until they answer. No staging, no reboot.
    fn cycle_fast(&self, tl: &Timeline, found: Option<VmInfo>) -> Step<()> {
        let inner = &self.inner;
        let vm = self.vm_up(found, tl)?;
        // Configuring only when `provision.sh` changed something. The forwards bind whatever the
        // guest runs yet, so they come up beside the provisioning.
        self.integrate(&vm)?;
        let done = self.provision(&vm)?;
        if done.isolation_changed || done.next_boot_changed {
            inner.set_state(State::Configuring, "");
        }
        tl.mark("provisioned");
        self.still_booted(&vm)?;
        self.await_answers(&vm, tl)?;
        self.still_booted(&vm)?;
        self.set_ready(tl);
        self.monitor(&vm)
    }

    /// Runs the image's `provision.sh` for the host account, in one ssh login that also waits for the guest
    /// to accept it. It starts podman's socket and the gateway without waiting for them.
    fn provision(&self, vm: &VmInfo) -> Step<guest::Provisioned> {
        let account = guest::Account {
            user: vm.user.clone(),
            uid: vm.uid,
            gid: vm.gid,
            home: if vm.home_shared && !vm.host_home.is_empty() {
                vm.host_home.clone()
            } else {
                vm.guest_home.clone()
            },
        };
        let out = self.guest(&guest::provision_script(&account))?;
        if out.code == 127 {
            return Err(Interrupt::Failed(format!(
                "the VM's image has no {}: it was made from an older desktop image; remove the VM with `vmmbox rm {}` and start again to get the current one",
                guest::PROVISION_PATH,
                self.inner.cfg.vm_name()
            )));
        }
        if !out.ok() {
            return Err(Interrupt::Failed(format!(
                "could not provision the VM for {}: {}",
                account.user,
                out.reason()
            )));
        }
        let Some(done) = guest::parse_provision(&out.stdout) else {
            return Err(Interrupt::Failed(format!(
                "{} did not report what it did: {}",
                guest::PROVISION_PATH,
                crate::model::one_line(&out.stdout)
            )));
        };
        info!(
            "provisioned the VM for {}: guest data in {} ({}{})",
            account.user,
            done.state,
            if done.isolation_changed {
                "configured now"
            } else {
                "already configured"
            },
            if done.next_boot_changed {
                ", boot settings apply from the next guest boot"
            } else {
                ""
            }
        );
        Ok(done)
    }

    /// Publishes Ready with the phases of this start.
    fn set_ready(&self, tl: &Timeline) {
        tl.mark("ready");
        let timing = tl.snapshot();
        info!("state: {}", State::Ready.label());
        info!("timing: {}", crate::timeline::summary(&timing));
        self.inner.update(|s| {
            s.state = State::Ready;
            s.detail.clear();
            s.progress = None;
            s.timing = Some(timing);
        });
    }

    /// How podman and the gateway are asked: through what the host forwards, else inside the guest.
    fn probe_plan(&self) -> (Option<PathBuf>, Option<u16>) {
        let forwarded = self.inner.forwarders.lock().unwrap().is_some();
        let socket = self.inner.snap.lock().unwrap().podman.socket.clone();
        let sock = socket
            .filter(|_| cfg!(unix) && forwarded)
            .map(PathBuf::from);
        (sock, forwarded.then_some(self.inner.cfg.openshell_port))
    }

    /// Asks podman and the gateway at once, at a tight interval, until both answer; Ready may follow within
    /// one interval of the second answer. A timeout is an Error naming podman first, the gateway's cause.
    fn await_answers(&self, vm: &VmInfo, tl: &Timeline) -> Step<()> {
        let inner = &self.inner;
        let t = &inner.cfg.timing;
        let (sock, port) = self.probe_plan();
        let image = self.eff.borrow().image.clone();
        let deadline = Instant::now() + t.podman_wait;
        // Cancels the probes, and the guest commands they run, however this attempt ends.
        let stop = CancelOnDrop(inner.cancel.child_until(deadline));
        let (tx, rx) = channel::<(Which, Result<(), String>)>();
        let worker = |which: Which, way: Way| {
            let (inner, tl, stop, tx, image) = (
                inner.clone(),
                tl.clone(),
                stop.0.clone(),
                tx.clone(),
                image.clone(),
            );
            let interval = t.probe_interval;
            std::thread::Builder::new()
                .name(format!("probe-{which:?}"))
                .spawn(move || {
                    let res = probe_until(&inner, &way, &image, interval, deadline, &stop);
                    if res.is_ok() {
                        tl.mark(match which {
                            Which::Podman => "podman_answers",
                            Which::Gateway => "gateway_answers",
                        });
                    }
                    let _ = tx.send((which, res));
                })
        };
        let podman_way = match &sock {
            Some(sock) => Way::Socket(sock.clone()),
            None => Way::Guest(guest::ping_script()),
        };
        let gateway_way = match port {
            Some(port) => Way::Port(port),
            None => Way::Guest(guest::gateway_script()),
        };
        let spawned = [(Which::Podman, podman_way), (Which::Gateway, gateway_way)]
            .map(|(which, way)| worker(which, way));
        drop(tx);
        if spawned.iter().any(Result::is_err) {
            return Err(Interrupt::Failed("could not start a thread".into()));
        }

        let began = Instant::now();
        let mut last_check = Instant::now();
        let mut waiting = false;
        let (mut podman, mut gateway) = (None, None);
        while podman.is_none() || gateway.is_none() {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok((Which::Podman, res)) => {
                    match &res {
                        Ok(()) => info!("podman answers"),
                        Err(why) => info!("podman does not answer: {why}"),
                    }
                    self.set_podman_health(res.is_ok(), res.as_ref().err().map_or("", |e| e));
                    podman = Some(res);
                }
                Ok((Which::Gateway, res)) => {
                    match &res {
                        Ok(()) => info!("the gateway answers"),
                        Err(why) => info!("the gateway does not answer: {why}"),
                    }
                    inner.update(|s| {
                        s.openshell.gateway = res.is_ok();
                        s.openshell.note = res.as_ref().err().cloned().unwrap_or_default();
                    });
                    gateway = Some(res);
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.poll()?;
                    if !waiting && began.elapsed() > Duration::from_secs(2) {
                        waiting = true;
                        let state = inner.snap.lock().unwrap().state.clone();
                        inner.set_state(state, "waiting for podman and the gateway");
                    }
                    if last_check.elapsed() >= Duration::from_millis(500) {
                        last_check = Instant::now();
                        self.still_booted(vm)?;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        match (podman, gateway) {
            (Some(Ok(())), Some(Ok(()))) => {
                // A forward that dropped after its answer proves nothing: ask again once it is back.
                let (socket_up, forward_up) = {
                    let s = inner.snap.lock().unwrap();
                    (s.podman.socket_up, s.openshell.forward_up)
                };
                let again = [
                    sock.clone().filter(|_| !socket_up).map(Way::Socket),
                    port.filter(|_| !forward_up).map(Way::Port),
                ];
                for way in again.iter().flatten() {
                    probe_until(inner, way, &image, t.probe_interval, deadline, &stop.0).map_err(
                        |why| {
                            Interrupt::Failed(format!(
                                "a forward went down after it answered: {why}"
                            ))
                        },
                    )?;
                }
                Ok(())
            }
            (Some(Err(why)), _) => {
                // The guest's own ask says which side is broken.
                let why = match (&sock, self.ping_guest()?) {
                    (Some(sock), Ok(())) => format!(
                        "podman answers in the VM but not through the forwarded socket {}: {why}",
                        sock.display()
                    ),
                    (_, Err(guest)) if sock.is_some() => guest,
                    _ => why,
                };
                Err(Interrupt::Failed(
                    self.podman_trouble(Some(t.podman_wait), &why)?,
                ))
            }
            (_, Some(Err(why))) => Err(Interrupt::Failed(format!(
                "the OpenShell gateway in the VM is not answering: {why}"
            ))),
            _ => Err(Interrupt::Failed(
                "the probes ended without an answer".into(),
            )),
        }
    }

    /// `Gone` unless `vm` is still the running boot; a vmmbox that cannot be asked briefly is not the VM going away.
    fn still_booted(&self, vm: &VmInfo) -> Step<()> {
        match self.find_vm() {
            Ok(Some(now)) if now.is_running() && now.boot_id() == vm.boot_id() => Ok(()),
            Ok(_) => Err(Interrupt::Gone),
            Err(Interrupt::Failed(e)) => {
                info!("could not check the VM: {e}");
                Ok(())
            }
            Err(other) => Err(other),
        }
    }

    fn configure(&self) -> Step<()> {
        self.inner.set_state(State::Configuring, "");
        // Podman and the gateway must never run with data in the shared home directory.
        let out = self.guest(&guest::isolate_script())?;
        if !out.ok() {
            // It may have written some files before failing.
            self.restart_podman.set(true);
            self.restart_openshell.set(true);
            return Err(Interrupt::Failed(format!(
                "could not keep the VM's podman and OpenShell data out of the shared home: {}",
                out.reason()
            )));
        }
        let changed = guest::parse_isolation(&out.stdout);
        if guest::parse_next_boot(&out.stdout) {
            info!(
                "guest boot settings written (stop timeouts, user units); they apply from the next guest boot"
            );
        }
        if changed {
            self.restart_podman.set(true);
            self.restart_openshell.set(true);
        }
        info!(
            "guest data is in {}/<uid> in the VM, outside the shared home ({})",
            guest::STATE_ROOT,
            if changed {
                "configured now"
            } else {
                "already configured"
            }
        );
        let out = self.guest(&guest::podman_script(self.restart_podman.get()))?;
        if !out.ok() {
            return Err(Interrupt::Failed(format!(
                "could not set up podman in the VM: {}",
                out.reason()
            )));
        }
        self.restart_podman.set(false);
        let out = self.guest(&guest::openshell_script(self.restart_openshell.get()))?;
        let (ok, note) = if out.ok() {
            self.restart_openshell.set(false);
            (true, String::new())
        } else {
            (false, out.reason())
        };
        *self.gateway_problem.borrow_mut() = note.clone();
        info!(
            "openshell gateway in the VM: {}",
            if ok { "ready".into() } else { note.clone() }
        );
        self.inner.update(|s| {
            s.openshell.gateway = ok;
            s.openshell.note = note;
        });
        Ok(())
    }

    fn set_targets(&self, vm: Option<&VmInfo>) {
        let target = vm.and_then(VmInfo::target);
        // The desktop guest's provisioning has started the gateway: forward at once, the probe finds when it answers.
        let gateway = self.fast.get() || self.inner.snap.lock().unwrap().openshell.gateway;
        if let Some(f) = self.inner.forwarders.lock().unwrap().as_ref() {
            if let Some(p) = &f.podman {
                p.set_target(target.clone());
            }
            for web in &f.web {
                web.set_target(target.clone());
            }
            f.openshell.set_target(target.filter(|_| gateway));
        }
    }

    /// Where the podman socket is forwarded to on the host, on a unix host.
    fn socket(cfg: &Config) -> Option<PathBuf> {
        cfg.socket.clone().or_else(crate::ssh::host_podman_socket)
    }

    fn ensure_forwarders(&self, ssh: &std::path::Path) {
        let mut guard = self.inner.forwarders.lock().unwrap();
        if guard.is_some() {
            return;
        }
        let cfg = &self.inner.cfg;
        let timing = || FwdTiming {
            healthy_after: Duration::from_secs(20),
            backoff: cfg.timing.forward_backoff,
            backoff_max: cfg.timing.forward_backoff_max,
            connect_poll: cfg.timing.connect_poll,
        };
        let log = Some(cfg.files.log());
        let podman = Self::socket(cfg).map(|sock| {
            self.inner.podman_link.store(true, Ordering::SeqCst);
            let weak: Weak<Inner> = Arc::downgrade(&self.inner);
            let local = sock.to_string_lossy().into_owned();
            Forwarder::spawn(
                "podman-socket",
                ssh.to_path_buf(),
                move |target| Forward {
                    local: Endpoint::Unix(local.clone()),
                    remote: Endpoint::Unix(target.podman_socket()),
                },
                timing(),
                log.clone(),
                move |state| {
                    if let Some(inner) = weak.upgrade() {
                        inner.link_changed(|s| s.podman.socket_up = state == LinkState::Up);
                    }
                },
            )
        });
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let openshell = Forwarder::spawn(
            "openshell-gateway",
            ssh.to_path_buf(),
            {
                let port = cfg.openshell_port;
                move |_| Forward {
                    local: Endpoint::Tcp("127.0.0.1".into(), port),
                    remote: Endpoint::Tcp("127.0.0.1".into(), crate::config::GATEWAY_PORT),
                }
            },
            timing(),
            log.clone(),
            move |state| {
                if let Some(inner) = weak.upgrade() {
                    inner.link_changed(|s| s.openshell.forward_up = state == LinkState::Up);
                }
            },
        );
        let web = WebApp::ALL
            .into_iter()
            .zip(cfg.web_upstreams.clone())
            .filter(|(app, _)| app.forwarded())
            .map(|(app, local)| {
                Forwarder::spawn(
                    app.id(),
                    ssh.to_path_buf(),
                    move |_| Forward {
                        local: local.clone(),
                        remote: Endpoint::Tcp("127.0.0.1".into(), app.port()),
                    },
                    timing(),
                    log.clone(),
                    |_| {},
                )
            })
            .collect();
        *guard = Some(Forwarders {
            podman,
            openshell,
            web,
        });
    }

    fn integrate(&self, vm: &VmInfo) -> Step<()> {
        self.poll()?;
        let inner = &self.inner;
        let cfg = &inner.cfg;
        if vm.target().is_none() {
            return Err(Interrupt::Failed(
                "the VM has no ssh port to forward to".into(),
            ));
        }
        let tools = (self.discover)();

        let mut podman = PodmanStatus::default();
        let (gateway, note) = {
            let s = inner.snap.lock().unwrap();
            (s.openshell.gateway, s.openshell.note.clone())
        };
        let mut openshell = OpenShellStatus {
            endpoint: Some(cfg.openshell_endpoint()),
            gateway,
            note,
            ..Default::default()
        };

        match &tools.ssh {
            Some(ssh) => {
                self.ensure_forwarders(ssh);
                podman.socket = Self::socket(cfg).map(|p| p.display().to_string());
                if let Some(sock) = &podman.socket {
                    info!(
                        "podman socket: {}",
                        crate::view::podman_copy_text(&PodmanStatus {
                            socket: Some(sock.clone()),
                            ..Default::default()
                        })
                        .unwrap_or_default()
                    );
                }
            }
            None => {
                let why = "no OpenSSH client found (vmmbox needs it too)";
                podman.note = why.into();
                openshell.note = why.into();
            }
        }
        self.set_targets(Some(vm));
        inner.update(|s| {
            s.podman = PodmanStatus {
                socket_up: s.podman.socket_up,
                ..podman
            };
            s.openshell = OpenShellStatus {
                forward_up: s.openshell.forward_up,
                ..openshell
            };
        });
        Ok(())
    }

    /// The forwarded socket on the host, when it is up and this host can ask it.
    fn host_socket(&self) -> Option<PathBuf> {
        if !cfg!(unix) {
            return None;
        }
        let s = self.inner.snap.lock().unwrap();
        s.podman
            .socket
            .as_ref()
            .filter(|_| s.podman.socket_up)
            .map(PathBuf::from)
    }

    /// Asks the guest's podman API to `_ping`. Uses the forwarded socket where up (the user's path), then the guest's own
    /// socket to say which side is broken; otherwise ssh.
    fn ping_podman(&self) -> Step<Result<(), String>> {
        if let Some(sock) = self.host_socket() {
            let Err(host) = ping::ping_unix(&sock, PING_TIMEOUT) else {
                return Ok(Ok(()));
            };
            return Ok(match self.ping_guest()? {
                Ok(()) => Err(format!(
                    "podman answers in the VM but not through the forwarded socket {}: {host}",
                    sock.display()
                )),
                Err(why) => Err(why),
            });
        }
        self.ping_guest()
    }

    fn ping_guest(&self) -> Step<Result<(), String>> {
        let out = self.guest(&guest::ping_script())?;
        Ok(if out.ok() { Ok(()) } else { Err(out.reason()) })
    }

    fn set_podman_health(&self, answering: bool, why: &str) {
        self.inner.update(|s| {
            s.podman.answering = Some(answering);
            s.podman.answer_reason = if answering {
                String::new()
            } else {
                why.to_string()
            };
        });
    }

    /// The text of "podman is not answering": cause first, then the ask and journal tail on following lines.
    fn podman_trouble(&self, after: Option<Duration>, why: &str) -> Step<String> {
        let journal = match self.guest(&guest::podman_log_script()) {
            Ok(out) if out.ok() => out.stdout,
            Ok(_) | Err(Interrupt::Failed(_)) => String::new(),
            Err(other) => return Err(other),
        };
        let lines: Vec<&str> = journal
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let cause = lines.last().copied().unwrap_or(why);
        let mut msg = format!(
            "podman is not answering in the VM{}: {cause}",
            after
                .map(|d| format!(" after {} s", d.as_secs()))
                .unwrap_or_default()
        );
        msg.push_str(&format!("\nask: {why}"));
        if !lines.is_empty() {
            msg.push_str("\npodman.service (journalctl --user -u podman.service -n 5):");
            for l in lines {
                msg.push_str(&format!("\n  {l}"));
            }
        }
        Ok(msg)
    }

    /// Waits up to `podman_wait` for the guest's podman, in Configuring; times out as an Error.
    fn await_podman(&self, vm: &VmInfo) -> Step<()> {
        let t = &self.inner.cfg.timing;
        let end = Instant::now() + t.podman_wait;
        let mut wait = t.podman_backoff;
        let mut waiting = false;
        loop {
            let why = match self.ping_podman()? {
                Ok(()) => {
                    info!("podman answers");
                    self.set_podman_health(true, "");
                    return Ok(());
                }
                Err(why) => why,
            };
            self.set_podman_health(false, &why);
            if Instant::now() >= end {
                info!("podman does not answer: {why}");
                return Err(Interrupt::Failed(
                    self.podman_trouble(Some(t.podman_wait), &why)?,
                ));
            }
            if !waiting {
                waiting = true;
                info!("waiting for podman: {why}");
                self.inner
                    .set_state(State::Configuring, "waiting for podman");
            }
            if let Some(c) = self.sleep(wait) {
                return Err(c.into());
            }
            wait = (wait * 2).min(t.podman_backoff_max);
            self.still_booted(vm)?;
        }
    }

    /// Part of Ready; checked after podman, whose failure is the root cause when both are down.
    fn require_gateway(&self) -> Step<()> {
        if self.inner.snap.lock().unwrap().openshell.gateway {
            return Ok(());
        }
        let note = self.gateway_problem.borrow().clone();
        let why = if note.is_empty() {
            "it is not running".to_string()
        } else {
            note
        };
        Err(Interrupt::Failed(format!(
            "the OpenShell gateway in the VM is not answering: {why}"
        )))
    }

    /// One look at podman while Ready; only a second failure in a row is shown, an answer recovers Ready.
    fn probe_podman(&self, misses: &mut u32, degraded: &mut bool) -> Step<()> {
        let why = match self.ping_podman() {
            Ok(Ok(())) => {
                *misses = 0;
                self.set_podman_health(true, "");
                if std::mem::take(degraded) {
                    info!("podman answers again");
                    self.inner.set_state(State::Ready, "");
                }
                return Ok(());
            }
            Ok(Err(why)) => why,
            // vmmbox failing for a moment says nothing about podman.
            Err(Interrupt::Failed(e)) => {
                info!("could not ask podman: {e}");
                return Ok(());
            }
            Err(other) => return Err(other),
        };
        *misses += 1;
        if *misses >= 2 && !*degraded {
            *degraded = true;
            info!("podman is not answering: {why}");
            self.set_podman_health(false, &why);
            let msg = match self.podman_trouble(None, &why) {
                Ok(m) => m,
                Err(Interrupt::Failed(_)) => format!("podman is not answering in the VM: {why}"),
                Err(other) => return Err(other),
            };
            self.inner.set_state(State::Error(msg), "");
        } else if *degraded {
            self.set_podman_health(false, &why);
        }
        Ok(())
    }

    /// Watches the VM until it is not the one we set up, asking podman every `podman_probe`.
    fn monitor(&self, vm: &VmInfo) -> Step<()> {
        let t = &self.inner.cfg.timing;
        let mut next_probe = Instant::now() + t.podman_probe;
        let (mut misses, mut degraded) = (0, false);
        loop {
            if let Some(c) = self.sleep(t.monitor) {
                return Err(c.into());
            }
            match self.find_vm() {
                // vmmbox failing for a moment is not the VM going away.
                Err(Interrupt::Failed(e)) => info!("could not check the VM: {e}"),
                Err(other) => return Err(other),
                Ok(Some(now)) if now.is_running() => {
                    if now.boot_id() != vm.boot_id() {
                        info!(
                            "the VM was restarted (ssh port {:?} -> {:?})",
                            vm.ssh_port, now.ssh_port
                        );
                        return Err(Interrupt::Gone);
                    }
                }
                Ok(_) => return Err(Interrupt::Gone),
            }
            if Instant::now() >= next_probe {
                self.probe_podman(&mut misses, &mut degraded)?;
                next_probe = Instant::now()
                    + if misses > 0 {
                        t.monitor
                    } else {
                        t.podman_probe
                    };
            }
        }
    }

    /// Powers the VM off for a Restart; the next cycle starts it.
    fn restart_vm(&self) -> Step<()> {
        let inner = &self.inner;
        self.poll_quit()?;
        let began = Instant::now();
        // One change: `agenticdesktop restart` must not see the count rise before the state leaves Ready.
        info!("state: {} (restarting the VM)", State::Starting.label());
        inner.update(|s| {
            s.restarts += 1;
            s.state = State::Starting;
            s.detail = "restarting the VM".into();
        });
        self.set_targets(None);
        inner.update(forget_podman_health);
        self.stop_and_wait()?;
        // The start that follows counts from the request.
        self.origin.set(Some(began));
        self.restart_took.set(Some(began.elapsed()));
        Ok(())
    }

    /// Powers the VM off within the budget of `poweroff.rs`, logs it and keeps the record for `status`.
    fn stop_vm(&self, start: Instant) -> poweroff::Stopped {
        let inner = &self.inner;
        let cfg = self.eff.borrow().clone();
        let (stopped, last) = poweroff::power_off_recorded(&inner.driver, &cfg, start);
        info!("{}", stopped.message(&inner.cfg.timing.stop));
        inner.update(|s| s.last_stop = Some(last));
        stopped
    }

    /// Powers the VM off for a Restart or the staged-OS boot. A VM left after the forced stop is an error
    /// (starting would adopt a dying one). A Restart that arrived meanwhile is counted as satisfied.
    fn stop_and_wait(&self) -> Step<()> {
        let stopped = self.stop_vm(Instant::now());
        let mut extra = 0;
        while let Ok(c) = self.rx.try_recv() {
            extra += u64::from(matches!(c, Command::Restart));
        }
        if extra > 0 {
            self.inner.update(|s| s.restarts += extra);
        }
        if !stopped.off {
            return Err(Interrupt::Failed(format!(
                "QEMU did not exit after `vmmbox stop` and a forced stop: {}",
                stopped.reason
            )));
        }
        self.known_off.set(true);
        Ok(())
    }

    fn poll_quit(&self) -> Step<()> {
        if self.inner.quitting.load(Ordering::SeqCst) {
            Err(Interrupt::Quit)
        } else {
            Ok(())
        }
    }

    /// Forwarders, host registrations, then the VM; the poweroff budget includes the first two.
    /// Returns whether the VM is off (else the state is Error).
    fn shutdown(&self) -> bool {
        let inner = &self.inner;
        let requested = Instant::now();
        inner.set_state(State::ShuttingDown, "");
        if let Some(mut f) = inner.forwarders.lock().unwrap().take() {
            if let Some(p) = f.podman.as_mut() {
                p.stop();
            }
            f.openshell.stop();
            f.web.iter_mut().for_each(Forwarder::stop);
        }
        let mut off = true;
        let mut why = String::new();
        if !inner.stopped.swap(true, Ordering::SeqCst) {
            if self.known_off.get() {
                info!("the VM is off already");
            } else {
                info!("powering the VM off");
                let stopped = self.stop_vm(requested);
                off = stopped.off;
                why = stopped.reason;
            }
        }
        if off {
            inner.set_state(State::Stopped, "");
        } else {
            inner.set_state(
                State::Error(format!(
                    "the VM is still running: it could not be powered off ({why})"
                )),
                "",
            );
        }
        inner.done.store(true, Ordering::SeqCst);
        for o in &inner.observers {
            o.done();
        }
        off
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Which {
    Podman,
    Gateway,
}

struct CancelOnDrop(Cancel);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// How one thing is asked.
enum Way {
    /// `GET /_ping` on the forwarded unix socket, once its forwarder is bound.
    Socket(PathBuf),
    /// A ClientHello to the forwarded TCP port, once its forwarder is bound.
    Port(u16),
    /// A script in the guest, for a host with nothing forwarded.
    Guest(String),
}

/// Asks until it answers, `stop` is set or `deadline` passes; `Err` is the last reason.
fn probe_until(
    inner: &Inner,
    way: &Way,
    image: &str,
    interval: Duration,
    deadline: Instant,
    stop: &Cancel,
) -> Result<(), String> {
    loop {
        let asked = match way {
            Way::Socket(sock) => {
                // A stale socket file is not the forward: only the forwarder's own bind counts.
                if inner.snap.lock().unwrap().podman.socket_up {
                    ping::ping_unix(sock, PING_TIMEOUT)
                } else {
                    Err("the podman socket's forward is not up yet".into())
                }
            }
            Way::Port(port) => {
                // Another program may hold the port: only the forwarder's own bind counts.
                if inner.snap.lock().unwrap().openshell.forward_up {
                    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], *port));
                    ping::probe_tls(addr, PING_TIMEOUT)
                } else {
                    Err("the gateway's forward is not up yet".into())
                }
            }
            Way::Guest(script) => match inner.driver.exec(image, &["bash", "-c", script], stop) {
                Ok(out) if out.ok() => Ok(()),
                Ok(out) => Err(out.reason()),
                Err(e) => Err(e.to_string()),
            },
        };
        let why = match asked {
            Ok(()) => return Ok(()),
            Err(why) => why,
        };
        let now = Instant::now();
        if stop.is_cancelled() || inner.quitting.load(Ordering::SeqCst) || now >= deadline {
            return Err(why);
        }
        let pause = match way {
            // A vmmbox run is a whole ssh login: no point asking faster than that.
            Way::Guest(_) => interval.max(Duration::from_millis(100)),
            _ => interval,
        };
        std::thread::sleep(pause.min(deadline - now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::fake::Fake;
    use crate::files::scratch;
    use std::time::Instant;

    #[derive(Default)]
    struct Recorder {
        states: Mutex<Vec<String>>,
        /// Every snapshot: (state, restarts, the VM's ssh port).
        log: Mutex<Vec<(String, u64, Option<u16>)>>,
        errors: Mutex<Vec<String>>,
        details: Mutex<Vec<String>>,
        done: AtomicBool,
    }

    impl Observer for Recorder {
        fn changed(&self, s: &Snapshot) {
            self.log.lock().unwrap().push((
                s.state.code().to_string(),
                s.restarts,
                s.vm.as_ref().and_then(|v| v.ssh_port),
            ));
            if let State::Error(m) = &s.state {
                self.errors.lock().unwrap().push(m.clone());
            }
            if !s.detail.is_empty() {
                self.details.lock().unwrap().push(s.detail.clone());
            }
            let mut states = self.states.lock().unwrap();
            let code = s.state.code().to_string();
            if states.last() != Some(&code) {
                states.push(code);
            }
        }
        fn done(&self) {
            self.done.store(true, Ordering::SeqCst);
        }
    }

    impl Recorder {
        fn seen(&self) -> Vec<String> {
            self.states.lock().unwrap().clone()
        }

        fn log(&self) -> Vec<(String, u64, Option<u16>)> {
            self.log.lock().unwrap().clone()
        }

        fn errors(&self) -> Vec<String> {
            self.errors.lock().unwrap().clone()
        }

        fn details(&self) -> Vec<String> {
            self.details.lock().unwrap().clone()
        }
    }

    struct Rig {
        handle: Handle,
        fake: Fake,
        rec: Arc<Recorder>,
        thread: Option<std::thread::JoinHandle<()>>,
        dir: PathBuf,
    }

    fn rig(fake: Fake, tools: Tools) -> Rig {
        rig_with(fake, tools, |_| {})
    }

    /// A rig on the desktop image, which is pulled already.
    fn desktop_rig(fake: &Fake, tune: impl FnOnce(&mut Config)) -> Rig {
        fake.0.lock().unwrap().image_present = true;
        rig_with(fake.clone(), Tools::default(), |c| {
            c.image = "agenticlinux:desktop".into();
            tune(c);
        })
    }

    fn rig_with(fake: Fake, tools: Tools, tune: impl FnOnce(&mut Config)) -> Rig {
        let dir = scratch("engine");
        let rec = Arc::new(Recorder::default());
        let mut cfg = Config::test(&dir);
        tune(&mut cfg);
        let (engine, handle) = Engine::new(
            cfg,
            Arc::new(fake.clone()),
            Box::new(move || tools.clone()),
            vec![rec.clone()],
        );
        let thread = Some(std::thread::spawn(move || {
            engine.run();
        }));
        Rig {
            handle,
            fake,
            rec,
            thread,
            dir,
        }
    }

    impl Rig {
        fn wait_state(&self, code: &str) {
            let end = Instant::now() + Duration::from_secs(20);
            while self.handle.snapshot().state.code() != code {
                assert!(
                    Instant::now() < end,
                    "timed out waiting for {code}; at {:?}, saw {:?}, calls {:?}",
                    self.handle.snapshot().state,
                    self.rec.seen(),
                    self.fake.calls()
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// Waits until an Error has been shown and returns its text.
        fn wait_error(&self) -> String {
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                if let Some(e) = self.rec.errors().last() {
                    return e.clone();
                }
                assert!(
                    Instant::now() < end,
                    "no error; saw {:?}, calls {:?}",
                    self.rec.seen(),
                    self.fake.calls()
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn quit(&mut self) {
            self.handle.quit();
            self.thread.take().unwrap().join().unwrap();
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.handle.quit();
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn first_run_pulls_stages_restarts_into_the_full_os_and_gets_ready() {
        let fake = Fake::new();
        fake.0.lock().unwrap().staging_polls = 2;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        let seen = r.rec.seen();
        let pos = |s: &str| {
            seen.iter()
                .position(|x| x == s)
                .unwrap_or_else(|| panic!("{s} not in {seen:?}"))
        };
        assert!(
            pos("pulling") < pos("starting") && pos("starting") < pos("staging"),
            "{seen:?}"
        );
        assert!(
            pos("staging") < pos("configuring") && pos("configuring") < pos("ready"),
            "{seen:?}"
        );
        let calls = fake.calls();
        let first_boot = calls.iter().position(|c| c.starts_with("boot")).unwrap();
        let stop = calls.iter().position(|c| c.starts_with("stop")).unwrap();
        let second_boot = calls.iter().rposition(|c| c.starts_with("boot")).unwrap();
        assert!(first_boot < stop && stop < second_boot, "{calls:?}");
        assert_eq!(fake.count("stop"), 1);
        assert!(
            fake.0
                .lock()
                .unwrap()
                .exec_scripts
                .iter()
                .any(|s| s.contains("enable-linger"))
        );
        assert!(
            fake.0
                .lock()
                .unwrap()
                .exec_scripts
                .iter()
                .any(|s| s.contains("openshell-gateway"))
        );
        assert!(r.handle.snapshot().vm.unwrap().is_running());
        r.quit();
        assert_eq!(
            fake.count("stop"),
            2,
            "one stop for the staging restart, one for Quit"
        );
    }

    #[test]
    fn a_running_vm_is_adopted_not_booted() {
        let fake = Fake::running_cloud();
        {
            let mut s = fake.0.lock().unwrap();
            s.full_os = true;
            s.boot_into_full = true;
        }
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        assert_eq!(fake.count("boot"), 0, "{:?}", fake.calls());
        assert!(!r.rec.seen().contains(&"pulling".to_string()));
        r.quit();
        assert_eq!(fake.count("stop"), 1);
    }

    #[test]
    fn an_already_staged_vm_restarts_without_waiting() {
        let fake = Fake::running_cloud();
        {
            let mut s = fake.0.lock().unwrap();
            s.staged = true;
            s.boot_into_full = true;
        }
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        assert_eq!(fake.count("stop"), 1);
        assert_eq!(fake.count("boot"), 1);
        r.quit();
    }

    #[test]
    fn quit_stops_the_vm_exactly_once_and_returns_only_afterwards() {
        let fake = Fake::new();
        fake.0.lock().unwrap().boot_into_full = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        let before = fake.count("stop");
        r.handle.quit();
        r.handle.quit();
        r.thread.take().unwrap().join().unwrap();
        assert_eq!(fake.count("stop") - before, 1);
        assert!(r.rec.done.load(Ordering::SeqCst));
        assert_eq!(r.handle.snapshot().state, State::Stopped);
        assert!(!fake.0.lock().unwrap().running);
        let seen = r.rec.seen();
        assert_eq!(&seen[seen.len() - 2..], ["shutting_down", "stopped"]);
    }

    #[test]
    fn quit_during_a_boot_cancels_it_and_still_stops_once() {
        let fake = Fake::new();
        fake.0.lock().unwrap().block_boot = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("starting");
        r.quit();
        assert_eq!(fake.count("stop"), 1);
        assert_eq!(r.handle.snapshot().state, State::Stopped);
    }

    #[test]
    fn a_failed_boot_is_an_error_with_a_reason_and_restart_retries() {
        let fake = Fake::new();
        fake.0.lock().unwrap().fail_boot = Some("no KVM".into());
        fake.0.lock().unwrap().boot_into_full = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("error");
        assert_eq!(r.handle.snapshot().state, State::Error("no KVM".into()));
        fake.0.lock().unwrap().fail_boot = None;
        r.handle.restart();
        r.wait_state("ready");
        r.quit();
    }

    #[test]
    fn a_podman_failure_in_the_guest_is_an_error() {
        let fake = Fake::running_cloud();
        {
            let mut s = fake.0.lock().unwrap();
            s.full_os = true;
            s.fail_exec = Some("the systemd user manager did not start".into());
        }
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("error");
        match r.handle.snapshot().state {
            State::Error(m) => assert!(
                m.contains("could not set up podman") && m.contains("user manager"),
                "{m}"
            ),
            s => panic!("{s:?}"),
        }
        r.quit();
    }

    #[test]
    fn the_staging_progress_is_the_share_of_the_layers_the_guest_holds() {
        let fake = Fake::running_cloud();
        {
            let mut s = fake.0.lock().unwrap();
            s.staging_polls = 100_000;
            s.layers = [("sha256:aa", 100), ("sha256:bb", 300), ("sha256:cc", 600)]
                .map(|(d, n)| (d.to_string(), n))
                .to_vec();
            s.layers_held = 2;
        }
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("staging");
        let end = Instant::now() + Duration::from_secs(10);
        while r.handle.snapshot().progress.is_none() {
            assert!(Instant::now() < end, "no progress");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            r.handle.snapshot().progress,
            Some(Progress {
                done: 400,
                total: Some(1000)
            })
        );
        fake.0.lock().unwrap().layers_held = 3;
        while r.handle.snapshot().progress.map(|p| p.done) != Some(1000) {
            assert!(Instant::now() < end, "no update");
            std::thread::sleep(Duration::from_millis(5));
        }
        r.quit();
    }

    #[test]
    fn staging_without_the_registry_has_no_progress_and_goes_on() {
        let fake = Fake::running_cloud();
        fake.0.lock().unwrap().staging_polls = 3;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        assert!(r.handle.snapshot().progress.is_none());
        r.quit();
    }

    #[test]
    fn an_interrupted_stage_service_is_started_again() {
        let fake = Fake::running_cloud();
        fake.0.lock().unwrap().needs_kick = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        let scripts = fake.0.lock().unwrap().exec_scripts.clone();
        let kicks = scripts
            .iter()
            .filter(|s| s.contains(crate::guest::KICK_MARK))
            .count();
        assert_eq!(kicks, 1, "started once, after waiting a moment");
        assert!(
            scripts
                .iter()
                .filter(|s| s.contains(crate::guest::PROBE_MARK))
                .count()
                >= 3
        );
        r.quit();
    }

    #[test]
    fn a_failed_stage_unit_is_an_error() {
        let fake = Fake::running_cloud();
        fake.0.lock().unwrap().stage_failed = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("error");
        match r.handle.snapshot().state {
            State::Error(m) => assert!(m.contains("agenticlinux-stage"), "{m}"),
            s => panic!("{s:?}"),
        }
        r.wait_state("ready");
        assert!(
            fake.0
                .lock()
                .unwrap()
                .exec_scripts
                .iter()
                .any(|s| s.contains(crate::guest::KICK_MARK))
        );
        r.quit();
    }

    #[test]
    fn a_host_without_ssh_says_so_in_the_status() {
        let fake = Fake::running_cloud();
        fake.0.lock().unwrap().full_os = true;
        let mut r = rig(fake, Tools::default());
        r.wait_state("ready");
        let snap = r.handle.snapshot();
        assert!(
            snap.podman.note.contains("no OpenSSH client"),
            "{}",
            snap.podman.note
        );
        assert_eq!(
            snap.openshell.endpoint.as_deref(),
            Some("https://127.0.0.1:17671")
        );
        r.quit();
    }

    #[test]
    fn the_guest_is_isolated_from_the_shared_home_before_podman_or_the_gateway_start() {
        const ISOLATE: &str = crate::guest::ISOLATE_MARK;
        let fake = Fake::new();
        fake.0.lock().unwrap().boot_into_full = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        let scripts = fake.0.lock().unwrap().exec_scripts.clone();
        let at = |mark: &str| {
            scripts
                .iter()
                .position(|s| s.contains(mark))
                .unwrap_or_else(|| panic!("no {mark} in {} scripts", scripts.len()))
        };
        let iso = at(crate::guest::ISOLATE_MARK);
        assert!(iso < at(crate::guest::PODMAN_MARK), "isolate comes first");
        assert!(iso < at(crate::guest::OPENSHELL_MARK));
        assert!(scripts[at(crate::guest::PODMAN_MARK)].contains("try-restart podman.service"));
        assert!(
            scripts[at(crate::guest::OPENSHELL_MARK)].contains("try-restart openshell-gateway")
        );
        r.handle.restart();
        let end = Instant::now() + Duration::from_secs(20);
        let isolations = || {
            let s = fake.0.lock().unwrap();
            s.exec_scripts
                .iter()
                .filter(|s| s.contains(ISOLATE))
                .count()
        };
        while isolations() < 2 {
            assert!(Instant::now() < end, "no second configuration");
            std::thread::sleep(Duration::from_millis(5));
        }
        r.wait_state("ready");
        let scripts = fake.0.lock().unwrap().exec_scripts.clone();
        let last_podman = scripts
            .iter()
            .rposition(|s| s.contains(crate::guest::PODMAN_MARK))
            .unwrap();
        assert!(!scripts[last_podman].contains("try-restart"));
        assert_eq!(
            scripts
                .iter()
                .filter(|s| s.contains(crate::guest::ISOLATE_MARK))
                .count(),
            2
        );
        r.quit();
    }

    #[test]
    fn nothing_is_started_when_the_isolation_fails() {
        let fake = Fake::running_cloud();
        {
            let mut s = fake.0.lock().unwrap();
            s.full_os = true;
            s.fail_isolate = Some("sudo: a password is required".into());
        }
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("error");
        match r.handle.snapshot().state {
            State::Error(m) => assert!(
                m.contains("out of the shared home") && m.contains("password"),
                "{m}"
            ),
            s => panic!("{s:?}"),
        }
        let scripts = fake.0.lock().unwrap().exec_scripts.clone();
        for mark in [crate::guest::PODMAN_MARK, crate::guest::OPENSHELL_MARK] {
            assert!(
                !scripts.iter().any(|s| s.contains(mark)),
                "{mark} ran without the isolation"
            );
        }
        r.quit();
    }

    #[test]
    fn a_vm_restarted_by_someone_else_is_adopted_again() {
        let fake = Fake::running_cloud();
        {
            let mut s = fake.0.lock().unwrap();
            s.full_os = true;
            s.boot_into_full = true;
        }
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        let first_port = r.handle.snapshot().vm.unwrap().ssh_port;
        fake.restart_externally();
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let snap = r.handle.snapshot();
            if snap.state == State::Ready && snap.vm.as_ref().unwrap().ssh_port != first_port {
                break;
            }
            assert!(Instant::now() < end, "never picked up the new port");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(fake.count("boot"), 0, "adopted, not booted");
        r.quit();
    }

    #[test]
    fn a_restart_waits_for_a_qemu_that_is_slow_to_exit() {
        let fake = Fake::new();
        fake.0.lock().unwrap().boot_into_full = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        let boots = fake.count("boot");
        let first_port = r.handle.snapshot().vm.unwrap().ssh_port;
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_fails_slowly = Some(5);
        }
        r.handle.restart();
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let snap = r.handle.snapshot();
            if snap.state == State::Ready && snap.vm.as_ref().unwrap().ssh_port != first_port {
                break;
            }
            assert!(
                Instant::now() < end,
                "never restarted: {:?} {:?}",
                snap.state,
                r.rec.seen()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(fake.count("boot"), boots + 1);
        assert!(
            !r.rec.seen().contains(&"error".to_string()),
            "{:?}",
            r.rec.seen()
        );
        r.quit();
    }

    #[test]
    fn quit_waits_for_a_slow_qemu_after_a_failed_stop() {
        let fake = Fake::new();
        fake.0.lock().unwrap().boot_into_full = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        fake.0.lock().unwrap().stop_fails_slowly = Some(5);
        r.quit();
        assert!(
            !fake.0.lock().unwrap().running,
            "exited only once QEMU was gone"
        );
        assert_eq!(r.handle.snapshot().state, State::Stopped);
    }

    #[test]
    fn a_vm_that_dies_is_booted_again() {
        let fake = Fake::new();
        fake.0.lock().unwrap().boot_into_full = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        let boots = fake.count("boot");
        fake.kill_vm();
        let end = Instant::now() + Duration::from_secs(10);
        while fake.count("boot") == boots {
            assert!(Instant::now() < end, "never booted again");
            std::thread::sleep(Duration::from_millis(5));
        }
        r.wait_state("ready");
        r.quit();
    }

    #[test]
    fn observers_hear_changes_in_the_order_they_were_made() {
        struct Slow {
            seen: Mutex<Vec<String>>,
            first: AtomicBool,
        }
        impl Observer for Slow {
            fn changed(&self, s: &Snapshot) {
                if !self.first.swap(true, Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(150));
                }
                self.seen.lock().unwrap().push(s.detail.clone());
            }
        }
        let dir = scratch("order");
        let slow = Arc::new(Slow {
            seen: Mutex::new(Vec::new()),
            first: AtomicBool::new(false),
        });
        let (_engine, handle) = Engine::new(
            Config::test(&dir),
            Arc::new(Fake::new()),
            Box::new(Tools::default),
            vec![slow.clone()],
        );
        // A forwarder commits a change and is slow to tell observers while the engine commits the next.
        let a = handle.clone();
        let first = std::thread::spawn(move || a.0.update(|s| s.detail = "a".into()));
        std::thread::sleep(Duration::from_millis(50));
        handle.0.update(|s| s.detail = "b".into());
        first.join().unwrap();
        assert_eq!(*slow.seen.lock().unwrap(), ["a", "b"]);
        assert_eq!(handle.snapshot().detail, "b");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restart_that_cannot_stop_the_vm_is_an_error_and_not_a_quiet_adoption() {
        let fake = Fake::new();
        fake.0.lock().unwrap().boot_into_full = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        let boots = fake.count("boot");
        {
            // vmmbox stop fails, and QEMU survives the forced stop as well.
            let mut s = fake.0.lock().unwrap();
            s.stop_stuck = true;
            s.unkillable = true;
        }
        r.handle.restart();
        let why = r.wait_error();
        assert!(why.contains("QEMU did not exit"), "{why}");
        assert_eq!(fake.count("boot"), boots, "the VM was never restarted");
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_stuck = false;
            s.unkillable = false;
        }
        r.handle.restart();
        let end = Instant::now() + Duration::from_secs(20);
        while fake.count("boot") == boots {
            assert!(Instant::now() < end, "never restarted: {:?}", fake.calls());
            std::thread::sleep(Duration::from_millis(5));
        }
        r.wait_state("ready");
        r.quit();
    }

    #[test]
    fn the_restart_count_goes_up_in_the_same_change_that_leaves_ready() {
        let fake = Fake::new();
        fake.0.lock().unwrap().boot_into_full = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        assert!(r.rec.log().iter().all(|e| e.1 == 0));
        r.handle.restart();
        let end = Instant::now() + Duration::from_secs(20);
        while r.handle.snapshot().restarts == 0 || r.handle.snapshot().state != State::Ready {
            assert!(
                Instant::now() < end,
                "never ready again: {:?}",
                r.rec.seen()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let log = r.rec.log();
        let first = log.iter().find(|e| e.1 == 1).unwrap();
        assert_eq!(first.0, "starting", "{log:?}");
        r.quit();
    }

    #[test]
    fn a_stage_service_that_cannot_be_started_is_an_error_and_is_tried_again() {
        let fake = Fake::running_cloud();
        {
            let mut s = fake.0.lock().unwrap();
            s.needs_kick = true;
            s.fail_kick = Some("Failed to start agenticlinux-stage.service".into());
        }
        let mut r = rig(fake.clone(), Tools::default());
        let why = r.wait_error();
        assert!(
            why.contains("could not start the stage service") && why.contains("Failed to start"),
            "{why}"
        );
        fake.0.lock().unwrap().fail_kick = None;
        r.wait_state("ready");
        r.quit();
    }

    #[test]
    fn a_vm_replaced_while_the_guest_is_configured_is_never_ready_on_the_old_boot() {
        let fake = Fake::running_cloud();
        {
            let mut s = fake.0.lock().unwrap();
            s.full_os = true;
            s.boot_into_full = true;
            s.replace_when_configuring = true;
        }
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        let new_port = fake.0.lock().unwrap().port;
        assert_ne!(new_port, 39999);
        let end = Instant::now() + Duration::from_secs(10);
        while r.handle.snapshot().vm.and_then(|v| v.ssh_port) != Some(new_port) {
            assert!(Instant::now() < end, "never on the new boot");
            std::thread::sleep(Duration::from_millis(5));
        }
        let log = r.rec.log();
        assert!(
            !log.iter().any(|e| e.0 == "ready" && e.2 == Some(39999)),
            "{log:?}"
        );
        assert_eq!(fake.count("boot"), 0, "adopted, not booted");
        r.quit();
    }

    #[test]
    fn units_owed_a_restart_still_get_it_after_a_failed_provisioning() {
        let fake = Fake::running_cloud();
        {
            let mut s = fake.0.lock().unwrap();
            s.full_os = true;
            s.fail_exec = Some("the systemd user manager did not start".into());
        }
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_error();
        fake.0.lock().unwrap().fail_exec = None;
        r.wait_state("ready");
        let scripts = fake.0.lock().unwrap().exec_scripts.clone();
        let isolations: Vec<_> = scripts
            .iter()
            .filter(|s| s.contains(crate::guest::ISOLATE_MARK))
            .collect();
        assert!(isolations.len() >= 2, "the retry isolated again");
        let last = |mark: &str| {
            scripts
                .iter()
                .rfind(|s| s.contains(mark))
                .unwrap_or_else(|| panic!("no {mark}"))
                .clone()
        };
        assert!(last(crate::guest::PODMAN_MARK).contains("try-restart podman.service"));
        assert!(last(crate::guest::OPENSHELL_MARK).contains("try-restart openshell-gateway"));
        r.handle.restart();
        let before = fake
            .0
            .lock()
            .unwrap()
            .exec_scripts
            .iter()
            .filter(|s| s.contains(crate::guest::PODMAN_MARK))
            .count();
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let scripts = fake.0.lock().unwrap().exec_scripts.clone();
            let podman: Vec<_> = scripts
                .iter()
                .filter(|s| s.contains(crate::guest::PODMAN_MARK))
                .collect();
            if podman.len() > before {
                assert!(!podman.last().unwrap().contains("try-restart"));
                break;
            }
            assert!(Instant::now() < end, "no second provisioning");
            std::thread::sleep(Duration::from_millis(5));
        }
        r.quit();
    }

    #[test]
    fn a_partly_written_isolation_still_owes_the_units_a_restart() {
        let fake = Fake::running_cloud();
        {
            let mut s = fake.0.lock().unwrap();
            s.full_os = true;
            s.fail_isolate = Some("sudo: no space left".into());
            s.isolate_wrote_first = true;
        }
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_error();
        fake.0.lock().unwrap().fail_isolate = None;
        r.wait_state("ready");
        let scripts = fake.0.lock().unwrap().exec_scripts.clone();
        let last = |mark: &str| scripts.iter().rfind(|s| s.contains(mark)).unwrap().clone();
        assert!(last(crate::guest::PODMAN_MARK).contains("try-restart podman.service"));
        assert!(last(crate::guest::OPENSHELL_MARK).contains("try-restart openshell-gateway"));
        r.quit();
    }

    #[test]
    fn a_restart_asked_during_a_restarts_power_off_is_counted_with_it() {
        let fake = Fake::new();
        let mut r = ready_rig(&fake);
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_millis(400));
        let (before, stops) = (r.handle.snapshot().restarts, fake.count("stop"));
        r.handle.restart();
        let end = Instant::now() + Duration::from_secs(10);
        while fake.count("stop") == stops {
            assert!(Instant::now() < end, "no stop: {:?}", fake.calls());
            std::thread::sleep(Duration::from_millis(2));
        }
        r.handle.restart();
        r.wait_state("ready");
        assert_eq!(r.handle.snapshot().restarts, before + 2);
        assert_eq!(fake.count("stop") - stops, 1, "one power off served both");
        r.quit();
    }

    #[test]
    fn quit_does_not_say_stopped_while_the_vm_is_still_running() {
        let fake = Fake::new();
        fake.0.lock().unwrap().boot_into_full = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_stuck = true;
            s.unkillable = true;
        }
        r.quit();
        assert!(fake.0.lock().unwrap().running);
        assert!(r.rec.done.load(Ordering::SeqCst), "it still ends");
        match r.handle.snapshot().state {
            State::Error(m) => assert!(m.contains("still running"), "{m}"),
            s => panic!("{s:?}"),
        }
        assert!(!r.rec.seen().contains(&"stopped".to_string()));
    }

    fn ready_rig(fake: &Fake) -> Rig {
        fake.0.lock().unwrap().boot_into_full = true;
        let r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        r
    }

    fn files(r: &Rig) -> crate::files::StateFiles {
        crate::files::StateFiles::new(r.dir.clone(), "test")
    }

    fn budget() -> Duration {
        Config::test(std::path::Path::new("/t")).timing.stop.budget
    }

    #[test]
    fn a_guest_that_powers_off_quickly_is_a_plain_stop_and_the_status_says_how_long() {
        let fake = Fake::new();
        let mut r = ready_rig(&fake);
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_millis(200));
        let before = fake.count("terminate");
        r.quit();
        assert_eq!(r.handle.snapshot().state, State::Stopped);
        let last = r.handle.snapshot().last_stop.unwrap();
        assert!(last.off && !last.forced, "{last:?}");
        assert!(last.seconds >= 0.2 && last.seconds < 0.6, "{last:?}");
        assert_eq!(last.reason, "");
        assert_eq!(fake.count("terminate"), before, "nothing was ended");
        assert_eq!(crate::poweroff::load(&files(&r)), Some(last));
        assert!(!fake.0.lock().unwrap().running);
    }

    #[test]
    fn a_slow_guest_is_cut_off_after_the_graceful_window_and_quit_stays_in_budget() {
        let fake = Fake::new();
        let mut r = ready_rig(&fake);
        let pid = fake.0.lock().unwrap().pid;
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_secs(3600));
        let started = Instant::now();
        r.quit();
        let took = started.elapsed();
        assert!(took < budget(), "{took:?}");
        assert!(
            took >= Config::test(&r.dir).timing.stop.graceful,
            "{took:?}"
        );
        assert_eq!(r.handle.snapshot().state, State::Stopped);
        assert!(!fake.0.lock().unwrap().running);
        let last = r.handle.snapshot().last_stop.unwrap();
        assert!(last.off && last.forced, "{last:?}");
        assert!(
            last.reason.contains("vmmbox stop did not return"),
            "{last:?}"
        );
        assert!(fake.calls().contains(&format!("terminate TERM {pid}")));
        assert_eq!(crate::poweroff::load(&files(&r)), Some(last.clone()));
        let (_engine, handle) = Engine::new(
            Config::test(&r.dir),
            Arc::new(Fake::new()),
            Box::new(Tools::default),
            Vec::new(),
        );
        let snap = handle.snapshot();
        assert_eq!(snap.last_stop, Some(last));
        assert_eq!(snap.state, State::Checking);
        assert!(snap.detail.is_empty());
    }

    #[test]
    fn a_vmmbox_stop_that_hangs_forever_is_bounded_and_qemu_is_ended() {
        let fake = Fake::new();
        let mut r = ready_rig(&fake);
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_takes = Some(Duration::from_secs(3600));
            s.stop_ignores_cancel = true;
        }
        let started = Instant::now();
        r.quit();
        assert!(started.elapsed() < budget(), "{:?}", started.elapsed());
        assert_eq!(r.handle.snapshot().state, State::Stopped);
        assert!(r.handle.snapshot().last_stop.unwrap().forced);
        assert_eq!(fake.count("terminate TERM"), 1, "{:?}", fake.calls());
    }

    #[test]
    fn a_qemu_that_ignores_sigterm_is_killed_inside_the_budget() {
        let fake = Fake::new();
        let mut r = ready_rig(&fake);
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_takes = Some(Duration::from_secs(3600));
            s.ignores_term = true;
        }
        let started = Instant::now();
        r.quit();
        assert!(started.elapsed() < budget(), "{:?}", started.elapsed());
        assert_eq!(r.handle.snapshot().state, State::Stopped);
        let last = r.handle.snapshot().last_stop.unwrap();
        assert!(
            last.forced && last.reason.contains("ignored SIGTERM"),
            "{last:?}"
        );
        let calls = fake.calls();
        let term = calls.iter().position(|c| c.starts_with("terminate TERM"));
        let kill = calls.iter().position(|c| c.starts_with("terminate KILL"));
        assert!(term.unwrap() < kill.unwrap(), "{calls:?}");
    }

    #[test]
    fn a_second_quit_while_the_vm_goes_off_waits_for_the_first_and_stops_nothing_twice() {
        let fake = Fake::new();
        let mut r = ready_rig(&fake);
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_millis(300));
        let before = fake.count("stop");
        r.handle.quit();
        let end = Instant::now() + Duration::from_secs(10);
        while fake.count("stop") == before {
            assert!(Instant::now() < end, "no stop: {:?}", fake.calls());
            std::thread::sleep(Duration::from_millis(2));
        }
        // More stop requests from other threads while the stop is under way.
        let again: Vec<_> = (0..3)
            .map(|_| {
                let h = r.handle.clone();
                std::thread::spawn(move || {
                    h.quit();
                    h.is_done()
                })
            })
            .collect();
        for t in again {
            assert!(!t.join().unwrap(), "the first stop was still going");
        }
        assert!(!r.handle.is_done());
        r.thread.take().unwrap().join().unwrap();
        assert!(r.handle.is_done());
        assert_eq!(fake.count("stop") - before, 1, "{:?}", fake.calls());
        assert_eq!(
            fake.count("terminate"),
            0,
            "the repeats did not cut it short"
        );
        assert_eq!(r.handle.snapshot().state, State::Stopped);
        assert!(!r.handle.snapshot().last_stop.unwrap().forced);
    }

    #[test]
    fn a_quit_during_a_restarts_power_off_waits_for_it_and_does_not_stop_again() {
        let fake = Fake::new();
        let mut r = ready_rig(&fake);
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_millis(300));
        let before = fake.count("stop");
        r.handle.restart();
        let end = Instant::now() + Duration::from_secs(10);
        while fake.count("stop") == before {
            assert!(Instant::now() < end, "no stop: {:?}", fake.calls());
            std::thread::sleep(Duration::from_millis(2));
        }
        r.quit();
        assert_eq!(fake.count("stop") - before, 1, "{:?}", fake.calls());
        assert!(!fake.0.lock().unwrap().running);
        assert_eq!(r.handle.snapshot().state, State::Stopped);
    }

    #[test]
    fn a_restart_uses_the_same_bounded_power_off() {
        let fake = Fake::new();
        let mut r = ready_rig(&fake);
        let boots = fake.count("boot");
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_secs(3600));
        let started = Instant::now();
        r.handle.restart();
        let end = Instant::now() + Duration::from_secs(10);
        while fake.count("boot") == boots {
            assert!(Instant::now() < end, "never restarted: {:?}", fake.calls());
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(started.elapsed() < budget() * 2, "{:?}", started.elapsed());
        assert!(fake.count("terminate TERM") >= 1, "{:?}", fake.calls());
        let last = r.handle.snapshot().last_stop.unwrap();
        assert!(last.forced && last.off, "{last:?}");
        fake.0.lock().unwrap().stop_takes = None;
        r.wait_state("ready");
        r.quit();
    }

    fn pings(fake: &Fake) -> usize {
        fake.0
            .lock()
            .unwrap()
            .exec_scripts
            .iter()
            .filter(|s| s.contains(crate::guest::PING_MARK))
            .count()
    }

    fn wait_pings(fake: &Fake, more: usize) {
        let want = pings(fake) + more;
        let end = Instant::now() + Duration::from_secs(20);
        while pings(fake) < want {
            assert!(Instant::now() < end, "podman was not asked again");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn ready_is_shown_after_podman_answered_and_not_before() {
        let fake = Fake::new();
        fake.0.lock().unwrap().boot_into_full = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        let scripts = fake.0.lock().unwrap().exec_scripts.clone();
        let at = |mark: &str| scripts.iter().position(|s| s.contains(mark)).unwrap();
        assert!(at(crate::guest::OPENSHELL_MARK) < at(crate::guest::PING_MARK));
        let snap = r.handle.snapshot();
        assert_eq!(snap.podman.answering, Some(true));
        assert_eq!(snap.podman.answer_reason, "");
        let seen = r.rec.seen();
        assert!(!seen.contains(&"error".to_string()), "{seen:?}");
        assert!(
            !r.rec.details().contains(&"waiting for podman".to_string()),
            "{:?}",
            r.rec.details()
        );
        r.quit();
    }

    #[test]
    fn a_podman_that_answers_after_a_few_tries_keeps_the_state_configuring_until_then() {
        let fake = Fake::new();
        {
            let mut s = fake.0.lock().unwrap();
            s.boot_into_full = true;
            s.podman_failing_pings = 3;
        }
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        let seen = r.rec.seen();
        let pos = |s: &str| seen.iter().position(|x| x == s).unwrap();
        assert!(pos("configuring") < pos("ready"), "{seen:?}");
        assert!(!seen.contains(&"error".to_string()), "{seen:?}");
        assert!(
            r.rec.details().contains(&"waiting for podman".to_string()),
            "{:?}",
            r.rec.details()
        );
        let log = r.rec.log();
        let ready = log.iter().position(|e| e.0 == "ready").unwrap();
        assert!(log[..ready].iter().all(|e| e.0 != "ready"));
        assert!(pings(&fake) >= 4);
        assert_eq!(r.handle.snapshot().podman.answering, Some(true));
        r.quit();
    }

    #[test]
    fn a_podman_that_never_answers_is_an_error_with_the_journal_and_a_restart_retries() {
        let fake = Fake::new();
        {
            let mut s = fake.0.lock().unwrap();
            s.boot_into_full = true;
            s.podman_down = true;
            s.podman_journal = "level=error msg=\"stat /var/home/eric/.config: no such file or directory\"\npodman.service: Main process exited, code=exited, status=1/FAILURE\n".into();
        }
        let mut r = rig(fake.clone(), Tools::default());
        let started = Instant::now();
        let why = r.wait_error();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "bounded by the injected wait"
        );
        assert!(why.contains("podman is not answering"), "{why}");
        assert!(why.contains(" s: "), "{why}");
        let first = why.lines().next().unwrap();
        assert!(first.contains("status=1/FAILURE"), "{why}");
        assert!(why.contains("no such file or directory"), "{why}");
        assert!(
            why.contains("journalctl --user -u podman.service -n 5"),
            "{why}"
        );
        assert!(
            why.contains("Empty reply from server"),
            "the failed ask: {why}"
        );
        let seen = r.rec.seen();
        assert!(!seen.contains(&"ready".to_string()), "{seen:?}");
        let snap = r.handle.snapshot();
        assert_eq!(snap.podman.answering, Some(false));
        assert!(
            fake.0
                .lock()
                .unwrap()
                .exec_scripts
                .iter()
                .any(|s| s.contains(crate::guest::PODMAN_LOG_MARK))
        );
        fake.0.lock().unwrap().podman_down = false;
        r.handle.restart();
        r.wait_state("ready");
        assert_eq!(r.handle.snapshot().podman.answering, Some(true));
        r.quit();
    }

    #[test]
    fn a_gateway_that_is_up_while_podman_is_down_is_an_error_that_names_podman() {
        let fake = Fake::new();
        {
            let mut s = fake.0.lock().unwrap();
            s.boot_into_full = true;
            s.podman_down = true;
        }
        let mut r = rig(fake.clone(), Tools::default());
        let why = r.wait_error();
        assert!(why.contains("podman is not answering"), "{why}");
        assert!(!why.contains("gateway"), "{why}");
        assert!(!r.rec.seen().contains(&"ready".to_string()));
        assert!(why.lines().next().unwrap().contains("Empty reply"), "{why}");
        r.quit();
    }

    #[test]
    fn podman_down_is_the_root_cause_when_the_gateway_is_down_too() {
        let fake = Fake::new();
        {
            let mut s = fake.0.lock().unwrap();
            s.boot_into_full = true;
            s.podman_down = true;
            s.gateway_down = true;
        }
        let mut r = rig(fake.clone(), Tools::default());
        let why = r.wait_error();
        assert!(why.contains("podman is not answering"), "{why}");
        r.quit();
    }

    #[test]
    fn a_gateway_that_does_not_answer_is_an_error_even_when_podman_does() {
        let fake = Fake::new();
        {
            let mut s = fake.0.lock().unwrap();
            s.boot_into_full = true;
            s.gateway_down = true;
        }
        let mut r = rig(fake.clone(), Tools::default());
        let why = r.wait_error();
        assert!(why.contains("OpenShell gateway"), "{why}");
        assert!(why.contains("does not listen"), "{why}");
        assert!(!r.rec.seen().contains(&"ready".to_string()));
        fake.0.lock().unwrap().gateway_down = false;
        r.wait_state("ready");
        r.quit();
    }

    #[test]
    fn a_podman_that_stops_answering_after_ready_is_shown_and_recovers() {
        let fake = Fake::new();
        fake.0.lock().unwrap().boot_into_full = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        fake.0.lock().unwrap().podman_down = true;
        r.wait_state("error");
        let snap = r.handle.snapshot();
        match &snap.state {
            State::Error(m) => assert!(m.contains("podman is not answering"), "{m}"),
            s => panic!("{s:?}"),
        }
        assert!(
            snap.state
                .label()
                .starts_with("Error: podman is not answering")
        );
        assert_eq!(snap.podman.answering, Some(false));
        assert!(snap.podman.answer_reason.contains("Empty reply"));
        assert_eq!(fake.count("boot"), 1, "{:?}", fake.calls());
        fake.0.lock().unwrap().podman_down = false;
        r.wait_state("ready");
        let snap = r.handle.snapshot();
        assert_eq!(snap.podman.answering, Some(true));
        assert_eq!(snap.podman.answer_reason, "");
        assert_eq!(fake.count("boot"), 1);
        r.quit();
    }

    #[test]
    fn one_failed_ask_after_ready_is_not_an_outage() {
        let fake = Fake::new();
        fake.0.lock().unwrap().boot_into_full = true;
        let mut r = rig(fake.clone(), Tools::default());
        r.wait_state("ready");
        fake.0.lock().unwrap().podman_failing_pings = 1;
        wait_pings(&fake, 4);
        assert!(!r.rec.seen().contains(&"error".to_string()));
        assert_eq!(r.handle.snapshot().state, State::Ready);
        assert_eq!(r.handle.snapshot().podman.answering, Some(true));
        r.quit();
    }

    #[test]
    fn podman_is_asked_again_only_on_the_probe_interval_while_ready() {
        let fake = Fake::new();
        fake.0.lock().unwrap().boot_into_full = true;
        let dir = scratch("probe-rate");
        let rec = Arc::new(Recorder::default());
        let mut cfg = Config::test(&dir);
        cfg.timing.podman_probe = Duration::from_secs(3600);
        let (engine, handle) = Engine::new(
            cfg,
            Arc::new(fake.clone()),
            Box::new(Tools::default),
            vec![rec.clone()],
        );
        let thread = std::thread::spawn(move || {
            engine.run();
        });
        let end = Instant::now() + Duration::from_secs(20);
        while handle.snapshot().state != State::Ready {
            assert!(Instant::now() < end, "never ready");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(pings(&fake), 1, "no busy loop: one ask, then the interval");
        handle.quit();
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// How many times `provision.sh` was run in the guest.
    fn provisions(fake: &Fake) -> usize {
        fake.0
            .lock()
            .unwrap()
            .exec_scripts
            .iter()
            .filter(|s| s.contains(crate::guest::PROVISION_MARK))
            .count()
    }

    fn ran(fake: &Fake, mark: &str) -> bool {
        fake.0
            .lock()
            .unwrap()
            .exec_scripts
            .iter()
            .any(|s| s.contains(mark))
    }

    #[test]
    fn the_desktop_image_provisions_once_and_goes_to_ready_with_no_staging_or_reboot() {
        let fake = Fake::new();
        let mut r = desktop_rig(&fake, |_| {});
        r.wait_state("ready");
        assert_eq!(
            r.rec.seen(),
            ["starting", "configuring", "ready"],
            "no pulling (the image is there) and no staging"
        );
        assert_eq!(fake.count("boot"), 1, "{:?}", fake.calls());
        assert_eq!(fake.count("stop"), 0, "no reboot into a staged OS");
        for mark in [
            crate::guest::PROBE_MARK,
            crate::guest::ISOLATE_MARK,
            crate::guest::PODMAN_MARK,
            crate::guest::OPENSHELL_MARK,
            crate::guest::KICK_MARK,
        ] {
            assert!(!ran(&fake, mark), "{mark} ran: provision.sh does that");
        }
        assert_eq!(
            provisions(&fake),
            1,
            "{:?}",
            fake.0.lock().unwrap().exec_scripts
        );
        let snap = r.handle.snapshot();
        assert_eq!(snap.podman.answering, Some(true));
        assert!(snap.openshell.gateway);
        let t = snap.timing.unwrap();
        assert_eq!(t.kind, "cold");
        let (found, up, provisioned, ready) = (
            t.vm_found_ms.unwrap(),
            t.vm_up_ms.unwrap(),
            t.provisioned_ms.unwrap(),
            t.ready_ms.unwrap(),
        );
        assert!(
            found <= up && up <= provisioned && provisioned <= ready,
            "{t:?}"
        );
        assert!(t.podman_answers_ms.unwrap() <= ready);
        assert!(t.gateway_answers_ms.unwrap() <= ready);
        r.quit();
    }

    #[test]
    fn provision_sh_is_run_for_the_host_account_as_root() {
        let fake = Fake::new();
        let mut r = desktop_rig(&fake, |_| {});
        r.wait_state("ready");
        let script = fake
            .0
            .lock()
            .unwrap()
            .exec_scripts
            .iter()
            .find(|s| s.contains(crate::guest::PROVISION_MARK))
            .cloned()
            .unwrap();
        assert!(
            script.contains(
                "exec sudo -n env VMMBOX_USER='eric' VMMBOX_UID=1000 VMMBOX_GID=1000 VMMBOX_HOME='/Users/eric' \"$p\""
            ),
            "{script}"
        );
        assert!(
            script.contains("p=/usr/lib/agenticdesktop/provision.sh"),
            "{script}"
        );
        r.quit();
    }

    #[test]
    fn an_adopted_desktop_vm_is_provisioned_again_and_a_restart_provisions_the_new_boot() {
        let fake = Fake::running_cloud();
        fake.0.lock().unwrap().image = "agenticlinux:desktop".into();
        let mut r = desktop_rig(&fake, |_| {});
        r.wait_state("ready");
        assert_eq!(fake.count("boot"), 0, "{:?}", fake.calls());
        assert_eq!(provisions(&fake), 1);
        r.handle.restart();
        let end = Instant::now() + Duration::from_secs(20);
        while r.handle.snapshot().restarts == 0 || r.handle.snapshot().state != State::Ready {
            assert!(Instant::now() < end, "never ready again");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(provisions(&fake), 2);
        r.quit();
    }

    #[test]
    fn configuring_is_published_on_the_first_start_and_not_on_a_start_of_a_provisioned_vm() {
        let fake = Fake::new();
        let mut r = desktop_rig(&fake, |_| {});
        r.wait_state("ready");
        assert_eq!(r.rec.seen(), ["starting", "configuring", "ready"]);
        let before = r.rec.log.lock().unwrap().len();
        r.handle.restart();
        let end = Instant::now() + Duration::from_secs(20);
        while r.handle.snapshot().restarts == 0 || r.handle.snapshot().state != State::Ready {
            assert!(Instant::now() < end, "never ready again");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(provisions(&fake), 2);
        let after: Vec<String> = r.rec.log.lock().unwrap()[before..]
            .iter()
            .map(|(state, _, _)| state.clone())
            .collect();
        assert!(after.contains(&"starting".to_string()), "{after:?}");
        assert!(
            !after.contains(&"configuring".to_string()),
            "a start that changed nothing says so: {after:?}"
        );
        assert_eq!(after.last().map(String::as_str), Some("ready"));
        r.quit();
    }

    #[test]
    fn a_desktop_image_without_provision_sh_is_an_error_that_names_it() {
        let fake = Fake::new();
        fake.0.lock().unwrap().provision_missing = true;
        let mut r = desktop_rig(&fake, |_| {});
        let why = r.wait_error();
        assert!(
            why.contains("/usr/lib/agenticdesktop/provision.sh") && why.contains("vmmbox rm"),
            "{why}"
        );
        // Nothing is asked of a guest that was not provisioned.
        assert!(!ran(&fake, crate::guest::PING_MARK));
        assert!(!ran(&fake, crate::guest::GATEWAY_MARK));
        assert!(!r.rec.seen().contains(&"ready".to_string()));
        fake.0.lock().unwrap().provision_missing = false;
        r.handle.restart();
        r.wait_state("ready");
        r.quit();
    }

    #[test]
    fn a_provisioning_that_fails_is_an_error_with_its_reason() {
        let fake = Fake::new();
        fake.0.lock().unwrap().fail_provision = Some("sudo: a password is required".into());
        let mut r = desktop_rig(&fake, |_| {});
        let why = r.wait_error();
        assert!(
            why.contains("could not provision the VM for eric")
                && why.contains("a password is required"),
            "{why}"
        );
        assert!(!ran(&fake, crate::guest::PING_MARK));
        assert!(!r.rec.seen().contains(&"ready".to_string()));
        fake.0.lock().unwrap().fail_provision = None;
        r.handle.restart();
        r.wait_state("ready");
        r.quit();
    }

    #[test]
    fn a_provision_sh_that_prints_no_status_is_an_error() {
        let fake = Fake::new();
        fake.0.lock().unwrap().provision_says = Some("hello\n".into());
        let mut r = desktop_rig(&fake, |_| {});
        let why = r.wait_error();
        assert!(why.contains("did not report what it did"), "{why}");
        assert!(why.contains("hello"), "{why}");
        r.quit();
    }

    #[test]
    fn a_missing_image_is_pulled_first_and_a_present_one_is_not() {
        let fake = Fake::new();
        let r = rig_with(fake.clone(), Tools::default(), |c| {
            c.image = "agenticlinux:desktop".into();
        });
        r.wait_state("ready");
        let seen = r.rec.seen();
        assert!(
            seen.iter().position(|s| s == "pulling").unwrap()
                < seen.iter().position(|s| s == "starting").unwrap(),
            "{seen:?}"
        );
        assert!(r.handle.snapshot().timing.unwrap().pulled_ms.is_some());
        let fake = Fake::new();
        let r = desktop_rig(&fake, |_| {});
        r.wait_state("ready");
        assert!(!r.rec.seen().contains(&"pulling".to_string()));
        assert_eq!(r.handle.snapshot().timing.unwrap().pulled_ms, None);
    }

    #[test]
    fn a_stopped_desktop_vm_is_a_warm_start_and_a_running_one_is_adopted() {
        let fake = Fake::new();
        {
            let mut s = fake.0.lock().unwrap();
            s.exists = true;
            s.image = "agenticlinux:desktop".into();
        }
        let mut r = desktop_rig(&fake, |_| {});
        r.wait_state("ready");
        assert_eq!(r.handle.snapshot().timing.unwrap().kind, "warm");
        assert_eq!(r.rec.seen(), ["starting", "configuring", "ready"]);
        r.quit();

        let fake = Fake::running_cloud();
        fake.0.lock().unwrap().image = "agenticlinux:desktop".into();
        let mut r = desktop_rig(&fake, |_| {});
        r.wait_state("ready");
        let t = r.handle.snapshot().timing.unwrap();
        assert_eq!(t.kind, "adopted");
        assert_eq!(fake.count("boot"), 0, "{:?}", fake.calls());
        let seen = r.rec.seen();
        assert!(
            !seen.contains(&"starting".to_string()) && !seen.contains(&"pulling".to_string()),
            "{seen:?}"
        );
        assert_eq!(seen[seen.len() - 2..], ["configuring", "ready"]);
        r.quit();
    }

    #[test]
    fn a_vm_of_the_old_image_keeps_the_old_path_unless_an_image_was_named() {
        let fake = Fake::running_cloud();
        {
            let mut s = fake.0.lock().unwrap();
            s.staging_polls = 1;
        }
        let mut r = rig_with(fake.clone(), Tools::default(), |c| {
            c.image = crate::config::DEFAULT_IMAGE.into();
            c.explicit = false;
        });
        r.wait_state("ready");
        let seen = r.rec.seen();
        assert!(seen.contains(&"staging".to_string()), "{seen:?}");
        assert!(ran(&fake, crate::guest::PROBE_MARK));
        assert!(ran(&fake, crate::guest::ISOLATE_MARK));
        assert_eq!(provisions(&fake), 0, "the old image has no provision.sh");
        let t = r.handle.snapshot().timing.unwrap();
        assert_eq!(t.kind, "legacy");
        assert_eq!(t.provisioned_ms, None);
        assert!(t.ready_ms.unwrap() >= t.podman_answers_ms.unwrap());
        let _ = r.handle.start_web_app(WebApp::OpenCode, &mut |_| {});
        assert_eq!(
            fake.calls().last().map(String::as_str),
            Some("exec agenticlinux:base bash")
        );
        r.quit();
        // The VM was asked for by the image it was made from.
        assert!(
            fake.calls()
                .iter()
                .any(|c| c.contains("exec agenticlinux:base")),
            "{:?}",
            fake.calls()
        );
    }

    #[test]
    fn a_restart_counts_its_power_off_and_the_start_runs_from_the_request() {
        let fake = Fake::new();
        let mut r = desktop_rig(&fake, |_| {});
        r.wait_state("ready");
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_millis(150));
        r.handle.restart();
        let end = Instant::now() + Duration::from_secs(20);
        while r.handle.snapshot().restarts == 0 || r.handle.snapshot().state != State::Ready {
            assert!(Instant::now() < end, "never ready again");
            std::thread::sleep(Duration::from_millis(5));
        }
        let t = r.handle.snapshot().timing.unwrap();
        assert!(t.power_off_ms.unwrap() >= 150, "{t:?}");
        assert!(t.vm_found_ms.unwrap() >= t.power_off_ms.unwrap(), "{t:?}");
        assert_eq!(t.kind, "warm");
        r.quit();
    }

    #[test]
    fn podman_that_never_answers_is_an_error_on_the_desktop_image_too() {
        let fake = Fake::new();
        {
            let mut s = fake.0.lock().unwrap();
            s.podman_down = true;
            s.podman_journal = "podman.service: Failed\n".into();
        }
        let mut r = desktop_rig(&fake, |_| {});
        let why = r.wait_error();
        assert!(why.contains("podman is not answering"), "{why}");
        assert!(why.contains("Failed"), "{why}");
        assert!(!r.rec.seen().contains(&"ready".to_string()));
        fake.0.lock().unwrap().podman_down = false;
        r.handle.restart();
        r.wait_state("ready");
        r.quit();
    }

    #[test]
    fn a_gateway_that_never_answers_is_an_error_on_the_desktop_image() {
        let fake = Fake::new();
        fake.0.lock().unwrap().gateway_down = true;
        let mut r = desktop_rig(&fake, |_| {});
        let why = r.wait_error();
        assert!(
            why.contains("OpenShell gateway") && why.contains("does not listen"),
            "{why}"
        );
        assert!(!r.rec.seen().contains(&"ready".to_string()));
        fake.0.lock().unwrap().gateway_down = false;
        r.wait_state("ready");
        r.quit();
    }

    #[cfg(unix)]
    #[test]
    fn with_ssh_both_are_asked_through_the_forwards_and_no_guest_script_runs() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::os::unix::net::UnixListener;
        let fake = Fake::new();
        let dir = scratch("host-probes");
        // What a bound forward looks like from the host: a unix socket answering a ping, a TCP port answering a hello.
        let sock = dir.join("podman.sock");
        let ssh = dir.join("ssh");
        let started = dir.join("started");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&started)
                .status()
                .unwrap()
                .success()
        );
        crate::files::write_script(
            &ssh,
            &format!(
                "#!/bin/sh\ncase \"$*\" in *podman.sock*) echo > \"{}\";; esac\nexec sleep 30\n",
                started.display()
            ),
        );
        // ssh makes the socket once it has connected, and clears a stale one first: serve after the one
        // for the socket started. Opening the fifo for reading waits for the script's write, so nothing
        // here sleeps or polls.
        {
            let sock = sock.clone();
            std::thread::spawn(move || {
                let mut line = String::new();
                let _ = std::io::BufRead::read_line(
                    &mut std::io::BufReader::new(std::fs::File::open(&started).unwrap()),
                    &mut line,
                );
                let unix = UnixListener::bind(&sock).unwrap();
                for c in unix.incoming().flatten() {
                    let mut c = c;
                    let mut buf = [0u8; 256];
                    let _ = c.read(&mut buf);
                    let _ = c.write_all(b"HTTP/1.1 200 OK\r\n\r\nOK");
                }
            });
        }
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = tcp.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for c in tcp.incoming().flatten() {
                let mut c = c;
                let mut buf = [0u8; 64];
                let _ = c.read(&mut buf);
                let _ = c.write_all(&[0x16, 3, 3, 0, 0]);
            }
        });
        let tools = Tools { ssh: Some(ssh) };
        fake.0.lock().unwrap().image_present = true;
        let mut r = rig_with(fake.clone(), tools, |c| {
            c.image = "agenticlinux:desktop".into();
            c.socket = Some(sock.clone());
            c.openshell_port = port;
        });
        r.wait_state("ready");
        assert!(
            !ran(&fake, crate::guest::PING_MARK),
            "podman was asked through the socket"
        );
        assert!(!ran(&fake, crate::guest::GATEWAY_MARK));
        let snap = r.handle.snapshot();
        assert!(snap.openshell.gateway && snap.openshell.forward_up);
        assert!(snap.podman.socket_up);
        let t = snap.timing.unwrap();
        assert!(
            t.ssh_ok_ms.is_some() && t.forwarders_ready_ms.is_some(),
            "{t:?}"
        );
        assert!(t.ssh_ok_ms <= t.forwarders_ready_ms, "{t:?}");
        assert!(t.forwarders_ready_ms <= t.ready_ms, "{t:?}");
        r.quit();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    mod host_socket {
        use super::*;
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;

        /// A host-side socket that answers like podman, or hangs up.
        struct Serve {
            stop: Arc<AtomicBool>,
        }

        impl Serve {
            fn new(path: &std::path::Path, answer: &'static [u8]) -> Serve {
                let listener = UnixListener::bind(path).unwrap();
                listener.set_nonblocking(true).unwrap();
                let stop = Arc::new(AtomicBool::new(false));
                let flag = stop.clone();
                std::thread::spawn(move || {
                    while !flag.load(Ordering::SeqCst) {
                        match listener.accept() {
                            Ok((mut c, _)) => {
                                let _ = c.set_nonblocking(false);
                                let mut buf = [0u8; 256];
                                let _ = c.read(&mut buf);
                                let _ = c.write_all(answer);
                            }
                            Err(_) => std::thread::sleep(Duration::from_millis(2)),
                        }
                    }
                });
                Serve { stop }
            }
        }

        impl Drop for Serve {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::SeqCst);
            }
        }

        fn forwarded(r: &Rig, path: &std::path::Path) {
            let sock = path.display().to_string();
            r.handle.0.update(|s| {
                s.podman.socket = Some(sock);
                s.podman.socket_up = true;
            });
        }

        #[test]
        fn with_the_forwarded_socket_up_the_hosts_own_ask_decides() {
            let fake = Fake::new();
            fake.0.lock().unwrap().boot_into_full = true;
            let mut r = rig(fake.clone(), Tools::default());
            r.wait_state("ready");
            let path = r.dir.join("fwd.sock");
            let _serve = Serve::new(&path, b"HTTP/1.1 200 OK\r\n\r\nOK");
            // The guest's own check would fail: only the host's is made.
            fake.0.lock().unwrap().podman_down = true;
            forwarded(&r, &path);
            let before = pings(&fake);
            std::thread::sleep(Duration::from_millis(400));
            assert_eq!(pings(&fake), before, "the guest was not asked");
            assert_eq!(r.handle.snapshot().state, State::Ready);
            r.quit();
        }

        #[test]
        fn a_forwarded_socket_that_does_not_answer_is_blamed_when_the_guest_does() {
            let fake = Fake::new();
            fake.0.lock().unwrap().boot_into_full = true;
            let mut r = rig(fake.clone(), Tools::default());
            r.wait_state("ready");
            let path = r.dir.join("fwd.sock");
            let _serve = Serve::new(&path, b"");
            forwarded(&r, &path);
            r.wait_state("error");
            let snap = r.handle.snapshot();
            match &snap.state {
                State::Error(m) => assert!(
                    m.contains("podman is not answering")
                        && m.contains("answers in the VM but not through the forwarded socket"),
                    "{m}"
                ),
                s => panic!("{s:?}"),
            }
            assert_eq!(snap.podman.answering, Some(false));
            r.quit();
        }
    }
}
