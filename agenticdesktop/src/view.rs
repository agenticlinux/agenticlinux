//! What the tray shows, as plain data: the menu (labels, enabled flags), the
//! tooltip, and the text of `agenticdesktop status`. The front-ends only draw it.

use crate::model::{PodmanStatus, Snapshot, State};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuId {
    Open,
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MenuEntry {
    pub id: MenuId,
    pub label: String,
    pub enabled: bool,
}

pub const MENU_ORDER: [MenuId; 2] = [MenuId::Open, MenuId::Quit];

pub fn status_line(s: &Snapshot) -> String {
    let label = s.state.label();
    if s.detail.is_empty() || matches!(s.state, State::Error(_)) {
        format!("AgenticLinux: {label}")
    } else {
        format!("AgenticLinux: {label}: {}", s.detail)
    }
}

pub fn menu(s: &Snapshot) -> Vec<MenuEntry> {
    let shutting = matches!(s.state, State::ShuttingDown | State::Stopped);
    vec![
        MenuEntry {
            id: MenuId::Open,
            label: "Open".into(),
            enabled: true,
        },
        MenuEntry {
            id: MenuId::Quit,
            label: "Quit".into(),
            enabled: !shutting,
        },
    ]
}

/// The VM is up and its podman does not fail its asks.
pub fn podman_ready(s: &Snapshot) -> bool {
    s.state == State::Ready && s.podman.answering != Some(false)
}

/// The VM is up and its OpenShell gateway runs.
pub fn openshell_ready(s: &Snapshot) -> bool {
    s.state == State::Ready && s.openshell.gateway
}

pub fn tooltip(s: &Snapshot) -> String {
    status_line(s)
}

/// `DOCKER_HOST=unix://...` for the forwarded socket, for a client that is not the launcher's: what
/// `status` prints.
pub fn podman_copy_text(p: &PodmanStatus) -> Option<String> {
    p.socket
        .as_ref()
        .map(|sock| format!("DOCKER_HOST=unix://{sock}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{OpenShellStatus, PodmanStatus};

    fn ready() -> Snapshot {
        let mut s = Snapshot::new();
        s.state = State::Ready;
        s.podman = PodmanStatus {
            socket: Some("/run/user/1000/agenticdesktop/podman.sock".into()),
            socket_up: true,
            ..Default::default()
        };
        s.openshell = OpenShellStatus {
            endpoint: Some("https://127.0.0.1:17670".into()),
            forward_up: true,
            gateway: true,
            ..Default::default()
        };
        s
    }

    #[test]
    fn the_menu_is_open_and_quit() {
        let m = menu(&ready());
        assert_eq!(m.iter().map(|e| e.id).collect::<Vec<_>>(), MENU_ORDER);
        assert_eq!(
            m.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(),
            ["Open", "Quit"]
        );
        assert!(m.iter().all(|e| e.enabled));
    }

    #[test]
    fn open_stays_available_and_quit_waits_for_the_power_off() {
        let mut s = Snapshot::new();
        for state in [State::Pulling, State::Staging, State::Error("x".into())] {
            s.state = state;
            assert!(menu(&s).iter().all(|e| e.enabled));
        }
        s.state = State::ShuttingDown;
        let m = menu(&s);
        assert!(m[0].enabled && !m[1].enabled);
    }

    #[test]
    fn the_integrations_are_ready_when_the_vm_is_and_they_are_connected() {
        let mut s = ready();
        assert!(podman_ready(&s) && openshell_ready(&s));
        s.podman.answering = Some(false);
        s.openshell.gateway = false;
        assert!(!podman_ready(&s) && !openshell_ready(&s));
        s.state = State::Staging;
        s.podman.answering = None;
        assert!(!podman_ready(&s));
    }

    #[test]
    fn the_copy_text_is_a_docker_host_for_the_socket() {
        let s = ready();
        assert_eq!(
            podman_copy_text(&s.podman).unwrap(),
            "DOCKER_HOST=unix:///run/user/1000/agenticdesktop/podman.sock"
        );
        assert_eq!(podman_copy_text(&PodmanStatus::default()), None);
    }

    #[test]
    fn no_em_dashes_in_what_we_show() {
        for s in [ready(), Snapshot::new()] {
            assert!(!status_line(&s).contains('\u{2014}'));
        }
    }
}
