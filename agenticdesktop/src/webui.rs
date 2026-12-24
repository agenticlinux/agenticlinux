//! The web UI the tray's Open shows: one page and the app's status as JSON, served on 127.0.0.1 only.
//! The page polls `/api/status`. Requests whose `Host` is not this server's own are refused, so a page
//! on the web cannot read the status through DNS rebinding.
//!
//! Its icons open the agents' web UIs signed in, which takes more than reaching this port: Open puts
//! a single-use code in the address, the page trades it for the key (`POST /api/session`), and
//! `POST /api/open/<app>` wants the key. An icon opens `/open/<app>`, the page that asks for that,
//! shows how far it is and then goes to the UI.

use crate::apps::WebApp;
use crate::engine::Handle;
use crate::gate;
use crate::icon;
use crate::info;
use crate::model::Snapshot;
use crate::opening::Opening;
use crate::view;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const PAGE: &str = include_str!("webui.html");
const OPEN_PAGE: &str = include_str!("open.html");

/// Tried first, so the address can be bookmarked; any free port when it is taken.
const PORT: u16 = 17672;

const FOUND: &str = "302 Found";

/// How many unused codes are kept: one per Open.
const CODES: usize = 16;

/// How long a request about a start is held with nothing new: a first start downloads an image,
/// too long for one request.
const HELD: Duration = Duration::from_secs(20);

/// The least time between two answers about a download.
const NEWS: Duration = Duration::from_millis(150);

/// Sign-in links expire: one not fetched this soon is made again.
const FRESH: Duration = Duration::from_secs(20);

#[derive(Clone)]
pub struct Webui {
    pub url: String,
    session: Arc<Session>,
}

impl Webui {
    /// The page's address with a new single-use code.
    pub fn open_url(&self) -> String {
        match self.session.new_code() {
            Ok(code) => format!("{}#c={code}", self.url),
            Err(e) => {
                info!("no sign-in code for the web UI: {e}");
                self.url.clone()
            }
        }
    }
}

/// What a run of the app trusts.
struct Session {
    key: String,
    codes: Mutex<Vec<String>>,
    /// The key of OpenShell's gate, whose UI has no login.
    gate_key: String,
    /// The apps whose port this process holds.
    held: Vec<WebApp>,
    /// Starts under way or not yet fetched.
    starting: Mutex<HashMap<WebApp, Arc<Start>>>,
    hold: Duration,
}

#[derive(Default)]
struct Start {
    state: Mutex<Starting>,
    news: Condvar,
}

#[derive(Default)]
struct Starting {
    opening: Opening,
    /// Counts the news, so a page can say what it has seen.
    told: u64,
    told_at: Option<Instant>,
    /// The link or error it ended with, and when. One page takes it: a link signs in once.
    done: Option<(Instant, Result<String, String>)>,
    taken: bool,
}

enum Answer {
    Link(String),
    Failed(String),
    Starting(Value),
}

impl Session {
    fn new_code(&self) -> std::io::Result<String> {
        let code = secret()?;
        let mut codes = self.codes.lock().unwrap();
        if codes.len() >= CODES {
            codes.remove(0);
        }
        codes.push(code.clone());
        Ok(code)
    }

    fn redeem(&self, code: &str) -> Option<&str> {
        let mut codes = self.codes.lock().unwrap();
        let at = codes.iter().position(|c| c == code)?;
        codes.remove(at);
        Some(&self.key)
    }
}

/// 128 random bits in hex, from the system.
fn secret() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    #[cfg(unix)]
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::Cryptography::{
            BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
        };
        // SAFETY: the buffer and its length are those of `bytes`.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != 0 {
            return Err(std::io::Error::other(format!(
                "BCryptGenRandom failed ({status:#x})"
            )));
        }
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Takes each app's port and passes it on to where the app is forwarded.
fn hold_ports(handle: &Handle, gate_key: &str) -> Vec<WebApp> {
    let upstreams = handle.config().web_upstreams.clone();
    WebApp::ALL
        .into_iter()
        .zip(upstreams)
        .filter(|(app, _)| app.forwarded())
        .filter_map(|(app, upstream)| {
            let key = (app == WebApp::OpenShell).then(|| gate_key.to_string());
            let held = TcpListener::bind(("127.0.0.1", app.port()))
                .and_then(|listener| gate::serve(listener, upstream, key));
            match held {
                Ok(()) => Some(app),
                Err(e) => {
                    info!(
                        "no {} web UI: port {} on this computer: {e}",
                        app.label(),
                        app.port()
                    );
                    None
                }
            }
        })
        .collect()
}

