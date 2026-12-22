//! KEY=VALUE config: defaults in /usr/lib, overrides in /etc. In each directory the
//! drop-ins `bootguard.conf.d/*.conf` follow `bootguard.conf`; later files win.

use crate::paths;
use std::collections::HashMap;
use std::time::Duration;

const FILE: &str = "bootguard.conf";
const DROPIN_DIR: &str = "bootguard.conf.d";

#[derive(Debug, Clone)]
pub struct Config {
    pub enabled: bool,
    pub preflight: bool,
    pub max_attempts: u32,
    pub trial_timeout: Duration,
    pub check_timeout: Duration,
    pub required_units: Vec<String>,
    pub fail_on_failed_units: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            enabled: true,
            preflight: true,
            max_attempts: 3,
            trial_timeout: Duration::from_secs(600),
            check_timeout: Duration::from_secs(120),
            required_units: vec![],
            fail_on_failed_units: false,
        }
    }
}

pub fn parse_kv(text: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for l in text.lines() {
        let l = l.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            m.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
        }
    }
    m
}

impl Config {
    pub fn from_map(m: &HashMap<String, String>) -> Config {
        let mut c = Config::default();
        let b = |k: &str, d: bool| match m.get(k).map(|s| s.as_str()) {
            Some("1") | Some("true") | Some("yes") => true,
            Some("0") | Some("false") | Some("no") => false,
            _ => d,
        };
        let n = |k: &str| m.get(k).and_then(|s| s.parse::<u64>().ok());
        c.enabled = b("ENABLED", c.enabled);
        c.preflight = b("PREFLIGHT", c.preflight);
        c.fail_on_failed_units = b("FAIL_ON_FAILED_UNITS", c.fail_on_failed_units);
        if let Some(v) = n("MAX_ATTEMPTS") {
            c.max_attempts = v.clamp(1, 20) as u32;
        }
        if let Some(v) = n("TRIAL_TIMEOUT") {
            c.trial_timeout = Duration::from_secs(v.max(10));
        }
        if let Some(v) = n("CHECK_TIMEOUT") {
            c.check_timeout = Duration::from_secs(v.max(1));
        }
        if let Some(v) = m.get("REQUIRED_UNITS") {
            c.required_units = v.split_whitespace().map(String::from).collect();
        }
        c
    }

    pub fn load() -> Config {
        let mut m = HashMap::new();
        for dir in paths::bases() {
            m.extend(read_layer(&dir));
        }
        Config::from_map(&m)
    }
}

/// The settings of one directory: its config file, then its drop-ins.
fn read_layer(dir: &str) -> HashMap<String, String> {
    let mut files = vec![std::path::PathBuf::from(dir).join(FILE)];
    let mut dropins: Vec<_> = std::fs::read_dir(format!("{dir}/{DROPIN_DIR}"))
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "conf")).collect())
        .unwrap_or_default();
    dropins.sort();
    files.extend(dropins);
    let mut m = HashMap::new();
    for f in files {
        if let Ok(t) = std::fs::read_to_string(f) {
            m.extend(parse_kv(&t));
        }
    }
    m
}

/// The former name the image configured. Only the vendor directory counts: the
/// name describes the image, not a machine.
pub fn vendor_legacy_name() -> Option<String> {
    let m = read_layer(&paths::abs(&format!("/usr/lib/{}", paths::NAME)));
    let name = m.get("LEGACY_NAME").filter(|v| !v.is_empty())?;
    if paths::is_valid_name(name) {
        Some(name.clone())
    } else {
        crate::warn!("ignoring invalid LEGACY_NAME {name:?}");
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_overrides() {
        let m = parse_kv("# c\nMAX_ATTEMPTS=5\nTRIAL_TIMEOUT=\"90\"\nREQUIRED_UNITS=\"a.service b.service\"\nENABLED=no\n");
        let c = Config::from_map(&m);
        assert_eq!(c.max_attempts, 5);
        assert_eq!(c.trial_timeout, Duration::from_secs(90));
        assert_eq!(c.required_units, vec!["a.service", "b.service"]);
        assert!(!c.enabled);
        assert!(c.preflight);
        assert_eq!(c.check_timeout, Duration::from_secs(120));
    }

    #[test]
    fn dropins_apply_in_name_order_and_admin_directories_win() {
        let root = paths::TestRoot::new("cfg");
        root.put("/usr/lib/bootguard/bootguard.conf", "MAX_ATTEMPTS=3\nCHECK_TIMEOUT=100\nREQUIRED_UNITS=\"a\"\n");
        root.put("/usr/lib/bootguard/bootguard.conf.d/20-b.conf", "MAX_ATTEMPTS=5\n");
        root.put("/usr/lib/bootguard/bootguard.conf.d/10-a.conf", "MAX_ATTEMPTS=4\nCHECK_TIMEOUT=50\n");
        root.put("/usr/lib/bootguard/bootguard.conf.d/30-ignored.txt", "MAX_ATTEMPTS=9\n");
        let c = Config::load();
        assert_eq!((c.max_attempts, c.check_timeout.as_secs()), (5, 50));
        root.put("/etc/bootguard/bootguard.conf.d/00-admin.conf", "MAX_ATTEMPTS=2\n");
        assert_eq!(Config::load().max_attempts, 2, "an admin drop-in beats every vendor file");
        root.put("/etc/bootguard/bootguard.conf", "MAX_ATTEMPTS=7\n");
        assert_eq!(Config::load().max_attempts, 2, "a drop-in beats the file of its own directory");
        assert_eq!(Config::load().required_units, vec!["a"]);
    }

    #[test]
    fn former_name_comes_from_the_vendor_directory_only() {
        let root = paths::TestRoot::new("legacy-name");
        assert_eq!(vendor_legacy_name(), None);
        root.put("/etc/bootguard/bootguard.conf", "LEGACY_NAME=from-etc\n");
        assert_eq!(vendor_legacy_name(), None);
        root.put("/usr/lib/bootguard/bootguard.conf.d/10-legacy.conf", "LEGACY_NAME=old-name\n");
        assert_eq!(vendor_legacy_name().as_deref(), Some("old-name"));
        root.put("/usr/lib/bootguard/bootguard.conf.d/20-bad.conf", "LEGACY_NAME=../etc\n");
        assert_eq!(vendor_legacy_name(), None, "a name that is not a plain file name is refused");
    }

    #[test]
    fn config_of_the_former_name_sits_between_vendor_and_admin() {
        let root = paths::TestRoot::new("cfg-legacy");
        paths::set_legacy(Some("old".into()));
        root.put("/usr/lib/bootguard/bootguard.conf", "MAX_ATTEMPTS=3\n");
        root.put("/etc/old/bootguard.conf", "MAX_ATTEMPTS=6\nTRIAL_TIMEOUT=90\n");
        let c = Config::load();
        assert_eq!((c.max_attempts, c.trial_timeout.as_secs()), (6, 90), "the old admin config still applies");
        root.put("/etc/bootguard/bootguard.conf", "MAX_ATTEMPTS=8\n");
        let c = Config::load();
        assert_eq!((c.max_attempts, c.trial_timeout.as_secs()), (8, 90), "the new admin config wins");
        paths::set_legacy(None);
        assert_eq!(Config::load().trial_timeout.as_secs(), 600, "without a former name /etc/old is not read");
    }

    #[test]
    fn clamps_absurd_values() {
        let c = Config::from_map(&parse_kv("MAX_ATTEMPTS=0\nTRIAL_TIMEOUT=1\n"));
        assert_eq!(c.max_attempts, 1);
        assert_eq!(c.trial_timeout, Duration::from_secs(10));
    }
}
