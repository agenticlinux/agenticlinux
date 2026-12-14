//! The web UI the tray's Open shows: one page and the app's status as JSON, served on 127.0.0.1 only.
//! The page polls `/api/status`. Requests whose `Host` is not this server's own are refused, so a page
//! on the web cannot read the status through DNS rebinding.

use crate::engine::Handle;
use crate::icon;
use crate::model::Snapshot;
use crate::view;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::OnceLock;
use std::time::Duration;

const PAGE: &str = include_str!("webui.html");

/// Tried first, so the address can be bookmarked; any free port when it is taken.
const PORT: u16 = 17672;

pub struct Webui {
    pub url: String,
}

pub fn start(handle: Handle) -> std::io::Result<Webui> {
    let listener =
        TcpListener::bind(("127.0.0.1", PORT)).or_else(|_| TcpListener::bind(("127.0.0.1", 0)))?;
    let port = listener.local_addr()?.port();
    std::thread::Builder::new()
        .name("webui".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let handle = handle.clone();
                let _ = std::thread::Builder::new()
                    .name("webui-conn".into())
                    .spawn(move || serve(stream, port, &handle));
            }
        })?;
    Ok(Webui {
        url: format!("http://127.0.0.1:{port}/"),
    })
}

fn serve(stream: TcpStream, port: u16, handle: &Handle) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut head = Vec::new();
    let mut reader = BufReader::new(&stream).take(8192);
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(n) if n > 0 => {
                let end = line.trim().is_empty();
                head.push(line);
                if end {
                    break;
                }
            }
            _ => return,
        }
    }
    let (status, content_type, body) = respond(&head, port, || handle.snapshot());
    let mut out = &stream;
    let _ = write!(
        out,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n\r\n",
        body.len()
    );
    let _ = out.write_all(&body);
}

/// The status line, content type and body for a request's lines.
fn respond(
    head: &[String],
    port: u16,
    snapshot: impl FnOnce() -> Snapshot,
) -> (&'static str, &'static str, Vec<u8>) {
    let text = |status, body: &str| {
        (
            status,
            "text/plain; charset=utf-8",
            body.as_bytes().to_vec(),
        )
    };
    let request = head.first().map_or("", |l| l.trim());
    let host = head.iter().skip(1).find_map(|l| {
        let (name, value) = l.split_once(':')?;
        name.eq_ignore_ascii_case("host").then(|| value.trim())
    });
    if host != Some(&format!("127.0.0.1:{port}")) && host != Some(&format!("localhost:{port}")) {
        return text("403 Forbidden", "forbidden\n");
    }
    match request
        .strip_suffix(" HTTP/1.1")
        .or_else(|| request.strip_suffix(" HTTP/1.0"))
    {
        Some("GET /" | "GET /index.html") => ("200 OK", "text/html; charset=utf-8", PAGE.into()),
        Some("GET /api/status") => (
            "200 OK",
            "application/json",
            status_json(&snapshot()).to_string().into_bytes(),
        ),
        Some("GET /icon.png") => ("200 OK", "image/png", icon_png().to_vec()),
        Some(r) if r.starts_with("GET ") => text("404 Not Found", "not found\n"),
        _ => text("405 Method Not Allowed", "method not allowed\n"),
    }
}

fn icon_png() -> &'static [u8] {
    static PNG: OnceLock<Vec<u8>> = OnceLock::new();
    PNG.get_or_init(|| icon::encode_png(&icon::app_rgba(128), 128))
}

/// What the page shows. Only what it needs: not the VM's key paths or ssh port.
pub fn status_json(s: &Snapshot) -> Value {
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "state": s.state.code(),
        "label": s.state.label(),
        "reason": s.state.reason(),
        "detail": s.detail,
        "progress": s.progress,
        "podman": { "ready": view::podman_ready(s) },
        "openshell": { "ready": view::openshell_ready(s) },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Progress, State};

    fn lines(request: &str, host: &str) -> Vec<String> {
        vec![request.into(), format!("Host: {host}\r\n"), "\r\n".into()]
    }

    fn get(path: &str) -> (&'static str, &'static str, Vec<u8>) {
        respond(
            &lines(&format!("GET {path} HTTP/1.1\r\n"), "127.0.0.1:9"),
            9,
            Snapshot::new,
        )
    }

    #[test]
    fn the_page_the_status_and_the_icon_are_served() {
        let (status, kind, body) = get("/");
        assert_eq!((status, kind), ("200 OK", "text/html; charset=utf-8"));
        assert!(String::from_utf8(body).unwrap().contains("AgenticDesktop"));
        let (status, kind, body) = get("/api/status");
        assert_eq!((status, kind), ("200 OK", "application/json"));
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["state"], "checking");
        assert_eq!(&get("/icon.png").2[1..4], b"PNG");
        assert_eq!(get("/nope").0, "404 Not Found");
    }

    #[test]
    fn only_reading_from_our_own_host_name_is_allowed() {
        let post = lines("POST /api/status HTTP/1.1\r\n", "127.0.0.1:9");
        assert_eq!(respond(&post, 9, Snapshot::new).0, "405 Method Not Allowed");
        for host in ["evil.example:9", "127.0.0.1:10", "127.0.0.1"] {
            let r = lines("GET /api/status HTTP/1.1\r\n", host);
            assert_eq!(respond(&r, 9, Snapshot::new).0, "403 Forbidden", "{host}");
        }
        let local = lines("GET / HTTP/1.1\r\n", "localhost:9");
        assert_eq!(respond(&local, 9, Snapshot::new).0, "200 OK");
        let no_host = vec!["GET / HTTP/1.1\r\n".to_string(), "\r\n".to_string()];
        assert_eq!(respond(&no_host, 9, Snapshot::new).0, "403 Forbidden");
    }

    #[test]
    fn the_status_has_the_progress_and_whether_the_integrations_are_ready() {
        let mut s = Snapshot::new();
        s.state = State::Pulling;
        s.progress = Some(Progress {
            done: 5,
            total: Some(10),
        });
        let v = status_json(&s);
        assert_eq!(v["label"], "Pulling image");
        assert_eq!(v["progress"], json!({"done": 5, "total": 10}));
        assert_eq!(v["podman"]["ready"], false);
        assert_eq!(v["openshell"]["ready"], false);

        s.state = State::Ready;
        s.progress = None;
        s.openshell.gateway = true;
        s.openshell.forward_up = true;
        s.openshell.endpoint = Some("https://127.0.0.1:17670".into());
        let v = status_json(&s);
        assert!(v["progress"].is_null());
        assert_eq!(v["podman"]["ready"], true);
        assert_eq!(v["openshell"]["ready"], true);
        // Nothing to copy or configure: the terminal's podman and openshell just work.
        let text = v.to_string();
        for private in ["ssh", "key", "17670", "DOCKER_HOST", "connection"] {
            assert!(!text.contains(private), "{private} in {text}");
        }
    }
}