pub fn start(handle: Handle) -> std::io::Result<Webui> {
    let listener =
        TcpListener::bind(("127.0.0.1", PORT)).or_else(|_| TcpListener::bind(("127.0.0.1", 0)))?;
    let port = listener.local_addr()?.port();
    let gate_key = secret()?;
    let session = Arc::new(Session {
        key: secret()?,
        codes: Mutex::default(),
        held: hold_ports(&handle, &gate_key),
        gate_key,
        starting: Mutex::default(),
        hold: HELD,
    });
    let served = session.clone();
    std::thread::Builder::new()
        .name("webui".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let (handle, session) = (handle.clone(), served.clone());
                let _ = std::thread::Builder::new()
                    .name("webui-conn".into())
                    .spawn(move || serve(stream, port, &handle, &session));
            }
        })?;
    Ok(Webui {
        url: format!("http://127.0.0.1:{port}/"),
        session,
    })
}

fn serve(stream: TcpStream, port: u16, handle: &Handle, session: &Session) {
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
    let (status, content_type, body) = respond(&head, port, session, || handle.snapshot(), {
        let handle = handle.clone();
        move |app, on_line: &mut dyn FnMut(&str)| handle.start_web_app(app, on_line)
    });
    reply(&stream, status, content_type, &body);
}

/// Sends one answer. A redirect's body is where it goes.
fn reply(mut out: impl Write, status: &str, content_type: &str, body: &[u8]) {
    let location = if status == FOUND {
        format!("Location: {}\r\n", String::from_utf8_lossy(body))
    } else {
        String::new()
    };
    let _ = write!(
        out,
        "HTTP/1.1 {status}\r\n{location}Content-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\r\n",
        body.len()
    );
    let _ = out.write_all(body);
}

/// The status line, content type and body for a request's lines.
fn respond(
    head: &[String],
    port: u16,
    session: &Session,
    snapshot: impl FnOnce() -> Snapshot,
    start: impl FnOnce(WebApp, &mut dyn FnMut(&str)) -> Result<String, String> + Send + 'static,
) -> (&'static str, &'static str, Vec<u8>) {
    let text = |status, body: &str| {
        (
            status,
            "text/plain; charset=utf-8",
            body.as_bytes().to_vec(),
        )
    };
    let request = head.first().map_or("", |l| l.trim());
    let header = |name: &str| head.iter().skip(1).find_map(|l| gate::header(l, name));
    let host = header("host");
    if host != Some(&format!("127.0.0.1:{port}")) && host != Some(&format!("localhost:{port}")) {
        return text("403 Forbidden", "forbidden\n");
    }
    let line = request
        .strip_suffix(" HTTP/1.1")
        .or_else(|| request.strip_suffix(" HTTP/1.0"))
        .unwrap_or_default();
    // The routes that name an app, split from the name.
    let (route, id) = ["GET /logo/", "GET /open/", "POST /api/open/"]
        .into_iter()
        .find_map(|route| Some((route, line.strip_prefix(route)?)))
        .unwrap_or((line, ""));
    let not_found = || text("404 Not Found", "not found\n");
    match (route, WebApp::from_id(id)) {
        ("GET /" | "GET /index.html", _) => ("200 OK", "text/html; charset=utf-8", PAGE.into()),
        ("GET /api/status", _) => (
            "200 OK",
            "application/json",
            status_json(&snapshot()).to_string().into_bytes(),
        ),
        ("GET /icon.png", _) => ("200 OK", "image/png", icon_png().to_vec()),
        ("GET /logo/", Some(app)) => (FOUND, "text/uri-list", app.logo().into()),
        // It starts the app by itself, so another site must not be able to open or frame it.
        ("GET /open/", Some(_)) => {
            if header("sec-fetch-site").is_none_or(|s| s == "same-origin" || s == "none") {
                ("200 OK", "text/html; charset=utf-8", OPEN_PAGE.into())
            } else {
                text("403 Forbidden", "Open this from AgenticDesktop.\n")
            }
        }
        // A page of another origin cannot send these headers without a preflight, which is refused.
        ("POST /api/session", _) => {
            match header("x-agenticdesktop-code").and_then(|c| session.redeem(c)) {
                Some(key) => json_body("200 OK", &json!({ "key": key })),
                None => text("403 Forbidden", "forbidden\n"),
            }
        }
        ("POST /api/open/", app) => {
            if header("x-agenticdesktop-key") != Some(&session.key) {
                return text("403 Forbidden", "forbidden\n");
            }
            let Some(app) = app else {
                return not_found();
            };
            let seen = header("x-agenticdesktop-seen").and_then(|n| n.parse().ok());
            match open(app, session, seen, start) {
                Answer::Link(url) => json_body("200 OK", &json!({ "url": url })),
                Answer::Failed(e) => json_body("502 Bad Gateway", &json!({ "error": e })),
                Answer::Starting(how_far) => json_body("202 Accepted", &how_far),
            }
        }
        (r, _) if r.starts_with("GET ") => not_found(),
        _ => text("405 Method Not Allowed", "method not allowed\n"),
    }
}

