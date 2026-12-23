//! How long the hardware watchdog waits, and what a reset says about the app (§12).

use crate::tick::LIMIT_MS;

/// Outside a tick: the longest gap between two feeds is a commit's checks or one bad USB pass.
pub const LONG_MS: u32 = 10_000;
/// During a tick. An app that only computes never reaches a contract, so only this stops it.
pub const TICK_MS: u32 = 2_600;

/// The time limit for each half of an I2C `write_read`.
pub const I2C_MS: u32 = 10;
/// What esp-hal may spend on freeing a stuck I2C bus, once before a transfer and once after a
/// failed one (its `CLEAR_BUS_TIMEOUT_MS`).
const I2C_CLEAR_MS: u32 = 50;
/// The longest that one contract can go on after the time is up: an I2C transfer on a stuck bus.
/// Drawing checks the time after every 480 bytes, which take 0.1 ms.
const LONGEST_OP_MS: u32 = 2 * I2C_MS + 2 * I2C_CLEAR_MS;
/// For what an app still computes after a contract failed at the limit. Upstream's largest demo
/// takes 121 ms for a whole tick on this board, with the drawing.
const WIND_DOWN_MS: u32 = 300;
/// The watchdog runs on the chip's RC oscillator, calibrated only at startup.
const CLOCK_ERROR_PERCENT: u32 = 5;
// So the watchdog never ends a tick that is within the limit, nor one that returns soon after a
// contract failed at the limit. It does end one that computes on. Fuel does not prevent that: some
// backward jumps are free. Such a tick has failed already, and the trial or the crash counter
// deals with the reset.
const _: () = assert!(
    LIMIT_MS as u32 + LONGEST_OP_MS + WIND_DOWN_MS < TICK_MS * (100 - CLOCK_ERROR_PERCENT) / 100
);

pub trait Watchdog {
    /// Starts counting again from zero, with this limit.
    fn restart(&mut self, limit_ms: u32);
}

/// The short limit while this exists. Every way out of the tick drops it.
pub struct TickGuard<W: Watchdog>(W);

impl<W: Watchdog> TickGuard<W> {
    pub fn new(mut w: W) -> Self {
        w.restart(TICK_MS);
        Self(w)
    }
}
impl<W: Watchdog> Drop for TickGuard<W> {
    fn drop(&mut self) {
        self.0.restart(LONG_MS);
    }
}

/// The chip's reset reasons, from Espressif's `soc/reset_reasons.h` for the ESP32-S3.
pub const POWER_ON: u32 = 0x01;
/// What our own watchdog gives: its first stage resets the core and leaves the RTC memory alone.
pub const RTC_WATCHDOG_CORE: u32 = 0x09;

/// Whether a watchdog ended the last run. A panic halts until the watchdog fires, so these are
/// all the resets that the running app can be blamed for.
pub fn abnormal(reason: u32) -> bool {
    matches!(
        reason,
        0x07 | 0x08             // timer group watchdogs, core
            | RTC_WATCHDOG_CORE
            | 0x0B | 0x0D | 0x11 // timer group 0, RTC and timer group 1 watchdogs, CPU
            | 0x10 | 0x12 // RTC and super watchdogs, system
    )
}

const MARK: u32 = 0x4352_5348;

/// The crash counter in RTC memory, which keeps its bytes through every reset but not without
/// power. Any bit pattern is valid.
#[repr(C)]
pub struct Crashes {
    mark: u32,
    pub count: u8,
    _pad: [u8; 3],
}

impl Crashes {
    pub const fn new() -> Self {
        Self {
            mark: 0,
            count: 0,
            _pad: [0; 3],
        }
    }

    /// Call once at every start, before `Kernel::boot`. Only a loss of power zeroes the count:
    /// the chip reports it, or, after a deep brownout, the mark is gone.
    pub fn start(&mut self, reason: u32) -> &mut u8 {
        if reason == POWER_ON || self.mark != MARK {
            self.count = 0;
            self.mark = MARK;
        }
        &mut self.count
    }
}

impl Default for Crashes {
    fn default() -> Self {
        Self::new()
    }
}
