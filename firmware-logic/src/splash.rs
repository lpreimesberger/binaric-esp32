//! The start screen, and what the kernel's other screens share with it. Painted into the copy of
//! the screen, so a test can do it on the PC.

use crate::shadow::{Area, Shadow};
use crate::BOARD;
use binaric_embed::FontStyle;

#[cfg(not(feature = "rlcd42"))]
mod look {
    use super::Rgb;
    pub const WIDTH: i64 = 240;
    pub const HEIGHT: i64 = 320;
    pub(crate) const INK: Rgb = (238, 242, 250);
    pub(crate) const DIM: Rgb = (138, 152, 180);
    pub(crate) const AMBER: Rgb = (255, 184, 60);
    pub(crate) const GREEN: Rgb = (64, 222, 140);
    pub(crate) const RED: Rgb = (255, 104, 96);
    pub(super) const WIRE: Rgb = (62, 78, 116);
    pub(super) const BLUE: Rgb = (104, 148, 255);
    pub(super) const TEAL: Rgb = (72, 206, 222);
    /// On top of an accent colour.
    pub(super) const DARK: Rgb = (14, 20, 38);
    pub(super) const SLOT: Rgb = (30, 32, 46);
    /// The middle of the picture, and of the text under it.
    pub(super) const PICTURE: (i32, i32) = (120, 46);
    pub(super) const TEXT_MID: i64 = 120;
    /// How far down the text moves.
    pub(super) const TEXT_DOWN: i64 = 0;
}

/// Only black and white, and no light of its own: dark on white is easiest to read.
#[cfg(feature = "rlcd42")]
mod look {
    use super::Rgb;
    pub const WIDTH: i64 = 400;
    pub const HEIGHT: i64 = 300;
    const BLACK: Rgb = (0, 0, 0);
    const WHITE: Rgb = (255, 255, 255);
    pub(crate) const INK: Rgb = BLACK;
    pub(crate) const DIM: Rgb = BLACK;
    pub(crate) const AMBER: Rgb = BLACK;
    pub(crate) const GREEN: Rgb = BLACK;
    pub(crate) const RED: Rgb = BLACK;
    pub(super) const WIRE: Rgb = BLACK;
    pub(super) const BLUE: Rgb = BLACK;
    pub(super) const TEAL: Rgb = BLACK;
    pub(super) const DARK: Rgb = WHITE;
    pub(super) const SLOT: Rgb = WHITE;
    /// Beside the text, not above it.
    pub(super) const PICTURE: (i32, i32) = (92, 94);
    pub(super) const TEXT_MID: i64 = 284;
    pub(super) const TEXT_DOWN: i64 = -92;
}

use look::*;
pub(crate) use look::{AMBER, DIM, GREEN, INK, RED};
pub use look::{HEIGHT, WIDTH};

/// Red, green and blue, 0..=255.
pub(crate) type Rgb = (i32, i32, i32);

/// "Binaric" in DejaVu Sans Bold, larger than the kernel's font goes. Two pixels a byte, the left
/// one in the high half, 0..=15; rows start at a byte. Made with ImageMagick:
/// `-background black -fill white -pointsize 48 label:Binaric -trim -depth 8`.
static WORD: &[u8; WORD_W.div_ceil(2) * WORD_H] = include_bytes!("wordmark.bin");
const WORD_W: usize = 181;
const WORD_H: usize = 38;

const MID: i32 = PICTURE.0;
const ROOT_Y: i32 = PICTURE.1;

