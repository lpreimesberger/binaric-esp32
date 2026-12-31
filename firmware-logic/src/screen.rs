//! The kernel's own screens.

use crate::shadow::Shadow;
use crate::splash::{self, Rgb, AMBER, DIM, GREEN, INK, RED};
use crate::BOARD;
use core::fmt::Write;
use kernel_core::kernel::Ownership;
use kernel_core::owners::format_fingerprint;
use kernel_core::{Error, Result};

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
}

/// One line of text, cut off after 40 characters.
pub(crate) struct Text {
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

impl Text {
    pub(crate) fn new(args: core::fmt::Arguments) -> Self {
        let mut t = Self {
            buf: [0; 40],
            len: 0,
        };
        let _ = t.write_fmt(args);
        t
    }
    pub(crate) fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }
}

fn text(s: &mut Shadow, y: i64, size_px: i64, colour: Rgb, args: core::fmt::Arguments) {
    splash::text(s, y, size_px, colour, Text::new(args).as_str());
}

/// Covers the whole screen, except for `App`, which leaves it alone. `build`: version and git
/// hash.
pub fn paint(s: &mut Shadow, screen: Screen, build: &str, device_id: &[u8; 8]) {
    let [id @ .., _, _] = device_id;
    match screen {
        Screen::App => return,
        Screen::Splash { claimed } => return splash::paint(s, claimed, build, id),
        _ => splash::ground(s, None),
    }
    match screen {
        Screen::App | Screen::Splash { .. } => {}
        Screen::Idle {
            ownership,
            ready,
            last_error,
            restarting,
        } => {
            text(s, 28, 32, INK, format_args!("Binaric"));
            text(
                s,
                72,
                12,
                DIM,
                format_args!(
                    "{BOARD}  {:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                    id[0], id[1], id[2], id[3], id[4], id[5]
                ),
            );
            match ready {
                Err(Error::Flash) => {
                    text(s, 124, 20, RED, format_args!("Cannot read"));
                    text(s, 150, 20, RED, format_args!("the flash"));
                    text(s, 200, 18, INK, format_args!("Restart the"));
                    text(s, 224, 18, INK, format_args!("device"));
                    return;
                }
                Err(_) => {
                    text(s, 124, 20, RED, format_args!("State damaged"));
                    text(s, 174, 18, INK, format_args!("Hold BOOT for"));
                    text(s, 198, 18, INK, format_args!("10 seconds for"));
                    text(s, 222, 18, INK, format_args!("factory reset"));
                    return;
                }
                Ok(()) => {}
            }
            let (owner, colour) = match ownership {
                Ownership::Claimed => ("Claimed", GREEN),
                _ => ("Unclaimed", AMBER),
            };
            text(s, 124, 20, colour, format_args!("{owner}"));
            if restarting {
                text(s, 174, 20, RED, format_args!("App failed"));
                text(s, 200, 18, INK, format_args!("Restarting it"));
                return;
            }
            match last_error {
                None => text(s, 174, 20, INK, format_args!("No app")),
                Some(Error::AppFailed) => {
                    text(s, 174, 20, RED, format_args!("App stopped:"));
                    text(s, 200, 20, RED, format_args!("it kept failing"));
                }
                Some(e) => {
                    text(s, 174, 20, RED, format_args!("No app"));
                    text(s, 200, 20, RED, format_args!("{e:?}"));
                }
            }
        }
        Screen::Claim(fingerprint) => {
            text(s, 28, 32, INK, format_args!("New owner"));
            text(s, 90, 18, INK, format_args!("Same on your PC?"));
            let f = format_fingerprint(fingerprint);
            let f = core::str::from_utf8(&f).unwrap_or("?");
            text(s, 122, 20, AMBER, format_args!("{f}"));
            text(s, 186, 20, GREEN, format_args!("Press BOOT"));
            text(s, 212, 20, GREEN, format_args!("to accept"));
            text(s, 272, 14, DIM, format_args!("Otherwise wait 30 seconds."));
        }
        Screen::Countdown(seconds) => {
            text(s, 90, 20, RED, format_args!("Factory reset in"));
            text(s, 134, 32, RED, format_args!("{seconds}"));
            text(s, 200, 18, INK, format_args!("Let go of BOOT"));
            text(s, 224, 18, INK, format_args!("to cancel"));
        }
        Screen::Resetting => {
            text(s, 120, 20, RED, format_args!("Erasing..."));
            text(s, 160, 18, INK, format_args!("Keep the power on"));
        }
    }
}
