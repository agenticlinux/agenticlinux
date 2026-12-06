//! ssh arguments for the supervised forwarders, following vmmbox's: its private key and known hosts, no user config.

use crate::files::{StateFiles, current_uid, ensure_private_dir, temp_subdir};
use crate::model::Target;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// The system's OpenSSH client (Windows: System32\OpenSSH first).
pub fn find_ssh() -> Option<PathBuf> {
    crate::tools::find_on_path("ssh", cfg!(windows))
}

#[derive(Clone, Debug, PartialEq)]
pub enum Endpoint {
    Unix(String),
    Tcp(String, u16),
}

impl Endpoint {
    fn spec(&self) -> String {
        match self {
            Endpoint::Unix(path) => path.clone(),
            Endpoint::Tcp(host, port) => format!("{host}:{port}"),
        }
    }
}

/// One `-L`: where it listens on the host, and where it leads in the guest.
#[derive(Clone, Debug, PartialEq)]
pub struct Forward {
    pub local: Endpoint,
    pub remote: Endpoint,
}

/// The ssh options before the destination: vmmbox's plus what a supervised `-N` needs.
/// ssh exits on a bind failure or a lost guest, so the supervisor restarts it.
pub fn forward_args(target: &Target, forward: &Forward) -> Vec<OsString> {
    // ssh splits `-o` values on whitespace, so the path is quoted; forward slashes avoid escapes on Windows.
    let known_hosts = target.known_hosts.to_string_lossy().replace('\\', "/");
    let mut a: Vec<OsString> = ["-F", NULL_DEVICE, "-i"].map(OsString::from).to_vec();
    a.push(target.key.clone().into_os_string());
    for opt in [
        "IdentitiesOnly=yes",
        "PreferredAuthentications=publickey",
        "PasswordAuthentication=no",
        "StrictHostKeyChecking=accept-new",
        "BatchMode=yes",
        "LogLevel=ERROR",
        "ConnectTimeout=10",
        "ExitOnForwardFailure=yes",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
        "StreamLocalBindUnlink=yes",
    ] {
        a.push("-o".into());
        a.push(opt.into());
    }
    a.push("-o".into());
    a.push(format!("UserKnownHostsFile=\"{known_hosts}\"").into());
    a.push("-p".into());
    a.push(target.port.to_string().into());
    a.push("-N".into());
    a.push("-L".into());
    a.push(format!("{}:{}", forward.local.spec(), forward.remote.spec()).into());
    a.push(format!("{}@{}", target.user, target.host).into());
    a
}

