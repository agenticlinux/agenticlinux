//! Running the app: the instance lock, the log, the status file, the signal
//! handlers and the control file around one engine. The tray and `daemon`
//! share it; only what they show differs.

use crate::config::Config;
use crate::control;
use crate::driver::{CliDriver, Driver, Error, Output};
use crate::engine::{Engine, Handle, Observer, Tools};
use crate::files::StateFiles;
use crate::info;
use crate::model::{Snapshot, StatusFile, VmInfo};
use crate::signals;
use crate::tools::{Search, find_vmmbox};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;

/// vmmbox, looked up at every call since it can be installed while the app runs.
pub struct LocatingDriver;

impl LocatingDriver {
    fn driver(&self) -> Result<CliDriver, Error> {
        vmmbox_path().map(CliDriver::new).map_err(Error::Missing)
    }
}

impl Driver for LocatingDriver {
    fn ps(&self, cancel: &crate::driver::Cancel) -> Result<Vec<VmInfo>, Error> {
        self.driver()?.ps(cancel)
    }

    fn boot(
        &self,
        image: &str,
        cancel: &crate::driver::Cancel,
        progress: &mut dyn FnMut(&str),
    ) -> Result<(), Error> {
        self.driver()?.boot(image, cancel, progress)
    }

    fn exec(
        &self,
        image: &str,
        argv: &[&str],
        cancel: &crate::driver::Cancel,
    ) -> Result<Output, Error> {
        self.driver()?.exec(image, argv, cancel)
    }

    fn exec_watched(
        &self,
        image: &str,
        argv: &[&str],
        cancel: &crate::driver::Cancel,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<Output, Error> {
        self.driver()?.exec_watched(image, argv, cancel, on_line)
    }

    fn stop(&self, image: &str, cancel: &crate::driver::Cancel) -> Result<(), Error> {
        self.driver()?.stop(image, cancel)
    }

    fn terminate(&self, pid: u32, hard: bool) -> Result<(), Error> {
        crate::driver::terminate_qemu(pid, hard)
    }

    fn helper_pid(&self, key: &str) -> Option<u32> {
        crate::driver::recorded_helper_pid(key)
    }

    fn helper_running(&self, pid: u32) -> bool {
        crate::driver::helper_alive(pid)
    }

    fn terminate_helper(&self, pid: u32, hard: bool) -> Result<(), Error> {
        crate::driver::terminate_virtiofsd(pid, hard)
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Keeps the status file current for `agenticdesktop status`.
struct StatusFileObserver {
    files: StateFiles,
}

impl Observer for StatusFileObserver {
    fn changed(&self, s: &Snapshot) {
        let file = StatusFile::from_snapshot(s, now());
        if let Ok(json) = serde_json::to_vec_pretty(&file) {
            let _ = self.files.write(&self.files.status(), &json);
        }
    }

    fn done(&self) {
        let _ = std::fs::remove_file(self.files.status());
    }
}

pub struct App {
    pub handle: Handle,
    /// The web UI, when it could be served.
    pub web: Option<crate::webui::Webui>,
    thread: JoinHandle<bool>,
}

impl App {
    /// Starts the engine on its own thread. `Err` when another instance runs.
    /// `echo` copies the log to stderr (the daemon). `observers` are the front-end's.
    pub fn start(
        cfg: Config,
        echo: bool,
        observers: Vec<Arc<dyn Observer>>,
    ) -> Result<App, String> {
        let app = Self::start_with(
            cfg,
            Arc::new(LocatingDriver),
            Box::new(Tools::discover),
            echo,
            observers,
        )?;
        install_launchers();
        Ok(app)
    }

    pub fn start_with(
        cfg: Config,
        driver: Arc<dyn Driver>,
        discover: crate::engine::Discover,
        echo: bool,
        mut observers: Vec<Arc<dyn Observer>>,
    ) -> Result<App, String> {
        cfg.files.prepare().map_err(|e| {
            format!(
                "cannot use the state directory {}: {e}",
                cfg.files.dir().display()
            )
        })?;
        match control::already_running(&cfg.files) {
            Ok(false) => {}
            Ok(true) => return Err("agenticdesktop is already running".into()),
            Err(e) => {
                return Err(format!(
                    "cannot take the instance lock {}: {e}",
                    cfg.files.lock().display()
                ));
            }
        }
        crate::log::init(&cfg.files, echo);
        info!(
            "agenticdesktop {} starting, image {}",
            env!("CARGO_PKG_VERSION"),
            cfg.image
        );
        observers.push(Arc::new(StatusFileObserver {
            files: cfg.files.clone(),
        }));
        let files = cfg.files.clone();
        let (engine, handle) = Engine::new(cfg, driver, discover, observers);
        let quit = handle.clone();
        if let Err(e) = signals::install(move |sig| {
            info!("signal {sig}: quitting");
            quit.quit();
        }) {
            info!("could not install signal handlers: {e}");
        }
        if let Err(e) = control::watch(files, handle.clone()) {
            control::release_lock();
            return Err(format!("cannot start the control thread: {e}"));
        }
        if let Some(secs) = test_deadline() {
            let quit = handle.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(secs));
                info!("test deadline of {secs} s reached: quitting");
                quit.quit();
            });
        }
        let web = match crate::webui::start(handle.clone()) {
            Ok(web) => {
                // For `daemon`: the log is private and the code works once.
                info!("web UI: {}", web.open_url());
                Some(web)
            }
            Err(e) => {
                info!("no web UI: {e}");
                None
            }
        };
        let thread = std::thread::Builder::new()
            .name("engine".into())
            .spawn(move || {
                let off = engine.run();
                signals::finished();
                off
            })
            .map_err(|e| format!("cannot start the engine: {e}"))?;
        Ok(App {
            handle,
            web,
            thread,
        })
    }

