//! Static checks of a staged deployment, run before the reboot: kernel,
//! initramfs, root= kargs and fstab.

use serde::Deserialize;
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Finding {
    pub fatal: bool,
    pub msg: String,
}

impl Finding {
    pub fn tag(&self) -> &'static str {
        if self.fatal {
            "FAIL"
        } else {
            "note"
        }
    }
}

fn fatal(m: impl Into<String>) -> Finding {
    Finding { fatal: true, msg: m.into() }
}
fn note(m: impl Into<String>) -> Finding {
    Finding { fatal: false, msg: m.into() }
}

fn le<const N: usize>(b: &[u8], o: usize) -> Option<[u8; N]> {
    b.get(o..o + N)?.try_into().ok()
}
fn u16le(b: &[u8], o: usize) -> Option<u16> {
    le(b, o).map(u16::from_le_bytes)
}
fn u32le(b: &[u8], o: usize) -> Option<u32> {
    le(b, o).map(u32::from_le_bytes)
}

/// Validate a kernel image from its header and total size.
pub fn check_kernel(head: &[u8], size: u64) -> Result<(), String> {
    let bz = head.get(0x202..0x206) == Some(b"HdrS");
    if !head.starts_with(b"MZ") {
        return if bz {
            check_bzimage(head, size)
        } else if head.get(56..60) == Some(b"ARM\x64") {
            check_arm64_image(size)
        } else {
            Err("not a recognizable kernel image (bad magic)".into())
        };
    }
    let pe = u32le(head, 0x3c).ok_or("truncated DOS header")? as usize;
    if head.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Err("MZ header without a valid PE signature".into());
    }
    let nsec = u16le(head, pe + 6).ok_or("truncated COFF header")? as usize;
    if nsec == 0 {
        return Err("PE image has no sections".into());
    }
    if u16le(head, pe + 24) != Some(0x20b) {
        return Err("PE image is not PE32+ (bad optional header magic)".into());
    }
    let sec0 = pe + 24 + u16le(head, pe + 20).ok_or("truncated COFF header")? as usize;
    let mut end = 0u64;
    for i in 0..nsec {
        let o = sec0 + i * 40;
        let raw = u32le(head, o + 16).ok_or("PE section table beyond header")? as u64;
        let ptr = u32le(head, o + 20).ok_or("PE section table beyond header")? as u64;
        end = end.max(ptr + raw);
    }
    if size < end {
        return Err(format!("truncated: file is {size} bytes but PE sections extend to {end}"));
    }
    if head.get(4..8) == Some(b"zimg") {
        let need = u32le(head, 8).unwrap_or(0) as u64 + u32le(head, 12).unwrap_or(0) as u64;
        if size < need {
            return Err(format!("truncated: zboot payload needs {need} bytes, file is {size}"));
        }
    }
    if bz {
        check_bzimage(head, size)?;
    }
    Ok(())
}

/// Raw arm64 `Image`: `image_size` is the memory size (with BSS), not the file
/// length, so only the 64-byte header is checked.
fn check_arm64_image(size: u64) -> Result<(), String> {
    if size < 64 {
        return Err(format!("truncated arm64 Image: file is {size} bytes"));
    }
    Ok(())
}

fn check_bzimage(head: &[u8], size: u64) -> Result<(), String> {
    let sects = match *head.get(0x1f1).ok_or("truncated bzImage header")? {
        0 => 4,
        n => n as u64,
    };
    let sys = u32le(head, 0x1f4).ok_or("truncated bzImage header")? as u64;
    let need = (sects + 1) * 512 + sys * 16;
    if size < need {
        return Err(format!("truncated bzImage: needs {need} bytes, file is {size}"));
    }
    Ok(())
}

/// An init entry the kernel can run: an executable file, or a symlink (systemd
/// initrds link /init to systemd).
fn is_init(name: &str, mode: u64) -> bool {
    let n = name.trim_start_matches("./").trim_start_matches('/');
    let named = ["init", "sbin/init", "usr/sbin/init", "usr/lib/systemd/systemd", "lib/systemd/systemd"].contains(&n);
    named
        && match mode & 0o170000 {
            0o120000 => true,
            0o100000 => mode & 0o111 != 0,
            _ => false,
        }
}

/// `Some(true)` for a CRC-format (070702) cpio header, which checksums its data.
fn cpio_has_checksum(magic: &[u8]) -> Option<bool> {
    match magic {
        b"070701" => Some(false),
        b"070702" => Some(true),
        _ => None,
    }
}

/// Sum of `n` bytes at `off`, modulo 2^32 (the cpio CRC format's checksum).
fn byte_sum(f: &File, mut off: u64, mut n: u64) -> std::io::Result<u32> {
    let mut buf = [0u8; 1 << 16];
    let mut sum = 0u32;
    while n > 0 {
        let k = n.min(buf.len() as u64) as usize;
        f.read_exact_at(&mut buf[..k], off)?;
        sum = buf[..k].iter().fold(sum, |s, &b| s.wrapping_add(b as u32));
        (off, n) = (off + k as u64, n - k as u64);
    }
    Ok(sum)
}

/// The offset of the first non-zero byte from `o` on, or `len`.
fn skip_zeros(f: &File, mut o: u64, len: u64) -> u64 {
    let mut buf = [0u8; 1 << 16];
    while o < len {
        let k = (len - o).min(buf.len() as u64) as usize;
        if f.read_exact_at(&mut buf[..k], o).is_err() {
            break;
        }
        if let Some(i) = buf[..k].iter().position(|&b| b != 0) {
            return o + i as u64;
        }
        o += k as u64;
    }
    o
}

/// Skip uncompressed cpio archives (early microcode) at the start of an
/// initramfs; returns the offset after them and whether they held an init.
pub fn initramfs_payload_offset(f: &File, len: u64) -> Result<(u64, bool), String> {
    skip_cpios(f, 0, len)
}

