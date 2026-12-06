//! The host side of the integrations: the podman remote connection and the
//! OpenShell gateway registration, both through the host's own CLIs.

use crate::config::CONNECTION;
use crate::driver::{Cancel, no_window, run_child};
use crate::model::Target;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(30);

fn run(exe: &Path, args: &[&str]) -> Result<crate::driver::Output, String> {
    run_with(exe, args, &[])
}

fn run_with(
    exe: &Path,
    args: &[&str],
    env: &[(&str, &Path)],
) -> Result<crate::driver::Output, String> {
    let mut cmd = Command::new(exe);
    cmd.args(args);
    cmd.envs(env.iter().copied());
    no_window(&mut cmd);
    run_child(cmd, &Cancel::default(), Some(LIMIT), |_| {})
        .map(|(out, _)| out)
        .map_err(|e| format!("could not run {}: {e}", exe.display()))
}

/// `podman system connection add` arguments for the guest; vmmbox picks a new ssh port each boot, so it is re-added every time.
pub fn podman_add_args(target: &Target) -> Vec<String> {
    vec![
        "system".into(),
        "connection".into(),
        "add".into(),
        "--default".into(),
        "--identity".into(),
        target.key.to_string_lossy().into_owned(),
        CONNECTION.into(),
        target.podman_uri(),
    ]
}

pub fn podman_remove_args() -> Vec<String> {
    ["system", "connection", "remove", CONNECTION]
        .map(String::from)
        .to_vec()
}

fn run_owned(exe: &Path, args: &[String]) -> Result<crate::driver::Output, String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run(exe, &refs)
}

pub fn register_podman(podman: &Path, target: &Target) -> Result<(), String> {
    // Removing a connection that is not there succeeds; a failure is not fatal.
    let _ = run_owned(podman, &podman_remove_args());
    let out = run_owned(podman, &podman_add_args(target))?;
    if out.ok() {
        Ok(())
    } else {
        Err(format!(
            "podman system connection add failed: {}",
            out.reason()
        ))
    }
}

pub fn unregister_podman(podman: &Path) {
    let _ = run_owned(podman, &podman_remove_args());
}

/// `$XDG_CONFIG_HOME` or `~/.config`: where OpenShell keeps its gateways on every OS.
pub fn openshell_config_dir() -> Option<PathBuf> {
    let from_env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = from_env("XDG_CONFIG_HOME")
        .filter(|p| p.is_absolute())
        .or_else(|| {
            from_env("HOME")
                .or_else(|| from_env("USERPROFILE"))
                .map(|h| h.join(".config"))
        })?;
    Some(base.join("openshell"))
}

pub fn gateway_dir(config: &Path) -> PathBuf {
    config.join("gateways").join(CONNECTION)
}

pub fn openshell_add_args(endpoint: &str) -> Vec<String> {
    ["gateway", "add", "--name", CONNECTION, "--local", endpoint]
        .map(String::from)
        .to_vec()
}

