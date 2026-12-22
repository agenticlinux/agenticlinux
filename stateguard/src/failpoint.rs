//! Test hooks: `STATEGUARD_FAILPOINT=NAME[:N]` kills the process at the N-th failpoint
//! starting with NAME; `STATEGUARD_PAUSE=NAME:DIR` waits there for `DIR/NAME.go`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

static HITS: AtomicU64 = AtomicU64::new(0);
static CFG: OnceLock<Option<(String, u64)>> = OnceLock::new();
static PAUSE: OnceLock<Option<(String, String)>> = OnceLock::new();

/// Whether any hook is configured; callers build dynamic names only then.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("STATEGUARD_FAILPOINT").is_some() || std::env::var_os("STATEGUARD_PAUSE").is_some())
}

pub fn hit(name: &str) {
    if !enabled() {
        return;
    }
    let cfg = CFG.get_or_init(|| {
        let v = std::env::var("STATEGUARD_FAILPOINT").ok()?;
        let (n, c) = v.rsplit_once(':').and_then(|(n, c)| Some((n, c.parse().ok()?))).unwrap_or((v.as_str(), 1));
        Some((n.to_string(), c))
    });
    if let Some((pat, n)) = cfg {
        if (pat == "*" || name.starts_with(pat.as_str())) && HITS.fetch_add(1, Ordering::SeqCst) + 1 == *n {
            // SAFETY: killing ourselves is the point.
            unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
        }
    }
    let pause = PAUSE.get_or_init(|| {
        let v = std::env::var("STATEGUARD_PAUSE").ok()?;
        let (n, d) = v.rsplit_once(':')?;
        Some((n.to_string(), d.to_string()))
    });
    if let Some((pat, dir)) = pause {
        if name == pat {
            let file = name.replace('/', "_");
            let _ = std::fs::write(format!("{dir}/{file}.reached"), "");
            for _ in 0..1200 {
                if std::path::Path::new(&format!("{dir}/{file}.go")).exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}
