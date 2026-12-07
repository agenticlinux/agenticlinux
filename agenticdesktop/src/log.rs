//! The log file, `agenticdesktop-<user>.log` in the app's private per-user
//! directory (see `files.rs`). Failures are written here and never shown in a
//! dialog; the next action retries.

use crate::files::StateFiles;
use std::fs::File;
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

struct Sink {
    file: Option<File>,
    echo: bool,
}

static SINK: OnceLock<Mutex<Sink>> = OnceLock::new();

/// Opens the log (a log over 1 MiB starts over) and, with `echo`, copies every
/// line to stderr too. A log that cannot be opened is not an error: the app
/// runs without one.
pub fn init(files: &StateFiles, echo: bool) {
    let path = files.log();
    let big = std::fs::symlink_metadata(&path).is_ok_and(|m| m.len() > 1 << 20);
    let file = files.open(&path, big).ok().and_then(|mut f| {
        use std::io::Seek;
        f.seek(std::io::SeekFrom::End(0)).ok()?;
        Some(f)
    });
    let _ = SINK.set(Mutex::new(Sink { file, echo }));
}

pub fn line(msg: &str) {
    let text = format!("{} {msg}\n", timestamp(now()));
    match SINK.get() {
        Some(sink) => {
            let mut sink = sink.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(f) = sink.file.as_mut() {
                let _ = f.write_all(text.as_bytes());
            }
            if sink.echo {
                eprint!("{text}");
            }
        }
        None if cfg!(test) => eprint!("{text}"),
        None => {}
    }
}

#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => { $crate::log::line(&format!($($arg)*)) };
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `2026-12-06T14:03:22Z`, from days since the epoch (Hinnant's algorithm).
pub fn timestamp(secs: u64) -> String {
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::timestamp;

    #[test]
    fn timestamps_are_utc_iso() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(timestamp(1_796_565_802), "2026-12-06T14:03:22Z");
    }
}