/// Writes the guest gateway's client certificates where the host CLI expects a local gateway's, and registers the forwarded endpoint.
/// The server certificate includes 127.0.0.1, so the loopback forward verifies. Returns whether the files changed.
pub fn register_openshell(
    openshell: &Path,
    config: &Path,
    endpoint: &str,
    certs: &[(String, String)],
) -> Result<(), String> {
    for want in ["ca.crt", "tls.crt", "tls.key"] {
        if !certs
            .iter()
            .any(|(n, body)| n == want && !body.trim().is_empty())
        {
            return Err(format!("the guest's OpenShell certificates lack {want}"));
        }
    }
    let mtls = gateway_dir(config).join("mtls");
    std::fs::create_dir_all(&mtls).map_err(|e| format!("cannot create {}: {e}", mtls.display()))?;
    for (name, body) in certs {
        if !matches!(name.as_str(), "ca.crt" | "tls.crt" | "tls.key") {
            continue;
        }
        let path = mtls.join(name);
        if std::fs::read_to_string(&path).is_ok_and(|old| &old == body) {
            continue;
        }
        crate::files::write_private(&path, body.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    // `add` refuses a name already registered; removing keeps its certificates.
    let _ = run(openshell, &["gateway", "remove", CONNECTION]);
    // `gateway add --local` would import a host gateway package's certificates over ours; point its TLS dir at nothing.
    let none = gateway_dir(config).join("no-package-tls");
    let args = openshell_add_args(endpoint);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run_with(openshell, &refs, &[("OPENSHELL_LOCAL_TLS_DIR", &none)])?;
    if out.ok() {
        Ok(())
    } else {
        // Do not leave the key behind after a failed registration.
        let _ = std::fs::remove_dir_all(gateway_dir(config));
        Err(format!("openshell gateway add failed: {}", out.reason()))
    }
}

pub fn unregister_openshell(openshell: &Path, config: Option<&Path>) {
    let _ = run(openshell, &["gateway", "remove", CONNECTION]);
    if let Some(config) = config {
        let _ = std::fs::remove_dir_all(gateway_dir(config));
    }
}

/// Whether the host's `openshell` reaches the gateway through the forward: the
/// output of `openshell --gateway agenticdesktop status`, or why not.
pub fn openshell_status(openshell: &Path) -> Result<String, String> {
    let out = run(openshell, &["--gateway", CONNECTION, "status"])?;
    if out.ok() {
        Ok(out.stdout.trim().to_string())
    } else {
        Err(out.reason())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::scratch;

    fn target() -> Target {
        Target {
            host: "127.0.0.1".into(),
            port: 40022,
            user: "eric".into(),
            uid: 1000,
            key: PathBuf::from("/v/id_ed25519"),
            known_hosts: PathBuf::from("/v/known_hosts"),
        }
    }

    #[test]
    fn the_podman_connection_is_a_default_ssh_connection_with_vmmboxs_key() {
        assert_eq!(
            podman_add_args(&target()),
            [
                "system",
                "connection",
                "add",
                "--default",
                "--identity",
                "/v/id_ed25519",
                "agenticdesktop",
                "ssh://eric@127.0.0.1:40022/run/user/1000/podman/podman.sock"
            ]
        );
        assert_eq!(
            podman_remove_args(),
            ["system", "connection", "remove", "agenticdesktop"]
        );
    }

    #[test]
    fn openshell_registers_a_local_gateway_under_our_name() {
        assert_eq!(
            openshell_add_args("https://127.0.0.1:17670"),
            [
                "gateway",
                "add",
                "--name",
                "agenticdesktop",
                "--local",
                "https://127.0.0.1:17670"
            ]
        );
        assert_eq!(
            gateway_dir(Path::new("/c/openshell")),
            PathBuf::from("/c/openshell/gateways/agenticdesktop")
        );
    }

    #[test]
    fn incomplete_certs_are_refused_before_anything_is_written() {
        let dir = scratch("certs-missing");
        let certs = vec![("ca.crt".to_string(), "CA\n".to_string())];
        let err = register_openshell(
            Path::new("/nonexistent"),
            &dir,
            "https://127.0.0.1:1",
            &certs,
        )
        .unwrap_err();
        assert!(err.contains("tls.crt"), "{err}");
        assert!(!dir.join("gateways").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn certs_are_written_private_and_the_cli_is_asked_to_add_the_gateway() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("certs");
        let cli = dir.join("openshell");
        crate::files::write_script(
            &cli,
            &format!(
                "#!/bin/sh\necho \"$*\" > \"{d}/args\"\necho \"$OPENSHELL_LOCAL_TLS_DIR\" > \"{d}/tlsdir\"\n",
                d = dir.display()
            ),
        );
        let certs: Vec<(String, String)> = [
            ("ca.crt", "CA\n"),
            ("tls.crt", "CRT\n"),
            ("tls.key", "KEY\n"),
            ("other", "x\n"),
        ]
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .to_vec();
        register_openshell(&cli, &dir, "https://127.0.0.1:17670", &certs).unwrap();
        let mtls = dir.join("gateways/agenticdesktop/mtls");
        assert_eq!(
            std::fs::read_to_string(mtls.join("tls.key")).unwrap(),
            "KEY\n"
        );
        assert_eq!(
            std::fs::metadata(mtls.join("tls.key"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(!mtls.join("other").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("args")).unwrap().trim(),
            "gateway add --name agenticdesktop --local https://127.0.0.1:17670"
        );
        let tlsdir = std::fs::read_to_string(dir.join("tlsdir")).unwrap();
        assert_eq!(
            tlsdir.trim(),
            dir.join("gateways/agenticdesktop/no-package-tls")
                .display()
                .to_string()
        );
        assert!(!dir.join("gateways/agenticdesktop/no-package-tls").exists());
        unregister_openshell(&cli, Some(&dir));
        assert!(!dir.join("gateways/agenticdesktop").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_registration_leaves_no_key_behind() {
        let dir = scratch("certs-failed");
        let cli = dir.join("openshell");
        crate::files::write_script(
            &cli,
            "#!/bin/sh\n[ \"$2\" = remove ] || { echo no >&2; exit 1; }\n",
        );
        let certs = ["ca.crt", "tls.crt", "tls.key"].map(|n| (n.to_string(), "X\n".to_string()));
        let err = register_openshell(&cli, &dir, "https://127.0.0.1:1", &certs).unwrap_err();
        assert!(err.contains("gateway add failed"), "{err}");
        assert!(!dir.join("gateways/agenticdesktop").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
