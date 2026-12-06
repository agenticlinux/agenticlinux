//! The icons, drawn pixel by pixel so nothing binary lives in git: a rounded square in the state's colour with a white `>_`.
//! `agenticdesktop --write-icons <dir>` writes PNGs of every size packaging needs.

use crate::model::State;
use std::path::Path;

/// What the tray icon shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconState {
    /// Working towards Ready: pulling, starting, staging, configuring, shutting down.
    Busy,
    Ready,
    Stopped,
    Error,
}

impl IconState {
    pub const ALL: [IconState; 4] = [
        IconState::Busy,
        IconState::Ready,
        IconState::Stopped,
        IconState::Error,
    ];

    pub fn of(state: &State) -> Self {
        match state {
            State::Ready => IconState::Ready,
            State::Stopped => IconState::Stopped,
            State::Error(_) => IconState::Error,
            _ => IconState::Busy,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            IconState::Busy => "starting",
            IconState::Ready => "ready",
            IconState::Stopped => "stopped",
            IconState::Error => "error",
        }
    }

    fn colour(self) -> [f32; 3] {
        let rgb: [u8; 3] = match self {
            IconState::Busy => [0xd2, 0x99, 0x22],
            IconState::Ready => [0x2e, 0xa4, 0x4f],
            IconState::Stopped => [0x6e, 0x77, 0x81],
            IconState::Error => [0xd1, 0x24, 0x2f],
        };
        rgb.map(f32::from)
    }
}

/// The colour of the application icon: indigo, not a state.
const APP: [f32; 3] = [0x3b as f32, 0x4f as f32, 0xc9 as f32];

/// Sizes of the application icon: Linux hicolor, macOS iconset, Windows .ico
/// and the MSIX logos (44, 50, 150).
pub const APP_SIZES: [u32; 13] = [16, 22, 24, 32, 44, 48, 50, 64, 128, 150, 256, 512, 1024];

pub const TRAY_SIZES: [u32; 2] = [32, 64];

fn dist_to_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (abx, aby) = (b.0 - a.0, b.1 - a.1);
    let (apx, apy) = (p.0 - a.0, p.1 - a.1);
    let t = ((apx * abx + apy * aby) / (abx * abx + aby * aby)).clamp(0.0, 1.0);
    let (cx, cy) = (a.0 + t * abx, a.1 + t * aby);
    ((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt()
}

/// Whether the point (unit square) is inside the rounded square.
fn in_tile(x: f32, y: f32) -> bool {
    let (margin, radius) = (0.04f32, 0.22f32);
    let (cx, cy) = ((x - 0.5).abs(), (y - 0.5).abs());
    let half = 0.5 - margin - radius;
    let (dx, dy) = ((cx - half).max(0.0), (cy - half).max(0.0));
    cx <= 0.5 - margin && cy <= 0.5 - margin && (dx * dx + dy * dy).sqrt() <= radius
}

/// Whether the point is on the white glyph: a chevron and an underscore.
fn on_glyph(x: f32, y: f32) -> bool {
    let half = 0.058;
    let p = (x, y);
    dist_to_segment(p, (0.29, 0.33), (0.48, 0.50)) <= half
        || dist_to_segment(p, (0.48, 0.50), (0.29, 0.67)) <= half
        || dist_to_segment(p, (0.55, 0.68), (0.72, 0.68)) <= half
}

/// RGBA pixels (straight alpha) of a `size` px icon, 4x4 supersampled.
pub fn render(colour: [f32; 3], size: u32) -> Vec<u8> {
    const SS: u32 = 4;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut a, mut rgb) = (0.0f32, [0.0f32; 3]);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (px * SS + sx) as f32 / (size * SS) as f32 + 0.5 / (size * SS) as f32;
                    let y = (py * SS + sy) as f32 / (size * SS) as f32 + 0.5 / (size * SS) as f32;
                    if !in_tile(x, y) {
                        continue;
                    }
                    let c = if on_glyph(x, y) { [255.0; 3] } else { colour };
                    a += 1.0;
                    for i in 0..3 {
                        rgb[i] += c[i];
                    }
                }
            }
            let n = (SS * SS) as f32;
            let alpha = a / n;
            for c in rgb {
                out.push(if a > 0.0 { (c / a).round() as u8 } else { 0 });
            }
            out.push((alpha * 255.0).round() as u8);
        }
    }
    out
}

