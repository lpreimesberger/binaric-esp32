//! The flash chip, through esp-storage's ROM calls. They ask the chip itself, not the cache.

use esp_hal::peripherals::FLASH;
use esp_storage::FlashStorage;
use firmware_logic::nor::{Nor, NorFlash};
use kernel_core::flash::SECTOR;
use kernel_core::{Error, Result};

pub type Flash = NorFlash<Chip, fn()>;

pub struct Chip(FlashStorage<'static>);

pub fn open(flash: FLASH<'static>) -> Flash {
    NorFlash::new(Chip(FlashStorage::new(flash)), crate::sys::pulse)
}

impl Nor for Chip {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()> {
        self.0.read_nor(off, buf).map_err(|_| Error::Flash)
    }
    fn write(&mut self, off: u32, bytes: &[u8]) -> Result<()> {
        self.0.write_nor(off, bytes).map_err(|_| Error::Flash)
    }
    fn erase_sector(&mut self, off: u32) -> Result<()> {
        self.0.erase(off, off + SECTOR).map_err(|_| Error::Flash)
    }
}