    /// Blocks until the engine is done; returns whether the VM is off.
    pub fn wait(self) -> bool {
        self.thread.join().unwrap_or(false)
    }
}

/// Debug builds only, for process tests: quit through the normal Quit path this many seconds after
/// start (`AGENTICDESKTOP_TEST_EXIT_AFTER_SECS`), so a leaked daemon ends itself.
pub const TEST_DEADLINE_ENV: &str = "AGENTICDESKTOP_TEST_EXIT_AFTER_SECS";

pub fn test_deadline() -> Option<u64> {
    deadline_from(
        cfg!(debug_assertions),
        std::env::var(TEST_DEADLINE_ENV).ok().as_deref(),
    )
}

fn deadline_from(debug_build: bool, value: Option<&str>) -> Option<u64> {
    if !debug_build {
        return None;
    }
    value?.trim().parse().ok().filter(|secs| *secs > 0)
}

/// `agenticdesktop daemon`: the whole lifecycle with no tray.
pub fn run_daemon(cfg: Config) -> i32 {
    match App::start(cfg, true, Vec::new()) {
        Ok(app) => {
            if app.wait() {
                0
            } else {
                eprintln!("agenticdesktop: the VM is still running; see the log");
                1
            }
        }
        Err(e) => {
            eprintln!("agenticdesktop: {e}");
            1
        }
    }
}

/// Puts the launchers where `launchers install` does, so `podman` and `openshell` in a terminal reach the VM.
fn install_launchers() {
    if cfg!(windows) || crate::tools::Own::current().packaged {
        return;
    }
    let made = crate::launchers::default_dir().and_then(|dir| {
        let program = crate::launchers::program()?;
        crate::launchers::install_all(&dir, &program, crate::launchers::Layout::native())
    });
    match made {
        Ok((_, said)) => info!("launchers: {}", said.trim().replace('\n', "; ")),
        Err(e) => info!("launchers: {e}"),
    }
}

pub fn vmmbox_path() -> Result<PathBuf, String> {
    find_vmmbox(&Search::current())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_deadline_is_for_debug_builds_only() {
        assert_eq!(deadline_from(true, Some("90")), Some(90));
        assert_eq!(deadline_from(true, Some(" 5 ")), Some(5));
        assert_eq!(deadline_from(false, Some("90")), None);
        assert_eq!(deadline_from(true, None), None);
        assert_eq!(deadline_from(true, Some("0")), None);
        assert_eq!(deadline_from(true, Some("soon")), None);
    }
}