/// Skip zero padding and uncompressed cpio archives from `o` on.
fn skip_cpios(f: &File, mut o: u64, len: u64) -> Result<(u64, bool), String> {
    let (mut after_cpio, mut has_init) = (false, false);
    loop {
        o = skip_zeros(f, o, len);
        let mut magic = [0u8; 6];
        let is_cpio = f.read_exact_at(&mut magic, o).is_ok() && cpio_has_checksum(&magic).is_some();
        // As in the kernel: a cpio, and what follows one, starts at a multiple of 4.
        if o < len && o % 4 != 0 && (is_cpio || after_cpio) {
            return Err(format!("misaligned archive at offset {o}"));
        }
        if !is_cpio {
            return Ok((o, has_init));
        }
        after_cpio = true;
        loop {
            let mut h = [0u8; 110];
            f.read_exact_at(&mut h, o).map_err(|e| format!("cpio header: {e}"))?;
            let hex = |a: usize| std::str::from_utf8(&h[a..a + 8]).ok().and_then(|s| u64::from_str_radix(s, 16).ok());
            let crc = cpio_has_checksum(&h[..6]).ok_or("bad cpio magic")?;
            let (Some(mode), Some(fsz), Some(nsz), Some(sum)) = (hex(14), hex(54), hex(94), hex(102)) else {
                return Err("bad cpio header".into());
            };
            if nsz == 0 || nsz > 4096 || o + 110 + nsz > len {
                return Err(format!("implausible cpio name size {nsz}"));
            }
            let mut name = vec![0u8; nsz as usize];
            f.read_exact_at(&mut name, o + 110).map_err(|e| format!("cpio name: {e}"))?;
            if name.last() != Some(&0) {
                return Err("cpio entry name is not NUL terminated".into());
            }
            let name = String::from_utf8_lossy(&name[..nsz as usize - 1]).into_owned();
            let a4 = |x: u64| (x + 3) & !3;
            let data = a4(o + 110 + nsz);
            o = a4(data + fsz);
            if o > len {
                return Err("cpio runs past end of file".into());
            }
            if crc && byte_sum(f, data, fsz).map_err(|e| format!("cpio data: {e}"))? as u64 != sum {
                return Err(format!("checksum mismatch in cpio entry {name}"));
            }
            if name == "TRAILER!!!" {
                break;
            }
            has_init |= is_init(&name, mode);
            if o == len {
                return Err("cpio ends without a trailer".into());
            }
        }
    }
}

pub fn detect_compression(b: &[u8]) -> Option<(&'static str, &'static [&'static str])> {
    const MAGIC: [(&[u8], &str, &[&str]); 5] = [
        (&[0x28, 0xB5, 0x2F, 0xFD], "zstd", &["-tq"]),
        (&[0x1f, 0x8b], "gzip", &["-tq"]),
        (&[0xFD, b'7', b'z', b'X', b'Z', 0], "xz", &["-tq"]),
        (&[0x02, 0x21, 0x4C, 0x18], "lz4", &["-tq"]), // legacy format, the only one the kernel takes
        (b"BZh", "bzip2", &["-tq"]),
    ];
    MAGIC.iter().find(|(m, ..)| b.starts_with(m)).map(|&(_, p, a)| (p, a))
}

/// The end of the zstd frame at `o`, from its block headers.
fn zstd_end(f: &File, mut o: u64) -> std::io::Result<u64> {
    let mut r = BufReader::new(f);
    r.seek(SeekFrom::Start(o))?;
    let mut h = [0u8; 5];
    r.read_exact(&mut h)?;
    let d = h[4];
    let single = d >> 5 & 1;
    let fields = (1 - single) + [0, 1, 2, 4][usize::from(d & 3)] + [single, 2, 4, 8][usize::from(d >> 6)];
    r.seek_relative(fields.into())?;
    o += 5 + u64::from(fields);
    loop {
        let mut b = [0u8; 4];
        r.read_exact(&mut b[..3])?;
        let b = u32::from_le_bytes(b);
        let size = if b >> 1 & 3 == 1 { 1 } else { b >> 3 }; // type 1: one repeated byte
        r.seek_relative(size.into())?;
        o += 3 + u64::from(size);
        if b & 1 == 1 {
            return Ok(o + u64::from(d >> 2 & 1) * 4); // checksum
        }
    }
}

/// The end of the lz4 stream at `o`. As in the kernel, only a zero block size or
/// the end of the file ends one.
fn lz4_end(f: &File, mut o: u64, len: u64) -> std::io::Result<u64> {
    let mut r = BufReader::new(f);
    r.seek(SeekFrom::Start(o))?;
    while o + 4 <= len {
        let mut b = [0u8; 4];
        r.read_exact(&mut b)?;
        let size = match u32::from_le_bytes(b) {
            0 => break,
            0x184C_2102 => 0, // the magic may repeat
            n => n,
        };
        r.seek_relative(size.into())?;
        o += 4 + u64::from(size);
    }
    Ok(o)
}

/// The end of the bzip2 stream at `o`: its end mark, which may start at any bit,
/// a 32-bit checksum and padding to a full byte.
fn bzip2_end(f: &File, mut o: u64) -> std::io::Result<u64> {
    let mut r = BufReader::new(f);
    r.seek(SeekFrom::Start(o))?;
    let mut bits = 0u64;
    loop {
        let mut b = [0u8; 1];
        r.read_exact(&mut b)?;
        o += 1;
        bits = bits << 8 | u64::from(b[0]);
        if (0..8).any(|s| bits >> s & 0xffff_ffff_ffff == 0x1772_4538_5090) {
            return Ok(o + 4);
        }
    }
}

/// One compressed archive of an initramfs, starting at `off`.
struct Part<'a> {
    f: &'a File,
    off: u64,
    prog: &'static str,
    args: &'static [&'static str],
    deadline: Instant,
}

