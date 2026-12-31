//! What runs, and what the last update changed. The kernel shows it under the app where the
//! screen has room. An app cannot know its own hash, and must not be able to fake this.

#[cfg(feature = "rlcd42")]
use crate::shadow::{Area, Shadow};
#[cfg(feature = "rlcd42")]
use crate::splash::{HEIGHT, WIDTH};

/// The part of the screen above the strip.
#[cfg(feature = "rlcd42")]
pub const APP_HEIGHT: i64 = HEIGHT - 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Trial,
    Confirmed,
    /// The app after this one failed.
    RolledBack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Strip {
    pub root: [u8; 32],
    pub cells: usize,
    /// Cells that the app before did not have.
    pub changed: usize,
    pub verdict: Verdict,
}

#[cfg(feature = "rlcd42")]
impl Strip {
    pub fn paint(&self, s: &mut Shadow) -> Area {
        use crate::screen::Text;
        const SIZE: i64 = 14;
        let area = Area {
            x0: 0,
            x1: WIDTH,
            y0: APP_HEIGHT,
            y1: HEIGHT,
        };
        s.fill(area, 0);
        let style = binaric_embed::FontStyle {
            font: 1,
            size_px: SIZE,
            fg: 0xFFFF,
            bg: -1,
        };
        let r = &self.root;
        let app = Text::new(format_args!(
            "app {:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            r[0], r[1], r[2], r[3], r[4], r[5]
        ));
        // All of them: a first app, or nothing to compare with since a rollback.
        let cells = if self.changed < self.cells {
            Text::new(format_args!("{}/{} cells new", self.changed, self.cells))
        } else {
            Text::new(format_args!("{} cells", self.cells))
        };
        let verdict = match self.verdict {
            Verdict::Trial => "on trial",
            Verdict::Confirmed => "confirmed",
            Verdict::RolledBack => "rolled back",
        };
        let y = APP_HEIGHT + 4;
        let width = |t: &str| (t.len() as i64 * SIZE * 602 + 999) / 1000;
        let (app, cells) = (app.as_str(), cells.as_str());
        let (left, right) = (6 + width(app), WIDTH - 6 - width(verdict));
        s.text(6, y, app, style);
        s.text((left + right - width(cells)) / 2, y, cells, style);
        s.text(right, y, verdict, style);
        area
    }
}