/// `build`: version and git hash. Covers the whole screen.
pub fn paint(s: &mut Shadow, claimed: bool, build: &str, device_id: &[u8; 6]) {
    let (accent, status) = if claimed {
        (GREEN, "Claimed")
    } else {
        (AMBER, "Ready to be claimed")
    };
    ground(s, Some(accent));

    // An app: cells that hash up to one root. Without an owner, the root is an empty slot.
    const CELLS: [i32; 2] = [MID - 44, MID + 44];
    const LEAVES: [i32; 2] = [-24, 24];
    for x in CELLS {
        line(s, (MID, ROOT_Y), (x, ROOT_Y + 50), 3, WIRE);
        for dx in LEAVES {
            line(s, (x, ROOT_Y + 50), (x + dx, ROOT_Y + 90), 3, WIRE);
        }
    }
    for x in CELLS {
        rounded(s, (x - 13, ROOT_Y + 37, 26, 26), 7, BLUE);
        for dx in LEAVES {
            rounded(s, (x + dx - 8, ROOT_Y + 82, 16, 16), 5, TEAL);
        }
    }
    rounded(s, (MID - 22, ROOT_Y - 22, 44, 44), 12, accent);
    if claimed {
        line(s, (MID - 11, ROOT_Y), (MID - 3, ROOT_Y + 8), 4, DARK);
        line(s, (MID - 3, ROOT_Y + 8), (MID + 11, ROOT_Y - 8), 4, DARK);
    } else {
        rounded(s, (MID - 18, ROOT_Y - 18, 36, 36), 9, SLOT);
    }

    let left = TEXT_MID - WORD_W as i64 / 2;
    for (y, row) in WORD
        .as_chunks::<{ WORD_W.div_ceil(2) }>()
        .0
        .iter()
        .enumerate()
    {
        for x in 0..WORD_W {
            let alpha = if x % 2 == 0 {
                row[x / 2] >> 4
            } else {
                row[x / 2] & 15
            };
            s.blend(
                left + x as i64,
                TEXT_DOWN + 164 + y as i64,
                rgb565(INK),
                alpha,
            );
        }
    }
    rounded(
        s,
        (TEXT_MID as i32 - 102, TEXT_DOWN as i32 + 222, 204, 32),
        16,
        accent,
    );
    let mut line = |y, size_px, colour, line: &str| {
        text_at(s, (TEXT_MID, TEXT_DOWN + y), size_px, colour, line);
    };
    line(228, 16, DARK, status);
    line(272, 14, INK, build);
    let mut device = [b' '; 21];
    let (name, id) = device.split_at_mut(BOARD.len() + 2);
    name[..BOARD.len()].copy_from_slice(BOARD.as_bytes());
    let hex = |n: u8| b"0123456789abcdef"[usize::from(n)];
    for (to, byte) in id.as_chunks_mut::<2>().0.iter_mut().zip(device_id) {
        *to = [hex(byte >> 4), hex(byte & 15)];
    }
    let device = &device[..BOARD.len() + 14];
    line(294, 12, DIM, core::str::from_utf8(device).unwrap_or("?"));
}

/// One centred line. Smaller than `size_px` if it would not fit; 40 characters always do.
pub(crate) fn text(s: &mut Shadow, y: i64, size_px: i64, colour: Rgb, text: &str) {
    text_at(s, (WIDTH / 2, y), size_px, colour, text);
}

/// `text` around another middle than the screen's.
fn text_at(s: &mut Shadow, (mid, y): (i64, i64), size_px: i64, colour: Rgb, text: &str) {
    let room = 2 * mid.min(WIDTH - mid);
    let width = |px| (text.chars().count() as i64 * px * 602 + 500) / 1000;
    let size_px = [size_px, 18, 16, 14, 12, 10]
        .into_iter()
        .find(|&px| px <= size_px && width(px) <= room - 8)
        .unwrap_or(8);
    let style = FontStyle {
        font: 1,
        size_px,
        fg: rgb565(colour).into(),
        bg: -1,
    };
    s.text(mid - width(size_px) / 2, y, text, style);
}

/// The background: white paper.
#[cfg(feature = "rlcd42")]
pub(crate) fn ground(s: &mut Shadow, _glow: Option<Rgb>) {
    if let Some(all) = Area::clip(0, 0, WIDTH, HEIGHT) {
        s.fill(all, 0xFFFF);
    }
}

