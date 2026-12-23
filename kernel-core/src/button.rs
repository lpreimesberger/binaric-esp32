//! What a press of BOOT means (§7). The firmware only samples the pin.

/// A level counts once it has lasted this long.
const DEBOUNCE_MS: u64 = 30;
/// Nobody knows what the button did in a longer gap between two samples.
const GAP_MS: u64 = 1_000;
/// A longer press is a factory reset that was broken off, not a yes.
const SHORT_MS: u64 = 2_000;
/// A press that begins sooner after its prompt was meant for what the screen showed before.
const READ_MS: u64 = 1_000;
pub const HOLD_MS: u64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Press {
    /// A short press, just released, that answers the prompt: accept the claim.
    Pressed,
    /// Held for 10 seconds, and still held: factory reset, whatever else is going on.
    Held10s,
}

/// Debounces BOOT. Every doubt counts against a press: after a restart or a gap in the samples
/// the button must first be seen released.
pub struct Button {
    /// The last sample, when its level was first seen, and when it was taken.
    raw: bool,
    raw_since: u64,
    sampled: Option<u64>,
    /// The debounced level.
    down: bool,
    /// When the current press began, if its beginning was seen.
    began: Option<u64>,
    /// Since when the button is known to be held, until it fires.
    hold: Option<u64>,
    /// It was up at the first sample after a gap, and has not been up for long enough since.
    unsure: bool,
}

impl Default for Button {
    fn default() -> Self {
        Self::new()
    }
}

impl Button {
    pub const fn new() -> Self {
        Self {
            raw: false,
            raw_since: 0,
            sampled: None,
            down: true,
            began: None,
            hold: None,
            unsure: false,
        }
    }

    /// Call at least every 100 ms or so, and act on the result at once. `prompt` is
    /// `Session::prompt_since`; pass None where no prompt can be on screen.
    #[must_use]
    pub fn sample(&mut self, down: bool, now_ms: u64, prompt: Option<u64>) -> Option<Press> {
        let blind = self
            .sampled
            .is_none_or(|t| now_ms < t || now_ms - t > GAP_MS);
        self.sampled = Some(now_ms);
        if blind {
            (self.raw, self.raw_since) = (down, now_ms);
            self.down = true; // so a release must be seen before anything counts as a press
            self.began = None;
            self.hold = down.then_some(now_ms);
            self.unsure = !down;
            return None;
        }
        if down != self.raw {
            if down && self.down && now_ms - self.raw_since >= DEBOUNCE_MS {
                // It was up for long enough, although nobody looked again in time.
                self.release();
            }
            if down && self.unsure {
                // A hold begins here, but `began` stays None: this can never be a yes.
                self.hold = Some(now_ms);
                self.unsure = false;
            }
            (self.raw, self.raw_since) = (down, now_ms);
        }
        if self.raw != self.down && now_ms - self.raw_since >= DEBOUNCE_MS {
            if down {
                self.down = true;
                self.began = Some(self.raw_since);
                self.hold = Some(self.raw_since);
            } else {
                let began = self.began;
                self.release();
                let answers = |b: u64, p: u64| {
                    self.raw_since - b < SHORT_MS && b >= p.saturating_add(READ_MS)
                };
                if began.zip(prompt).is_some_and(|(b, p)| answers(b, p)) {
                    return Some(Press::Pressed);
                }
            }
        }
        if down && self.held_ms(now_ms) >= HOLD_MS {
            self.hold = None;
            self.began = None;
            return Some(Press::Held10s);
        }
        None
    }

    /// How long it has been held, for the countdown. 0 once it has fired.
    pub fn held_ms(&self, now_ms: u64) -> u64 {
        self.hold.map_or(0, |t| now_ms.saturating_sub(t))
    }

    fn release(&mut self) {
        self.down = false;
        self.began = None;
        self.hold = None;
        self.unsure = false;
    }
}
