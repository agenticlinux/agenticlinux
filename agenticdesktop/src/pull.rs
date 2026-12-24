//! Progress of the image download. vmmbox draws its bar only on a terminal, so the app watches the
//! file vmmbox writes (`disk.qcow2.part`) and asks the release server how big they will be.

use crate::model::Progress;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const URL_DIR: &str = "https://github.com/agenticlinux/agenticlinux/releases/latest/download";

/// Where vmmbox keeps what it pulls: `$VMMBOX_HOME`, else `~/.local/share/vmmbox`. Unknown on Windows.
fn store() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("VMMBOX_HOME").filter(|h| !h.is_empty()) {
        return Some(home.into());
    }
    if cfg!(windows) {
        return None;
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share"))
        })?;
    Some(data.join("vmmbox"))
}

/// What vmmbox keeps and downloads for an image: the finished disk, the file in flight and its URL.
struct Files {
    disk: PathBuf,
    part: PathBuf,
    url: String,
}

/// Where the release files are: `VMMBOX_AGENTICLINUX_URL` replaces it, as for vmmbox.
fn base_url() -> String {
    match std::env::var("VMMBOX_AGENTICLINUX_URL") {
        Ok(u) if !u.trim().is_empty() => format!("{}/", u.trim().trim_end_matches('/')),
        _ => format!("{URL_DIR}/"),
    }
}

/// The files of `agenticlinux:<variant>` (`base` without one).
fn locate(image: &str, root: PathBuf, base: &str) -> Option<Files> {
    let (distro, variant) = image.split_once(':').unwrap_or((image, "base"));
    let arch = std::env::consts::ARCH;
    (distro == "agenticlinux").then(|| {
        let dir = root.join("images").join(distro).join(variant).join(arch);
        Files {
            disk: dir.join("disk.qcow2"),
            part: dir.join("disk.qcow2.part"),
            url: format!("{base}agenticlinux-{variant}-{arch}.qcow2"),
        }
    })
}

/// Whether vmmbox has `image` already (`None` where its store is not known).
pub fn present(image: &str) -> Option<bool> {
    let files = locate(image, store()?, &base_url())?;
    Some(files.disk.is_file())
}

/// The size from the last response's `Content-Length` of a `curl -sIL` (after the redirects).
fn final_content_length(headers: &str) -> Option<u64> {
    let last = headers.rsplit("\r\n\r\n").find(|b| !b.trim().is_empty())?;
    last.lines().find_map(|l| {
        let (name, value) = l.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse().ok())
            .flatten()
    })
}

fn content_length(url: &str) -> Option<u64> {
    let out = Command::new("curl")
        .args(["-sIL", "--max-time", "30", url])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    final_content_length(&String::from_utf8_lossy(&out.stdout)).filter(|n| *n > 0)
}

/// Reports the download's progress until dropped.
pub struct Watch(Arc<AtomicBool>);

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Watches the download of `image`: `report` gets the bytes so far every 250 ms while the file
/// exists. An image or a host this does not know the file of reports nothing.
pub fn watch(image: &str, report: impl Fn(Progress) + Send + 'static) -> Watch {
    match store().and_then(|root| locate(image, root, &base_url())) {
        Some(f) => watch_file(f.part, Some(f.url), report),
        None => Watch(Arc::new(AtomicBool::new(true))),
    }
}

fn watch_file(
    part: PathBuf,
    url: Option<String>,
    report: impl Fn(Progress) + Send + 'static,
) -> Watch {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let _ = std::thread::Builder::new()
        .name("pull".into())
        .spawn(move || {
            let total = url.and_then(|u| content_length(&u));
            while !flag.load(Ordering::Relaxed) {
                if let Ok(m) = std::fs::metadata(&part) {
                    report(Progress {
                        done: m.len(),
                        total,
                    });
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
    Watch(stop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_size_is_the_last_responses() {
        let redirected = "HTTP/2 302\r\ncontent-length: 5\r\nlocation: /x\r\n\r\nHTTP/2 200\r\nContent-Length: 900000\r\n\r\n";
        assert_eq!(final_content_length(redirected), Some(900_000));
        let unknown = "HTTP/2 302\r\ncontent-length: 5\r\n\r\nHTTP/2 200\r\n\r\n";
        assert_eq!(final_content_length(unknown), None);
        assert_eq!(final_content_length(""), None);
    }

    #[test]
    fn only_agenticlinux_images_have_known_files() {
        let f = locate("agenticlinux:kde", PathBuf::from("/s"), "http://h/").unwrap();
        assert!(f.part.starts_with("/s/images/agenticlinux/kde/"));
        assert!(f.part.ends_with("disk.qcow2.part"));
        assert!(f.url.starts_with("http://h/") && f.url.contains("-kde-"));
        assert!(
            locate("agenticlinux", PathBuf::from("/s"), "http://h/")
                .unwrap()
                .url
                .contains("-base-")
        );
        assert!(locate("fedora:45", PathBuf::from("/s"), "http://h/").is_none());
    }

    #[test]
    fn the_desktop_image_is_one_disk_like_the_others() {
        let f = locate("agenticlinux:desktop", PathBuf::from("/s"), "http://h/").unwrap();
        assert!(f.part.ends_with("disk.qcow2.part"));
        assert!(f.url.contains("-desktop-") && f.url.ends_with(".qcow2"));
        assert!(f.disk.ends_with(
            "images/agenticlinux/desktop/".to_string() + std::env::consts::ARCH + "/disk.qcow2"
        ));
    }

    #[test]
    fn an_image_is_present_when_its_disk_is_there_not_its_part() {
        let dir = crate::files::scratch("pull-present");
        let f = locate("agenticlinux:desktop", dir.clone(), "http://h/").unwrap();
        std::fs::create_dir_all(f.disk.parent().unwrap()).unwrap();
        assert!(!f.disk.is_file());
        std::fs::write(&f.part, b"x").unwrap();
        assert!(!f.disk.is_file(), "a download in flight is not an image");
        std::fs::write(&f.disk, b"x").unwrap();
        assert!(f.disk.is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_download_reports_what_is_on_disk_until_dropped() {
        let dir = crate::files::scratch("pull");
        let part = dir.join("disk.qcow2.part");
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let watch = watch_file(part.clone(), None, move |p| {
            let _ = tx.lock().unwrap().send(p);
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(600)).is_err(),
            "no file, no report"
        );
        std::fs::write(&part, vec![0u8; 1234]).unwrap();
        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((got.done, got.total), (1234, None));
        drop(watch);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
