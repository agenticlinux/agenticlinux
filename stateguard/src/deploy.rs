//! Which bootc deployments there are, as told by `bootc status --format=json`.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::process::Command;

/// One deployment, known by its image digest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deployment {
    pub digest: String,
    pub image: String,
    pub version: String,
}

impl std::fmt::Display for Deployment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hex = self.digest.rsplit(':').next().unwrap_or("");
        let words = [self.image.as_str(), self.version.as_str(), hex.get(..12).unwrap_or(hex)];
        f.write_str(&words.iter().filter(|w| !w.is_empty()).copied().collect::<Vec<_>>().join(" "))
    }
}

#[derive(Debug, Clone)]
pub struct Status {
    pub booted: Deployment,
    /// What the next boot starts, when that is not the booted deployment.
    pub next: Option<Deployment>,
    /// The digests of every deployment there is.
    pub known: BTreeSet<String>,
}

/// `None` for a deployment that is not there. One that is there but cannot be
/// named is an error: leaving it out would let its revisions be dropped.
fn entry(v: &Value) -> Result<Option<Deployment>> {
    if v.is_null() {
        return Ok(None);
    }
    let image = &v["image"];
    let digest = [&image["imageDigest"], &v["ostree"]["checksum"], &v["composefs"]["verity"]]
        .iter()
        .find_map(|d| d.as_str())
        .ok_or_else(|| Error::other("the deployment status has a deployment with no digest"))?;
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    Ok(Some(Deployment { digest: digest.into(), image: text(&image["image"]["image"]), version: text(&image["version"]) }))
}

pub fn parse(json: &[u8]) -> Result<Status> {
    let v: Value = serde_json::from_slice(json).map_err(|e| Error::other(format!("cannot read the deployment status: {e}")))?;
    let s = &v["status"];
    let booted = entry(&s["booted"])?.ok_or_else(|| Error::other("the deployment status names no booted deployment"))?;
    let staged = entry(&s["staged"])?;
    let rollback = entry(&s["rollback"])?;
    let others = match &s["otherDeployments"] {
        Value::Null => vec![],
        Value::Array(a) => a.iter().map(entry).collect::<Result<_>>()?,
        _ => return Err(Error::other("the deployment status has no list of other deployments")),
    };
    let known = [Some(booted.clone()), staged.clone(), rollback.clone()].into_iter().chain(others).flatten().map(|d| d.digest).collect();
    // a downloaded update is not applied by the next boot
    let staged = staged.filter(|_| s["staged"]["downloadOnly"].as_bool() != Some(true));
    let queued = rollback.filter(|_| s["rollbackQueued"].as_bool() == Some(true));
    let next = staged.or(queued).filter(|d| d.digest != booted.digest);
    Ok(Status { booted, next, known })
}

pub fn query(command: &[String]) -> Result<Status> {
    let (program, args) = command.split_first().ok_or_else(|| Error::usage("deployments.command is empty"))?;
    let out = Command::new(program).args(args).output().map_err(|e| Error::other(format!("cannot run {program}: {e}")))?;
    if !out.status.success() {
        return Err(Error::other(format!("{program} failed ({}): {}", out.status, String::from_utf8_lossy(&out.stderr).trim())));
    }
    parse(&out.stdout)
}
