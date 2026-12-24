//! Serves the VM's web UIs on this computer. The app holds each loopback port itself and passes
//! connections on, so a sign-in link never reaches another program that took the port. A keyed gate
//! is for a UI with no login (other local users can reach the port): only the browser handed the key
//! gets in, and no request from another origin's page. So that it sees every request, the UI closes
//! each connection after one, except an upgraded one (a WebSocket).

use crate::ssh::Endpoint;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::time::Duration;

/// Where the key is handed over; answered by the gate, never passed on.
const ENTRY: &str = "/.agenticdesktop?k=";
const COOKIE: &str = "agenticdesktop";
/// Presses the Dashboard's "Continue as developer", all there is to its sign-in without a login.
const SIGNED_IN: &str = "<!doctype html><meta name=\"color-scheme\" content=\"dark light\"><title>OpenShell</title>\
<script>try{sessionStorage.setItem(\"console.devMode\",\"true\")}catch{}location.replace(location.pathname+location.search)</script>";
const MAX_HEAD: usize = 32 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);

/// The link that lets a browser through a gate with `key`.
pub fn entry_url(port: u16, key: &str) -> String {
    format!("http://127.0.0.1:{port}{ENTRY}{key}")
}

/// Serves `listener` until the process ends.
pub fn serve(
    listener: TcpListener,
    upstream: Endpoint,
    key: Option<String>,
) -> std::io::Result<()> {
    let origin = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    std::thread::Builder::new()
        .name("gate".into())
        .spawn(move || {
            for client in listener.incoming().flatten() {
                let (upstream, key, origin) = (upstream.clone(), key.clone(), origin.clone());
                let _ = std::thread::Builder::new()
                    .name("gate-conn".into())
                    .spawn(move || pass(client, &upstream, key.as_deref(), &origin));
            }
        })?;
    Ok(())
}

fn pass(mut client: TcpStream, upstream: &Endpoint, key: Option<&str>, origin: &str) {
    let mut first = Vec::new();
    if let Some(key) = key {
        let _ = client.set_read_timeout(Some(HEAD_TIMEOUT));
        if !read_head(&mut client, &mut first) {
            return;
        }
        let _ = client.set_read_timeout(None);
        match admit(&first, key, origin) {
            Admit::Pass => close_after(&mut first),
            Admit::Enter => {
                let headers = format!(
                    "Set-Cookie: {COOKIE}={key}; Path=/; HttpOnly; SameSite=Strict\r\nLocation: /\r\nCache-Control: no-store\r\n"
                );
                answer(&mut client, "303 See Other", &headers, "");
                return;
            }
            Admit::Visit => {
                let headers =
                    "Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\n";
                answer(&mut client, "200 OK", headers, SIGNED_IN);
                return;
            }
            Admit::Refuse => {
                refuse(
                    &mut client,
                    "403 Forbidden",
                    "Open this from AgenticDesktop.\n",
                );
                return;
            }
        }
    }
    match upstream {
        Endpoint::Tcp(host, port) => relay(
            client,
            TcpStream::connect((host.as_str(), *port)),
            &first,
            TcpStream::try_clone,
            TcpStream::shutdown,
        ),
        #[cfg(unix)]
        Endpoint::Unix(path) => {
            use std::os::unix::net::UnixStream;
            relay(
                client,
                UnixStream::connect(path),
                &first,
                UnixStream::try_clone,
                UnixStream::shutdown,
            )
        }
        #[cfg(not(unix))]
        Endpoint::Unix(_) => not_reachable(&mut client),
    }
}

fn not_reachable(client: &mut TcpStream) {
    refuse(
        client,
        "502 Bad Gateway",
        "The VM's web UI is not reachable.\n",
    );
}

/// Copies both ways between `client` and the UI, `first` ahead of the client's bytes, until both
/// sides are done.
fn relay<S: Read + Write + Send + 'static>(
    mut client: TcpStream,
    server: std::io::Result<S>,
    first: &[u8],
    try_clone: fn(&S) -> std::io::Result<S>,
    shutdown: fn(&S, Shutdown) -> std::io::Result<()>,
) {
    let clones = server.and_then(|s| Ok((try_clone(&s)?, s, client.try_clone()?)));
    let Ok((mut to_server, mut server, mut to_client)) = clones else {
        return not_reachable(&mut client);
    };
    if to_server.write_all(first).is_err() {
        return;
    }
    let up = std::thread::Builder::new()
        .name("gate-up".into())
        .spawn(move || {
            let _ = std::io::copy(&mut client, &mut to_server);
            let _ = shutdown(&to_server, Shutdown::Write);
        });
    let _ = std::io::copy(&mut server, &mut to_client);
    let _ = to_client.shutdown(Shutdown::Both);
    if let Ok(up) = up {
        let _ = up.join();
    }
}

