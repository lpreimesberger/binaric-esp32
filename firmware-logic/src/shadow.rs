//! A copy of what is on the screen. Smooth text blends with what is under it, and reading that
//! back from the panel would be slow.

use crate::splash::{HEIGHT, WIDTH};
use binaric_embed::{blend565, text_spans, FontStyle};

/// The screen's pixels, row by row, as the panel takes them: RGB565, high byte first.
pub struct Shadow([[u8; 2]; (WIDTH * HEIGHT) as usize]);

/// `x0..x1` and `y0..y1`: on the screen, and not empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x0: i64,
    pub x1: i64,
    pub y0: i64,
    pub y1: i64,
}

impl Area {
    /// The part of `[x, x + w) x [y, y + h)` that is on the screen.
    pub fn clip(x: i64, y: i64, w: i64, h: i64) -> Option<Self> {
        let a = Self {
            x0: x.clamp(0, WIDTH),
            x1: x.saturating_add(w).clamp(0, WIDTH),
            y0: y.clamp(0, HEIGHT),
            y1: y.saturating_add(h).clamp(0, HEIGHT),
        };
        (a.x0 < a.x1 && a.y0 < a.y1).then_some(a)
    }
}

impl Default for Shadow {
    fn default() -> Self {
        Self::BLACK
    }
}

impl Shadow {
    pub const BLACK: Self = Self([[0; 2]; (WIDTH * HEIGHT) as usize]);

    pub fn fill(&mut self, a: Area, rgb565: u16) {
        for y in a.y0..a.y1 {
            self.row(a, y).fill(rgb565.to_be_bytes());
        }
    }

    /// Paints one line of smooth text. Returns the box around what changed.
    /// `style` must be valid.
    pub fn text(&mut self, x: i64, y: i64, text: &str, style: FontStyle) -> Option<Area> {
        let fg = style.fg as u16;
        let bg = u16::try_from(style.bg).ok();
        let mut changed: Option<Area> = None;
        text_spans(text, x, y, style.size_px, bg.is_some(), |x, y, w, alpha| {
            let Some(a) = Area::clip(x, y, w, 1) else {
                return;
            };
            for px in self.row(a, a.y0) {
                let under = bg.unwrap_or(u16::from_be_bytes(*px));
                *px = blend565(under, fg, alpha).to_be_bytes();
            }
            changed = Some(changed.map_or(a, |c| Area {
                x0: c.x0.min(a.x0),
                x1: c.x1.max(a.x1),
                y0: c.y0.min(a.y0),
                y1: c.y1.max(a.y1),
            }));
        });
        changed
    }

    /// `fg` over one pixel, with `alpha` 0..=15. Nothing happens beside the screen.
    pub fn blend(&mut self, x: i64, y: i64, fg: u16, alpha: u8) {
        if alpha > 0 && (0..WIDTH).contains(&x) && (0..HEIGHT).contains(&y) {
            let px = &mut self.0[(y * WIDTH + x) as usize];
            *px = blend565(u16::from_be_bytes(*px), fg, alpha).to_be_bytes();
        }
    }

    pub fn bytes(&self) -> &[u8] {
        self.0.as_flattened()
    }

    /// The pixels of `a` in row `y`.
    pub fn row(&mut self, a: Area, y: i64) -> &mut [[u8; 2]] {
        let at = y * WIDTH;
        &mut self.0[(at + a.x0) as usize..(at + a.x1) as usize]
    }
}
