//! Room for the validated cells of the running app: 5 KB each, too much for the internal RAM.

use core::mem::size_of;
use esp_hal::peripherals::PSRAM;
use esp_hal::psram::Psram;
use kernel_core::app::Slot;
use kernel_core::manifest::MAX_CELLS;

/// The start of the PSRAM, which nothing else uses.
pub struct Room(*mut u8);

impl Room {
    /// None if the PSRAM is missing or too small.
    pub fn new(psram: PSRAM<'static>) -> Option<Self> {
        let (start, len) = Psram::new(psram, Default::default()).raw_parts();
        let fits = len >= size_of::<[Slot; MAX_CELLS]>();
        (fits && start.cast::<Slot>().is_aligned()).then_some(Self(start))
    }

    /// Forgets the last app.
    pub fn empty<'s, 'a>(&'s mut self) -> &'s mut [Slot<'a>] {
        let p = self.0.cast::<Slot<'a>>();
        // SAFETY: `new` checked size and alignment, and made the only `Room`, which stays borrowed
        // as long as the slice. Every slot is written before the slice exists. What was there
        // before needs no drop: an image consists of plain data.
        unsafe {
            for i in 0..MAX_CELLS {
                p.add(i).write(None);
            }
            core::slice::from_raw_parts_mut(p, MAX_CELLS)
        }
    }
}
