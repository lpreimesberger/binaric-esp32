//! The PSRAM: room for the validated cells of the running app, 5 KB each, and a copy of the
//! screen. Both are too much for the internal RAM.

use core::mem::size_of;
use esp_hal::peripherals::PSRAM;
use esp_hal::psram::Psram;
use firmware_logic::shadow::Shadow;
use kernel_core::app::Slot;
use kernel_core::manifest::MAX_CELLS;

/// The start of the PSRAM. The screen's copy comes after it, and nothing else is there.
pub struct Room(*mut u8);

impl Room {
    /// None if the PSRAM is missing or too small.
    pub fn new(psram: PSRAM<'static>) -> Option<(Self, &'static mut Shadow)> {
        const SLOTS: usize = size_of::<[Slot; MAX_CELLS]>();
        const { assert!(align_of::<Shadow>() == 1) };
        let (start, len) = Psram::new(psram, Default::default()).raw_parts();
        if len < SLOTS + size_of::<Shadow>() || !start.cast::<Slot>().is_aligned() {
            return None;
        }
        // SAFETY: it is in the PSRAM and behind the slots, any address is aligned for it, and
        // `psram` can be given away only once. All zeros are a valid `Shadow`: black.
        let shadow = unsafe {
            let p = start.add(SLOTS).cast::<Shadow>();
            p.write_bytes(0, 1);
            &mut *p
        };
        Some((Self(start), shadow))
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
