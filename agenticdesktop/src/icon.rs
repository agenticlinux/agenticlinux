//! The icons, drawn pixel by pixel so nothing binary lives in git: the AgenticLinux robot (the logo,
//! `agenticlinux-logo.svg`, redrawn here from its shapes), and in the tray a dot in the state's colour.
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

/// Sizes of the application icon: Linux hicolor, macOS iconset, Windows .ico
/// and the MSIX logos (44, 50, 150).
pub const APP_SIZES: [u32; 13] = [16, 22, 24, 32, 44, 48, 50, 64, 128, 150, 256, 512, 1024];

pub const TRAY_SIZES: [u32; 2] = [32, 64];

/// A colour with alpha (straight), 0 to 1 per channel.
type Rgba = [f32; 4];

const INK: [f32; 3] = [0x2b as f32, 0x2f as f32, 0x4a as f32];
const SCREEN: [f32; 3] = [0x1b as f32, 0x1e as f32, 0x38 as f32];
const EYE: [f32; 3] = [0x7c as f32, 0xf2 as f32, 0xe8 as f32];
const BLUSH: [f32; 3] = [0xff as f32, 0x8f as f32, 0xab as f32];

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [0, 1, 2].map(|i| f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t)
}

fn in_rrect(x: f32, y: f32, (x0, y0, w, h, r): (f32, f32, f32, f32, f32)) -> bool {
    let (dx, dy) = (
        ((x - x0 - w / 2.0).abs() - (w / 2.0 - r)).max(0.0),
        ((y - y0 - h / 2.0).abs() - (h / 2.0 - r)).max(0.0),
    );
    x >= x0 && x <= x0 + w && y >= y0 && y <= y0 + h && dx * dx + dy * dy <= r * r
}

fn dist(x: f32, y: f32, cx: f32, cy: f32) -> f32 {
    ((x - cx).powi(2) + (y - cy).powi(2)).sqrt()
}

/// Distance from the point to the logo's smile: the quadratic curve M100 164 Q128 186 156 164.
fn smile_distance(x: f32, y: f32) -> f32 {
    const STEPS: u32 = 24;
    let at = |t: f32| {
        let u = 1.0 - t;
        (
            u * u * 100.0 + 2.0 * u * t * 128.0 + t * t * 156.0,
            u * u * 164.0 + 2.0 * u * t * 186.0 + t * t * 164.0,
        )
    };
    (0..STEPS)
        .map(|i| {
            let (a, b) = (
                at(i as f32 / STEPS as f32),
                at((i + 1) as f32 / STEPS as f32),
            );
            let (abx, aby) = (b.0 - a.0, b.1 - a.1);
            let t = (((x - a.0) * abx + (y - a.1) * aby) / (abx * abx + aby * aby)).clamp(0.0, 1.0);
            dist(x, y, a.0 + t * abx, a.1 + t * aby)
        })
        .fold(f32::MAX, f32::min)
}

/// The logo's colour at a point of its 256 x 256 canvas, painted in the SVG's order; `None` where nothing is.
fn robot(x: f32, y: f32) -> Option<Rgba> {
    let mut out: Option<Rgba> = None;
    let mut paint = |c: [f32; 3], a: f32| {
        out = Some(match out {
            None => [c[0], c[1], c[2], a],
            Some(o) => {
                let alpha = a + o[3] * (1.0 - a);
                let [r, g, b] = [0, 1, 2].map(|i| (c[i] * a + o[i] * o[3] * (1.0 - a)) / alpha);
                [r, g, b, alpha]
            }
        });
    };
    if in_rrect(x, y, (122.0, 26.0, 12.0, 34.0, 6.0)) {
        paint(INK, 1.0);
    }
    let glow = dist(x, y, 128.0, 24.0) / 13.0;
    if glow <= 1.0 {
        paint(mix([0xff, 0xd0, 0x6b], [0xff, 0xb3, 0x47], glow), 1.0);
    }
    if in_rrect(x, y, (10.0, 112.0, 20.0, 56.0, 10.0))
        || in_rrect(x, y, (226.0, 112.0, 20.0, 56.0, 10.0))
    {
        paint(INK, 1.0);
    }
    if in_rrect(x, y, (26.0, 56.0, 204.0, 172.0, 48.0)) {
        paint(
            mix(
                [0x7c, 0x6c, 0xf8],
                [0x2b, 0xc4, 0xd9],
                ((x - 26.0) / 204.0 + (y - 56.0) / 172.0) / 2.0,
            ),
            1.0,
        );
    }
    if in_rrect(x, y, (50.0, 82.0, 156.0, 120.0, 32.0)) {
        paint(SCREEN, 1.0);
    }
    for cx in [98.0, 158.0] {
        if dist(x, y, cx, 130.0) <= 17.0 {
            paint(EYE, 1.0);
        }
        if dist(x, y, cx + 6.0, 124.0) <= 5.5 {
            paint([255.0; 3], 1.0);
        }
    }
    if smile_distance(x, y) <= 4.5 {
        paint(EYE, 1.0);
    }
    for cx in [72.0, 184.0] {
        if dist(x, y, cx, 158.0) <= 7.0 {
            paint(BLUSH, 0.85);
        }
    }
    out
}

