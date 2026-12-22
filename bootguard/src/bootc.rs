//! Interface to `bootc` and `ostree`.

use crate::sys::{capture, status_ok};
use serde::Deserialize;

#[derive(Debug, Deserialize, Default, Clone)]
struct Raw {
    status: Option<Host>,
}
#[derive(Debug, Deserialize, Default, Clone)]
struct Host {
    booted: Option<Entry>,
    staged: Option<Entry>,
    rollback: Option<Entry>,
}
#[derive(Debug, Deserialize, Default, Clone)]
struct Entry {
    image: Option<Img>,
    ostree: Option<Ostree>,
    composefs: Option<Composefs>,
}
#[derive(Debug, Deserialize, Default, Clone)]
struct Composefs {
    verity: Option<String>,
    bootloader: Option<String>,
}
#[derive(Debug, Deserialize, Default, Clone)]
struct Img {
    #[serde(rename = "imageDigest")]
    image_digest: Option<String>,
}
#[derive(Debug, Deserialize, Default, Clone)]
struct Ostree {
    checksum: Option<String>,
    #[serde(rename = "deploySerial")]
    deploy_serial: Option<u32>,
    stateroot: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Deployment {
    pub digest: String,
    pub checksum: String,
    pub serial: u32,
    pub stateroot: String,
    /// composefs backend: the deployment id and its bootloader.
    pub verity: Option<String>,
    pub loader: Option<String>,
}

impl Deployment {
    pub fn dir(&self) -> std::path::PathBuf {
        std::path::PathBuf::from(format!("/sysroot/ostree/deploy/{}/deploy/{}.{}", self.stateroot, self.checksum, self.serial))
    }
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    pub booted: Option<Deployment>,
    pub staged: Option<Deployment>,
    pub rollback: Option<Deployment>,
}

fn conv(e: &Option<Entry>) -> Option<Deployment> {
    let e = e.as_ref()?;
    let digest = e.image.as_ref()?.image_digest.clone()?;
    let o = e.ostree.clone().unwrap_or_default();
    Some(Deployment {
        digest,
        checksum: o.checksum.unwrap_or_default(),
        serial: o.deploy_serial.unwrap_or(0),
        stateroot: o.stateroot.unwrap_or_else(|| "default".into()),
        verity: e.composefs.as_ref().and_then(|c| c.verity.clone()),
        loader: e.composefs.as_ref().and_then(|c| c.bootloader.clone()),
    })
}

pub fn parse_status(json: &str) -> Result<Status, String> {
    let raw: Raw = serde_json::from_str(json).map_err(|e| format!("parse bootc status: {e}"))?;
    let h = raw.status.unwrap_or_default();
    Ok(Status { booted: conv(&h.booted), staged: conv(&h.staged), rollback: conv(&h.rollback) })
}

pub fn status() -> Result<Status, String> {
    parse_status(&capture("bootc", &["status", "--json"])?)
}

pub fn rollback() -> Result<(), String> {
    if status_ok("bootc", &["rollback"]) {
        Ok(())
    } else {
        Err("bootc rollback failed".into())
    }
}

/// Is the booted deployment first in the boot order? A non-booted first entry
/// ("(pending)") boots next; a "(staged)" one is not in the order yet.
pub fn booted_is_default() -> Result<bool, String> {
    parse_booted_is_default(&capture("ostree", &["admin", "status"])?)
}

/// Errors when no deployment can be read, rather than assuming the booted one
/// is the default.
pub fn parse_booted_is_default(out: &str) -> Result<bool, String> {
    for l in out.lines() {
        let t = l.trim_start_matches(' ');
        let booted = t.starts_with("* ");
        let t = t.trim_start_matches("* ");
        let mut it = t.split_whitespace();
        let (Some(_root), Some(id)) = (it.next(), it.next()) else { continue };
        if !id.contains('.') || l.contains("(staged)") {
            continue;
        }
        return Ok(booted);
    }
    Err("no deployment found in `ostree admin status`".into())
}

/// Drop the staged deployment so `ostree-finalize-staged` has nothing to do.
/// Returns whether one was staged.
pub fn unstage() -> Result<bool, String> {
    crate::sys::remove_if_exists(&crate::paths::abs("/run/ostree/staged-deployment"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status() {
        let j = r#"{"status":{"booted":{"image":{"imageDigest":"sha256:aa"},"ostree":{"checksum":"c1","deploySerial":1,"stateroot":"default"}},
                    "staged":{"image":{"imageDigest":"sha256:bb"},"ostree":{"checksum":"c2","deploySerial":0,"stateroot":"default"}},"rollback":null}}"#;
        let s = parse_status(j).unwrap();
        assert_eq!(s.booted.unwrap().digest, "sha256:aa");
        let st = s.staged.unwrap();
        assert_eq!(st.dir().to_str().unwrap(), "/sysroot/ostree/deploy/default/deploy/c2.0");
        assert!(s.rollback.is_none());
    }

    #[test]
    fn parses_composefs_status() {
        let j = r#"{"status":{"booted":{"image":{"imageDigest":"sha256:aa"},"ostree":null,"composefs":{"verity":"v1","bootloader":"systemd"}},
                    "staged":{"image":{"imageDigest":"sha256:bb"},"composefs":{"verity":"v2","bootloader":"systemd"}}}}"#;
        let s = parse_status(j).unwrap();
        let (b, st) = (s.booted.unwrap(), s.staged.unwrap());
        assert_eq!((b.verity.as_deref(), b.loader.as_deref(), b.digest.as_str()), (Some("v1"), Some("systemd"), "sha256:aa"));
        assert_eq!(st.verity.as_deref(), Some("v2"));
    }

    #[test]
    fn default_order() {
        let d = parse_booted_is_default;
        assert_eq!(d("* default abc.0\n    origin: x\n  default def.0 (rollback)\n"), Ok(true));
        assert_eq!(d("  default def.0\n    origin: x\n* default abc.1 (rollback)\n"), Ok(false));
        assert_eq!(d("  default new.0 (pending)\n* default abc.0\n"), Ok(false));
        assert_eq!(d("  default new.0 (staged)\n* default abc.0\n"), Ok(true));
        assert!(d("").is_err());
        assert!(d("  default new.0 (staged)\n").is_err());
        assert!(d("error: something\n").is_err());
    }
}
