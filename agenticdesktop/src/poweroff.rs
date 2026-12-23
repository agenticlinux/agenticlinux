//! Power off within [`STOP_BUDGET`] (30 s): a graceful guest poweroff first, then
//! QEMU and the virtio-fs server are ended if the guest does not go in time.

use crate::config::Config;
use crate::driver::{Cancel, Driver, Error};
use crate::files::StateFiles;
use crate::guest;
use crate::info;
use crate::model::LastStop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// Everything, from the request to "the VM is off".
pub const STOP_BUDGET: Duration = Duration::from_secs(30);
/// How long the guest gets to power off before QEMU is ended.
pub const GRACEFUL: Duration = Duration::from_secs(15);
/// After SIGTERM.
pub const TERM_WAIT: Duration = Duration::from_secs(5);
/// After SIGKILL.
pub const KILL_WAIT: Duration = Duration::from_secs(5);
/// For the virtio-fs server to exit by itself once QEMU is gone.
pub const HELPER_WAIT: Duration = Duration::from_secs(2);
/// After SIGTERM to it, and again after SIGKILL.
pub const HELPER_TERM_WAIT: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(250);

/// Debug builds only: the budget in milliseconds, divided like the real one.
pub const TEST_BUDGET_ENV: &str = "AGENTICDESKTOP_TEST_STOP_BUDGET_MS";

pub fn test_budget() -> Option<Duration> {
    budget_from(
        cfg!(debug_assertions),
        std::env::var(TEST_BUDGET_ENV).ok().as_deref(),
    )
}

fn budget_from(debug_build: bool, value: Option<&str>) -> Option<Duration> {
    if !debug_build {
        return None;
    }
    value?
        .trim()
        .parse()
        .ok()
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
}

#[derive(Clone, Debug, PartialEq)]
pub struct StopTiming {
    /// The whole power off.
    pub budget: Duration,
    /// The guest's own poweroff gets this long.
    pub graceful: Duration,
    /// QEMU gets this long to exit after SIGTERM, and then
    pub term_wait: Duration,
    /// this long after SIGKILL. Every wait ends at the budget at the latest.
    pub kill_wait: Duration,
    /// Once QEMU is gone, the virtio-fs server has this long to exit by itself,
    pub helper_wait: Duration,
    /// and this long after SIGTERM, and again after SIGKILL.
    pub helper_term_wait: Duration,
    /// Between looks at `vmmbox ps` while waiting for QEMU to exit.
    pub poll: Duration,
}

impl Default for StopTiming {
    fn default() -> Self {
        Self {
            budget: STOP_BUDGET,
            graceful: GRACEFUL,
            term_wait: TERM_WAIT,
            kill_wait: KILL_WAIT,
            helper_wait: HELPER_WAIT,
            helper_term_wait: HELPER_TERM_WAIT,
            poll: POLL,
        }
    }
}

impl StopTiming {
    /// The default proportions for another budget.
    pub fn scaled(budget: Duration) -> Self {
        Self {
            budget,
            graceful: budget / 2,
            term_wait: budget / 6,
            kill_wait: budget / 6,
            helper_wait: budget / 15,
            helper_term_wait: budget / 30,
            poll: (budget / 120).clamp(Duration::from_millis(10), POLL),
        }
    }
}

/// How a power off ended.
#[derive(Clone, Debug, PartialEq)]
pub struct Stopped {
    /// The VM is off (or vmmbox cannot be asked, so there is nothing to stop).
    pub off: bool,
    /// The guest did not power off in the graceful window and QEMU was ended.
    pub forced: bool,
    pub elapsed: Duration,
    /// Why it was forced, or why it failed; empty for a plain power off.
    pub reason: String,
}

/// `2`, `17.4`: seconds to a tenth, without a needless `.0`.
pub fn secs(s: f64) -> String {
    let tenths = (s * 10.0).round() / 10.0;
    if tenths.fract() == 0.0 {
        format!("{}", tenths as u64)
    } else {
        format!("{tenths:.1}")
    }
}

impl Stopped {
    /// What the log (and `stop`) says.
    pub fn message(&self, t: &StopTiming) -> String {
        let took = secs(self.elapsed.as_secs_f64());
        if !self.off {
            format!(
                "VM could not be powered off in {took} s, not even forcibly (reason: {})",
                self.reason
            )
        } else if self.forced {
            format!(
                "VM did not power off in {} s, stopped it forcibly after {took} s (reason: {})",
                secs(t.graceful.as_secs_f64()),
                self.reason
            )
        } else {
            format!("VM stopped in {took} s")
        }
    }

