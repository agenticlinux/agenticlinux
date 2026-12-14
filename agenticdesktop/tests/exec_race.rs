//! A script a test has just written must be runnable at once, however many other threads fork meanwhile.

#![cfg(unix)]

mod common;

use common::script;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[test]
fn a_script_just_written_runs_while_other_threads_fork() {
    let dir = std::env::temp_dir().join(format!("agenticdesktop-exec-race-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let stop = AtomicBool::new(false);
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    std::thread::scope(|s| {
        let guard = Stop(&stop);
        for _ in 0..4 {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    Command::new("true").status().unwrap();
                }
            });
        }
        let writers: Vec<_> = (0..8)
            .map(|w| {
                let dir = &dir;
                s.spawn(move || {
                    let end = Instant::now() + Duration::from_secs(3);
                    let mut n = 0;
                    while Instant::now() < end {
                        let p = dir.join(format!("script-{w}-{n}"));
                        script(&p, "#!/bin/sh\nexit 0\n");
                        // Run by this thread, and by another program, as the daemon runs a fake vmmbox.
                        let mut cmd = if n % 2 == 0 {
                            Command::new(&p)
                        } else {
                            let mut sh = Command::new("sh");
                            sh.args(["-c", "exec \"$0\"", p.to_str().unwrap()]);
                            sh
                        };
                        let status = cmd.stdin(Stdio::null()).status().unwrap();
                        assert!(status.success());
                        std::fs::remove_file(&p).unwrap();
                        n += 1;
                    }
                    n
                })
            })
            .collect();
        let done: Vec<_> = writers.into_iter().map(|w| w.join()).collect();
        drop(guard);
        let runs: usize = done.into_iter().map(|n| n.unwrap()).sum();
        assert!(runs > 0);
    });
    std::fs::remove_dir_all(&dir).unwrap();
}
