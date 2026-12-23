//! The BOOT button between the pin and the run loop: remembers what it did, and holds back the
//! app while it is down.

use kernel_core::button::{Button, Press};

/// BOOT held for this long can no longer be a yes, so show where it leads.
pub const COUNTDOWN_MS: u64 = 2_000;
/// The app stays paused until the button has been up for this long, so not while it bounces.
const SETTLE_MS: u64 = 30;

pub struct Boot {
    button: Button,
    prompt: Option<u64>,
    /// `Button` reports a press once, so it stays here until the run loop takes it.
    press: Option<Press>,
    /// Since when every sample read up. None if the last one read down.
    up_since: Option<u64>,
}

impl Default for Boot {
    fn default() -> Self {
        Self::new()
    }
}

impl Boot {
    pub const fn new() -> Self {
        Self {
            button: Button::new(),
            prompt: None,
            press: None,
            up_since: None,
        }
    }

    /// Which prompt a press answers: `Session::prompt_since`. The run loop tells this in every
    /// pass, so it is None during ticks and flash writes. It may outlive its claim by a moment;
    /// whoever acts on the press asks the session again.
    pub fn set_prompt(&mut self, prompt: Option<u64>) {
        self.prompt = prompt;
    }

    pub fn sample(&mut self, down: bool, now_ms: u64) {
        if down {
            self.up_since = None;
        } else {
            self.up_since.get_or_insert(now_ms);
        }
        match self.button.sample(down, now_ms, self.prompt) {
            // Nothing may replace a factory reset that the run loop has not seen yet.
            Some(p) if self.press != Some(Press::Held10s) => self.press = Some(p),
            _ => {}
        }
    }

    /// What the button did, once.
    pub fn take_press(&mut self) -> Option<Press> {
        self.press.take()
    }

    /// Whether a factory reset waits for the run loop.
    pub fn reset_wanted(&self) -> bool {
        self.press == Some(Press::Held10s)
    }

    pub fn held_ms(&self, now_ms: u64) -> u64 {
        self.button.held_ms(now_ms)
    }

    /// Whether an app may start, or start a tick. Sample right before asking.
    ///
    /// Never while the button is down. A tick that computes for over a second without a contract
    /// takes no samples, and after such a gap `Button` begins a hold anew. If ticks went on, no
    /// hold would ever last 10 seconds, and such an app could prevent a factory reset.
    pub fn may_run(&self, now_ms: u64) -> bool {
        self.up_since
            .is_some_and(|t| now_ms.saturating_sub(t) >= SETTLE_MS)
    }
}
