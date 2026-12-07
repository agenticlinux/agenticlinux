//! What the tray shows, as plain data: the menu (labels, enabled flags), the
//! tooltip, and the text of `agenticdesktop status`. The front-ends only draw it.

use crate::model::{OpenShellStatus, PodmanStatus, Snapshot, State};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuId {
    Status,
    Terminal,
    Podman,
    OpenShell,
    Restart,
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MenuEntry {
    pub id: MenuId,
    pub label: String,
    pub enabled: bool,
}

pub const MENU_ORDER: [MenuId; 6] = [
    MenuId::Status,
    MenuId::Terminal,
    MenuId::Podman,
    MenuId::OpenShell,
    MenuId::Restart,
    MenuId::Quit,
];

pub fn status_line(s: &Snapshot) -> String {
    let label = s.state.label();
    if s.detail.is_empty() || matches!(s.state, State::Error(_)) {
        format!("AgenticLinux: {label}")
    } else {
        format!("AgenticLinux: {label}: {}", s.detail)
    }
}

pub fn podman_summary(p: &PodmanStatus, ready: bool) -> String {
    if !ready {
        return if p.client.is_none() {
            "Podman: not ready, no client on this host (see status)".into()
        } else {
            "Podman: not ready".into()
        };
    }
    if p.connection.is_some() {
        return if p.socket.is_some() {
            "Podman: connected (copy DOCKER_HOST)".into()
        } else {
            "Podman: connected (copy connection)".into()
        };
    }
    if p.client.is_none() {
        return "Podman: no client on this host (see status)".into();
    }
    if p.socket_up {
        return "Podman: socket forwarded (copy DOCKER_HOST)".into();
    }
    "Podman: not connected (see status)".into()
}

pub fn openshell_summary(o: &OpenShellStatus, ready: bool) -> String {
    if !ready {
        return if o.client.is_none() {
            "OpenShell: not ready, no client on this host (see status)".into()
        } else {
            "OpenShell: not ready".into()
        };
    }
    let port = o
        .endpoint
        .as_deref()
        .and_then(|e| e.rsplit(':').next())
        .unwrap_or("17670");
    if !o.gateway {
        return "OpenShell: gateway not running in the VM".into();
    }
    match (o.client.is_some(), o.registered, o.forward_up) {
        (true, true, true) => format!("OpenShell: gateway on 127.0.0.1:{port} (copy)"),
        (false, _, true) => {
            format!("OpenShell: forwarded on 127.0.0.1:{port}, no client on this host")
        }
        (true, _, _) => "OpenShell: not connected (see status)".into(),
        (false, _, false) => "OpenShell: not forwarded".into(),
    }
}

pub fn menu(s: &Snapshot) -> Vec<MenuEntry> {
    let ready = s.state == State::Ready;
    let shutting = matches!(s.state, State::ShuttingDown | State::Stopped);
    let entry = |id, label: String, enabled| MenuEntry { id, label, enabled };
    vec![
        entry(MenuId::Status, status_line(s), false),
        entry(MenuId::Terminal, "Open terminal".into(), !shutting),
        entry(MenuId::Podman, podman_summary(&s.podman, ready), ready),
        entry(
            MenuId::OpenShell,
            openshell_summary(&s.openshell, ready),
            ready,
        ),
        entry(MenuId::Restart, "Restart VM".into(), !shutting),
        entry(MenuId::Quit, "Quit".into(), !shutting),
    ]
}

pub fn tooltip(s: &Snapshot) -> String {
    status_line(s)
}

/// `DOCKER_HOST=unix://...` for the forwarded socket.
pub fn docker_host(socket: &str) -> String {
    format!("unix://{socket}")
}

/// What "Copy podman socket path / DOCKER_HOST" puts on the clipboard, and
/// what `status` prints: `DOCKER_HOST=unix://...` where there is a socket, else
/// the connection name.
pub fn podman_copy_text(p: &PodmanStatus) -> Option<String> {
    match (&p.socket, &p.connection) {
        (Some(sock), _) => Some(format!("DOCKER_HOST={}", docker_host(sock))),
        (None, Some(c)) => Some(format!("podman --connection {c}")),
        _ => None,
    }
}

pub fn openshell_copy_text(o: &OpenShellStatus) -> Option<String> {
    o.endpoint.clone().filter(|_| o.forward_up)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PodmanStatus;

    fn ready() -> Snapshot {
        let mut s = Snapshot::new();
        s.state = State::Ready;
        s.podman = PodmanStatus {
            client: Some("/usr/bin/podman".into()),
            connection: Some("agenticdesktop".into()),
            socket: Some("/run/user/1000/agenticdesktop/podman.sock".into()),
            socket_up: true,
            ..Default::default()
        };
        s.openshell = OpenShellStatus {
            client: Some("/usr/bin/openshell".into()),
            endpoint: Some("https://127.0.0.1:17670".into()),
            forward_up: true,
            registered: true,
            gateway: true,
            ..Default::default()
        };
        s
    }

    fn labels(s: &Snapshot) -> Vec<String> {
        menu(s).into_iter().map(|e| e.label).collect()
    }

    #[test]
    fn the_menu_has_the_documented_items_in_order() {
        let m = menu(&ready());
        assert_eq!(m.iter().map(|e| e.id).collect::<Vec<_>>(), MENU_ORDER);
        assert_eq!(m[0].label, "AgenticLinux: Ready");
        assert!(!m[0].enabled, "the status line is a disabled item");
        assert_eq!(m[1].label, "Open terminal");
        assert!(m[2].label.starts_with("Podman: connected"));
        assert!(
            m[3].label
                .starts_with("OpenShell: gateway on 127.0.0.1:17670")
        );
        assert_eq!(m[4].label, "Restart VM");
        assert_eq!(m[5].label, "Quit");
        assert!(m.iter().skip(1).all(|e| e.enabled));
    }

    #[test]
    fn items_follow_the_state() {
        let mut s = Snapshot::new();
        s.state = State::Pulling;
        s.detail = "download 40%".into();
        s.podman.client = Some("/usr/bin/podman".into());
        s.openshell.client = Some("/usr/bin/openshell".into());
        let m = menu(&s);
        assert_eq!(m[0].label, "AgenticLinux: Pulling image: download 40%");
        assert!(!m[2].enabled && !m[3].enabled);
        assert_eq!(m[2].label, "Podman: not ready");
        assert_eq!(m[3].label, "OpenShell: not ready");
        assert!(m[1].enabled && m[4].enabled && m[5].enabled);

        // "No client" is said only when the host was looked at and has none.
        s.podman.client = None;
        s.openshell.client = None;
        let m = menu(&s);
        assert!(
            m[2].label.contains("no client on this host"),
            "{}",
            m[2].label
        );
        assert!(
            m[3].label.contains("no client on this host"),
            "{}",
            m[3].label
        );
        s.podman.client = Some("/opt/homebrew/bin/podman".into());
        s.openshell.client = Some("/opt/homebrew/bin/openshell".into());
        let m = menu(&s);
        assert!(!m[2].label.contains("no client") && !m[3].label.contains("no client"));

        s.state = State::Staging;
        s.detail = "downloading the full OS in the background".into();
        assert!(labels(&s)[0].starts_with("AgenticLinux: Staging the full OS"));

        s.state = State::Error("vmmbox not found: brew install ericcurtin/tap/vmmbox\nmore".into());
        assert_eq!(
            labels(&s)[0],
            "AgenticLinux: Error: vmmbox not found: brew install ericcurtin/tap/vmmbox"
        );

        s.state = State::ShuttingDown;
        s.detail.clear();
        let m = menu(&s);
        assert_eq!(m[0].label, "AgenticLinux: Shutting down...");
        assert!(
            m.iter().all(|e| !e.enabled),
            "nothing can be clicked while shutting down"
        );
    }

    #[test]
    fn missing_clients_show_in_the_menu() {
        let mut s = ready();
        s.podman = PodmanStatus {
            note: "no podman client".into(),
            ..Default::default()
        };
        s.openshell.client = None;
        s.openshell.registered = false;
        assert_eq!(labels(&s)[2], "Podman: no client on this host (see status)");
        assert_eq!(
            labels(&s)[3],
            "OpenShell: forwarded on 127.0.0.1:17670, no client on this host"
        );
        s.openshell.gateway = false;
        assert_eq!(labels(&s)[3], "OpenShell: gateway not running in the VM");
    }

    #[test]
    fn the_copy_text_is_a_docker_host_for_the_socket() {
        let s = ready();
        assert_eq!(
            podman_copy_text(&s.podman).unwrap(),
            "DOCKER_HOST=unix:///run/user/1000/agenticdesktop/podman.sock"
        );
        let mut p = s.podman.clone();
        p.socket = None;
        assert_eq!(
            podman_copy_text(&p).unwrap(),
            "podman --connection agenticdesktop"
        );
        assert_eq!(podman_copy_text(&PodmanStatus::default()), None);
        assert_eq!(
            openshell_copy_text(&s.openshell).unwrap(),
            "https://127.0.0.1:17670"
        );
    }

    #[test]
    fn no_em_dashes_in_what_we_show() {
        for s in [ready(), Snapshot::new()] {
            for l in labels(&s) {
                assert!(!l.contains('\u{2014}'));
            }
        }
    }
}
