//! The picture for a panel that knows only black and white: the ST7305 of the Waveshare
//! ESP32-S3-RLCD-4.2.

use crate::shadow::{Area, Shadow};
use crate::splash::{HEIGHT, WIDTH};
use binaric_embed::{text_spans, FontStyle};
use kernel_core::proto::screen::mono_at;

/// Two columns of the picture: the least that the panel takes, one of its own rows.
pub const PAIR: usize = HEIGHT as usize / 4;
pub const PAIRS: usize = WIDTH as usize / 2;

/// The panel's memory, one bit per pixel, 1 is white. `mono_at` tells which.
#[derive(Clone)]
pub struct Mono([[u8; PAIR]; PAIRS]);

impl Default for Mono {
    fn default() -> Self {
        Self::BLACK
    }
}

impl Mono {
    pub const BLACK: Self = Self([[0; PAIR]; PAIRS]);

    /// Shades become a pattern, by place and brightness.
    fn set(&mut self, x: i64, y: i64, rgb565: u16) {
        const PATTERN: [[u32; 4]; 4] =
            [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
        let c = u32::from(rgb565);
        // As bright as the eye sees it, 0..=63_000.
        let bright = (c >> 11) * 2 * 299 + (c >> 5 & 63) * 587 + (c & 31) * 2 * 114;
        // 0..=62_587, for white has only 62 in red and blue.
        let white = bright * 16 > (PATTERN[(y & 3) as usize][(x & 3) as usize] * 2 + 1) * 31_293;
        let (at, bit) = mono_at(HEIGHT as usize, x as usize, y as usize);
        let byte = &mut self.0.as_flattened_mut()[at];
        if white {
            *byte |= bit;
        } else {
            *byte &= !bit;
        }
    }

    pub fn fill(&mut self, a: Area, rgb565: u16) {
        for y in a.y0..a.y1 {
            for x in a.x0..a.x1 {
                self.set(x, y, rgb565);
            }
        }
    }

    /// Takes over `a` from the copy of the screen, for the kernel's own black and white: without
    /// a pattern, so that smooth edges become sharp.
    pub fn take(&mut self, shadow: &mut Shadow, a: Area) {
        for y in a.y0..a.y1 {
            for (x, px) in (a.x0..).zip(shadow.row(a, y)) {
                let green = u16::from_be_bytes(*px) >> 5 & 63;
                self.set(x, y, if green > 31 { 0xFFFF } else { 0 });
            }
        }
    }

    /// Paints one line of text with sharp edges. `style` must be valid.
    pub fn text(&mut self, x: i64, y: i64, text: &str, style: FontStyle) {
        let bg = u16::try_from(style.bg).ok();
        text_spans(text, x, y, style.size_px, bg.is_some(), |x, y, w, alpha| {
            let colour = if alpha > 7 { Some(style.fg as u16) } else { bg };
            if let (Some(a), Some(colour)) = (Area::clip(x, y, w, 1), colour) {
                self.fill(a, colour);
            }
        });
    }

    pub fn bytes(&self) -> &[u8] {
        self.0.as_flattened()
    }

    /// The panel rows that `a` touches: the first one, and their bytes.
    pub fn rows(&self, a: Area) -> (usize, &[[u8; PAIR]]) {
        let first = a.x0 as usize / 2;
        (first, &self.0[first..(a.x1 as usize).div_ceil(2)])
    }
}
