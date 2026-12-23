//! The wall-clock limit of one app tick (§8).

/// Past this, contracts stop waiting and return `EIO`, and the tick counts as failed.
pub const LIMIT_MS: u64 = 2_000;
/// Ticks start at least this far apart, so a trial of 100 ticks lasts a second.
pub const SPACING_MS: u64 = 10;
/// Good ticks before an app is confirmed.
pub const TRIAL_TICKS: u32 = 100;

/// One tick. Every contract asks `over` before it touches hardware and whenever it waits.
#[derive(Debug, Clone, Copy)]
pub struct Tick {
    began: u64,
    over: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    InTime,
    /// The tick failed, whatever the app returned.
    TooLong,
}

impl Tick {
    pub const fn begin(now_ms: u64) -> Self {
        Self {
            began: now_ms,
            over: false,
        }
    }

    /// Whether to stop now: the time is up, or BOOT was `held` for a factory reset. Once true it
    /// stays true for this tick.
    pub fn over(&mut self, now_ms: u64, held: bool) -> bool {
        self.over |= held || self.elapsed(now_ms) >= LIMIT_MS;
        self.over
    }

    /// Call when the app has returned. An app that used no contract is judged here.
    pub fn end(&self, now_ms: u64) -> End {
        if self.elapsed(now_ms) >= LIMIT_MS {
            End::TooLong
        } else {
            End::InTime
        }
    }

    /// The earliest start of the next tick.
    pub fn next(&self) -> u64 {
        self.began + SPACING_MS
    }

    fn elapsed(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.began)
    }
}
