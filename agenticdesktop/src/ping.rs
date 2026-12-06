//! The podman API's liveness check from the host: `GET /_ping` on the forwarded unix socket.
//! A listening socket proves nothing (podman.socket and the forwarder's end listen regardless), so this asks.

use std::path::Path;
use std::time::Duration;

/// What the request line says about the answer: `Ok` for `200`, else why not.
pub fn ping_response(raw: &[u8]) -> Result<(), String> {
    let text = String::from_utf8_lossy(raw);
    let line = text.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        return Err("no answer (the connection was closed)".into());
    }
    let mut parts = line.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some(version), Some("200")) if version.starts_with("HTTP/") => Ok(()),
        _ => Err(format!(
            "unexpected answer: {}",
            line.chars().take(80).collect::<String>()
        )),
    }
}

/// Asks the podman API behind the unix socket `path` to `_ping`.
#[cfg(unix)]
pub fn ping_unix(path: &Path, timeout: Duration) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    let mut stream = UnixStream::connect(path)
        .map_err(|e| format!("cannot connect to {}: {e}", path.display()))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    stream
        .write_all(b"GET /_ping HTTP/1.0\r\nHost: d\r\nConnection: close\r\n\r\n")
        .map_err(|e| format!("cannot ask {}: {e}", path.display()))?;
    // The status line is all that is needed.
    let mut raw = Vec::new();
    let mut chunk = [0u8; 512];
    while raw.len() < 4096 && !raw.contains(&b'\n') {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) if raw.is_empty() => {
                return Err(format!("no answer from {}: {e}", path.display()));
            }
            Err(_) => break,
        }
    }
    ping_response(&raw)
}

/// Hosts without unix sockets in std use the in-guest check only.
#[cfg(not(unix))]
pub fn ping_unix(path: &Path, _timeout: Duration) -> Result<(), String> {
    Err(format!(
        "unix sockets are not available here ({})",
        path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_200_status_line_is_an_answer() {
        assert!(ping_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK").is_ok());
        assert!(ping_response(b"HTTP/1.0 200 OK\n").is_ok());
        assert!(ping_response(b"").unwrap_err().contains("no answer"));
        assert!(
            ping_response(b"HTTP/1.1 500 Internal Server Error\r\n")
                .unwrap_err()
                .contains("500")
        );
        assert!(ping_response(b"garbage 200").is_err());
    }

    #[cfg(unix)]
    mod unix {
        use super::*;
        use crate::files::scratch;
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;

        fn serve(dir: &Path, reply: &'static [u8]) -> std::path::PathBuf {
            let sock = dir.join("p.sock");
            let listener = UnixListener::bind(&sock).unwrap();
            std::thread::spawn(move || {
                if let Ok((mut c, _)) = listener.accept() {
                    let mut buf = [0u8; 256];
                    let n = c.read(&mut buf).unwrap_or(0);
                    assert!(buf[..n].starts_with(b"GET /_ping "));
                    let _ = c.write_all(reply);
                }
            });
            sock
        }

        #[test]
        fn a_socket_that_answers_200_pings() {
            let dir = scratch("ping-ok");
            let sock = serve(&dir, b"HTTP/1.1 200 OK\r\n\r\nOK");
            assert!(ping_unix(&sock, Duration::from_secs(5)).is_ok());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_socket_that_hangs_up_does_not_ping() {
            // What a podman.service that exits at once looks like.
            let dir = scratch("ping-eof");
            let sock = serve(&dir, b"");
            let why = ping_unix(&sock, Duration::from_secs(5)).unwrap_err();
            assert!(why.contains("no answer"), "{why}");
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_missing_socket_does_not_ping() {
            let dir = scratch("ping-none");
            let why = ping_unix(&dir.join("none.sock"), Duration::from_secs(1)).unwrap_err();
            assert!(why.contains("cannot connect"), "{why}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
