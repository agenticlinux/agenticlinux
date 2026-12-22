//! Thin system call wrappers. A protected tree is only reached through directory
//! descriptors, never following a symlink.

use std::ffi::CString;
use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

pub type Stat = libc::stat;

const FICLONE: libc::c_ulong = 0x4004_9409;

fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

fn cvt_sz(r: isize) -> io::Result<usize> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r as usize)
    }
}

pub fn cstr(b: &[u8]) -> io::Result<CString> {
    CString::new(b).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

pub fn zeroed_stat() -> Stat {
    // SAFETY: stat is plain data; all-zero is a valid value.
    unsafe { std::mem::zeroed() }
}

pub fn open_path(path: &[u8], flags: i32) -> io::Result<OwnedFd> {
    let c = cstr(path)?;
    // SAFETY: c is a valid NUL-terminated string.
    let fd = cvt(unsafe { libc::open(c.as_ptr(), flags | libc::O_CLOEXEC) })?;
    // SAFETY: fd is a fresh descriptor we own.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub fn openat(dir: RawFd, name: &[u8], flags: i32, mode: u32) -> io::Result<OwnedFd> {
    let c = cstr(name)?;
    // SAFETY: c is valid; dir is a descriptor the caller owns.
    let fd = cvt(unsafe { libc::openat(dir, c.as_ptr(), flags | libc::O_CLOEXEC, mode) })?;
    // SAFETY: fd is a fresh descriptor we own.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Open a subdirectory without following a symlink.
pub fn opendir_at(dir: RawFd, name: &[u8]) -> io::Result<OwnedFd> {
    openat(dir, name, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW, 0)
}

pub fn fstatat(dir: RawFd, name: &[u8]) -> io::Result<Stat> {
    let c = cstr(name)?;
    let mut st = zeroed_stat();
    // SAFETY: c and st are valid.
    cvt(unsafe { libc::fstatat(dir, c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) })?;
    Ok(st)
}

pub fn fstat(fd: RawFd) -> io::Result<Stat> {
    let mut st = zeroed_stat();
    // SAFETY: st is valid.
    cvt(unsafe { libc::fstat(fd, &mut st) })?;
    Ok(st)
}

pub fn mkdirat(dir: RawFd, name: &[u8], mode: u32) -> io::Result<()> {
    let c = cstr(name)?;
    // SAFETY: c is valid.
    cvt(unsafe { libc::mkdirat(dir, c.as_ptr(), mode) }).map(|_| ())
}

pub fn unlinkat(dir: RawFd, name: &[u8], rmdir: bool) -> io::Result<()> {
    let c = cstr(name)?;
    let flags = if rmdir { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: c is valid.
    cvt(unsafe { libc::unlinkat(dir, c.as_ptr(), flags) }).map(|_| ())
}

pub fn renameat(from_dir: RawFd, from: &[u8], to_dir: RawFd, to: &[u8]) -> io::Result<()> {
    let (a, b) = (cstr(from)?, cstr(to)?);
    // SAFETY: both are valid.
    cvt(unsafe { libc::renameat(from_dir, a.as_ptr(), to_dir, b.as_ptr()) }).map(|_| ())
}

pub fn symlinkat(target: &[u8], dir: RawFd, name: &[u8]) -> io::Result<()> {
    let (t, n) = (cstr(target)?, cstr(name)?);
    // SAFETY: both are valid.
    cvt(unsafe { libc::symlinkat(t.as_ptr(), dir, n.as_ptr()) }).map(|_| ())
}

pub fn linkat(from_dir: RawFd, from: &[u8], to_dir: RawFd, to: &[u8]) -> io::Result<()> {
    let (a, b) = (cstr(from)?, cstr(to)?);
    // SAFETY: both are valid. No AT_SYMLINK_FOLLOW: link the symlink itself.
    cvt(unsafe { libc::linkat(from_dir, a.as_ptr(), to_dir, b.as_ptr(), 0) }).map(|_| ())
}

pub fn readlinkat(dir: RawFd, name: &[u8]) -> io::Result<Vec<u8>> {
    let c = cstr(name)?;
    let mut buf = vec![0u8; 4096];
    loop {
        // SAFETY: buf is valid for buf.len() bytes.
        let n = cvt_sz(unsafe { libc::readlinkat(dir, c.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) })?;
        if n < buf.len() {
            buf.truncate(n);
            return Ok(buf);
        }
        buf.resize(buf.len() * 2, 0);
    }
}

pub fn fchownat(dir: RawFd, name: &[u8], uid: u32, gid: u32) -> io::Result<()> {
    let c = cstr(name)?;
    // SAFETY: c is valid.
    cvt(unsafe { libc::fchownat(dir, c.as_ptr(), uid, gid, libc::AT_SYMLINK_NOFOLLOW) }).map(|_| ())
}

pub fn fchown(fd: RawFd, uid: u32, gid: u32) -> io::Result<()> {
    // SAFETY: plain call.
    cvt(unsafe { libc::fchown(fd, uid, gid) }).map(|_| ())
}

pub fn fchmod(fd: RawFd, mode: u32) -> io::Result<()> {
    // SAFETY: plain call.
    cvt(unsafe { libc::fchmod(fd, mode as libc::mode_t) }).map(|_| ())
}

fn ts(sec: i64, nsec: u32) -> libc::timespec {
    libc::timespec { tv_sec: sec, tv_nsec: nsec as _ }
}

pub fn utimensat(dir: RawFd, name: &[u8], sec: i64, nsec: u32) -> io::Result<()> {
    let c = cstr(name)?;
    let times = [ts(sec, nsec), ts(sec, nsec)];
    // SAFETY: c and times are valid.
    cvt(unsafe { libc::utimensat(dir, c.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) }).map(|_| ())
}

pub fn futimens(fd: RawFd, sec: i64, nsec: u32) -> io::Result<()> {
    let times = [ts(sec, nsec), ts(sec, nsec)];
    // SAFETY: times is valid.
    cvt(unsafe { libc::futimens(fd, times.as_ptr()) }).map(|_| ())
}

pub fn fsync(fd: RawFd) -> io::Result<()> {
    // SAFETY: plain call.
    cvt(unsafe { libc::fsync(fd) }).map(|_| ())
}

pub fn syncfs(fd: RawFd) -> io::Result<()> {
    // SAFETY: plain call.
    cvt(unsafe { libc::syncfs(fd) }).map(|_| ())
}

pub fn ftruncate(fd: RawFd, len: u64) -> io::Result<()> {
    // SAFETY: plain call.
    cvt(unsafe { libc::ftruncate(fd, len as libc::off_t) }).map(|_| ())
}

pub fn flock(fd: RawFd, op: i32) -> io::Result<()> {
    // SAFETY: plain call.
    cvt(unsafe { libc::flock(fd, op) }).map(|_| ())
}

/// Names in a directory (without `.` and `..`), in the order the filesystem
/// returns them.
pub fn readdir(dir: RawFd) -> io::Result<Vec<Vec<u8>>> {
    // SAFETY: dup of a valid descriptor; fdopendir takes ownership of the copy.
    let copy = cvt(unsafe { libc::fcntl(dir, libc::F_DUPFD_CLOEXEC, 3) })?;
    let d = unsafe { libc::fdopendir(copy) };
    if d.is_null() {
        let e = io::Error::last_os_error();
        // SAFETY: fdopendir failed, so the copy is still ours.
        unsafe { libc::close(copy) };
        return Err(e);
    }
    let mut out = Vec::new();
    unsafe { libc::rewinddir(d) };
    loop {
        // SAFETY: errno is reset so that end of directory can be told from an error.
        unsafe { *libc::__errno_location() = 0 };
        let ent = unsafe { libc::readdir(d) };
        if ent.is_null() {
            let errno = unsafe { *libc::__errno_location() };
            unsafe { libc::closedir(d) };
            return if errno == 0 { Ok(out) } else { Err(io::Error::from_raw_os_error(errno)) };
        }
        // SAFETY: d_name is NUL-terminated.
        let name = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." {
            out.push(name.to_vec());
        }
    }
}

// ---- extended attributes --------------------------------------------------

fn xattr_names(buf: &[u8]) -> Vec<Vec<u8>> {
    buf.split(|&b| b == 0).filter(|n| !n.is_empty()).map(<[u8]>::to_vec).collect()
}

/// Run a call that reports the size it needs when given no buffer.
fn sized(call: impl Fn(*mut u8, usize) -> isize) -> io::Result<Vec<u8>> {
    loop {
        let n = cvt_sz(call(std::ptr::null_mut(), 0))?;
        let mut buf = vec![0u8; n];
        if n == 0 {
            return Ok(buf);
        }
        match cvt_sz(call(buf.as_mut_ptr(), n)) {
            Ok(m) => {
                buf.truncate(m);
                return Ok(buf);
            }
            Err(e) if e.raw_os_error() == Some(libc::ERANGE) => continue,
            Err(e) => return Err(e),
        }
    }
}

// SAFETY, for each call given to `sized`: the buffer is valid for `n` bytes, or null with `n` 0.
pub fn flistxattr(fd: RawFd) -> io::Result<Vec<Vec<u8>>> {
    sized(|buf, n| unsafe { libc::flistxattr(fd, buf.cast(), n) }).map(|b| xattr_names(&b))
}

pub fn fgetxattr(fd: RawFd, name: &[u8]) -> io::Result<Vec<u8>> {
    let c = cstr(name)?;
    sized(|buf, n| unsafe { libc::fgetxattr(fd, c.as_ptr(), buf.cast(), n) })
}

pub fn fsetxattr(fd: RawFd, name: &[u8], value: &[u8]) -> io::Result<()> {
    let c = cstr(name)?;
    // SAFETY: value is valid for its length.
    cvt(unsafe { libc::fsetxattr(fd, c.as_ptr(), value.as_ptr().cast(), value.len(), 0) }).map(|_| ())
}

pub fn fremovexattr(fd: RawFd, name: &[u8]) -> io::Result<()> {
    let c = cstr(name)?;
    // SAFETY: c is valid.
    cvt(unsafe { libc::fremovexattr(fd, c.as_ptr()) }).map(|_| ())
}

/// A symlink cannot be opened: its attributes are reached through the directory's
/// descriptor in /proc with the `l` calls.
fn proc_path(dir: RawFd, name: &[u8]) -> Vec<u8> {
    let mut p = format!("/proc/self/fd/{dir}/").into_bytes();
    p.extend_from_slice(name);
    p
}

pub fn llistxattr_at(dir: RawFd, name: &[u8]) -> io::Result<Vec<Vec<u8>>> {
    let c = cstr(&proc_path(dir, name))?;
    sized(|buf, n| unsafe { libc::llistxattr(c.as_ptr(), buf.cast(), n) }).map(|b| xattr_names(&b))
}

pub fn lgetxattr_at(dir: RawFd, name: &[u8], attr: &[u8]) -> io::Result<Vec<u8>> {
    let (c, a) = (cstr(&proc_path(dir, name))?, cstr(attr)?);
    sized(|buf, n| unsafe { libc::lgetxattr(c.as_ptr(), a.as_ptr(), buf.cast(), n) })
}

pub fn lsetxattr_at(dir: RawFd, name: &[u8], attr: &[u8], value: &[u8]) -> io::Result<()> {
    let c = cstr(&proc_path(dir, name))?;
    let a = cstr(attr)?;
    // SAFETY: value is valid for its length.
    cvt(unsafe { libc::lsetxattr(c.as_ptr(), a.as_ptr(), value.as_ptr().cast(), value.len(), 0) }).map(|_| ())
}

// ---- content --------------------------------------------------------------

/// Share `src`'s data with `dst` (an empty file) without copying it.
pub fn ficlone(dst: RawFd, src: RawFd) -> io::Result<()> {
    // SAFETY: FICLONE takes the source descriptor as its argument.
    cvt(unsafe { libc::ioctl(dst, FICLONE, src) }).map(|_| ())
}

fn lseek(fd: RawFd, off: u64, whence: i32) -> io::Result<u64> {
    // SAFETY: plain call.
    let r = unsafe { libc::lseek(fd, off as libc::off_t, whence) };
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r as u64)
    }
}