fn json_body(status: &'static str, body: &Value) -> (&'static str, &'static str, Vec<u8>) {
    (status, "application/json", body.to_string().into_bytes())
}

/// Starts `app`, or joins the start under way, and waits for its link or for news the page has not
/// `seen`.
fn open(
    app: WebApp,
    session: &Session,
    seen: Option<u64>,
    start: impl FnOnce(WebApp, &mut dyn FnMut(&str)) -> Result<String, String> + Send + 'static,
) -> Answer {
    if !app.forwarded() {
        return Answer::Failed(format!(
            "{}'s web UI is not available on Windows yet",
            app.label()
        ));
    }
    if !session.held.contains(&app) {
        return Answer::Failed(format!(
            "port {} on this computer is in use by another program; free it and restart AgenticDesktop",
            app.port()
        ));
    }
    let run = {
        let mut starting = session.starting.lock().unwrap();
        let usable = |run: &&Arc<Start>| {
            let state = run.state.lock().unwrap();
            !state.taken
                && state
                    .done
                    .as_ref()
                    .is_none_or(|(at, _)| at.elapsed() < FRESH)
        };
        match starting.get(&app).filter(usable) {
            Some(run) => run.clone(),
            None => {
                let run = Arc::new(Start::default());
                let (ours, gate_key) = (run.clone(), session.gate_key.clone());
                let spawned = std::thread::Builder::new()
                    .name("webui-start".into())
                    .spawn(move || {
                        let said = start(app, &mut |line| ours.line(line));
                        let link = said.and_then(|said| sign_in_link(app, &said, &gate_key));
                        ours.state.lock().unwrap().done = Some((Instant::now(), link));
                        ours.news.notify_all();
                    });
                if let Err(e) = spawned {
                    return Answer::Failed(e.to_string());
                }
                starting.insert(app, run.clone());
                run
            }
        }
    };
    let state = run.state.lock().unwrap();
    let nothing_new = |s: &mut Starting| !s.taken && s.done.is_none() && seen == Some(s.told);
    let (mut state, _) = run
        .news
        .wait_timeout_while(state, session.hold, nothing_new)
        .unwrap();
    let Some((_, link)) = state.done.take() else {
        let mut how_far = state.opening.json();
        how_far["seen"] = state.told.into();
        return Answer::Starting(how_far);
    };
    // Other pages waiting on this start wake and ask again, for links of their own.
    state.taken = true;
    run.news.notify_all();
    match link {
        Ok(url) => Answer::Link(url),
        Err(e) => Answer::Failed(e),
    }
}

impl Start {
    fn line(&self, line: &str) {
        let mut state = self.state.lock().unwrap();
        let Some(new_step) = state.opening.line(line) else {
            return;
        };
        if new_step || state.told_at.is_none_or(|at| at.elapsed() >= NEWS) {
            state.told += 1;
            state.told_at = Some(Instant::now());
            self.news.notify_all();
        }
    }
}

