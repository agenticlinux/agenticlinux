//! Linux: a StatusNotifierItem over D-Bus, with no GTK. A left click opens the web UI;
//! the menu is Open and Quit.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};

use crate::app::App;
use crate::config::Config;
use crate::engine::{Handle, Observer};
use crate::icon::{self, IconState, TRAY_SIZES};
use crate::model::Snapshot;
use crate::view::{self, MenuId};
use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem};

enum Event {
    State(Box<Snapshot>),
    Menu(MenuId),
    Done,
}

struct Forward(Mutex<Sender<Event>>);

impl Observer for Forward {
    fn changed(&self, s: &Snapshot) {
        let _ = self
            .0
            .lock()
            .unwrap()
            .send(Event::State(Box::new(s.clone())));
    }

    fn done(&self) {
        let _ = self.0.lock().unwrap().send(Event::Done);
    }
}

struct Tray {
    handle: Handle,
    web: Option<crate::webui::Webui>,
    events: Sender<Event>,
    snap: Snapshot,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "agenticdesktop".into()
    }

    fn title(&self) -> String {
        "AgenticDesktop".into()
    }

    fn status(&self) -> ksni::Status {
        if IconState::of(&self.snap.state) == IconState::Error {
            ksni::Status::NeedsAttention
        } else {
            ksni::Status::Active
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let state = IconState::of(&self.snap.state);
        TRAY_SIZES
            .iter()
            .map(|&size| ksni::Icon {
                width: size as i32,
                height: size as i32,
                data: argb(&icon::state_rgba(state, size)),
            })
            .collect()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: view::tooltip(&self.snap),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        crate::actions::perform(MenuId::Open, &self.handle, self.web.as_ref());
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        view::menu(&self.snap)
            .into_iter()
            .map(|entry| {
                let id = entry.id;
                StandardItem {
                    label: entry.label,
                    enabled: entry.enabled,
                    activate: Box::new(move |tray: &mut Tray| {
                        let _ = tray.events.send(Event::Menu(id));
                    }),
                    ..Default::default()
                }
                .into()
            })
            .collect()
    }
}

/// StatusNotifierItem pixmaps are ARGB32 in network byte order.
fn argb(rgba: &[u8]) -> Vec<u8> {
    let (pixels, _) = rgba.as_chunks::<4>();
    pixels
        .iter()
        .flat_map(|&[r, g, b, a]| [a, r, g, b])
        .collect()
}

/// Runs until Quit has powered the VM off. Without a StatusNotifierWatcher
/// (no tray host yet, say at login) the icon appears once one does.
pub fn run(cfg: Config) {
    let (events, inbox) = channel();
    let app = match App::start(
        cfg,
        false,
        vec![Arc::new(Forward(Mutex::new(events.clone())))],
    ) {
        Ok(app) => app,
        Err(_) => return,
    };
    let tray = Tray {
        handle: app.handle.clone(),
        web: app.web.clone(),
        events: events.clone(),
        snap: app.handle.snapshot(),
    };
    let tray_handle = match tray.assume_sni_available(true).spawn() {
        Ok(handle) => Some(handle),
        Err(e) => {
            // No D-Bus session: the VM still runs, and Quit is a signal away.
            crate::info!("no tray: {e}");
            None
        }
    };
    for event in inbox {
        match event {
            Event::State(snap) => {
                if let Some(h) = &tray_handle {
                    let _ = h.update(|t| t.snap = *snap);
                }
            }
            Event::Menu(id) => crate::actions::perform(id, &app.handle, app.web.as_ref()),
            Event::Done => break,
        }
    }
    app.wait();
    if let Some(h) = tray_handle {
        h.shutdown().wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argb_moves_alpha_first() {
        assert_eq!(argb(&[1, 2, 3, 4, 5, 6, 7, 8]), [4, 1, 2, 3, 8, 5, 6, 7]);
    }
}
