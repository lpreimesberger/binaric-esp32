//! The start screen. Only filled rectangles, so a test can paint it on the PC.

use binaric_embed::{text_runs, TextStyle, GLYPH_ADVANCE};

pub const WIDTH: i64 = 240;
pub const HEIGHT: i64 = 320;

const GROUND: u16 = 0x10A5;
const INK: u16 = 0xF77B;
const DIM: u16 = 0x8C96;
const WIRE: u16 = 0x3A2F;
const CELL: u16 = 0x6C7F;
const AMBER: u16 = 0xFDA5;
const GREEN: u16 = 0x3EF1;

/// `build`: version and git hash. Calls `fill` with x, y, width, height and an RGB565 colour, and
/// covers the whole screen.
pub fn draw(
    claimed: bool,
    build: &str,
    device_id: &[u8; 6],
    mut fill: impl FnMut(i64, i64, i64, i64, u16),
) {
    fill(0, 0, WIDTH, HEIGHT, GROUND);
    let (accent, status) = if claimed {
        (GREEN, "CLAIMED")
    } else {
        (AMBER, "READY TO BE CLAIMED")
    };

    // An app: cells that hash up to one root. Without an owner, the root is an empty slot.
    fill(118, 54, 4, 14, WIRE);
    fill(82, 66, 76, 4, WIRE);
    for x in [84, 156] {
        fill(x - 2, 66, 4, 36, WIRE);
        fill(x - 20, 100, 40, 4, WIRE);
        fill(x - 9, 76, 18, 18, CELL);
        for leaf in [x - 18, x + 18] {
            fill(leaf - 2, 100, 4, 10, WIRE);
            fill(leaf - 6, 108, 12, 12, CELL);
        }
    }
    fill(102, 20, 36, 36, accent);
    if !claimed {
        fill(108, 26, 24, 24, GROUND);
    }

    fill(0, 210, WIDTH, 36, accent);
    let mut line = |y, scale, colour: u16, text: &str| {
        let style = TextStyle {
            scale,
            fg: colour.into(),
            bg: -1,
        };
        text_runs(text, (WIDTH - width(text, scale)) / 2, y, style, &mut fill);
    };
    line(136, 5, INK, "Binaric");
    line(182, 2, DIM, "booted");
    line(221, 2, GROUND, status);
    let scale = if width(build, 2) <= WIDTH { 2 } else { 1 };
    line(262, scale, INK, build);
    let mut device = *b"fnk0104   device 000000000000";
    let hex = |n: u8| b"0123456789abcdef"[usize::from(n)];
    for (to, byte) in device[17..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(device_id)
    {
        *to = [hex(byte >> 4), hex(byte & 15)];
    }
    line(290, 1, DIM, core::str::from_utf8(&device).unwrap_or("?"));
}

/// Without the gap after the last character.
fn width(text: &str, scale: i64) -> i64 {
    (text.len() as i64 * GLYPH_ADVANCE - 1) * scale
}