/// An answer of the gate's own. Each of `headers` ends with CRLF.
fn answer(client: &mut TcpStream, status: &str, headers: &str, body: &str) {
    let _ = write!(
        client,
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn refuse(client: &mut TcpStream, status: &str, body: &str) {
    let headers = "Content-Type: text/plain; charset=utf-8\r\n";
    answer(client, status, headers, body);
    // Closing with the request still unread resets the connection, which can lose the answer.
    let _ = client.shutdown(Shutdown::Write);
    let _ = client.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = std::io::copy(
        &mut Read::take(client, MAX_HEAD as u64),
        &mut std::io::sink(),
    );
}

/// Reads at least the request's head into `buf`.
fn read_head(client: &mut TcpStream, buf: &mut Vec<u8>) -> bool {
    let mut chunk = [0u8; 4096];
    loop {
        match client.read(&mut chunk) {
            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => return false,
        }
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            return true;
        }
        if buf.len() > MAX_HEAD {
            return false;
        }
    }
}

#[derive(Debug, PartialEq)]
enum Admit {
    Pass,
    /// A page visit that does not come from the UI itself.
    Visit,
    Enter,
    Refuse,
}

/// Where the head's last line ends.
fn head_end(request: &[u8]) -> usize {
    request
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(request.len())
}

pub(crate) fn header<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let (n, value) = line.split_once(':')?;
    n.eq_ignore_ascii_case(name).then(|| value.trim())
}

/// Has the UI close the connection after answering, unless the request is an upgrade.
fn close_after(request: &mut Vec<u8>) {
    let end = head_end(request);
    let head = String::from_utf8_lossy(&request[..end]);
    if head.split("\r\n").any(|l| header(l, "upgrade").is_some()) {
        return;
    }
    let mut out = head
        .split("\r\n")
        .filter(|l| header(l, "connection").is_none())
        .collect::<Vec<_>>()
        .join("\r\n")
        .into_bytes();
    out.extend_from_slice(b"\r\nConnection: close");
    out.extend_from_slice(&request[end..]);
    *request = out;
}