    pub fn last_stop(&self) -> LastStop {
        LastStop {
            seconds: (self.elapsed.as_secs_f64() * 10.0).round() / 10.0,
            forced: self.forced,
            off: self.off,
            reason: self.reason.clone(),
            at: crate::app::now(),
        }
    }
}

/// [`power_off`] with the app's configuration, recording the result for `status`.
pub fn power_off_recorded(
    driver: &Arc<dyn Driver>,
    cfg: &Config,
    start: Instant,
) -> (Stopped, LastStop) {
    // The desktop guest stops its units and syncs in its own shutdown (short stop timeouts): no prepare step.
    let stopped = power_off_with(
        driver,
        &cfg.image,
        cfg.vm_name(),
        &cfg.timing.stop,
        start,
        !cfg.fast(),
    );
    let last = stopped.last_stop();
    save(&cfg.files, &last);
    (stopped, last)
}

/// Keeps `last` for `agenticdesktop status`, which outlives the app.
pub fn save(files: &StateFiles, last: &LastStop) {
    if let Ok(json) = serde_json::to_vec_pretty(last) {
        let _ = files.write(&files.last_stop(), &json);
    }
}

pub fn load(files: &StateFiles) -> Option<LastStop> {
    serde_json::from_str(&files.read(&files.last_stop()).ok()?).ok()
}

/// What `vmmbox ps` says of the VM.
enum Is {
    Running {
        pid: Option<u32>,
        /// `ps --json`'s ssh key path, beside the VM's `vm.json`.
        key: String,
    },
    Off,
    /// `ps` failed or did not answer in time.
    Unknown,
}

/// One `vmmbox ps` within `until` and `cap`; without vmmbox the VM counts as off.
fn look(driver: &Arc<dyn Driver>, vm_name: &str, until: Instant, cap: Duration) -> Is {
    let cancel = Cancel::until(until.min(Instant::now() + cap));
    match driver.ps(&cancel) {
        Ok(vms) => match vms.iter().find(|v| v.name == vm_name && v.is_running()) {
            Some(vm) => Is::Running {
                pid: vm.pid,
                key: vm.key.clone(),
            },
            None => Is::Off,
        },
        Err(Error::Missing(_)) => Is::Off,
        Err(_) => Is::Unknown,
    }
}