pub fn state_rgba(state: IconState, size: u32) -> Vec<u8> {
    render(state.colour(), size)
}

pub fn app_rgba(size: u32) -> Vec<u8> {
    render(APP, size)
}

pub fn encode_png(rgba: &[u8], size: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, size, size);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().expect("PNG header");
    writer.write_image_data(rgba).expect("PNG data");
    writer.finish().expect("PNG end");
    out
}

/// Writes the application icon at every size as `agenticdesktop-<size>.png`
/// and the tray icons as `tray-<state>-<size>.png`; returns the file names.
pub fn write_icons(dir: &Path) -> std::io::Result<Vec<String>> {
    std::fs::create_dir_all(dir)?;
    let mut names = Vec::new();
    let mut put = |name: String, rgba: Vec<u8>, size: u32| -> std::io::Result<()> {
        std::fs::write(dir.join(&name), encode_png(&rgba, size))?;
        names.push(name);
        Ok(())
    };
    for size in APP_SIZES {
        put(format!("agenticdesktop-{size}.png"), app_rgba(size), size)?;
    }
    for state in IconState::ALL {
        for size in TRAY_SIZES {
            put(
                format!("tray-{}-{size}.png", state.name()),
                state_rgba(state, size),
                size,
            )?;
        }
    }
    Ok(names)
}

/// RGBA pixels, width and height of a PNG made by `encode_png`.
pub fn decode(png: &[u8]) -> (Vec<u8>, u32, u32) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .expect("PNG header");
    let mut rgba = vec![0; reader.output_buffer_size().expect("PNG size")];
    let info = reader.next_frame(&mut rgba).expect("PNG data");
    rgba.truncate(info.buffer_size());
    (rgba, info.width, info.height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_map_to_icons() {
        assert_eq!(IconState::of(&State::Ready), IconState::Ready);
        assert_eq!(IconState::of(&State::Pulling), IconState::Busy);
        assert_eq!(IconState::of(&State::Staging), IconState::Busy);
        assert_eq!(IconState::of(&State::ShuttingDown), IconState::Busy);
        assert_eq!(IconState::of(&State::Error("x".into())), IconState::Error);
        assert_eq!(IconState::of(&State::Stopped), IconState::Stopped);
    }

    #[test]
    fn the_icon_is_a_transparent_cornered_tile_with_a_glyph() {
        for state in IconState::ALL {
            let rgba = state_rgba(state, 64);
            assert_eq!(rgba.len(), 64 * 64 * 4);
            assert_eq!(rgba[3], 0, "corners are transparent");
            let centre = (32 * 64 + 20) * 4;
            assert_eq!(rgba[centre + 3], 255, "the tile is opaque");
            assert!(
                rgba.chunks(4)
                    .any(|p| p[..3] == [255, 255, 255] && p[3] == 255),
                "the glyph is white"
            );
        }
    }

    #[test]
    fn ready_and_not_ready_differ() {
        let ready = state_rgba(IconState::Ready, 32);
        for other in [IconState::Busy, IconState::Stopped, IconState::Error] {
            assert_ne!(ready, state_rgba(other, 32));
        }
    }

    #[test]
    fn png_round_trips() {
        let rgba = state_rgba(IconState::Ready, 32);
        let (back, w, h) = decode(&encode_png(&rgba, 32));
        assert_eq!((w, h), (32, 32));
        assert_eq!(back, rgba);
    }

    #[test]
    fn write_icons_writes_every_size_and_state() {
        let dir = crate::files::scratch("icons");
        let names = write_icons(&dir).unwrap();
        for size in [16, 32, 44, 50, 150, 512, 1024] {
            assert!(
                names.contains(&format!("agenticdesktop-{size}.png")),
                "{size}"
            );
        }
        assert!(names.contains(&"tray-ready-32.png".to_string()));
        assert!(names.contains(&"tray-error-64.png".to_string()));
        let (_, w, _) = decode(&std::fs::read(dir.join("agenticdesktop-1024.png")).unwrap());
        assert_eq!(w, 1024);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