impl Part<'_> {
    fn damaged(&self) -> Finding {
        fatal(format!("initramfs ({}) failed its integrity test; it is corrupt or truncated", self.prog))
    }

    /// The exit code of the tool for the data up to `end`, followed by `zeros` zero bytes.
    fn test(&self, args: &[&str], end: u64, zeros: u64) -> Result<Option<i32>, Finding> {
        let cannot = |e| note(format!("cannot verify initramfs with `{}`: {e}", self.prog));
        let mut data = self.f.try_clone().map_err(cannot)?;
        data.seek(SeekFrom::Start(self.off)).map_err(cannot)?;
        let data = data.take(end - self.off).chain(std::io::repeat(0).take(zeros));
        let mut cmd = Command::new(self.prog);
        cmd.args(self.args).args(args).stdout(Stdio::null()).stderr(Stdio::null());
        let left = self.deadline.saturating_duration_since(Instant::now());
        match crate::sys::run_timeout_input(cmd, data, left).map_err(cannot)? {
            Some(st) => Ok(st.code()),
            None => Err(fatal("initramfs integrity test timed out")),
        }
    }

    /// Test a gzip or xz archive and find its end. Only decompressing shows where that
    /// is, so search for the shortest piece that the tool finds complete.
    fn test_and_find_end(&self, len: u64) -> Result<u64, Finding> {
        // Mostly nothing follows, or only more of the same format.
        if self.test(&[], len, 0)? == Some(0) {
            return Ok(len);
        }
        let args: &[&str] = if self.prog == "xz" { &["--single-stream"] } else { &[] };
        // gzip exits with 2 if other data follows.
        let complete = |end, zeros| self.test(args, end, zeros).map(|c| c == Some(0) || (self.prog == "gzip" && c == Some(2)));
        if !complete(len, 0)? {
            return Err(self.damaged());
        }
        let mut last = [0u8; 1];
        let mut hi = len;
        while hi > self.off && last[0] == 0 {
            hi -= 1;
            self.f.read_exact_at(&mut last, hi).map_err(|e| fatal(format!("cannot read initramfs: {e}")))?;
        }
        // The added zeros keep gzip from taking one or two bytes of the next archive
        // for a cut header. The end found may be short by zero bytes: padding.
        if !complete(hi, 2)? {
            return Ok(len); // only zeros follow
        }
        // What follows is mostly small, so start near the end.
        let (mut lo, mut step) = (self.off, 512);
        while hi - lo > 1 {
            let mid = hi.saturating_sub(step).max(lo + (hi - lo) / 2);
            if complete(mid, 2)? {
                (hi, step) = (mid, step * 2);
            } else {
                lo = mid;
            }
        }
        Ok(hi)
    }
}

/// Like the kernel, take a sequence of cpio archives, plain or compressed, with
/// zero padding between them.
pub fn check_initramfs(path: &Path) -> Vec<Finding> {
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) => return vec![fatal(format!("cannot open {}: {e}", path.display()))],
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len < 1024 {
        return vec![fatal(format!("initramfs is only {len} bytes"))];
    }
    let cpio_damaged = |e| fatal(format!("initramfs cpio is damaged: {e}"));
    let (mut off, has_init) = match initramfs_payload_offset(&f, len) {
        Ok(r) => r,
        Err(e) => return vec![cpio_damaged(e)],
    };
    if off >= len {
        // only cpio archives: fine as a plain initramfs if it has an init
        return if has_init { vec![] } else { vec![fatal("initramfs holds only early archives and no executable init")] };
    }
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut out = Vec::new();
    while off < len {
        match check_part(&f, off, len, deadline, &mut out).and_then(|end| skip_cpios(&f, end, len).map_err(cpio_damaged)) {
            Ok((next, _)) => off = next,
            Err(e) => {
                out.push(e);
                break;
            }
        }
    }
    out
}

/// Test the compressed archive at `off` and return its end, or why the check stops here.
fn check_part(f: &File, off: u64, len: u64, deadline: Instant, notes: &mut Vec<Finding>) -> Result<u64, Finding> {
    let mut head = [0u8; 8];
    let n = (len - off).min(8) as usize;
    let _ = f.read_exact_at(&mut head[..n], off);
    let (prog, args) = detect_compression(&head).ok_or_else(|| fatal(format!("initramfs data at offset {off} has no known compression magic")))?;
    let part = Part { f, off, prog, args, deadline };
    let end = match prog {
        "zstd" => zstd_end(f, off),
        "lz4" => lz4_end(f, off, len),
        "bzip2" => bzip2_end(f, off),
        _ => return part.test_and_find_end(len),
    };
    let end = end.ok().filter(|&e| e <= len).ok_or_else(|| part.damaged())?;
    match part.test(&[], end, 0) {
        Ok(Some(0)) => {}
        Ok(_) => return Err(part.damaged()),
        Err(e) if e.fatal => return Err(e),
        Err(e) => notes.push(e), // no such tool: the next archive can still be tested
    }
    Ok(end)
}

#[derive(Deserialize, Default)]
struct KargsFile {
    #[serde(default)]
    kargs: Vec<String>,
    #[serde(default, rename = "match-architectures")]
    match_architectures: Vec<String>,
}

/// Kernel arguments from a bootc kargs.d file that apply to `arch`.
pub fn parse_kargs_toml(text: &str, arch: &str) -> Result<Vec<String>, String> {
    let f: KargsFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let applies = f.match_architectures.is_empty() || f.match_architectures.iter().any(|a| a == arch);
    Ok(if applies { f.kargs } else { vec![] })
}

/// Map a `root=`/fstab spec to a device node we can test for existence; `None`
/// if it cannot be (not a device, or `PARTUUID=<uuid>/PARTNROFF=<n>`).
pub fn spec_to_dev(spec: &str) -> Option<String> {
    let by = |dir: &str, v: &str| (!v.contains('/')).then(|| format!("/dev/disk/{dir}/{}", v.trim_matches('"')));
    match spec.split_once('=') {
        Some(("UUID", v)) => by("by-uuid", v),
        Some(("LABEL", v)) => by("by-label", v),
        Some(("PARTUUID", v)) => by("by-partuuid", v),
        Some(("PARTLABEL", v)) => by("by-partlabel", v),
        _ => spec.starts_with("/dev/").then(|| spec.to_string()),
    }
}

