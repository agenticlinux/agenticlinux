//! macOS and Windows: a tray-icon on a tao event loop. The menu (Open, Quit) opens on a left
//! click (and on a right click); a double click on Windows opens the web UI.

use std::sync::{Arc, Mutex};

use crate::app::App;
use crate::config::Config;
use crate::engine::Observer;
use crate::icon::{self, IconState};
use crate::model::Snapshot;
use crate::view::{self, MENU_ORDER, MenuId};
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, TrayIconBuilder, TrayIconEvent};

enum UserEvent {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    State(Box<Snapshot>),
    Done,
}

struct Forward(Mutex<EventLoopProxy<UserEvent>>);

impl Observer for Forward {
    fn changed(&self, s: &Snapshot) {
        let _ = self
            .0
            .lock()
            .unwrap()
            .send_event(UserEvent::State(Box::new(s.clone())));
    }

    fn done(&self) {
        let _ = self.0.lock().unwrap().send_event(UserEvent::Done);
    }
}

fn tray_icon(state: IconState) -> Icon {
    let size = if cfg!(target_os = "macos") { 64 } else { 32 };
    Icon::from_rgba(icon::state_rgba(state, size), size, size).expect("tray icon")
}

pub fn run(cfg: Config) -> ! {
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }

    let proxy = event_loop.create_proxy();
    TrayIconEvent::set_event_handler(Some({
        let proxy = proxy.clone();
        move |event| {
            let _ = proxy.send_event(UserEvent::Tray(event));
        }
    }));
    MenuEvent::set_event_handler(Some(Arc::new({
        let proxy = proxy.clone();
        move |event| {
            let _ = proxy.send_event(UserEvent::Menu(event));
        }
    })));
    let Ok(app) = App::start(cfg, false, vec![Arc::new(Forward(Mutex::new(proxy)))]) else {
        std::process::exit(0);
    };
    let app = Arc::new(app);

    let snap = app.handle.snapshot();
    let items: Vec<(MenuId, MenuItem)> = view::menu(&snap)
        .into_iter()
        .map(|e| (e.id, MenuItem::new(e.label, e.enabled, None)))
        .collect();
    debug_assert_eq!(items.iter().map(|i| i.0).collect::<Vec<_>>(), MENU_ORDER);
    let menu = Menu::new();
    for (_, item) in &items {
        menu.append(item).expect("tray menu");
    }
    let mut tray = None;
    let mut shown = IconState::of(&snap.state);

    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            // macOS needs the icon made once the loop runs.
            Event::NewEvents(StartCause::Init) => {
                tray = Some(
                    TrayIconBuilder::new()
                        .with_icon(tray_icon(shown))
                        .with_tooltip(view::tooltip(&snap))
                        .with_menu(Box::new(menu.clone()))
                        .with_menu_on_left_click(true)
                        .build()
                        .expect("tray icon"),
                );
            }
            Event::UserEvent(UserEvent::Tray(TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            })) => crate::actions::perform(MenuId::Open, &app.handle, app.url.as_deref()),
            Event::UserEvent(UserEvent::Menu(event)) => {
                if let Some((id, _)) = items.iter().find(|(_, item)| *item.id() == event.id) {
                    crate::actions::perform(*id, &app.handle, app.url.as_deref());
                }
            }
            Event::UserEvent(UserEvent::State(snap)) => {
                for (entry, (_, item)) in view::menu(&snap).iter().zip(&items) {
                    item.set_text(&entry.label);
                    item.set_enabled(entry.enabled);
                }
                if let Some(tray) = &tray {
                    let state = IconState::of(&snap.state);
                    if state != shown {
                        shown = state;
                        let _ = tray.set_icon(Some(tray_icon(state)));
                    }
                    let _ = tray.set_tooltip(Some(view::tooltip(&snap)));
                }
            }
            Event::UserEvent(UserEvent::Done) => {
                // Without this the icon lingers in the tray until hovered.
                tray = None;
                *flow = ControlFlow::Exit;
            }
            // The loop ends and tao exits right after this returns. On Windows a sign-out or shutdown
            // (WM_ENDSESSION) gets here with the VM running: power it off first, as for Quit.
            Event::LoopDestroyed => {
                app.handle.quit();
                while !app.handle.is_done() {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            _ => {}
        }
    })
}