fn copy_range(src: RawFd, dst: RawFd, off: u64, len: u64) -> io::Result<()> {
    let (mut o_in, mut o_out) = (off as libc::off64_t, off as libc::off64_t);
    let mut left = len;
    let mut buf: Option<Vec<u8>> = None;
    while left > 0 {
        let chunk = left.min(1 << 30) as usize;
        if buf.is_none() {
            // SAFETY: both offsets are valid pointers.
            let r = unsafe { libc::copy_file_range(src, &mut o_in, dst, &mut o_out, chunk, 0) };
            match r {
                0 => return Err(io::Error::from_raw_os_error(libc::EIO)),
                n if n > 0 => {
                    left -= n as u64;
                    continue;
                }
                _ => {
                    let e = io::Error::last_os_error();
                    match e.raw_os_error() {
                        Some(libc::EXDEV) | Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::EOPNOTSUPP) | Some(libc::EPERM) => {
                            buf = Some(vec![0u8; 1 << 20]);
                        }
                        _ => return Err(e),
                    }
                }
            }
        }
        let b = buf.as_mut().unwrap();
        let n = chunk.min(b.len());
        // SAFETY: b is valid for n bytes.
        let r = cvt_sz(unsafe { libc::pread(src, b.as_mut_ptr().cast(), n, o_in) })?;
        if r == 0 {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        let mut done = 0;
        while done < r {
            // SAFETY: the slice is within b.
            let w = cvt_sz(unsafe { libc::pwrite(dst, b[done..r].as_ptr().cast(), r - done, o_out + done as libc::off64_t) })?;
            done += w;
        }
        o_in += r as libc::off64_t;
        o_out += r as libc::off64_t;
        left -= r as u64;
    }
    Ok(())
}