pub fn check_kargs(kargs: &[String], exists: &dyn Fn(&str) -> bool) -> Vec<String> {
    kargs
        .iter()
        .filter_map(|k| k.strip_prefix("root=").and_then(spec_to_dev).map(|dev| (k, dev)))
        .filter(|(_, dev)| !exists(dev))
        .map(|(k, dev)| format!("kernel argument `{k}` refers to {dev}, which does not exist"))
        .collect()
}

pub fn check_fstab(text: &str, exists: &dyn Fn(&str) -> bool) -> Vec<String> {
    const SKIP_OPTS: [&str; 4] = ["nofail", "noauto", "bind", "rbind"];
    const SKIP_FS: [&str; 10] = ["nfs", "nfs4", "cifs", "smb3", "9p", "virtiofs", "tmpfs", "overlay", "none", "bpf"];
    let mut errs = Vec::new();
    for l in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 2 {
            continue;
        }
        let fstype = f.get(2).copied().unwrap_or("auto");
        let opts = f.get(3).copied().unwrap_or("defaults");
        if opts.split(',').any(|o| SKIP_OPTS.contains(&o)) || SKIP_FS.contains(&fstype) || fstype.starts_with("fuse") {
            continue;
        }
        if let Some(dev) = spec_to_dev(f[0]).filter(|d| !exists(d)) {
            errs.push(format!("fstab entry `{l}`: {dev} does not exist and the entry lacks `nofail`"));
        }
    }
    errs
}

/// Resolve `path` beneath `root`, symlinks included.
fn resolve_beneath(root: &Path, path: &str) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::path::Component::{Normal, ParentDir};
    // Path names, reversed.
    fn names(p: &Path) -> Vec<OsString> {
        let it = p.components().filter_map(|c| match c {
            Normal(n) => Some(n.to_owned()),
            ParentDir => Some("..".into()),
            _ => None,
        });
        it.rev().collect()
    }
    let mut done = PathBuf::new();
    let mut todo = names(Path::new(path));
    let mut links = 0;
    while let Some(n) = todo.pop() {
        if n == ".." {
            done.pop();
            continue;
        }
        let cur = root.join(&done).join(&n);
        if !std::fs::symlink_metadata(&cur).is_ok_and(|m| m.is_symlink()) {
            done.push(n);
            continue;
        }
        links += 1;
        if links > 40 {
            return None;
        }
        let target = std::fs::read_link(&cur).ok()?;
        if target.is_absolute() {
            done.clear();
        }
        todo.extend(names(&target));
    }
    Some(root.join(done))
}

/// The image must carry the tool under one of the accepted names: ours, or the
/// former name when the image configured one (an older image has only that).
fn check_tools(deploy: &Path, tools: &[String]) -> Option<Finding> {
    let found = tools.iter().any(|t| resolve_beneath(deploy, t).is_some_and(|p| crate::sys::is_executable(&p)));
    (!found).then(|| fatal(format!("new image has no executable {}; a trial boot could never be confirmed", tools.join(" or "))))
}

fn read_head(path: &Path, n: usize) -> Result<(Vec<u8>, u64), String> {
    let mut f = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    let mut buf = vec![0u8; n.min(size as usize)];
    f.read_exact(&mut buf).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok((buf, size))
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> =
        std::fs::read_dir(dir).map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir()).collect()).unwrap_or_default();
    v.sort();
    v
}

