//! The podman API's liveness check from the host: `GET /_ping` on the forwarded unix socket.
//! A listening socket proves nothing (podman.socket and the forwarder's end listen regardless), so this asks.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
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

/// A TLS 1.3 ClientHello with no server name: a TLS server answers it with a ServerHello or an alert.
fn client_hello() -> Vec<u8> {
    let mut ext = Vec::new();
    // supported_versions: 1.3; supported_groups: x25519; signature_algorithms; key_share: x25519.
    ext.extend_from_slice(&[0x00, 0x2b, 0x00, 0x03, 0x02, 0x03, 0x04]);
    ext.extend_from_slice(&[0x00, 0x0a, 0x00, 0x04, 0x00, 0x02, 0x00, 0x1d]);
    ext.extend_from_slice(&[0x00, 0x0d, 0x00, 0x06, 0x00, 0x04, 0x04, 0x03, 0x08, 0x07]);
    ext.extend_from_slice(&[0x00, 0x33, 0x00, 0x26, 0x00, 0x24, 0x00, 0x1d, 0x00, 0x20]);
    ext.extend((1..=32u8).map(|b| b.wrapping_mul(7)));
    let mut body = vec![0x03, 0x03];
    body.extend((0..32u8).map(|b| b ^ 0x5a));
    body.push(0);
    body.extend_from_slice(&[0x00, 0x04, 0x13, 0x01, 0x13, 0x02, 0x01, 0x00]);
    body.extend_from_slice(&(ext.len() as u16).to_be_bytes());
    body.extend_from_slice(&ext);
    let mut hello = vec![0x01, 0x00];
    hello.extend_from_slice(&(body.len() as u16).to_be_bytes());
    hello.extend_from_slice(&body);
    let mut record = vec![0x16, 0x03, 0x01];
    record.extend_from_slice(&(hello.len() as u16).to_be_bytes());
    record.extend_from_slice(&hello);
    record
}

/// Whether something answers behind the forwarded TCP port `addr`: an ssh forward accepts every
/// connection and closes it when the guest end refuses, so only a reply to a ClientHello says the
/// gateway is there. Any reply counts (a TLS alert is one).
pub fn probe_tls(addr: SocketAddr, timeout: Duration) -> Result<(), String> {
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("cannot connect to {addr}: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    stream
        .write_all(&client_hello())
        .map_err(|e| format!("cannot ask {addr}: {e}"))?;
    let mut first = [0u8; 1];
    match stream.read(&mut first) {
        Ok(0) => Err(format!(
            "nothing listens behind {addr} (the connection was closed)"
        )),
        Ok(_) => Ok(()),
        Err(e) => Err(format!("no answer from {addr}: {e}")),
    }
}

/// Asks the podman API behind the unix socket `path` to `_ping`.
#[cfg(unix)]
pub fn ping_unix(path: &Path, timeout: Duration) -> Result<(), String> {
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

    #[test]
    fn the_client_hello_is_a_well_formed_record() {
        let h = client_hello();
        assert_eq!(&h[..3], [0x16, 0x03, 0x01]);
        assert_eq!(usize::from(u16::from_be_bytes([h[3], h[4]])), h.len() - 5);
        assert_eq!(h[5], 0x01, "a ClientHello");
        let body = usize::from(u16::from_be_bytes([h[7], h[8]]));
        assert_eq!(body, h.len() - 9);
    }

    #[test]
    fn a_port_that_answers_is_there_and_one_that_hangs_up_is_not() {
        use std::net::TcpListener;
        let live = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = live.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut c, _)) = live.accept() {
                let mut buf = [0u8; 16];
                let _ = c.read(&mut buf);
                let _ = c.write_all(&[0x15, 3, 3, 0, 2, 2, 40]);
            }
        });
        assert!(probe_tls(addr, Duration::from_secs(5)).is_ok());
        let dead = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = dead.local_addr().unwrap();
        std::thread::spawn(move || drop(dead.accept()));
        let why = probe_tls(addr, Duration::from_secs(5)).unwrap_err();
        assert!(why.contains("closed") || why.contains("no answer"), "{why}");
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = free.local_addr().unwrap();
        drop(free);
        assert!(
            probe_tls(addr, Duration::from_secs(1))
                .unwrap_err()
                .contains("cannot connect")
        );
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
