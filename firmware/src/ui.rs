//! The kernel's own screens. Everything is drawn at once, so it is complete when these return.

use crate::board::Board;
use binaric_embed::TextStyle;
use core::fmt::Write;
use firmware_logic::splash;
use kernel_core::kernel::Ownership;
use kernel_core::owners::format_fingerprint;
use kernel_core::{Error, Result};

/// Version and git hash.
const BUILD: &str = concat!("v", env!("CARGO_PKG_VERSION"), "  ", env!("KERNEL_GIT"));

const WHITE: u16 = 0xFFFF;
const GREY: u16 = 0x8410;
const YELLOW: u16 = 0xFFE0;
const RED: u16 = 0xF800;
const GREEN: u16 = 0x07E0;

/// What the kernel shows. `App`: the screen belongs to the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    App,
    /// All is well. `claimed` or not.
    Splash {
        claimed: bool,
    },
    /// No app runs, and something is wrong.
    Idle {
        ownership: Ownership,
        ready: Result<()>,
        last_error: Option<Error>,
        /// An app failed and starts again soon.
        restarting: bool,
    },
    Claim([u8; 8]),
    /// Seconds until the factory reset.
    Countdown(u64),
    Resetting,
    SelfTestFailed,
}

/// One line of text, cut off at the screen's edge.
struct Text {
    buf: [u8; 40],
    len: usize,
}
impl Write for Text {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.bytes().filter(u8::is_ascii) {
            *self.buf.get_mut(self.len).ok_or(core::fmt::Error)? = b;
            self.len += 1;
        }
        Ok(())
    }
}

fn text(b: &mut Board, y: i64, scale: i64, colour: u16, args: core::fmt::Arguments) {
    let mut t = Text {
        buf: [0; 40],
        len: 0,
    };
    let _ = t.write_fmt(args);
    let s = core::str::from_utf8(&t.buf[..t.len]).unwrap_or("?");
    let style = TextStyle {
        scale,
        fg: colour.into(),
        bg: 0,
    };
    b.show_text(6, y, s, style);
}

/// Draws `new` if it is not on the screen yet.
pub fn show(b: &mut Board, on: &mut Screen, new: Screen, device_id: &[u8; 8]) {
    if *on == new {
        return;
    }
    let counting = matches!((&*on, &new), (Screen::Countdown(_), Screen::Countdown(_)));
    *on = new;
    if new == Screen::App {
        return; // it draws its own on tick 0
    }
    if let Screen::Splash { claimed } = new {
        let [id @ .., _, _] = device_id;
        splash::draw(claimed, BUILD, id, |x, y, w, h, c| b.fill(x, y, w, h, c));
        return;
    }
    if !counting {
        b.clear();
    }
    match new {
        Screen::App | Screen::Splash { .. } => {}
        Screen::Idle {
            ownership,
            ready,
            last_error,
            restarting,
        } => {
            text(b, 10, 3, WHITE, format_args!("Binaric"));
            let id = device_id;
            text(
                b,
                44,
                1,
                GREY,
                format_args!(
                    "fnk0104 {:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                    id[0], id[1], id[2], id[3], id[4], id[5]
                ),
            );
            match ready {
                Err(Error::Flash) => {
                    text(b, 80, 2, RED, format_args!("Cannot read"));
                    text(b, 100, 2, RED, format_args!("the flash"));
                    text(b, 140, 2, WHITE, format_args!("Restart the"));
                    text(b, 160, 2, WHITE, format_args!("device"));
                    return;
                }
                Err(_) => {
                    text(b, 80, 2, RED, format_args!("State damaged"));
                    text(b, 120, 2, WHITE, format_args!("Hold BOOT for"));
                    text(b, 140, 2, WHITE, format_args!("10 seconds for"));
                    text(b, 160, 2, WHITE, format_args!("factory reset"));
                    return;
                }
                Ok(()) => {}
            }
            let (owner, colour) = match ownership {
                Ownership::Claimed => ("Claimed", GREEN),
                _ => ("Unclaimed", YELLOW),
            };
            text(b, 80, 2, colour, format_args!("{owner}"));
            if restarting {
                text(b, 120, 2, RED, format_args!("App failed"));
                text(b, 140, 2, WHITE, format_args!("Restarting it"));
                return;
            }
            match last_error {
                None => text(b, 120, 2, WHITE, format_args!("No app")),
                Some(Error::AppFailed) => {
                    text(b, 120, 2, RED, format_args!("App stopped:"));
                    text(b, 140, 2, RED, format_args!("it kept failing"));
                }
                Some(e) => {
                    text(b, 120, 2, RED, format_args!("No app"));
                    text(b, 140, 2, RED, format_args!("{e:?}"));
                }
            }
        }
        Screen::Claim(fingerprint) => {
            text(b, 10, 3, WHITE, format_args!("New owner"));
            text(b, 60, 2, WHITE, format_args!("Same on your PC?"));
            let f = format_fingerprint(fingerprint);
            let f = core::str::from_utf8(&f).unwrap_or("?");
            text(b, 100, 2, YELLOW, format_args!("{f}"));
            text(b, 150, 2, GREEN, format_args!("Press BOOT"));
            text(b, 170, 2, GREEN, format_args!("to accept"));
            text(b, 220, 1, GREY, format_args!("Otherwise wait 30 seconds."));
        }
        Screen::Countdown(seconds) => {
            text(b, 60, 2, RED, format_args!("Factory reset in"));
            text(b, 110, 6, RED, format_args!("{seconds:<2}"));
            text(b, 190, 2, WHITE, format_args!("Let go of BOOT"));
            text(b, 210, 2, WHITE, format_args!("to cancel"));
        }
        Screen::Resetting => {
            text(b, 60, 2, RED, format_args!("Erasing..."));
            text(b, 100, 2, WHITE, format_args!("Keep the power on"));
        }
        Screen::SelfTestFailed => {
            text(b, 60, 2, RED, format_args!("Self-test failed"));
            text(b, 100, 2, WHITE, format_args!("This kernel is"));
            text(b, 120, 2, WHITE, format_args!("broken. Install"));
            text(b, 140, 2, WHITE, format_args!("it again."));
        }
    }
}