fn admit(request: &[u8], key: &str, origin: &str) -> Admit {
    let head = String::from_utf8_lossy(&request[..head_end(request)]);
    let mut lines = head.split("\r\n");
    let target = lines
        .next()
        .and_then(|l| l.strip_prefix("GET "))
        .and_then(|l| l.split(' ').next());
    if target.and_then(|t| t.strip_prefix(ENTRY)) == Some(key) {
        return Admit::Enter;
    }
    // Other ports' pages send the cookie too, not always with an `Origin`; Fetch Metadata tells them
    // apart. From elsewhere only a page visit passes, not a frame.
    let first_of = |name: &str| lines.clone().find_map(|l| header(l, name));
    let elsewhere = first_of("sec-fetch-site").is_some_and(|s| s != "same-origin" && s != "none");
    if (elsewhere && first_of("sec-fetch-dest") != Some("document"))
        || lines
            .clone()
            .filter_map(|l| header(l, "origin"))
            .any(|o| o != origin)
    {
        return Admit::Refuse;
    }
    let ours = format!("{COOKIE}={key}");
    let has_cookie = lines
        .clone()
        .filter_map(|l| header(l, "cookie"))
        .any(|value| value.split(';').any(|c| c.trim() == ours));
    // SIGNED_IN's reload comes from the UI's own origin, so it passes on to the UI.
    let visit = target.is_some()
        && first_of("sec-fetch-dest") == Some("document")
        && first_of("sec-fetch-site").is_some_and(|s| s != "same-origin");
    match (has_cookie, visit) {
        (true, false) => Admit::Pass,
        (true, true) => Admit::Visit,
        (false, _) => Admit::Refuse,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upstream() -> Endpoint {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut s in server.incoming().flatten() {
                let mut head = Vec::new();
                if read_head(&mut s, &mut head) {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello");
                }
            }
        });
        Endpoint::Tcp("127.0.0.1".into(), port)
    }

    fn gate(upstream: Endpoint, key: Option<&str>) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        serve(listener, upstream, key.map(String::from)).unwrap();
        port
    }

    fn ask(port: u16, path: &str, cookie: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{cookie}\r\n"
        )
        .unwrap();
        s.shutdown(Shutdown::Write).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    #[test]
    fn an_open_gate_passes_everything_on() {
        let port = gate(upstream(), None);
        assert!(ask(port, "/", "").ends_with("hello"));
    }

    #[test]
    fn a_keyed_gate_wants_the_key_then_the_cookie() {
        let port = gate(upstream(), Some("k1"));
        assert!(ask(port, "/", "").starts_with("HTTP/1.1 403"));
        assert!(ask(port, "/", "Cookie: agenticdesktop=k2\r\n").starts_with("HTTP/1.1 403"));
        assert!(ask(port, "/.agenticdesktop?k=k2", "").starts_with("HTTP/1.1 403"));
        let entry = ask(port, "/.agenticdesktop?k=k1", "");
        assert!(entry.starts_with("HTTP/1.1 303"), "{entry}");
        assert!(entry.contains("Set-Cookie: agenticdesktop=k1;"), "{entry}");
        let in_ = ask(port, "/", "cookie: a=b; agenticdesktop=k1\r\n");
        assert!(in_.ends_with("hello"), "{in_}");
    }

    #[test]
    fn a_keyed_gate_refuses_another_origins_page() {
        let port = gate(upstream(), Some("k1"));
        let cookie = "Cookie: agenticdesktop=k1\r\n";
        let own = format!("{cookie}Origin: http://127.0.0.1:{port}\r\n");
        assert!(ask(port, "/", &own).ends_with("hello"));
        for other in ["http://127.0.0.1:1", "null"] {
            let out = ask(port, "/", &format!("{cookie}Origin: {other}\r\n"));
            assert!(out.starts_with("HTTP/1.1 403"), "{other}: {out}");
        }
    }

    #[test]
    fn a_keyed_gate_refuses_what_another_page_loads_without_an_origin() {
        let port = gate(upstream(), Some("k1"));
        let from = |site: &str, dest: &str| {
            let head = format!(
                "Cookie: agenticdesktop=k1\r\nSec-Fetch-Site: {site}\r\nSec-Fetch-Dest: {dest}\r\n"
            );
            ask(port, "/", &head)
        };
        assert!(from("same-origin", "empty").ends_with("hello"));
        // A page visit is marked as signed in, then comes again from the UI's own origin.
        for site in ["same-site", "none"] {
            let out = from(site, "document");
            assert!(
                out.starts_with("HTTP/1.1 200") && out.contains("console.devMode"),
                "{out}"
            );
        }
        assert!(from("same-origin", "document").ends_with("hello"));
        for dest in ["empty", "image", "iframe"] {
            let out = from("same-site", dest);
            assert!(out.starts_with("HTTP/1.1 403"), "{dest}: {out}");
        }
    }

    #[test]
    fn each_request_but_an_upgrade_ends_its_connection() {
        let closed = |request: &str| {
            let mut bytes = request.as_bytes().to_vec();
            close_after(&mut bytes);
            String::from_utf8(bytes).unwrap()
        };
        assert_eq!(
            closed("POST /a HTTP/1.1\r\nconnection: keep-alive\r\nHost: h\r\n\r\nbody"),
            "POST /a HTTP/1.1\r\nHost: h\r\nConnection: close\r\n\r\nbody"
        );
        let upgrade = "GET /ws HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
        assert_eq!(closed(upgrade), upgrade);
    }

    #[test]
    fn a_ui_that_is_not_there_is_a_bad_gateway() {
        let free = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let port = gate(Endpoint::Tcp("127.0.0.1".into(), free), None);
        assert!(ask(port, "/", "").starts_with("HTTP/1.1 502"));
    }

    #[cfg(unix)]
    #[test]
    fn a_unix_socket_upstream_works() {
        use std::os::unix::net::UnixListener;
        let dir = crate::files::scratch("gate");
        let path = dir.join("ui.sock");
        let server = UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || {
            for mut s in server.incoming().flatten() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nunix");
            }
        });
        let port = gate(Endpoint::Unix(path.display().to_string()), None);
        assert!(ask(port, "/", "").ends_with("unix"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