/// What the tray adds to the robot: a dot in the state's colour in the lower right corner, on a white ring.
fn badge(x: f32, y: f32, colour: [f32; 3]) -> Option<Rgba> {
    let d = dist(x, y, 206.0, 212.0);
    (d <= 46.0).then(|| {
        if d <= 34.0 {
            [colour[0], colour[1], colour[2], 1.0]
        } else {
            [255.0, 255.0, 255.0, 1.0]
        }
    })
}

/// RGBA pixels (straight alpha) of a `size` px icon, 4x4 supersampled (2x2 from 512 px up).
fn render(size: u32, dot: Option<[f32; 3]>) -> Vec<u8> {
    let ss = if size >= 512 { 2 } else { 4 };
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            let (mut a, mut rgb) = (0.0f32, [0.0f32; 3]);
            for sy in 0..ss {
                for sx in 0..ss {
                    // The logo's drawing is 256 wide and its content 11 to 228 high: centred in the square.
                    let x = (px * ss + sx) as f32 / (size * ss) as f32 * 256.0;
                    let y = (py * ss + sy) as f32 / (size * ss) as f32 * 256.0 - 8.0;
                    let Some(c) = dot.and_then(|c| badge(x, y, c)).or_else(|| robot(x, y)) else {
                        continue;
                    };
                    a += c[3];
                    for i in 0..3 {
                        rgb[i] += c[i] * c[3];
                    }
                }
            }
            let n = (ss * ss) as f32;
            for c in rgb {
                out.push(if a > 0.0 { (c / a).round() as u8 } else { 0 });
            }
            out.push((a / n * 255.0).round() as u8);
        }
    }
    out
}

pub fn state_rgba(state: IconState, size: u32) -> Vec<u8> {
    render(size, Some(state.colour()))
}

pub fn app_rgba(size: u32) -> Vec<u8> {
    render(size, None)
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

    fn pixel(rgba: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * size + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    }

    #[test]
    fn the_app_icon_is_the_robot() {
        let rgba = app_rgba(256);
        assert_eq!(pixel(&rgba, 256, 0, 0)[3], 0, "corners are transparent");
        // The screen face, an eye and the antenna's ball.
        assert_eq!(pixel(&rgba, 256, 70, 100), [0x1b, 0x1e, 0x38, 255]);
        assert_eq!(pixel(&rgba, 256, 98, 146), [0x7c, 0xf2, 0xe8, 255]);
        let ball = pixel(&rgba, 256, 128, 32);
        assert!(ball[0] == 255 && ball[3] == 255, "{ball:?}");
        // The head's gradient runs from violet to cyan.
        assert!(pixel(&rgba, 256, 40, 80)[0] > pixel(&rgba, 256, 215, 215)[0]);
    }

    #[test]
    fn the_tray_icon_is_the_robot_with_a_dot_in_the_states_colour() {
        for state in IconState::ALL {
            let rgba = state_rgba(state, 64);
            assert_eq!(rgba.len(), 64 * 64 * 4);
            assert_eq!(rgba[3], 0, "corners are transparent");
            let [r, g, b, a] = pixel(&rgba, 64, 51, 55);
            assert_eq!(a, 255);
            assert_eq!([r, g, b].map(f32::from), state.colour(), "{state:?}");
            assert_eq!(
                pixel(&rgba, 64, 24, 24),
                pixel(&app_rgba(64), 64, 24, 24),
                "the face is the same"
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