/// Looks until the VM is off or `until` has come; returns the last look.
fn wait_off(driver: &Arc<dyn Driver>, vm_name: &str, until: Instant, t: &StopTiming) -> Is {
    loop {
        let now = look(driver, vm_name, until, t.term_wait);
        let left = until.saturating_duration_since(Instant::now());
        if matches!(now, Is::Off) || left.is_zero() {
            return now;
        }
        std::thread::sleep(t.poll.min(left));
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .is_ok()
}

/// The guest-side step that runs beside the poweroff request.
struct Prepare {
    cancel: Cancel,
    done: mpsc::Receiver<()>,
}

impl Prepare {
    /// Runs only for a VM that is up, not once the stop has finished (`vmmbox run`
    /// would start a VM that is down).
    fn start(
        driver: &Arc<dyn Driver>,
        image: &str,
        vm_name: &str,
        until: Instant,
        stop_done: Arc<AtomicBool>,
    ) -> Self {
        let cancel = Cancel::until(until);
        let (tx, done) = mpsc::channel();
        let (driver, image, vm_name, c) = (
            driver.clone(),
            image.to_string(),
            vm_name.to_string(),
            cancel.clone(),
        );
        spawn("poweroff-prepare", move || {
            let cap = until.saturating_duration_since(Instant::now());
            let up = matches!(look(&driver, &vm_name, until, cap), Is::Running { .. });
            if up && !stop_done.load(Ordering::SeqCst) && !c.is_cancelled() {
                let script = guest::prepare_stop_script();
                match driver.exec(&image, &["bash", "-c", &script], &c) {
                    Ok(out) if out.ok() => {}
                    Ok(out) => info!(
                        "guest step before power off: {} (the guest may be going down already)",
                        out.reason()
                    ),
                    Err(Error::Cancelled) => {}
                    Err(e) => info!("guest step before power off: {e}"),
                }
            }
            let _ = tx.send(());
        });
        Self { cancel, done }
    }

    /// No step: finishing it is immediate.
    fn skipped() -> Self {
        let (_tx, done) = mpsc::channel();
        Self {
            cancel: Cancel::default(),
            done,
        }
    }

    /// Ends it and waits a moment for its thread.
    fn finish(self) {
        self.cancel.cancel();
        let _ = self.done.recv_timeout(Duration::from_secs(2));
    }
}

/// Powers the VM off within `t.budget` of `start`; blocks until it is off or has given up.
pub fn power_off(
    driver: &Arc<dyn Driver>,
    image: &str,
    vm_name: &str,
    t: &StopTiming,
    start: Instant,
) -> Stopped {
    power_off_with(driver, image, vm_name, t, start, true)
}

/// [`power_off`]; `prepare` says whether the guest-side step runs beside the request.
pub fn power_off_with(
    driver: &Arc<dyn Driver>,
    image: &str,
    vm_name: &str,
    t: &StopTiming,
    start: Instant,
    prepare: bool,
) -> Stopped {
    let deadline = start + t.budget;
    let graceful_end = (start + t.graceful).min(deadline);
    let done = |off: bool, forced: bool, reason: String| Stopped {
        off,
        forced,
        elapsed: start.elapsed(),
        reason,
    };

    let stop_done = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let cancel = Cancel::until(graceful_end);
    let spawned = {
        let (driver, image, flag, tx) = (
            driver.clone(),
            image.to_string(),
            stop_done.clone(),
            tx.clone(),
        );
        spawn("poweroff-stop", move || {
            let result = driver.stop(&image, &cancel);
            flag.store(true, Ordering::SeqCst);
            let _ = tx.send(result);
        })
    };
    if !spawned {
        let _ = tx.send(Err(Error::Failed("could not start a thread".into())));
    }
    drop(tx);
    let prepare = if prepare {
        Prepare::start(driver, image, vm_name, graceful_end, stop_done)
    } else {
        Prepare::skipped()
    };

    let wait = graceful_end.saturating_duration_since(Instant::now());
    // At `graceful_end` either this wait times out or the attempt gives up
    // (`Cancelled`): report both the same way.
    let not_in_time = || {
        format!(
            "vmmbox stop did not return in {} s",
            secs(t.graceful.as_secs_f64())
        )
    };
    let mut reason = match rx.recv_timeout(wait) {
        Ok(Ok(())) => {
            prepare.finish();
            return done(true, false, String::new());
        }
        Ok(Err(Error::Cancelled)) => not_in_time(),
        Ok(Err(e)) => format!("vmmbox stop failed: {e}"),
        Err(mpsc::RecvTimeoutError::Timeout) => not_in_time(),
        Err(mpsc::RecvTimeoutError::Disconnected) => "vmmbox stop gave no answer".into(),
    };
    // A failed or abandoned `vmmbox stop` can still have powered the guest off.
    let off = matches!(wait_off(driver, vm_name, graceful_end, t), Is::Off);
    prepare.finish();
    if off {
        return done(true, false, String::new());
    }

    let (pid, key) = loop {
        match look(driver, vm_name, deadline, t.term_wait) {
            Is::Off => return done(true, false, String::new()),
            Is::Running {
                pid: Some(pid),
                key,
            } => break (pid, key),
            Is::Running { pid: None, .. } | Is::Unknown => {
                if Instant::now() >= deadline {
                    return done(
                        false,
                        false,
                        format!("{reason}; `vmmbox ps` did not say which QEMU to end"),
                    );
                }
                let left = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(t.poll.min(left));
            }
        }
    };
    // Read while QEMU is up and vmmbox's record is whole.
    let helper = driver.helper_pid(&key);
    // The virtio-fs server goes too, inside the budget.
    let forced = |reason: String| {
        end_helper(driver, helper, deadline, t);
        done(true, true, reason)
    };
    info!(
        "VM did not power off in {} s ({reason}): ending QEMU (pid {pid}) with SIGTERM",
        secs(t.graceful.as_secs_f64())
    );
    let term = driver.terminate(pid, false);
    if let Err(e) = &term {
        info!("SIGTERM to QEMU (pid {pid}): {e}");
    }
    let until = (Instant::now() + t.term_wait).min(deadline);
    if matches!(wait_off(driver, vm_name, until, t), Is::Off) {
        return forced(reason);
    }
    reason.push_str(match term {
        Ok(()) => "; QEMU ignored SIGTERM, so it was killed",
        Err(_) => "; SIGTERM did not work, so QEMU was killed",
    });
    info!("QEMU (pid {pid}) still runs: SIGKILL");
    if let Err(e) = driver.terminate(pid, true) {
        info!("SIGKILL to QEMU (pid {pid}): {e}");
    }
    let until = (Instant::now() + t.kill_wait).min(deadline);
    if matches!(wait_off(driver, vm_name, until, t), Is::Off) {
        return forced(reason);
    }
    reason.push_str("; QEMU is still there after SIGKILL");
    done(false, true, reason)
}

/// With QEMU gone: the virtio-fs server `pid` gets time to exit, then SIGTERM, then SIGKILL.
/// The waits end at `deadline`; the driver checks it is still a virtio-fs server.
fn end_helper(driver: &Arc<dyn Driver>, pid: Option<u32>, deadline: Instant, t: &StopTiming) {
    let Some(pid) = pid else { return };
    let began = Instant::now();
    let gone = |limit: Duration| {
        let until = (Instant::now() + limit).min(deadline);
        loop {
            if !driver.helper_running(pid) {
                return true;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            std::thread::sleep(t.poll.min(left));
        }
    };
    let since = || secs(began.elapsed().as_secs_f64());
    if gone(t.helper_wait) {
        info!(
            "virtio-fs server (pid {pid}) is gone ({} s after QEMU)",
            since()
        );
        return;
    }
    info!(
        "virtio-fs server (pid {pid}) still runs {} s after QEMU: SIGTERM",
        since()
    );
    if let Err(e) = driver.terminate_helper(pid, false) {
        info!("SIGTERM to virtio-fs server (pid {pid}): {e}");
    }
    if gone(t.helper_term_wait) {
        info!(
            "virtio-fs server (pid {pid}) ended after SIGTERM ({} s)",
            since()
        );
        return;
    }
    info!("virtio-fs server (pid {pid}) still runs: SIGKILL");
    if let Err(e) = driver.terminate_helper(pid, true) {
        info!("SIGKILL to virtio-fs server (pid {pid}): {e}");
    }
    if gone(t.helper_term_wait) {
        info!(
            "virtio-fs server (pid {pid}) ended after SIGKILL ({} s)",
            since()
        );
    } else {
        info!(
            "virtio-fs server (pid {pid}) is still there after SIGKILL ({} s)",
            since()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::fake::Fake;

    fn timing() -> StopTiming {
        StopTiming {
            budget: Duration::from_millis(1200),
            graceful: Duration::from_millis(600),
            term_wait: Duration::from_millis(150),
            kill_wait: Duration::from_millis(150),
            helper_wait: Duration::from_millis(100),
            helper_term_wait: Duration::from_millis(50),
            poll: Duration::from_millis(10),
        }
    }

    fn running() -> Fake {
        let fake = Fake::running_cloud();
        fake.0.lock().unwrap().pid = 4242;
        fake
    }

    fn stop(fake: &Fake) -> Stopped {
        stop_within(fake, &timing())
    }

    fn stop_within(fake: &Fake, t: &StopTiming) -> Stopped {
        let driver: Arc<dyn Driver> = Arc::new(fake.clone());
        power_off(&driver, "agenticlinux", "agenticlinux", t, Instant::now())
    }

    /// The VM's virtio-fs server, as vmmbox recorded it, alive.
    fn with_helper(fake: &Fake) {
        let mut s = fake.0.lock().unwrap();
        s.fsd_pid = Some(777);
        s.fsd_up = true;
    }

    fn helper_calls(fake: &Fake) -> Vec<String> {
        fake.calls()
            .into_iter()
            .filter(|c| c.starts_with("terminate_helper"))
            .collect()
    }

    /// A `vmmbox stop` that fails at once with this error.
    struct StopFails(Fake, Error);

    impl Driver for StopFails {
        fn ps(&self, c: &Cancel) -> Result<Vec<crate::model::VmInfo>, Error> {
            self.0.ps(c)
        }
        fn boot(&self, i: &str, c: &Cancel, p: &mut dyn FnMut(&str)) -> Result<(), Error> {
            self.0.boot(i, c, p)
        }
        fn exec(&self, i: &str, a: &[&str], c: &Cancel) -> Result<crate::driver::Output, Error> {
            self.0.exec(i, a, c)
        }
        fn stop(&self, _image: &str, _cancel: &Cancel) -> Result<(), Error> {
            Err(self.1.clone())
        }
        fn terminate(&self, pid: u32, hard: bool) -> Result<(), Error> {
            self.0.terminate(pid, hard)
        }
        fn helper_pid(&self, key: &str) -> Option<u32> {
            self.0.helper_pid(key)
        }
        fn helper_running(&self, pid: u32) -> bool {
            self.0.helper_running(pid)
        }
        fn terminate_helper(&self, pid: u32, hard: bool) -> Result<(), Error> {
            self.0.terminate_helper(pid, hard)
        }
    }

    fn prepared(fake: &Fake) -> bool {
        fake.0
            .lock()
            .unwrap()
            .exec_scripts
            .iter()
            .any(|s| s.contains(guest::PREPARE_STOP_MARK))
    }

    #[test]
    fn a_guest_that_powers_off_in_time_is_not_forced() {
        let fake = running();
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_millis(200));
        let s = stop(&fake);
        assert!(s.off && !s.forced, "{s:?}");
        assert!(s.elapsed >= Duration::from_millis(200));
        assert!(s.elapsed < timing().graceful, "{s:?}");
        assert_eq!(s.reason, "");
        assert_eq!(fake.count("terminate"), 0, "{:?}", fake.calls());
        assert!(!fake.0.lock().unwrap().running);
        let m = s.message(&timing());
        assert!(m.starts_with("VM stopped in 0.2 s"), "{m}");
    }

    #[test]
    fn the_guest_step_runs_beside_the_request_for_a_vm_that_is_up() {
        let fake = running();
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_takes = Some(Duration::from_millis(100));
            s.stop_waits_for_exec = true;
        }
        stop(&fake);
        assert!(prepared(&fake), "{:?}", fake.calls());
        let script = guest::prepare_stop_script();
        assert!(script.contains(
            "systemctl --user stop openshell-gateway.service podman.socket podman.service"
        ));
        assert!(script.contains("timeout -k 1 5"));
        assert!(script.contains("sync"));
    }

    #[test]
    fn nothing_runs_in_the_guest_for_a_vm_that_is_not_up() {
        // `vmmbox run` would start it.
        let fake = Fake::new();
        let s = stop(&fake);
        assert!(s.off && !s.forced, "{s:?}");
        assert!(!prepared(&fake));
        assert_eq!(fake.count("exec"), 0, "{:?}", fake.calls());
        assert_eq!(fake.count("boot"), 0);
    }

    #[test]
    fn the_desktop_image_runs_no_step_in_the_guest_and_keeps_the_forced_stop() {
        let driver_of = |fake: &Fake| -> Arc<dyn Driver> { Arc::new(fake.clone()) };
        let dir = crate::files::scratch("po-desktop");
        let mut cfg = Config::test(&dir);
        cfg.image = "agenticlinux:desktop".into();
        cfg.timing.stop = timing();
        let fake = running();
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_millis(30));
        let (s, last) = power_off_recorded(&driver_of(&fake), &cfg, Instant::now());
        assert!(s.off && !s.forced, "{s:?}");
        assert!(!last.forced && last.off);
        assert!(!prepared(&fake), "{:?}", fake.calls());
        assert_eq!(fake.count("exec"), 0, "{:?}", fake.calls());
        // A guest that does not go is still cut off.
        let fake = running();
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_secs(3600));
        let (s, _) = power_off_recorded(&driver_of(&fake), &cfg, Instant::now());
        assert!(s.off && s.forced, "{s:?}");
        assert!(!prepared(&fake));
        // The old image keeps its step.
        cfg.image = "agenticlinux".into();
        let fake = running();
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_millis(60));
        fake.0.lock().unwrap().stop_waits_for_exec = true;
        power_off_recorded(&driver_of(&fake), &cfg, Instant::now());
        assert!(prepared(&fake));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_slow_guest_is_forced_after_the_graceful_window_and_inside_the_budget() {
        let fake = running();
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_secs(3600));
        let s = stop(&fake);
        assert!(s.off && s.forced, "{s:?}");
        assert!(s.elapsed >= timing().graceful, "{s:?}");
        assert!(s.elapsed < timing().budget, "{s:?}");
        assert_eq!(s.reason, "vmmbox stop did not return in 0.6 s", "{s:?}");
        let calls = fake.calls();
        assert!(
            calls.contains(&"terminate TERM 4242".to_string()),
            "{calls:?}"
        );
        assert!(!calls.iter().any(|c| c.contains("KILL")), "{calls:?}");
        assert!(!fake.0.lock().unwrap().running);
        let m = s.message(&timing());
        assert!(
            m.starts_with("VM did not power off in 0.6 s, stopped it forcibly after "),
            "{m}"
        );
        assert!(
            m.ends_with("(reason: vmmbox stop did not return in 0.6 s)"),
            "{m}"
        );
    }

    #[test]
    fn the_step_beside_a_request_that_runs_out_of_time_has_run() {
        let fake = running();
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_takes = Some(Duration::from_secs(3600));
            s.stop_waits_for_exec = true;
        }
        let s = stop(&fake);
        assert!(s.off && s.forced, "{s:?}");
        assert!(prepared(&fake), "the step ran beside the request");
    }

    #[test]
    fn a_stop_that_gave_up_on_its_own_deadline_and_a_wait_that_ran_out_say_the_same() {
        // The attempt may see its deadline first and end with `Cancelled`.
        let fake = running();
        let driver: Arc<dyn Driver> = Arc::new(StopFails(fake.clone(), Error::Cancelled));
        let s = power_off(
            &driver,
            "agenticlinux",
            "agenticlinux",
            &timing(),
            Instant::now(),
        );
        assert!(s.off && s.forced, "{s:?}");
        assert_eq!(s.reason, "vmmbox stop did not return in 0.6 s", "{s:?}");
    }

    #[test]
    fn a_genuine_vmmbox_failure_keeps_what_vmmbox_said() {
        let fake = running();
        let driver: Arc<dyn Driver> = Arc::new(StopFails(
            fake.clone(),
            Error::Failed("could not stop QEMU (pid 4242)".into()),
        ));
        let s = power_off(
            &driver,
            "agenticlinux",
            "agenticlinux",
            &timing(),
            Instant::now(),
        );
        assert!(s.off && s.forced, "{s:?}");
        assert_eq!(
            s.reason, "vmmbox stop failed: could not stop QEMU (pid 4242)",
            "{s:?}"
        );
    }

    #[test]
    fn a_vmmbox_stop_that_never_returns_and_never_looks_at_its_clock_is_left_behind() {
        let fake = running();
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_takes = Some(Duration::from_secs(3600));
            s.stop_ignores_cancel = true;
        }
        let s = stop(&fake);
        assert!(s.off && s.forced, "{s:?}");
        assert!(s.elapsed < timing().budget, "{s:?}");
        assert!(fake.calls().contains(&"terminate TERM 4242".to_string()));
    }

    #[test]
    fn a_qemu_that_ignores_sigterm_gets_sigkill() {
        let fake = running();
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_takes = Some(Duration::from_secs(3600));
            s.ignores_term = true;
        }
        let s = stop(&fake);
        assert!(s.off && s.forced, "{s:?}");
        assert!(s.elapsed < timing().budget, "{s:?}");
        let calls = fake.calls();
        let term = calls
            .iter()
            .position(|c| c == "terminate TERM 4242")
            .unwrap();
        let kill = calls
            .iter()
            .position(|c| c == "terminate KILL 4242")
            .unwrap();
        assert!(term < kill, "{calls:?}");
        assert!(s.reason.contains("ignored SIGTERM"), "{s:?}");
    }

    #[test]
    fn a_qemu_that_survives_everything_is_reported_at_the_budget_and_not_as_off() {
        let fake = running();
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_stuck = true;
            s.unkillable = true;
        }
        let s = stop(&fake);
        assert!(!s.off && s.forced, "{s:?}");
        // The slack is for a busy machine.
        let windows = timing().graceful + timing().term_wait + timing().kill_wait;
        assert!(s.elapsed >= windows, "{s:?}");
        assert!(
            s.elapsed <= timing().budget + Duration::from_millis(1000),
            "{s:?}"
        );
        assert!(s.reason.contains("still there after SIGKILL"), "{s:?}");
        assert!(s.reason.contains("vmmbox stop failed"), "{s:?}");
        assert!(s.message(&timing()).contains("not even forcibly"));
        assert!(fake.0.lock().unwrap().running);
    }

    #[test]
    fn a_failed_stop_whose_qemu_exits_by_itself_in_time_is_not_forced() {
        let fake = running();
        fake.0.lock().unwrap().stop_fails_slowly = Some(5);
        let s = stop(&fake);
        assert!(s.off && !s.forced, "{s:?}");
        assert_eq!(fake.count("terminate"), 0);
    }

    #[test]
    fn a_virtio_fs_server_that_exits_by_itself_is_left_alone_but_waited_for() {
        let fake = running();
        with_helper(&fake);
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_takes = Some(Duration::from_secs(3600));
            s.fsd_exits_after = Some(Duration::from_millis(40));
        }
        let s = stop(&fake);
        assert!(s.off && s.forced, "{s:?}");
        assert!(!fake.0.lock().unwrap().fsd_up);
        assert_eq!(helper_calls(&fake), Vec::<String>::new());
        assert!(
            s.elapsed >= timing().graceful + Duration::from_millis(40),
            "{s:?}"
        );
        assert!(s.elapsed < timing().budget, "{s:?}");
    }

    #[test]
    fn a_virtio_fs_server_that_stays_is_ended_with_sigterm_after_its_wait() {
        let fake = running();
        with_helper(&fake);
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_secs(3600));
        let s = stop(&fake);
        assert!(s.off && s.forced, "{s:?}");
        assert!(!fake.0.lock().unwrap().fsd_up);
        assert_eq!(helper_calls(&fake), ["terminate_helper TERM 777"]);
        let calls = fake.calls();
        let qemu = calls.iter().position(|c| c == "terminate TERM 4242");
        let helper = calls.iter().position(|c| c == "terminate_helper TERM 777");
        assert!(qemu.unwrap() < helper.unwrap(), "{calls:?}");
        assert!(
            s.elapsed >= timing().graceful + timing().helper_wait,
            "{s:?}"
        );
        assert!(s.elapsed < timing().budget, "{s:?}");
        // The reason is why it was forced, not about the helper.
        assert_eq!(s.reason, "vmmbox stop did not return in 0.6 s", "{s:?}");
    }

    #[test]
    fn a_virtio_fs_server_that_ignores_sigterm_gets_sigkill() {
        let fake = running();
        with_helper(&fake);
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_takes = Some(Duration::from_secs(3600));
            s.fsd_ignores_term = true;
            s.ignores_term = true;
        }
        let t = StopTiming {
            budget: Duration::from_millis(3000),
            ..timing()
        };
        let s = stop_within(&fake, &t);
        assert!(s.off && s.forced, "{s:?}");
        assert!(!fake.0.lock().unwrap().fsd_up);
        assert_eq!(
            helper_calls(&fake),
            ["terminate_helper TERM 777", "terminate_helper KILL 777"]
        );
        assert!(s.elapsed < t.budget, "{s:?}");
    }

    #[test]
    fn the_virtio_fs_server_is_left_alone_when_nothing_was_forced() {
        let fake = running();
        with_helper(&fake);
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_millis(50));
        let s = stop(&fake);
        assert!(s.off && !s.forced, "{s:?}");
        assert_eq!(helper_calls(&fake), Vec::<String>::new());
        assert!(fake.0.lock().unwrap().fsd_up, "not this app's to end");
    }

    #[test]
    fn the_virtio_fs_server_is_left_alone_while_qemu_is_still_there() {
        let fake = running();
        with_helper(&fake);
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_stuck = true;
            s.unkillable = true;
        }
        let s = stop(&fake);
        assert!(!s.off && s.forced, "{s:?}");
        assert_eq!(helper_calls(&fake), Vec::<String>::new());
        assert!(fake.0.lock().unwrap().fsd_up, "QEMU still uses it");
    }

    #[test]
    fn nothing_is_signalled_for_a_vm_with_no_recorded_virtio_fs_server() {
        let fake = running();
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_secs(3600));
        let s = stop(&fake);
        assert!(s.off && s.forced, "{s:?}");
        assert_eq!(helper_calls(&fake), Vec::<String>::new());
        // Recorded but gone already: no waiting either.
        let fake = running();
        with_helper(&fake);
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_takes = Some(Duration::from_secs(3600));
            s.fsd_up = false;
        }
        let s = stop(&fake);
        assert!(s.off && s.forced, "{s:?}");
        assert_eq!(helper_calls(&fake), Vec::<String>::new());
        assert!(
            s.elapsed < timing().graceful + timing().helper_wait,
            "{s:?}"
        );
    }

    #[test]
    fn the_helper_cleanup_never_goes_past_the_budget() {
        // Only 150 ms of budget remain once QEMU is ended, so the helper waits are cut.
        let fake = running();
        with_helper(&fake);
        {
            let mut s = fake.0.lock().unwrap();
            s.stop_takes = Some(Duration::from_secs(3600));
            s.fsd_ignores_term = true;
        }
        let t = StopTiming {
            budget: Duration::from_millis(750),
            helper_wait: Duration::from_secs(10),
            helper_term_wait: Duration::from_secs(10),
            ..timing()
        };
        let s = stop_within(&fake, &t);
        assert!(s.off && s.forced, "{s:?}");
        assert_eq!(
            helper_calls(&fake),
            ["terminate_helper TERM 777", "terminate_helper KILL 777"]
        );
        assert!(s.elapsed >= t.budget, "{s:?}");
        assert!(s.elapsed < t.budget + Duration::from_millis(1000), "{s:?}");
    }

    #[test]
    fn the_budget_is_never_longer_than_asked_for() {
        let fake = running();
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_secs(3600));
        let t = StopTiming {
            budget: Duration::from_millis(300),
            graceful: Duration::from_secs(60),
            ..timing()
        };
        let driver: Arc<dyn Driver> = Arc::new(fake.clone());
        let s = power_off(&driver, "agenticlinux", "agenticlinux", &t, Instant::now());
        assert!(s.elapsed < Duration::from_millis(900), "{s:?}");
    }

    #[test]
    fn time_already_spent_on_the_request_counts() {
        let fake = running();
        fake.0.lock().unwrap().stop_takes = Some(Duration::from_secs(3600));
        let driver: Arc<dyn Driver> = Arc::new(fake.clone());
        // Half the graceful window went elsewhere before the call.
        let start = Instant::now() - Duration::from_millis(300);
        let s = power_off(&driver, "agenticlinux", "agenticlinux", &timing(), start);
        assert!(s.forced && s.off, "{s:?}");
        assert!(s.elapsed < timing().budget, "{s:?}");
    }

    #[test]
    fn seconds_are_shown_to_a_tenth() {
        assert_eq!(secs(2.0), "2");
        assert_eq!(secs(17.44), "17.4");
        assert_eq!(secs(0.04), "0");
        assert_eq!(secs(30.0), "30");
    }

    #[test]
    fn the_default_split_is_15_5_5_of_30() {
        let t = StopTiming::default();
        assert_eq!(
            (t.budget, t.graceful, t.term_wait, t.kill_wait),
            (
                Duration::from_secs(30),
                Duration::from_secs(15),
                Duration::from_secs(5),
                Duration::from_secs(5)
            )
        );
        assert_eq!(StopTiming::scaled(Duration::from_secs(30)), t);
        let s = StopTiming::scaled(Duration::from_secs(6));
        assert_eq!(s.graceful, Duration::from_secs(3));
        assert_eq!(s.term_wait, Duration::from_secs(1));
        assert_eq!(
            (t.helper_wait, t.helper_term_wait),
            (Duration::from_secs(2), Duration::from_secs(1))
        );
        assert!(
            t.graceful + t.term_wait + t.kill_wait + t.helper_wait + t.helper_term_wait * 2
                < t.budget
        );
    }

    #[test]
    fn the_test_budget_is_for_debug_builds_only() {
        assert_eq!(
            budget_from(true, Some("4000")),
            Some(Duration::from_secs(4))
        );
        assert_eq!(budget_from(false, Some("4000")), None);
        assert_eq!(budget_from(true, Some("0")), None);
        assert_eq!(budget_from(true, Some("soon")), None);
        assert_eq!(budget_from(true, None), None);
    }

    #[test]
    fn the_record_survives_the_app_and_is_read_back() {
        let dir = crate::files::scratch("last-stop");
        let files = StateFiles::new(dir.clone(), "t");
        assert_eq!(load(&files), None);
        let last = Stopped {
            off: true,
            forced: true,
            elapsed: Duration::from_millis(21_430),
            reason: "vmmbox stop did not return in 15 s".into(),
        }
        .last_stop();
        assert_eq!(last.seconds, 21.4);
        save(&files, &last);
        assert_eq!(load(&files), Some(last.clone()));
        let line = last.line();
        assert!(
            line.starts_with("forced after 21.4 s (vmmbox stop"),
            "{line}"
        );
        assert!(line.contains("crash-consistent"), "{line}");
        assert!(!line.contains('\u{2014}'));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