/// Candidate host paths for the forwarded podman socket, best first, never a shared path.
/// Paths over 99 bytes (sockaddr_un) are left out; empty on Windows.
pub fn podman_socket_candidates(state: &Path, cache: Option<&Path>, uid: u32) -> Vec<PathBuf> {
    if cfg!(windows) {
        return Vec::new();
    }
    let mut dirs = vec![state.to_path_buf()];
    for dir in cache
        .map(|c| c.join("agenticdesktop"))
        .into_iter()
        .chain([temp_subdir(Path::new("/tmp"), uid)])
    {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs.into_iter()
        .map(|d| d.join("podman.sock"))
        .filter(|p| p.as_os_str().len() <= 99)
        .collect()
}

/// The first candidate whose directory `ensure` makes or finds private and ours; a failing one is skipped.
fn first_usable(
    candidates: Vec<PathBuf>,
    mut ensure: impl FnMut(&Path) -> std::io::Result<()>,
) -> Option<PathBuf> {
    candidates.into_iter().find(|sock| {
        let Some(dir) = sock.parent() else {
            return false;
        };
        match ensure(dir) {
            Ok(()) => true,
            Err(e) => {
                crate::info!(
                    "not forwarding the podman socket to {}: {e}",
                    sock.display()
                );
                false
            }
        }
    })
}

/// The socket path on this host, in a directory that is private or made so.
pub fn host_podman_socket() -> Option<PathBuf> {
    let cache = std::env::var_os("HOME").map(PathBuf::from).map(|h| {
        if cfg!(target_os = "macos") {
            h.join("Library").join("Caches")
        } else {
            h.join(".cache")
        }
    });
    let candidates =
        podman_socket_candidates(StateFiles::current().dir(), cache.as_deref(), current_uid());
    first_usable(candidates, ensure_private_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        Target {
            host: "127.0.0.1".into(),
            port: 40022,
            user: "eric".into(),
            uid: 1000,
            key: PathBuf::from("/v/vms/agenticlinux/id_ed25519"),
            known_hosts: PathBuf::from("/v/vms/agenticlinux/known_hosts"),
        }
    }

    fn strings(a: &[OsString]) -> Vec<String> {
        a.iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn the_unix_socket_forward_uses_vmmboxs_key_and_known_hosts() {
        let f = Forward {
            local: Endpoint::Unix("/run/user/1000/agenticdesktop/podman.sock".into()),
            remote: Endpoint::Unix("/run/user/1000/podman/podman.sock".into()),
        };
        let a = strings(&forward_args(&target(), &f));
        let joined = a.join(" ");
        assert!(
            joined.contains("-i /v/vms/agenticlinux/id_ed25519"),
            "{joined}"
        );
        assert!(
            joined.contains(r#"-o UserKnownHostsFile="/v/vms/agenticlinux/known_hosts""#),
            "{joined}"
        );
        assert!(joined.contains("-o IdentitiesOnly=yes"));
        assert!(joined.contains("-o ExitOnForwardFailure=yes"));
        assert!(joined.contains("-o ServerAliveInterval=15"));
        assert!(joined.contains("-o BatchMode=yes"));
        assert!(joined.contains("-p 40022"));
        assert!(a.contains(&"-N".to_string()));
        assert_eq!(
            &a[a.len() - 3..],
            [
                "-L",
                "/run/user/1000/agenticdesktop/podman.sock:/run/user/1000/podman/podman.sock",
                "eric@127.0.0.1"
            ]
        );
        assert_eq!(&a[..2], ["-F", NULL_DEVICE]);
    }

    #[test]
    fn the_gateway_forward_is_loopback_to_loopback() {
        let f = Forward {
            local: Endpoint::Tcp("127.0.0.1".into(), 17670),
            remote: Endpoint::Tcp("127.0.0.1".into(), 17670),
        };
        let a = strings(&forward_args(&target(), &f));
        assert!(
            a.contains(&"127.0.0.1:17670:127.0.0.1:17670".to_string()),
            "{a:?}"
        );
    }

    #[test]
    fn windows_paths_have_no_backslashes_in_known_hosts() {
        let mut t = target();
        t.known_hosts = PathBuf::from(r"C:\Users\e\AppData\Local\vmmbox\known_hosts");
        let f = Forward {
            local: Endpoint::Tcp("127.0.0.1".into(), 1),
            remote: Endpoint::Tcp("127.0.0.1".into(), 1),
        };
        let joined = strings(&forward_args(&t, &f)).join(" ");
        assert!(
            joined.contains(r#"UserKnownHostsFile="C:/Users/e/AppData/Local/vmmbox/known_hosts""#),
            "{joined}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_socket_candidates_start_with_the_state_dir_and_are_never_shared() {
        let state = Path::new("/run/user/7/agenticdesktop");
        let cache = Some(Path::new("/Users/e/Library/Caches"));
        assert_eq!(
            podman_socket_candidates(state, cache, 7),
            [
                "/run/user/7/agenticdesktop/podman.sock",
                "/Users/e/Library/Caches/agenticdesktop/podman.sock",
                "/tmp/agenticdesktop-7/podman.sock",
            ]
            .map(PathBuf::from)
        );
        // The state dir that is the /tmp one is listed once; a long one is left out.
        let tmp = Path::new("/tmp/agenticdesktop-7");
        assert_eq!(
            podman_socket_candidates(tmp, None, 7),
            [PathBuf::from("/tmp/agenticdesktop-7/podman.sock")]
        );
        let long = PathBuf::from(format!("/{}", "x".repeat(90)));
        let all = podman_socket_candidates(&long, None, 7);
        assert_eq!(all, [PathBuf::from("/tmp/agenticdesktop-7/podman.sock")]);
        for p in all {
            assert_ne!(p, PathBuf::from("/tmp/agenticdesktop/podman.sock"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_candidate_that_cannot_be_made_private_is_skipped_never_used_unchecked() {
        let candidates = ["/a/agenticdesktop", "/b/agenticdesktop-7"]
            .map(|d| PathBuf::from(d).join("podman.sock"))
            .to_vec();
        let mut tried = Vec::new();
        let got = first_usable(candidates.clone(), |dir| {
            tried.push(dir.to_path_buf());
            if dir.starts_with("/a") {
                Err(std::io::Error::other("not private"))
            } else {
                Ok(())
            }
        });
        assert_eq!(got, Some(candidates[1].clone()));
        assert_eq!(tried.len(), 2);
        assert_eq!(
            first_usable(candidates, |_| Err(std::io::Error::other("no"))),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_socket_is_picked_in_a_real_private_dir_and_a_hostile_one_is_skipped() {
        use std::os::unix::fs::PermissionsExt;
        let base = crate::files::scratch("sock-pick");
        let (bad, good) = (base.join("bad"), base.join("good"));
        std::fs::create_dir(&bad).unwrap();
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
        let candidates = vec![bad.join("podman.sock"), good.join("podman.sock")];
        let got = first_usable(candidates, ensure_private_dir).unwrap();
        assert_eq!(got, good.join("podman.sock"));
        assert_eq!(
            std::fs::metadata(&good).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&bad).unwrap().permissions().mode() & 0o777,
            0o755
        );
        std::fs::remove_dir_all(&base).unwrap();
    }
}
