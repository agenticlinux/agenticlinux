//! Settings from the environment, and the timings the lifecycle runs on.

use crate::apps::WebApp;
use crate::files::StateFiles;
use crate::model::VmInfo;
use crate::poweroff::StopTiming;
use crate::ssh::Endpoint;
use std::path::PathBuf;
use std::time::Duration;

pub const DEFAULT_IMAGE: &str = "agenticlinux:desktop";
/// The variant of the cloud-init desktop image: provisioned by one script, with no staging and no reboot.
pub const FAST_VARIANT: &str = "desktop";
/// Where the OpenShell gateway listens in the guest (the packaged default).
pub const GATEWAY_PORT: u16 = 17670;
/// The gateway's port on the host: the host may run a gateway of its own on the guest's.
pub const HOST_GATEWAY_PORT: u16 = 17671;

/// How long the guest's podman gets to answer `_ping` after provisioning.
pub const PODMAN_WAIT: Duration = Duration::from_secs(90);

#[derive(Clone, Debug)]
pub struct Timing {
    /// Between checks of a download the cloud image runs in the background.
    pub stage_poll: Duration,
    /// Between looks at how far that download is, within a `stage_poll`.
    pub stage_sample: Duration,
    /// Between checks that the VM is still the one we know.
    pub monitor: Duration,
    /// The first wait after a failure; it doubles up to `retry_max`.
    pub retry: Duration,
    pub retry_max: Duration,
    /// ssh into a freshly booted guest can refuse for a moment.
    pub ssh_retries: u32,
    pub ssh_wait: Duration,
    /// How long a forwarder gets to bind its local end.
    pub forward_up: Duration,
    pub forward_backoff: Duration,
    pub forward_backoff_max: Duration,
    /// Power off for Quit, Restart and anything else that stops the VM: the budget and its division (see `poweroff.rs`).
    pub stop: StopTiming,
    /// How long the guest's podman gets to answer before Ready is refused.
    pub podman_wait: Duration,
    /// Between asks while waiting for it: starts here, doubles up to the max.
    pub podman_backoff: Duration,
    pub podman_backoff_max: Duration,
    /// Between asks once Ready (a failed ask is repeated every `monitor`).
    pub podman_probe: Duration,
    /// Between host-side asks of the forwarded podman socket and of the gateway while waiting for Ready.
    pub probe_interval: Duration,
    /// Between looks at whether a forwarder's local end is bound, while it connects.
    pub connect_poll: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            stage_poll: Duration::from_secs(15),
            stage_sample: Duration::from_secs(2),
            monitor: Duration::from_secs(5),
            retry: Duration::from_secs(30),
            retry_max: Duration::from_secs(300),
            ssh_retries: 30,
            ssh_wait: Duration::from_secs(2),
            forward_up: Duration::from_secs(20),
            forward_backoff: Duration::from_millis(200),
            forward_backoff_max: Duration::from_secs(30),
            stop: StopTiming::default(),
            podman_wait: PODMAN_WAIT,
            podman_backoff: Duration::from_secs(1),
            podman_backoff_max: Duration::from_secs(5),
            podman_probe: Duration::from_secs(30),
            probe_interval: Duration::from_millis(15),
            connect_poll: Duration::from_millis(10),
        }
    }
}