/// Copy `size` bytes from `src` to the empty file `dst`, keeping holes.
pub fn copy_sparse(src: RawFd, dst: RawFd, size: u64) -> io::Result<()> {
    if fstat(src)?.st_size < size as libc::off_t {
        return Err(io::Error::from_raw_os_error(libc::EIO));
    }
    ftruncate(dst, size)?;
    let mut pos = 0u64;
    while pos < size {
        let data = match lseek(src, pos, libc::SEEK_DATA) {
            Ok(d) => d,
            Err(e) if e.raw_os_error() == Some(libc::ENXIO) => break,
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) => {
                return copy_range(src, dst, pos, size - pos);
            }
            Err(e) => return Err(e),
        };
        if data >= size {
            break;
        }
        let hole = match lseek(src, data, libc::SEEK_HOLE) {
            Ok(h) => h.min(size),
            Err(_) => size,
        };
        copy_range(src, dst, data, hole - data)?;
        pos = hole;
    }
    Ok(())
}

pub fn same_content(a: RawFd, b: RawFd, size: u64) -> io::Result<bool> {
    let (mut ba, mut bb) = (vec![0u8; 1 << 18], vec![0u8; 1 << 18]);
    let mut off = 0u64;
    while off < size {
        let want = ((size - off) as usize).min(ba.len());
        let ra = read_full(a, &mut ba[..want], off)?;
        let rb = read_full(b, &mut bb[..want], off)?;
        if ra != rb || ba[..ra] != bb[..rb] || ra < want {
            return Ok(false);
        }
        off += want as u64;
    }
    Ok(true)
}

