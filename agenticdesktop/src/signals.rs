//! Quit from outside: SIGTERM, SIGINT and SIGHUP on unix; console events on Windows (Ctrl+C, Ctrl+Break, close, logoff, shutdown).
//! The handler only asks the engine to quit; the process exits once the engine has powered the VM off.

use std::sync::atomic::{AtomicBool, Ordering};

static FINISHED: AtomicBool = AtomicBool::new(false);

/// The engine is done: lets the Windows console handler return, which ends the process.
pub fn finished() {
    FINISHED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
mod imp {
    use std::sync::atomic::{AtomicI32, Ordering};

    static PIPE_W: AtomicI32 = AtomicI32::new(-1);

    extern "C" fn on_signal(sig: libc::c_int) {
        let fd = PIPE_W.load(Ordering::Relaxed);
        if fd >= 0 {
            let byte = sig as u8;
            // SAFETY: write(2) is async-signal-safe; the fd is our pipe's.
            unsafe {
                libc::write(fd, (&raw const byte).cast(), 1);
            }
        }
    }

    pub fn install(quit: impl Fn(i32) + Send + 'static) -> std::io::Result<()> {
        install_for(
            &[libc::SIGTERM, libc::SIGINT, libc::SIGHUP],
            quit,
            |reader| {
                std::thread::Builder::new()
                    .name("signals".into())
                    .spawn(reader)
                    .map(drop)
            },
        )
    }

    /// Installs the handler for each of `sigs` once `spawn` has started the pipe reader (an unread pipe would swallow SIGTERM); rolls back on failure.
    fn install_for(
        sigs: &[libc::c_int],
        quit: impl Fn(i32) + Send + 'static,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: fds has room for the two descriptors pipe(2) writes.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let [read_fd, write_fd] = fds;
        for fd in fds {
            // SAFETY: fcntl on our own descriptors.
            unsafe {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        let reader = move || {
            let mut byte = 0u8;
            loop {
                // SAFETY: reading one byte into a local from our pipe.
                let n = unsafe { libc::read(read_fd, (&raw mut byte).cast(), 1) };
                if n == 1 {
                    quit(i32::from(byte));
                } else if n == 0
                    || (n < 0
                        && std::io::Error::last_os_error().kind()
                            != std::io::ErrorKind::Interrupted)
                {
                    break;
                }
            }
            // SAFETY: the reader owns the read end.
            unsafe {
                libc::close(read_fd);
            }
        };
        if let Err(e) = spawn(Box::new(reader)) {
            // SAFETY: both ends are ours and nothing else has them.
            unsafe {
                libc::close(read_fd);
                libc::close(write_fd);
            }
            return Err(e);
        }
        PIPE_W.store(write_fd, Ordering::SeqCst);
        let mut before: Vec<(libc::c_int, libc::sigaction)> = Vec::new();
        for &sig in sigs {
            // SAFETY: the sigaction structs are zeroed then filled; the handler is async-signal-safe.
            let failed = unsafe {
                let mut act: libc::sigaction = std::mem::zeroed();
                act.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
                act.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut act.sa_mask);
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(sig, &act, &mut old) == 0 {
                    before.push((sig, old));
                    None
                } else {
                    Some(std::io::Error::last_os_error())
                }
            };
            if let Some(e) = failed {
                for (sig, old) in before.iter().rev() {
                    // SAFETY: puts back what sigaction returned for this signal.
                    unsafe {
                        libc::sigaction(*sig, old, std::ptr::null_mut());
                    }
                }
                PIPE_W.store(-1, Ordering::SeqCst);
                // SAFETY: the write end is ours, and no handler uses it now.
                unsafe {
                    libc::close(write_fd);
                }
                return Err(e);
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::Mutex;

        /// The pipe is process-wide: one test at a time.
        static ONE: Mutex<()> = Mutex::new(());

        fn disposition(sig: libc::c_int) -> usize {
            // SAFETY: reads the current action of a signal.
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                libc::sigaction(sig, std::ptr::null(), &mut old);
                old.sa_sigaction
            }
        }

        #[test]
        fn handlers_are_put_back_when_one_cannot_be_installed() {
            let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            let before = disposition(libc::SIGUSR2);
            // SIGKILL cannot be caught: the second handler fails.
            let err = install_for(
                &[libc::SIGUSR2, libc::SIGKILL],
                |_| {},
                |reader| {
                    std::thread::spawn(reader);
                    Ok(())
                },
            );
            assert!(err.is_err());
            assert_eq!(disposition(libc::SIGUSR2), before);
            assert_eq!(PIPE_W.load(Ordering::SeqCst), -1);
        }

        #[test]
        fn no_handler_is_installed_when_the_reader_cannot_start() {
            let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            let before = disposition(libc::SIGUSR2);
            let err = install_for(
                &[libc::SIGUSR2],
                |_| {},
                |_| Err(std::io::Error::other("no threads")),
            );
            assert_eq!(err.unwrap_err().to_string(), "no threads");
            assert_eq!(disposition(libc::SIGUSR2), before);
            assert_eq!(PIPE_W.load(Ordering::SeqCst), -1);
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::FINISHED;
    use std::sync::OnceLock;
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
        SetConsoleCtrlHandler,
    };
    use windows_sys::core::BOOL;

    static QUIT: OnceLock<Box<dyn Fn(i32) + Send + Sync>> = OnceLock::new();

    unsafe extern "system" fn handler(event: u32) -> BOOL {
        match event {
            CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT
            | CTRL_SHUTDOWN_EVENT => {
                if let Some(quit) = QUIT.get() {
                    quit(event as i32);
                }
                // Windows ends the process when this returns, so wait for the poweroff (the system waits only a few seconds).
                while !FINISHED.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                1
            }
            _ => 0,
        }
    }

    pub fn install(quit: impl Fn(i32) + Send + Sync + 'static) -> std::io::Result<()> {
        let _ = QUIT.set(Box::new(quit));
        // SAFETY: registers a handler function that lives for the whole process.
        if unsafe { SetConsoleCtrlHandler(Some(handler), 1) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Calls `quit` (with the signal number) when the process is asked to end.
pub fn install(quit: impl Fn(i32) + Send + Sync + 'static) -> std::io::Result<()> {
    imp::install(quit)
}