/// A socket in the private state directory, which only this user reaches. Windows' ssh cannot listen
/// on one and gets a loopback port.
fn web_upstream(state: &std::path::Path, app: WebApp) -> Endpoint {
    if cfg!(windows) {
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .and_then(|l| l.local_addr())
            .map_or(0, |a| a.port());
        Endpoint::Tcp("127.0.0.1".into(), port)
    } else {
        let sock = state.join(format!("{}.sock", app.id()));
        Endpoint::Unix(sock.to_string_lossy().into_owned())
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// What `vmmbox run` takes: `agenticlinux` or `agenticlinux:kde`.
    pub image: String,
    /// `AGENTICDESKTOP_IMAGE` was set: the VM is not left to follow the image it was made from.
    pub explicit: bool,
    /// The port the gateway is forwarded to on the host.
    pub openshell_port: u16,
    /// Where each web UI is forwarded to, behind its gate, in `WebApp::ALL` order.
    pub web_upstreams: [Endpoint; 4],
    pub files: StateFiles,
    /// Where the forwarded podman socket goes; `None` is the platform's place.
    pub socket: Option<PathBuf>,
    pub timing: Timing,
}

impl Config {
    pub fn from_env() -> Self {
        let set = std::env::var("AGENTICDESKTOP_IMAGE")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let explicit = set.is_some();
        let image = set.unwrap_or_else(|| DEFAULT_IMAGE.into());
        let openshell_port = std::env::var("AGENTICDESKTOP_OPENSHELL_PORT")
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(HOST_GATEWAY_PORT);
        let mut timing = Timing::default();
        if let Some(budget) = crate::poweroff::test_budget() {
            timing.stop = StopTiming::scaled(budget);
        }
        let files = StateFiles::current();
        let web_upstreams = WebApp::ALL.map(|app| web_upstream(files.dir(), app));
        Self {
            image,
            explicit,
            openshell_port,
            web_upstreams,
            files,
            socket: None,
            timing,
        }
    }

    /// The VM's name: the distro, without the variant.
    pub fn vm_name(&self) -> &str {
        self.image.split(':').next().unwrap_or(&self.image)
    }

    /// `agenticlinux:<variant>` as `vmmbox ps` reports it (`base` is the default).
    pub fn full_image(&self) -> String {
        match self.image.split_once(':') {
            Some(_) => self.image.clone(),
            None => format!("{}:base", self.image),
        }
    }

    /// The variant: what follows the colon (`base` without one).
    pub fn variant(&self) -> &str {
        self.image.split_once(':').map_or("base", |(_, v)| v)
    }

    /// The guest is the desktop image (see [`FAST_VARIANT`]): one `provision.sh` run, then the engine wires the host.
    pub fn fast(&self) -> bool {
        self.variant() == FAST_VARIANT
    }

    /// The settings for the VM that exists: unless the image was named explicitly, the VM keeps
    /// the image it was made from (an old `agenticlinux:base` VM stays on the old path).
    pub fn for_vm(&self, vm: Option<&VmInfo>) -> Config {
        let mut c = self.clone();
        if let Some(vm) = vm.filter(|v| {
            !self.explicit
                && v.name == self.vm_name()
                && !v.image.is_empty()
                && v.image != self.full_image()
        }) {
            c.image = vm.image.clone();
        }
        c
    }

    pub fn openshell_endpoint(&self) -> String {
        format!("https://127.0.0.1:{}", self.openshell_port)
    }

    /// A config for tests: state files in `dir`, quick timings.
    #[cfg(test)]
    pub fn test(dir: &std::path::Path) -> Self {
        let ms = Duration::from_millis;
        Self {
            image: "agenticlinux".into(),
            explicit: true,
            openshell_port: HOST_GATEWAY_PORT,
            web_upstreams: WebApp::ALL.map(|app| web_upstream(dir, app)),
            files: StateFiles::new(dir.to_path_buf(), "test"),
            socket: Some(dir.join("podman.sock")),
            timing: Timing {
                stage_poll: ms(20),
                stage_sample: ms(5),
                monitor: ms(20),
                retry: ms(50),
                retry_max: ms(100),
                ssh_retries: 3,
                ssh_wait: ms(10),
                forward_up: ms(500),
                forward_backoff: ms(20),
                forward_backoff_max: ms(100),
                stop: StopTiming {
                    budget: ms(1200),
                    graceful: ms(600),
                    term_wait: ms(150),
                    kill_wait: ms(150),
                    helper_wait: ms(100),
                    helper_term_wait: ms(50),
                    poll: ms(10),
                },
                podman_wait: ms(400),
                podman_backoff: ms(10),
                podman_backoff_max: ms(40),
                podman_probe: ms(40),
                probe_interval: ms(3),
                connect_poll: ms(3),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_image_names_the_vm_and_the_variant() {
        let mut c = Config::test(std::path::Path::new("/t"));
        assert_eq!(c.vm_name(), "agenticlinux");
        assert_eq!(c.full_image(), "agenticlinux:base");
        c.image = "agenticlinux:kde".into();
        assert_eq!(c.vm_name(), "agenticlinux");
        assert_eq!(c.full_image(), "agenticlinux:kde");
        assert_eq!(c.openshell_endpoint(), "https://127.0.0.1:17671");
    }

    #[test]
    fn only_the_desktop_image_takes_the_fast_path() {
        let mut c = Config::test(std::path::Path::new("/t"));
        assert!(!c.fast());
        for (image, fast) in [
            ("agenticlinux:desktop", true),
            ("agenticlinux", false),
            ("agenticlinux:base", false),
            ("agenticlinux:kde", false),
        ] {
            c.image = image.into();
            assert_eq!(c.fast(), fast, "{image}");
        }
        assert_eq!(DEFAULT_IMAGE, "agenticlinux:desktop");
    }

    fn vm(image: &str) -> VmInfo {
        VmInfo {
            name: "agenticlinux".into(),
            image: image.into(),
            ..Default::default()
        }
    }

    #[test]
    fn an_existing_vm_keeps_its_image_unless_one_was_named() {
        let mut c = Config::test(std::path::Path::new("/t"));
        c.image = DEFAULT_IMAGE.into();
        c.explicit = false;
        let old = c.for_vm(Some(&vm("agenticlinux:base")));
        assert_eq!(old.image, "agenticlinux:base");
        assert!(!old.fast(), "an old VM takes the old path");
        assert_eq!(c.for_vm(Some(&vm("agenticlinux:desktop"))).image, c.image);
        assert_eq!(c.for_vm(None).image, c.image);
        c.explicit = true;
        assert_eq!(c.for_vm(Some(&vm("agenticlinux:base"))).image, c.image);
    }
}