fn read_full(fd: RawFd, buf: &mut [u8], off: u64) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        // SAFETY: the slice is valid for its length.
        let n = cvt_sz(unsafe { libc::pread(fd, buf[got..].as_mut_ptr().cast(), buf.len() - got, (off + got as u64) as libc::off_t) })?;
        if n == 0 {
            break;
        }
        got += n;
    }
    Ok(got)
}

pub fn read_all_at(fd: RawFd, max: usize) -> io::Result<Vec<u8>> {
    let st = fstat(fd)?;
    let len = (st.st_size as usize).min(max);
    let mut buf = vec![0u8; len];
    let n = read_full(fd, &mut buf, 0)?;
    buf.truncate(n);
    Ok(buf)
}

pub fn write_all(fd: RawFd, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        // SAFETY: data is valid for its length.
        let n = cvt_sz(unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) })?;
        data = &data[n..];
    }
    Ok(())
}

// ---- misc -----------------------------------------------------------------

pub struct FsSpace {
    pub total: u64,
    pub free: u64,
    pub avail: u64,
}

pub fn fs_space(fd: RawFd) -> io::Result<FsSpace> {
    // SAFETY: statvfs is plain data.
    let mut v: libc::statvfs = unsafe { std::mem::zeroed() };
    cvt(unsafe { libc::fstatvfs(fd, &mut v) })?;
    let bs = v.f_frsize as u64;
    Ok(FsSpace { total: v.f_blocks as u64 * bs, free: v.f_bfree as u64 * bs, avail: v.f_bavail as u64 * bs })
}

pub fn now() -> (i64, u32) {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: t is valid.
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut t) };
    (t.tv_sec, t.tv_nsec as u32)
}