/// Run every static check against a deployment's file tree, which must carry one of
/// `tools`; the fstab of each `extra_etc` directory applies too.
pub fn run(deploy: &Path, tools: &[String], extra_etc: &[PathBuf]) -> Vec<Finding> {
    if !deploy.is_dir() {
        return vec![fatal(format!("staged deployment {} not found", deploy.display()))];
    }
    let exists = |p: &str| Path::new(p).exists();
    let mut out = Vec::new();

    let mut found_kernel = false;
    for d in subdirs(&deploy.join("usr/lib/modules")) {
        let vm = d.join("vmlinuz");
        if !vm.exists() {
            continue;
        }
        found_kernel = true;
        if let Err(e) = read_head(&vm, 65536).and_then(|(h, s)| check_kernel(&h, s)) {
            out.push(fatal(format!("kernel {}: {e}", vm.display())));
        }
        let ir = d.join("initramfs.img");
        if ir.exists() {
            out.extend(check_initramfs(&ir));
        } else {
            out.push(fatal(format!("{} is missing", ir.display())));
        }
    }
    if !found_kernel {
        out.push(fatal("no kernel found under usr/lib/modules"));
    }

    // Missing is fine, unreadable is fatal.
    let kdir = deploy.join("usr/lib/bootc/kargs.d");
    let mut files = Vec::new();
    match std::fs::read_dir(&kdir) {
        Ok(rd) => {
            for e in rd {
                match e {
                    Ok(e) => files.push(e.path()),
                    Err(e) => out.push(fatal(format!("{}: cannot read: {e}", kdir.display()))),
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => out.push(fatal(format!("{}: cannot read: {e}", kdir.display()))),
    }
    // bootc only reads *.toml
    for p in files.into_iter().filter(|p| p.extension().is_some_and(|x| x == "toml")) {
        match std::fs::read_to_string(&p)
            .map_err(|e| format!("cannot read: {e}"))
            .and_then(|t| parse_kargs_toml(&t, std::env::consts::ARCH).map_err(|e| format!("invalid TOML: {e}")))
        {
            Ok(k) => out.extend(check_kargs(&k, &exists).into_iter().map(|m| fatal(format!("{}: {m}", p.display())))),
            Err(e) => out.push(fatal(format!("{}: {e}", p.display()))),
        }
    }

    // Staged /etc is merged again at finalize, so check every source.
    let mut seen = HashSet::new();
    let extra = extra_etc.iter().map(|d| d.join("fstab"));
    for p in [deploy.join("etc/fstab"), PathBuf::from(crate::paths::abs("/etc/fstab")), deploy.join("usr/etc/fstab")].into_iter().chain(extra) {
        // Missing is fine, unreadable is fatal.
        let msgs = match crate::sys::read_or_empty(&p.to_string_lossy()) {
            Ok(t) => check_fstab(&t, &exists).into_iter().map(|m| format!("{}: {m}", p.display())).collect(),
            Err(e) => vec![e],
        };
        out.extend(msgs.into_iter().filter(|m| seen.insert(m.clone())).map(fatal));
    }

    out.extend(check_tools(deploy, tools));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A temp file removed on drop, even if the test fails.
    struct Tmp(PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    impl std::ops::Deref for Tmp {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }
    impl AsRef<Path> for Tmp {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    fn tools(t: &str) -> Vec<String> {
        vec![t.to_string()]
    }

    fn check_tool(deploy: &Path, tool: &str) -> Option<Finding> {
        check_tools(deploy, &tools(tool))
    }

    fn tmp(name: &str, data: &[u8]) -> Tmp {
        let p = std::env::temp_dir().join(format!("bg-{name}-{}", std::process::id()));
        File::create(&p).unwrap().write_all(data).unwrap();
        Tmp(p)
    }

    fn pe(raw: u32, ptr: u32) -> Vec<u8> {
        let mut h = vec![0u8; 0x400];
        h[..2].copy_from_slice(b"MZ");
        h[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        h[0x80..0x84].copy_from_slice(b"PE\0\0");
        h[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
        h[0x94..0x96].copy_from_slice(&0xf0u16.to_le_bytes());
        h[0x98..0x9a].copy_from_slice(&0x20bu16.to_le_bytes());
        let s = 0x80 + 24 + 0xf0;
        h[s + 16..s + 20].copy_from_slice(&raw.to_le_bytes());
        h[s + 20..s + 24].copy_from_slice(&ptr.to_le_bytes());
        h
    }

    fn cpio_entry(name: &str, data: &[u8], nsz: usize) -> Vec<u8> {
        cpio_mode(name, data, nsz, 0o100755)
    }

    fn cpio_mode(name: &str, data: &[u8], nsz: usize, mode: u32) -> Vec<u8> {
        let mut v = format!(
            "070701{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
            0,
            mode,
            0,
            0,
            1,
            0,
            data.len(),
            0,
            0,
            0,
            0,
            nsz,
            0
        )
        .into_bytes();
        v.extend_from_slice(name.as_bytes());
        v.push(0);
        while v.len() % 4 != 0 {
            v.push(0);
        }
        v.extend_from_slice(data);
        while v.len() % 4 != 0 {
            v.push(0);
        }
        v
    }

    fn cpio(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut b: Vec<u8> = entries.iter().flat_map(|(n, d)| cpio_entry(n, d, n.len() + 1)).collect();
        b.extend(cpio_entry("TRAILER!!!", b"", 11));
        b
    }

    #[test]
    fn kernel_pe_ok_truncated_and_garbage() {
        let h = pe(1000, 0x400);
        assert!(check_kernel(&h, 0x400 + 1000).is_ok());
        assert!(check_kernel(&h, 0x400 + 999).unwrap_err().contains("truncated"));
        assert!(check_kernel(&[0xAB; 4096], 4096).unwrap_err().contains("bad magic"));
        assert!(check_kernel(b"MZ", 2).is_err());
        let mut none = pe(1000, 0x400);
        none[0x86..0x88].copy_from_slice(&0u16.to_le_bytes());
        assert!(check_kernel(&none, 4096).unwrap_err().contains("no sections"));
        let mut pe32 = pe(1000, 0x400);
        pe32[0x98..0x9a].copy_from_slice(&0x10bu16.to_le_bytes());
        assert!(check_kernel(&pe32, 4096).unwrap_err().contains("PE32+"));
    }

    #[test]
    fn kernel_zboot_payload_truncation() {
        let mut h = pe(100, 0x400);
        h[4..8].copy_from_slice(b"zimg");
        h[8..12].copy_from_slice(&0x400u32.to_le_bytes());
        h[12..16].copy_from_slice(&5000u32.to_le_bytes());
        assert!(check_kernel(&h, 0x400 + 5000).is_ok());
        assert!(check_kernel(&h, 0x400 + 4000).unwrap_err().contains("truncated"));
    }

    #[test]
    fn kernel_bzimage() {
        let mut h = vec![0u8; 0x400];
        h[0x202..0x206].copy_from_slice(b"HdrS");
        h[0x1f1] = 3;
        h[0x1f4..0x1f8].copy_from_slice(&100u32.to_le_bytes());
        let need = 4 * 512 + 100 * 16;
        assert!(check_kernel(&h, need).is_ok());
        assert!(check_kernel(&h, need - 1).is_err());
    }

    #[test]
    fn kernel_raw_arm64() {
        let mut h = vec![0u8; 64];
        h[16..24].copy_from_slice(&(1u64 << 25).to_le_bytes());
        h[56..60].copy_from_slice(b"ARM\x64");
        assert!(check_kernel(&h, 64).is_ok(), "image_size is not a file length");
        assert!(check_kernel(&h[..60], 60).unwrap_err().contains("truncated"));
    }

    #[test]
    fn compression_magic() {
        assert_eq!(detect_compression(&[0x28, 0xB5, 0x2F, 0xFD, 0]).unwrap().0, "zstd");
        assert_eq!(detect_compression(&[0x1f, 0x8b, 8]).unwrap().0, "gzip");
        assert!(detect_compression(&[1, 2, 3, 4, 5, 6]).is_none());
        assert!(detect_compression(b"070701").is_none());
    }

    #[test]
    fn early_cpio_is_skipped() {
        let mut blob = cpio(&[("kernel/x86/microcode/a.bin", b"MICROCODE")]);
        let early = blob.len() as u64;
        blob.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD, 1, 2, 3, 4]);
        blob.resize(4096, 0);
        let p = tmp("early", &blob);
        let f = File::open(&p).unwrap();
        assert_eq!(initramfs_payload_offset(&f, 4096).unwrap(), (early, false));
    }

    #[test]
    fn plain_cpio_needs_an_executable_init() {
        let with = |name: &str, mode: u32| {
            let mut b = cpio_mode(name, b"#!/bin/sh", name.len() + 1, mode);
            b.extend(cpio_entry("TRAILER!!!", b"", 11));
            b.resize(2048, 0);
            tmp(&format!("plain-{mode:o}-{}", name.len()), &b)
        };
        let cases = [
            ("init", 0o100755, true),
            ("init", 0o120777, true), // symlink, as in systemd initrds
            ("init", 0o100644, false),
            ("init", 0o040755, false),
            ("kernel/x86/microcode/a.bin", 0o100755, false),
        ];
        for (name, mode, ok) in cases {
            let r = check_initramfs(&with(name, mode));
            assert_eq!(r.is_empty(), ok, "{name} {mode:o}: {r:?}");
            assert!(ok || r.iter().any(|f| f.fatal && f.msg.contains("no executable init")), "{r:?}");
        }
    }

    #[test]
    fn cpio_crc_checksum_and_trailer_bounds() {
        let data = [b'x'; 1100];
        let crc = |chk: u32| {
            let mut e = cpio_entry("init", &data, 5);
            e[..6].copy_from_slice(b"070702");
            e[102..110].copy_from_slice(format!("{chk:08x}").as_bytes());
            e.extend(cpio_entry("TRAILER!!!", b"", 11));
            e
        };
        let sum = 1100 * u32::from(b'x');
        let mut big_trailer = cpio(&[("init", &data)]);
        let t = cpio_entry("init", &data, 5).len();
        big_trailer[t + 54..t + 62].copy_from_slice(b"00010000");
        let no_trailer = cpio_entry("init", &data, 5);
        let files = [tmp("crc-ok", &crc(sum)), tmp("crc-bad", &crc(sum + 1)), tmp("bigtrailer", &big_trailer), tmp("notrailer", &no_trailer)];
        assert!(check_initramfs(&files[0]).is_empty());
        for (p, why) in files[1..].iter().zip(["checksum mismatch", "past end", "without a trailer"]) {
            let r = check_initramfs(p);
            assert!(r.iter().any(|f| f.fatal && f.msg.contains("damaged") && f.msg.contains(why)), "{why}: {r:?}");
        }
    }

    #[test]
    fn cpio_name_must_be_nul_terminated() {
        // "initX" with namesize 5 would read as "init" if the last byte were dropped unchecked
        let mut blob = cpio_entry("initX", b"#!/bin/sh", 5);
        blob.extend(cpio_entry("TRAILER!!!", b"", 11));
        blob.resize(2048, 0);
        let r = check_initramfs(&tmp("nonul", &blob));
        assert!(r.iter().any(|f| f.fatal && f.msg.contains("NUL")), "{r:?}");
    }

    #[test]
    fn oversized_cpio_name_is_rejected_without_allocating() {
        let mut blob = cpio_entry("x", b"", 0xffff_ffff);
        blob.resize(4096, 0);
        let p = tmp("bigname", &blob);
        let r = check_initramfs(&p);
        assert!(r.iter().any(|f| f.fatal && f.msg.contains("name size")), "{r:?}");
    }

    #[test]
    fn garbage_initramfs_rejected() {
        let p = tmp("garbage", &vec![0xA7u8; 8192]);
        assert!(check_initramfs(&p).iter().any(|f| f.fatal && f.msg.contains("magic")));
    }

    /// `data` compressed by `prog`.
    fn pack(prog: &str, data: &[u8]) -> Vec<u8> {
        let t = tmp(&format!("pack-{prog}-{:?}", std::thread::current().id()), data);
        let args: &[&str] = if prog == "lz4" { &["-qlc"] } else { &["-qc"] };
        let o = Command::new(prog).args(args).stdin(File::open(&t).unwrap()).output().unwrap_or_else(|e| panic!("{prog}: {e}"));
        assert!(o.status.success() && !o.stdout.is_empty(), "{prog}: {o:?}");
        o.stdout
    }

    /// A cpio of `n` bytes that do not compress to almost nothing.
    fn noise_cpio(name: &str, n: usize) -> Vec<u8> {
        let mut x = 1u32;
        let noise = std::iter::repeat_with(|| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 26) as u8
        });
        cpio(&[(name, &noise.take(n).collect::<Vec<u8>>())])
    }

    fn check_bytes(name: &str, data: &[u8]) -> Vec<Finding> {
        check_initramfs(&tmp(&format!("parts-{name}"), data))
    }

    fn padded(mut v: Vec<u8>, to: usize) -> Vec<u8> {
        v.resize(v.len().next_multiple_of(to), 0);
        v
    }

    fn rejected(r: &[Finding], why: &str) -> bool {
        r.iter().any(|f| f.fatal && f.msg.contains(why))
    }

    #[test]
    fn archives_may_follow_a_compressed_one() {
        let (early, tail) = (cpio(&[("kernel/x86/microcode/a.bin", b"MICROCODE")]), noise_cpio("random", 600));
        for prog in ["zstd", "gzip", "xz", "bzip2", "lz4"] {
            let main = [early.clone(), pack(prog, &noise_cpio("init", 200_000))].concat();
            assert!(check_bytes(prog, &main).is_empty(), "{prog} alone");
            assert!(check_bytes(prog, &padded(main.clone(), 4096)).is_empty(), "{prog} + padding");
            // An lz4 stream needs a zero word after it.
            let main = if prog == "lz4" { [&main[..], &[0; 4]].concat() } else { main };
            for (what, next) in [("gzip", pack("gzip", &tail)), ("zstd", pack("zstd", &tail)), ("xz", pack("xz", &tail))] {
                let r = check_bytes(prog, &[&main[..], &next].concat());
                assert!(r.is_empty(), "{prog} + {what}: {r:?}");
            }
            let r = check_bytes(prog, &[padded(main.clone(), 512), tail.clone(), pack("gzip", &tail)].concat());
            assert!(r.is_empty(), "{prog} + padding + cpio + gzip: {r:?}");
        }
    }

    #[test]
    fn damage_in_any_archive_is_fatal() {
        let tail = noise_cpio("random", 600);
        for (a, b) in [("zstd", "gzip"), ("gzip", "zstd"), ("xz", "bzip2"), ("bzip2", "xz")] {
            let (first, second) = (pack(a, &noise_cpio("init", 200_000)), pack(b, &tail));
            let why = |p: &str| format!("({p}) failed its integrity test");
            let flip = |v: &[u8]| {
                let mut v = v.to_vec();
                let mid = v.len() / 2;
                v[mid] ^= 0x10;
                v
            };
            let name = format!("damage-{a}");
            assert!(check_bytes(&name, &[&first[..], &second].concat()).is_empty(), "{a} + {b}");
            let r = check_bytes(&name, &[flip(&first), second.clone()].concat());
            assert!(rejected(&r, &why(a)), "{a} flipped: {r:?}");
            let r = check_bytes(&name, &[first.clone(), flip(&second)].concat());
            assert!(rejected(&r, &why(b)), "{b} flipped: {r:?}");
            for cut in [1, 5, second.len() / 2] {
                let r = check_bytes(&name, &[&first[..], &second[..second.len() - cut]].concat());
                assert!(rejected(&r, &why(b)), "{b} cut by {cut}: {r:?}");
                let r = check_bytes(&name, &first[..first.len() - cut]);
                assert!(rejected(&r, &why(a)), "{a} cut by {cut}: {r:?}");
                let r = check_bytes(&name, &[&first[..first.len() - cut], &second].concat());
                assert!(r.iter().any(|f| f.fatal), "{a} cut by {cut} + {b}: {r:?}");
            }
        }
        // A cut or misaligned plain cpio after a compressed archive.
        let first = padded(pack("zstd", &noise_cpio("init", 200_000)), 4);
        let r = check_bytes("damage-cpio", &[&first[..], &tail[..tail.len() - 200]].concat());
        assert!(rejected(&r, "cpio is damaged"), "{r:?}");
        let r = check_bytes("damage-cpio", &[&first[..], &[0], &tail].concat());
        assert!(rejected(&r, "misaligned"), "{r:?}");
    }

    #[test]
    fn unknown_trailing_data_is_fatal() {
        for prog in ["zstd", "gzip", "xz", "bzip2", "lz4"] {
            let mut main = padded(pack(prog, &noise_cpio("init", 200_000)), 4);
            main.extend([0; 4]);
            for junk in [&b"BX"[..], b"junk", &[0xA7; 700]] {
                let r = check_bytes(&format!("junk-{prog}"), &[&main[..], junk].concat());
                assert!(rejected(&r, "magic"), "{prog} + {junk:?}: {r:?}");
            }
        }
    }

    #[test]
    fn partnroff_roots_are_not_checked() {
        assert_eq!(spec_to_dev("PARTUUID=ab-cd").as_deref(), Some("/dev/disk/by-partuuid/ab-cd"));
        assert_eq!(spec_to_dev("PARTUUID=ab-cd/PARTNROFF=1"), None);
        assert!(check_kargs(&["root=PARTUUID=ab-cd/PARTNROFF=1".into()], &|_| false).is_empty());
    }

    #[test]
    fn kargs_toml_is_parsed_structurally() {
        let t = "# kargs = [\"root=UUID=comment\"]\nkargs = [\"quiet\", 'root=UUID=dead-beef', \"x=\\\"y\\\"\"]\n";
        let k = parse_kargs_toml(t, "aarch64").unwrap();
        assert_eq!(k, vec!["quiet", "root=UUID=dead-beef", "x=\"y\""]);
        assert_eq!(check_kargs(&k, &|_| false).len(), 1);
        assert!(check_kargs(&k, &|_| true).is_empty());
        assert!(check_kargs(&["root=live:http://x".into()], &|_| false).is_empty());
        let multi = "kargs = [\n \"a\",\n \"b\"\n]\nmatch-architectures = [\"x86_64\"]\n";
        assert_eq!(parse_kargs_toml(multi, "x86_64").unwrap(), vec!["a", "b"]);
        assert!(parse_kargs_toml(multi, "aarch64").unwrap().is_empty());
        assert!(parse_kargs_toml("kargs = [", "x86_64").is_err());
    }

    #[test]
    fn only_toml_files_in_kargs_d_are_parsed() {
        let d = std::env::temp_dir().join(format!("bg-kargs-{}", std::process::id()));
        let k = d.join("usr/lib/bootc/kargs.d");
        std::fs::create_dir_all(&k).unwrap();
        std::fs::write(k.join("README"), "not [ toml").unwrap();
        std::fs::write(k.join("10-bad.toml"), "kargs = [").unwrap();
        std::fs::write(k.join("20-binary.toml"), [0xff, 0xfe]).unwrap();
        let msgs: Vec<_> = run(&d, &tools("/usr/bin/t"), &[]).into_iter().map(|f| f.msg).collect();
        assert!(!msgs.iter().any(|m| m.contains("README")), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.contains("10-bad.toml") && m.contains("invalid TOML")), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.contains("20-binary.toml") && m.contains("cannot read")), "{msgs:?}");
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn unreadable_kargs_dir_is_fatal_but_a_missing_one_is_not() {
        let d = std::env::temp_dir().join(format!("bg-kdir-{}", std::process::id()));
        std::fs::create_dir_all(d.join("usr/lib/bootc")).unwrap();
        let bad = |d: &Path| run(d, &tools("/usr/bin/t"), &[]).into_iter().filter(|f| f.msg.contains("kargs.d: cannot read")).count();
        assert_eq!(bad(&d), 0, "missing");
        // Not a directory.
        std::fs::write(d.join("usr/lib/bootc/kargs.d"), "x").unwrap();
        assert_eq!(bad(&d), 1, "not a directory");
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn fstab_rules() {
        let t = "UUID=1111 /gbtest xfs defaults 0 0\nUUID=2222 /ok xfs defaults,nofail 0 0\n\
                 //srv/share /mnt cifs defaults 0 0\n/dev/nope /x ext4 defaults 0 0\nUUID=3333 /y xfs noauto 0 0\n\
                 # UUID=4444 / xfs defaults\ntmpfs /tmp tmpfs defaults 0 0\n";
        let errs = check_fstab(t, &|_| false);
        assert_eq!(errs.len(), 2, "{errs:?}");
        assert!(errs[0].contains("1111"));
        assert!(check_fstab(t, &|_| true).is_empty());
    }

    #[test]
    fn tool_symlinks_resolve_inside_the_deployment() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let d = std::env::temp_dir().join(format!("bg-toollink-{}", std::process::id()));
        std::fs::create_dir_all(d.join("usr/bin")).unwrap();
        std::fs::write(d.join("usr/bin/real"), "x").unwrap();
        std::fs::set_permissions(d.join("usr/bin/real"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let exe = std::env::current_exe().unwrap();
        for (name, target, ok) in [
            ("rel", "real", true),
            ("abs", "/usr/bin/real", true),
            ("host", exe.to_str().unwrap(), false),
            ("dangling", "missing", false),
            ("loop", "loop", false),
        ] {
            symlink(target, d.join("usr/bin").join(name)).unwrap();
            let found = check_tool(&d, &format!("/usr/bin/{name}")).is_none();
            assert_eq!(found, ok, "{name} -> {target}");
        }
        symlink("/usr/bin", d.join("lib")).unwrap();
        assert!(check_tool(&d, "/lib/real").is_none());
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn unreadable_fstab_is_fatal_but_a_missing_one_is_not() {
        let d = std::env::temp_dir().join(format!("bg-fstab-{}", std::process::id()));
        std::fs::create_dir_all(d.join("etc")).unwrap();
        let fstab = d.join("etc/fstab");
        let bad = |d: &Path| run(d, &tools("/usr/bin/t"), &[]).into_iter().filter(|f| f.msg.contains("cannot read")).count();
        assert_eq!(bad(&d), 0, "missing fstab");
        std::fs::write(&fstab, [0xff, 0xfe]).unwrap();
        assert_eq!(bad(&d), 1, "invalid UTF-8");
        std::fs::remove_file(&fstab).unwrap();
        std::fs::create_dir(&fstab).unwrap();
        assert_eq!(bad(&d), 1, "directory");
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn tool_must_be_an_executable_file() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("bg-tool-{}", std::process::id()));
        std::fs::create_dir_all(d.join("usr/bin")).unwrap();
        let tool = "/usr/bin/t";
        assert!(check_tool(&d, tool).is_some());
        std::fs::write(d.join("usr/bin/t"), "x").unwrap();
        assert!(check_tool(&d, tool).is_some());
        std::fs::set_permissions(d.join("usr/bin/t"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(check_tool(&d, tool).is_none());
        std::fs::create_dir_all(d.join("usr/bin/dir")).unwrap();
        assert!(check_tool(&d, "/usr/bin/dir").is_some());
        std::fs::remove_dir_all(d).ok();
    }

    /// The layout of /usr/bin in an image that keeps the former name as a symlink:
    /// the former binary's preflight and ours must both accept it.
    #[test]
    fn symlink_under_the_former_name_satisfies_the_former_binarys_check() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let d = std::env::temp_dir().join(format!("bg-former-link-{}", std::process::id()));
        std::fs::create_dir_all(d.join("usr/bin")).unwrap();
        std::fs::write(d.join("usr/bin/bootguard"), "x").unwrap();
        std::fs::set_permissions(d.join("usr/bin/bootguard"), std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink("bootguard", d.join("usr/bin/agenticlinux-bootguard")).unwrap();
        // What the former binary asked for: one path, resolved inside the image.
        assert!(check_tool(&d, "/usr/bin/agenticlinux-bootguard").is_none());
        assert!(check_tool(&d, "/usr/bin/bootguard").is_none());
        std::fs::remove_dir_all(d).ok();
    }

    #[test]
    fn tool_may_carry_either_name_when_a_former_name_is_configured() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("bg-either-{}", std::process::id()));
        std::fs::create_dir_all(d.join("usr/bin")).unwrap();
        let exec = |name: &str| {
            std::fs::write(d.join("usr/bin").join(name), "x").unwrap();
            std::fs::set_permissions(d.join("usr/bin").join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let ours = ["/usr/bin/bootguard".to_string()];
        let both = ["/usr/bin/bootguard".to_string(), "/usr/bin/old-name".to_string()];
        let missing = check_tools(&d, &both).expect("neither name present is fatal");
        assert!(missing.fatal && missing.msg.contains("/usr/bin/bootguard or /usr/bin/old-name"), "{}", missing.msg);
        assert!(check_tools(&d, &ours).is_some());
        exec("old-name");
        assert!(check_tools(&d, &both).is_none(), "an older image with only the former name is accepted");
        assert!(check_tools(&d, &ours).is_some(), "without a former name it is not");
        exec("bootguard");
        assert!(check_tools(&d, &both).is_none() && check_tools(&d, &ours).is_none());
        std::fs::remove_file(d.join("usr/bin/old-name")).unwrap();
        assert!(check_tools(&d, &both).is_none());
        std::fs::set_permissions(d.join("usr/bin/bootguard"), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(check_tools(&d, &both).is_some(), "a non-executable file does not count");
        std::fs::remove_dir_all(d).ok();
    }
}