/// The background, with a glow around the root. The panel has too few shades for a gradient:
/// without the pattern of 4x4 pixels, its steps would show.
#[cfg(not(feature = "rlcd42"))]
pub(crate) fn ground(s: &mut Shadow, glow: Option<Rgb>) {
    const PATTERN: [[i32; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    const RADIUS2: i32 = 100 * 100;
    let all = Area {
        x0: 0,
        x1: WIDTH,
        y0: 0,
        y1: HEIGHT,
    };
    for y in 0..HEIGHT as i32 {
        let base = mix((20, 28, 54), (7, 10, 20), y, HEIGHT as i32);
        for (x, px) in (0..).zip(s.row(all, y.into())) {
            let near = RADIUS2 - (x - MID).pow(2) - (y - ROOT_Y).pow(2);
            let c = match glow {
                Some(glow) if near > 0 => mix(base, glow, near * near / RADIUS2, RADIUS2 * 4),
                _ => base,
            };
            let t = PATTERN[(y & 3) as usize][(x & 3) as usize];
            let c = (c.0 + t / 2, c.1 + t / 4, c.2 + t / 2);
            *px = rgb565(c).to_be_bytes();
        }
    }
}

/// `a` for `n` = 0, `b` for `n` = `d`.
#[cfg(not(feature = "rlcd42"))]
fn mix(a: Rgb, b: Rgb, n: i32, d: i32) -> Rgb {
    let f = |a, b| a + (b - a) * n / d;
    (f(a.0, b.0), f(a.1, b.1), f(a.2, b.2))
}

fn rgb565((r, g, b): Rgb) -> u16 {
    let c = |v: i32| v.clamp(0, 255) as u16;
    c(r) >> 3 << 11 | c(g) >> 2 << 5 | c(b) >> 3
}

/// Paints the part of `x0..x1`, `y0..y1` that is `inside`, with smooth edges: asks for 16 points
/// in every pixel, in eighths of a pixel.
fn shape(
    s: &mut Shadow,
    (x0, y0, x1, y1): (i32, i32, i32, i32),
    colour: Rgb,
    inside: impl Fn(i32, i32) -> bool,
) {
    let colour = rgb565(colour);
    for y in y0..y1 {
        for x in x0..x1 {
            let hits = (0..16)
                .filter(|i| inside(x * 8 + 1 + i % 4 * 2, y * 8 + 1 + i / 4 * 2))
                .count();
            s.blend(x.into(), y.into(), colour, (hits * 15 / 16) as u8);
        }
    }
}

/// A rectangle (x, y, width, height) whose corners have the radius `r`.
fn rounded(s: &mut Shadow, (x, y, w, h): (i32, i32, i32, i32), r: i32, colour: Rgb) {
    let past =
        |v: i32, from: i32, len: i32| ((from + r) * 8 - v).max(v - (from + len - r) * 8).max(0);
    shape(s, (x, y, x + w, y + h), colour, |px, py| {
        past(px, x, w).pow(2) + past(py, y, h).pow(2) <= (r * 8).pow(2)
    });
}

/// A line with round ends.
fn line(s: &mut Shadow, a: (i32, i32), b: (i32, i32), width: i32, colour: Rgb) {
    let (dx, dy) = ((b.0 - a.0) * 8, (b.1 - a.1) * 8);
    let len2 = dx * dx + dy * dy;
    let around = (
        a.0.min(b.0) - width,
        a.1.min(b.1) - width,
        a.0.max(b.0) + width,
        a.1.max(b.1) + width,
    );
    shape(s, around, colour, |x, y| {
        let (x, y) = (x - a.0 * 8, y - a.1 * 8);
        let along = (x * dx + y * dy).clamp(0, len2); // to the nearest point, times the length
        let off = |v: i32, d: i32| (v * len2 - d * along) / len2;
        off(x, dx).pow(2) + off(y, dy).pow(2) <= (width * 4).pow(2)
    });
}