/// The statfs `f_type` of the filesystem holding `path`.
pub fn fs_magic(path: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statfs is plain data.
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some(s.f_type as u64 & 0xffff_ffff)
}

pub fn fs_type_name(fd: RawFd) -> String {
    // SAFETY: statfs is plain data.
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(fd, &mut s) } != 0 {
        return "unknown".into();
    }
    match s.f_type as i64 {
        0x5846_5342 => "xfs",
        0x9123_683e => "btrfs",
        0xef53 => "ext4",
        0xca45_1a4e => "bcachefs",
        0x0102_1994 => "tmpfs",
        0x794c_7630 => "overlayfs",
        0x2fc1_2fc1 => "zfs",
        0x6969 => "nfs",
        0x4d44 => "vfat",
        0xf2f5_2010 => "f2fs",
        _ => "other",
    }
    .into()
}

pub fn getuid() -> u32 {
    // SAFETY: plain call.
    unsafe { libc::getuid() }
}

pub fn geteuid() -> u32 {
    // SAFETY: plain call.
    unsafe { libc::geteuid() }
}

pub fn is_dir(st: &Stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFDIR
}
pub fn is_reg(st: &Stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFREG
}

/// Block until `fd` has no other process holding the flock. `notice` runs once
/// when the wait has lasted `notice_after`. Gives up after `limit`, if there is one.
pub fn flock_wait(fd: RawFd, op: i32, limit: Option<Duration>, notice_after: Duration, notice: impl FnOnce()) -> io::Result<()> {
    let start = std::time::Instant::now();
    let mut notice = Some(notice);
    loop {
        match flock(fd, op | libc::LOCK_NB) {
            Ok(()) => return Ok(()),
            Err(e) if e.raw_os_error() == Some(libc::EWOULDBLOCK) => {
                let waited = start.elapsed();
                if limit.is_some_and(|l| waited >= l) {
                    return Err(e);
                }
                if waited >= notice_after {
                    if let Some(n) = notice.take() {
                        n();
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
}

// ---- operations on a verified inode through /proc/self/fd -------------------

/// Open a name without following a symlink and without needing read access.
pub fn open_nofollow_path(dir: RawFd, name: &[u8]) -> io::Result<OwnedFd> {
    openat(dir, name, libc::O_PATH | libc::O_NOFOLLOW, 0)
}

pub fn proc_fd_path(fd: RawFd) -> Vec<u8> {
    format!("/proc/self/fd/{fd}").into_bytes()
}

pub fn chmod_path(path: &[u8], mode: u32) -> io::Result<()> {
    let c = cstr(path)?;
    // SAFETY: c is valid.
    cvt(unsafe { libc::chmod(c.as_ptr(), mode as libc::mode_t) }).map(|_| ())
}

pub fn utimens_path(path: &[u8], sec: i64, nsec: u32) -> io::Result<()> {
    let c = cstr(path)?;
    let times = [ts(sec, nsec), ts(sec, nsec)];
    // SAFETY: c and times are valid.
    cvt(unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), times.as_ptr(), 0) }).map(|_| ())
}

pub fn listxattr_path(path: &[u8]) -> io::Result<Vec<Vec<u8>>> {
    let c = cstr(path)?;
    sized(|buf, n| unsafe { libc::listxattr(c.as_ptr(), buf.cast(), n) }).map(|b| xattr_names(&b))
}

pub fn getxattr_path(path: &[u8], attr: &[u8]) -> io::Result<Vec<u8>> {
    let (c, a) = (cstr(path)?, cstr(attr)?);
    sized(|buf, n| unsafe { libc::getxattr(c.as_ptr(), a.as_ptr(), buf.cast(), n) })
}

pub fn setxattr_path(path: &[u8], attr: &[u8], value: &[u8]) -> io::Result<()> {
    let c = cstr(path)?;
    let a = cstr(attr)?;
    // SAFETY: value is valid for its length.
    cvt(unsafe { libc::setxattr(c.as_ptr(), a.as_ptr(), value.as_ptr().cast(), value.len(), 0) }).map(|_| ())
}

pub fn removexattr_path(path: &[u8], attr: &[u8]) -> io::Result<()> {
    let c = cstr(path)?;
    let a = cstr(attr)?;
    // SAFETY: c and a are valid.
    cvt(unsafe { libc::removexattr(c.as_ptr(), a.as_ptr()) }).map(|_| ())
}

pub fn lremovexattr_at(dir: RawFd, name: &[u8], attr: &[u8]) -> io::Result<()> {
    let c = cstr(&proc_path(dir, name))?;
    let a = cstr(attr)?;
    // SAFETY: c and a are valid.
    cvt(unsafe { libc::lremovexattr(c.as_ptr(), a.as_ptr()) }).map(|_| ())
}

// ---- acting as a user -------------------------------------------------------

use std::cell::Cell;

thread_local! {
    static LIVE_IDS: Cell<Option<(u32, u32)>> = const { Cell::new(None) };
}

/// Run `f` with file system access checks made as `ids` (uid, gid); the
/// process keeps its other privileges. Called with `None`, runs `f` as is.
pub fn live_scope<T>(ids: Option<(u32, u32)>, f: impl FnOnce() -> T) -> T {
    let Some((uid, gid)) = ids else { return f() };
    // SAFETY: setfsuid/setfsgid only change the file system identity.
    unsafe {
        libc::setfsgid(gid);
        libc::setfsuid(uid);
    }
    LIVE_IDS.with(|c| c.set(Some((uid, gid))));
    let r = f();
    LIVE_IDS.with(|c| c.set(None));
    // SAFETY: as above; back to the identity we started with.
    unsafe {
        libc::setfsuid(0);
        libc::setfsgid(0);
    }
    r
}

/// Inside `live_scope`, run `f` with the store's identity (root).
pub fn store_scope<T>(f: impl FnOnce() -> T) -> T {
    let Some((uid, gid)) = LIVE_IDS.with(Cell::get) else { return f() };
    // SAFETY: see live_scope.
    unsafe {
        libc::setfsuid(0);
        libc::setfsgid(0);
    }
    let r = f();
    unsafe {
        libc::setfsgid(gid);
        libc::setfsuid(uid);
    }
    r
}

pub fn set_groups(groups: &[u32]) -> io::Result<()> {
    let g: Vec<libc::gid_t> = groups.to_vec();
    // SAFETY: g is valid for its length.
    cvt(unsafe { libc::setgroups(g.len(), g.as_ptr()) }).map(|_| ())
}

pub fn group_list(user: &str, gid: u32) -> io::Result<Vec<u32>> {
    group_list_from(user, gid, 64)
}

fn group_list_from(user: &str, gid: u32, first: libc::c_int) -> io::Result<Vec<u32>> {
    let c = CString::new(user).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    let mut n = first;
    for _ in 0..4 {
        let mut buf = vec![0 as libc::gid_t; n as usize];
        // SAFETY: buf is valid for n entries.
        let r = unsafe { libc::getgrouplist(c.as_ptr(), gid, buf.as_mut_ptr(), &mut n) };
        if r >= 0 {
            buf.truncate(n as usize);
            return Ok(buf);
        }
    }
    Err(io::Error::other("cannot list the groups of the user"))
}

pub fn peer_credentials(fd: RawFd) -> io::Result<(u32, u32, i32)> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: cred and len are valid.
    cvt(unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len) })?;
    Ok((cred.uid, cred.gid, cred.pid))
}

/// The uid whose rights `live_scope` is checking, if any.
pub fn live_uid() -> Option<u32> {
    LIVE_IDS.with(Cell::get).map(|i| i.0)
}

/// Open as the current identity, or as the store's if only the mode of the served user's
/// own file refuses: they could `chmod` it, and mode 000 files stay protected.
pub fn open_for_capture(dir: RawFd, name: &[u8], flags: i32, owner: u32) -> io::Result<OwnedFd> {
    match openat(dir, name, flags, 0) {
        Err(e) if e.raw_os_error() == Some(libc::EACCES) && live_uid() == Some(owner) => store_scope(|| openat(dir, name, flags, 0)),
        r => r,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn group_list_has_the_primary_group() {
        // SAFETY: no arguments.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let groups = super::group_list(&crate::engine::user_name(uid), gid).unwrap();
        assert!(groups.contains(&gid));
    }

    #[test]
    fn group_list_grows_its_buffer() {
        // SAFETY: no arguments.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let user = crate::engine::user_name(uid);
        let mut small = super::group_list_from(&user, gid, 0).unwrap();
        let mut full = super::group_list(&user, gid).unwrap();
        small.sort_unstable();
        full.sort_unstable();
        assert_eq!(small, full);
    }
}
