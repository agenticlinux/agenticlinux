//! What a menu click does, the same on every front-end.

use crate::engine::Handle;
use crate::info;
use crate::view::MenuId;
use std::process::{Command, Stdio};

/// Runs the action for `id` on its own thread, so the tray never blocks.
pub fn perform(id: MenuId, handle: &Handle, url: Option<&str>) {
    let (handle, url) = (handle.clone(), url.map(String::from));
    let _ = std::thread::Builder::new()
        .name("action".into())
        .spawn(move || match id {
            MenuId::Open => match url {
                Some(url) => match open_in_browser(&url) {
                    Ok(()) => info!("opened {url}"),
                    Err(e) => info!("could not open {url}: {e}"),
                },
                None => info!("no web UI to open"),
            },
            MenuId::Quit => handle.quit(),
        });
}

/// The platform's own opener, which starts the default browser.
fn open_in_browser(url: &str) -> std::io::Result<()> {
    let mut cmd = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(windows) {
        let mut c = Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        Command::new("xdg-open")
    };
    cmd.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|mut child| {
            // Reaped on its own thread: `open` and `xdg-open` return quickly.
            let _ = std::thread::spawn(move || child.wait());
        })
}
