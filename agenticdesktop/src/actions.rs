//! What a menu click does, the same on every front-end.

use crate::engine::Handle;
use crate::info;
use crate::view::{self, MenuId};

/// Runs the action for `id` on its own thread, so the tray never blocks.
pub fn perform(id: MenuId, handle: &Handle) {
    let handle = handle.clone();
    let _ = std::thread::Builder::new()
        .name("action".into())
        .spawn(move || run(id, &handle));
}

fn run(id: MenuId, handle: &Handle) {
    let snap = handle.snapshot();
    match id {
        MenuId::Status => {}
        MenuId::Terminal => match crate::terminal::open() {
            Ok(cmd) => info!("opened a terminal: {cmd}"),
            Err(e) => info!("could not open a terminal: {e}"),
        },
        MenuId::Podman => match view::podman_copy_text(&snap.podman) {
            Some(text) => copy(&text),
            None => info!("podman: {}", snap.podman.note),
        },
        MenuId::OpenShell => match view::openshell_copy_text(&snap.openshell) {
            Some(text) => copy(&text),
            None => info!("openshell: {}", snap.openshell.note),
        },
        MenuId::Restart => handle.restart(),
        MenuId::Quit => handle.quit(),
    }
}

/// The text is in the log whether or not a clipboard command took it.
fn copy(text: &str) {
    info!("copy: {text}");
    match crate::clipboard::copy(text) {
        Ok(cmd) => info!("copied with {cmd}"),
        Err(e) => info!("not copied: {e}"),
    }
}
