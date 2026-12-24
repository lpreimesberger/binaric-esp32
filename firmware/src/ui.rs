//! Shows the kernel's own screens. Everything is drawn at once, so it is complete when these
//! return.

use crate::board::Board;
use binaric_embed::TextStyle;
use firmware_logic::screen;
pub use firmware_logic::screen::Screen;

/// Version and git hash.
const BUILD: &str = concat!("v", env!("CARGO_PKG_VERSION"), "  ", env!("KERNEL_GIT"));

/// Draws `new` if it is not on the screen yet.
pub fn show(b: &mut Board, on: &mut Screen, new: Screen, device_id: &[u8; 8]) {
    if *on == new {
        return;
    }
    *on = new;
    // An app draws its own on tick 0.
    if new != Screen::App {
        b.paint(|s| screen::paint(s, new, BUILD, device_id));
    }
}

/// In the simple font: the PSRAM, which smooth text needs, may be what failed.
pub fn self_test_failed(b: &mut Board) {
    b.clear();
    let mut line = |y, fg, text| {
        let style = TextStyle {
            scale: 2,
            fg,
            bg: 0,
        };
        b.show_text(6, y, text, style);
    };
    line(60, 0xF800, "Self-test failed");
    line(100, 0xFFFF, "This kernel is");
    line(120, 0xFFFF, "broken. Install");
    line(140, 0xFFFF, "it again.");
}
