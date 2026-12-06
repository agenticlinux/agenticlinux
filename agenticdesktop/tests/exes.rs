//! The two Windows programs differ only in their PE subsystem: the command line
//! must be a console program (a terminal waits for it) and the tray a GUI
//! program (no console window). Reads the headers, so it needs no console.

const GUI: u16 = 2;
const CONSOLE: u16 = 3;

/// The Subsystem field of a PE file's optional header (same offset in PE32
/// and PE32+).
fn pe_subsystem(bytes: &[u8]) -> Result<u16, String> {
    let at = |off: usize, len: usize| {
        bytes
            .get(off..off + len)
            .ok_or_else(|| "truncated PE file".to_string())
    };
    if at(0, 2)? != b"MZ" {
        return Err("not an MZ file".into());
    }
    let pe = u32::from_le_bytes(at(0x3c, 4)?.try_into().unwrap()) as usize;
    if at(pe, 4)? != b"PE\0\0" {
        return Err("no PE signature".into());
    }
    // PE signature (4) + COFF header (20), then 68 bytes into the optional header.
    Ok(u16::from_le_bytes(at(pe + 24 + 68, 2)?.try_into().unwrap()))
}

#[cfg(windows)]
#[test]
fn the_command_line_is_a_console_program_and_the_tray_a_gui_program() {
    for (exe, want) in [
        (env!("CARGO_BIN_EXE_agenticdesktop"), CONSOLE),
        (env!("CARGO_BIN_EXE_agenticdesktop-tray"), GUI),
    ] {
        let bytes = std::fs::read(exe).unwrap();
        assert_eq!(pe_subsystem(&bytes), Ok(want), "{exe}");
    }
}

#[cfg(windows)]
#[test]
fn the_console_program_reports_its_version_to_a_pipe() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_agenticdesktop"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("agenticdesktop {}", env!("CARGO_PKG_VERSION"))
    );
}

fn header(subsystem: u16) -> Vec<u8> {
    let pe = 0x80usize;
    let mut b = vec![0u8; pe + 24 + 68 + 2];
    b[..2].copy_from_slice(b"MZ");
    b[0x3c..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
    b[pe..pe + 4].copy_from_slice(b"PE\0\0");
    b[pe + 24 + 68..].copy_from_slice(&subsystem.to_le_bytes());
    b
}

#[test]
fn the_subsystem_is_read_from_the_optional_header() {
    assert_eq!(pe_subsystem(&header(CONSOLE)), Ok(CONSOLE));
    assert_eq!(pe_subsystem(&header(GUI)), Ok(GUI));
}

#[test]
fn what_is_not_a_pe_file_is_an_error() {
    assert!(pe_subsystem(b"\x7fELF").is_err());
    assert!(pe_subsystem(&header(GUI)[..100]).is_err());
    let mut no_signature = header(GUI);
    no_signature[0x80] = b'X';
    assert!(pe_subsystem(&no_signature).is_err());
}
