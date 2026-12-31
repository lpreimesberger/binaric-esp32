//! The state that an update hands over from the old app to the new one, or back to the old one
//! after a rollback. In RTC memory: an app that hangs ends with a reset.

const MARK: u32 = 0x4341_5259;

#[repr(C)]
pub struct Carry {
    mark: u32,
    low: u32,
    high: u32,
    check: u32,
}

impl Carry {
    pub const fn new() -> Self {
        Self {
            mark: 0,
            low: 0,
            high: 0,
            check: 0,
        }
    }

    pub fn keep(&mut self, state: i64) {
        let (low, high) = (state as u32, (state >> 32) as u32);
        *self = Self {
            mark: MARK,
            low,
            high,
            check: check(low, high),
        };
    }

    pub fn forget(&mut self) {
        *self = Self::new();
    }

    /// What an app starts with. 0 if nothing was kept, or if the memory holds something else.
    pub fn state(&self) -> i64 {
        if self.mark == MARK && self.check == check(self.low, self.high) {
            i64::from(self.high) << 32 | i64::from(self.low)
        } else {
            0
        }
    }
}

impl Default for Carry {
    fn default() -> Self {
        Self::new()
    }
}

fn check(low: u32, high: u32) -> u32 {
    !(low.rotate_left(7) ^ high)
}