/// The link for what the VM `said` when it had started `app`.
fn sign_in_link(app: WebApp, said: &str, gate_key: &str) -> Result<String, String> {
    if app == WebApp::OpenShell {
        return Ok(gate::entry_url(app.port(), gate_key));
    }
    app.link(said)
        .ok_or_else(|| format!("{} did not give a sign-in link", app.label()))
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

    fn session() -> Session {
        Session {
            key: "k".into(),
            codes: Mutex::default(),
            gate_key: "g".into(),
            held: vec![WebApp::OpenCode, WebApp::OpenShell],
            starting: Mutex::default(),
            hold: Duration::from_secs(30),
        }
    }

    fn answer(head: &[String]) -> (&'static str, &'static str, Vec<u8>) {
        respond(head, 9, &session(), Snapshot::new, |_, _| {
            Err("not asked".into())
        })
    }

    /// A request to our own host with more headers.
    fn with(request: &str, headers: &[&str]) -> Vec<String> {
        let mut head = lines(&format!("{request} HTTP/1.1\r\n"), "127.0.0.1:9");
        head.splice(2..2, headers.iter().map(|h| format!("{h}\r\n")));
        head
    }

    fn get(path: &str) -> (&'static str, &'static str, Vec<u8>) {
        answer(&with(&format!("GET {path}"), &[]))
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
        assert_eq!(answer(&post).0, "405 Method Not Allowed");
        for host in ["evil.example:9", "127.0.0.1:10", "127.0.0.1"] {
            let r = lines("GET /api/status HTTP/1.1\r\n", host);
            assert_eq!(answer(&r).0, "403 Forbidden", "{host}");
        }
        let local = lines("GET / HTTP/1.1\r\n", "localhost:9");
        assert_eq!(answer(&local).0, "200 OK");
        let no_host = vec!["GET / HTTP/1.1\r\n".to_string(), "\r\n".to_string()];
        assert_eq!(answer(&no_host).0, "403 Forbidden");
    }

    #[test]
    fn a_slow_start_tells_how_far_it_is_and_runs_once() {
        let s = session();
        let ask = |seen: &str| {
            let seen = format!("X-AgenticDesktop-Seen: {seen}");
            with(
                "POST /api/open/opencode",
                &["X-AgenticDesktop-Key: k", &seen],
            )
        };
        let json = |r: (&str, &str, Vec<u8>)| {
            let v: Value = serde_json::from_slice(&r.2).unwrap();
            (r.0.to_string(), v)
        };
        let (say, said) = std::sync::mpsc::channel::<&str>();
        // The first question is answered at once.
        let (status, v) = json(respond(
            &ask(""),
            9,
            &s,
            Snapshot::new,
            move |_, on_line| {
                while let Ok(line) = said.recv() {
                    on_line(line);
                }
                Ok("{\"code\":\"abc\"}".into())
            },
        ));
        assert_eq!((status.as_str(), &v["step"]), ("202 Accepted", &json!("")));
        let again = |seen: &Value| {
            let head = ask(&seen.to_string());
            json(respond(&head, 9, &s, Snapshot::new, |_, _| {
                panic!("started twice")
            }))
        };
        say.send("agd:step download").unwrap();
        let (status, v) = again(&v["seen"]);
        assert_eq!(
            (status.as_str(), &v["step"]),
            ("202 Accepted", &json!("download"))
        );
        drop(say);
        let (status, v) = again(&v["seen"]);
        assert_eq!(status, "200 OK");
        assert!(v["url"].as_str().unwrap().ends_with("/auth/connect/abc"));
        // The link was for one use: the next click starts again.
        let mut next = json(respond(&ask(""), 9, &s, Snapshot::new, |_, _| {
            Err("again".into())
        }));
        if next.0 == "202 Accepted" {
            next = again(&next.1["seen"]);
        }
        assert_eq!(next.0, "502 Bad Gateway");
    }

    #[test]
    fn of_two_waiting_pages_one_gets_the_link_and_the_other_asks_again_at_once() {
        let s = session();
        let (say, said) = std::sync::mpsc::channel::<()>();
        let first = open(WebApp::OpenCode, &s, None, move |_, _| {
            let _ = said.recv();
            Ok("{\"code\":\"abc\"}".into())
        });
        assert!(matches!(first, Answer::Starting(_)));
        let run = s.starting.lock().unwrap()[&WebApp::OpenCode].clone();
        std::thread::scope(|scope| {
            let wait = || {
                open(WebApp::OpenCode, &s, Some(0), |_, _| {
                    panic!("started twice")
                })
            };
            let pages = [scope.spawn(wait), scope.spawn(wait)];
            // The map, the start, this test and both pages.
            while Arc::strong_count(&run) < 5 {
                std::thread::yield_now();
            }
            let since = Instant::now();
            drop(say);
            let answers = pages.map(|p| p.join().unwrap());
            assert!(since.elapsed() < s.hold);
            let links = answers.iter().filter(|a| matches!(a, Answer::Link(_)));
            assert_eq!(links.count(), 1);
        });
    }

    #[test]
    fn the_opening_page_is_not_for_other_sites() {
        for (site, status) in [
            ("same-origin", "200 OK"),
            ("none", "200 OK"),
            ("same-site", "403 Forbidden"),
            ("cross-site", "403 Forbidden"),
        ] {
            let head = with("GET /open/hermes", &[&format!("Sec-Fetch-Site: {site}")]);
            assert_eq!(answer(&head).0, status, "{site}");
        }
        assert_eq!(get("/open/podman").0, "404 Not Found");
        for app in WebApp::ALL {
            assert!(OPEN_PAGE.contains(&format!("{}: [\"{}\"", app.id(), app.label())));
            assert!(PAGE.contains(&format!("{}: \"{}\"", app.id(), app.label())));
        }
    }

    #[test]
    fn a_logo_is_fetched_from_its_project_with_no_referrer() {
        for app in WebApp::ALL {
            let (status, kind, body) = get(&format!("/logo/{}", app.id()));
            assert_eq!((status, kind), ("302 Found", "text/uri-list"));
            let url = String::from_utf8(body).unwrap();
            assert_eq!(url, app.logo());
            assert!(url.starts_with("https://raw.githubusercontent.com/"));
            let commit = url.split('/').nth(5).unwrap();
            assert!(
                commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
                "{url}"
            );
            let mut sent = Vec::new();
            reply(&mut sent, status, kind, url.as_bytes());
            let sent = String::from_utf8(sent).unwrap();
            assert!(sent.contains(&format!("\r\nLocation: {url}\r\n")), "{sent}");
            assert!(
                sent.contains("\r\nReferrer-Policy: no-referrer\r\n"),
                "{sent}"
            );
        }
        assert_eq!(get("/logo/podman").0, "404 Not Found");
    }

    #[test]
    fn a_code_is_traded_for_the_key_once() {
        let s = session();
        let code = s.new_code().unwrap();
        assert_eq!(code.len(), 32);
        assert_ne!(code, s.new_code().unwrap());
        let ask = |code: &str| {
            let code = format!("X-AgenticDesktop-Code: {code}");
            let head = with("POST /api/session", &[&code]);
            respond(&head, 9, &s, Snapshot::new, |_, _| Err("no".into()))
        };
        assert_eq!(ask("guess").0, "403 Forbidden");
        let (status, _, body) = ask(&code);
        assert_eq!(status, "200 OK");
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["key"], "k");
        assert_eq!(ask(&code).0, "403 Forbidden");
    }

    #[test]
    fn opening_an_app_wants_the_key_and_gives_its_link() {
        let open = |app: &str, key: &str, said: Result<&str, &str>| {
            let key = format!("X-AgenticDesktop-Key: {key}");
            let head = with(
                &format!("POST /api/open/{app}"),
                &["X-AgenticDesktop-Seen: 0", &key],
            );
            let said = said.map(String::from).map_err(String::from);
            let (status, _, body) = respond(&head, 9, &session(), Snapshot::new, move |_, _| said);
            (status, String::from_utf8(body).unwrap())
        };
        assert_eq!(open("opencode", "wrong", Ok("")).0, "403 Forbidden");
        assert_eq!(open("podman", "k", Ok("")).0, "404 Not Found");
        let (status, body) = open("opencode", "k", Ok("{\"code\":\"abc\"}"));
        assert_eq!(status, "200 OK");
        assert!(
            body.contains("http://127.0.0.1:17673/auth/connect/abc"),
            "{body}"
        );
        let (status, body) = open("openshell", "k", Ok("ok"));
        let expected = if WebApp::OpenShell.forwarded() {
            ("200 OK", "http://127.0.0.1:17674/.agenticdesktop?k=g")
        } else {
            ("502 Bad Gateway", "not available on Windows")
        };
        assert_eq!(status, expected.0);
        assert!(body.contains(expected.1), "{body}");
        let (status, body) = open("opencode", "k", Err("the VM is not ready"));
        assert_eq!(status, "502 Bad Gateway");
        assert!(body.contains("the VM is not ready"), "{body}");
        // Its port is someone else's: nothing is started or handed out.
        let (status, body) = open("openclaw", "k", Ok(""));
        assert_eq!(status, "502 Bad Gateway");
        assert!(body.contains("17680"), "{body}");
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
