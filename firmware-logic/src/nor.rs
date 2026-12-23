//! `kernel_core::flash::Flash` over a raw flash driver: which addresses may be touched, and
//! alignment.

use kernel_core::flash::{Flash, CELLS_END, SECTOR, STATE_BASE};
use kernel_core::{Error, Result};

/// Where the kernel's own image starts, and its first byte. Never blank while this code runs.
pub const IMAGE: u32 = 0x1_0000;
pub const IMAGE_MAGIC: u8 = 0xE9;
const WORD: usize = 4;
/// Bytes per access to the chip.
pub const BOUNCE: usize = 256;

/// The driver. Every offset, length and buffer address it gets is a multiple of 4, and no buffer
/// is longer than `BOUNCE`.
pub trait Nor {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()>;
    fn write(&mut self, off: u32, bytes: &[u8]) -> Result<()>;
    /// `off` is the start of a 4 KiB sector.
    fn erase_sector(&mut self, off: u32) -> Result<()>;
}

/// `pulse` runs after every erase and every `alive`, however they end. It feeds the watchdog: a
/// factory reset takes far longer than that allows.
pub struct NorFlash<N, P> {
    nor: N,
    pulse: P,
}

#[repr(align(4))]
struct Bounce([u8; BOUNCE]);

impl<N: Nor, P: FnMut()> NorFlash<N, P> {
    pub const fn new(nor: N, pulse: P) -> Self {
        Self { nor, pulse }
    }

    /// Reads any range, through a buffer that is cleared first: a driver that does nothing must
    /// not leave the bytes of an earlier read behind.
    fn fetch(&mut self, mut off: u32, mut buf: &mut [u8]) -> Result<()> {
        buf.fill(0);
        let mut bounce = Bounce([0; BOUNCE]);
        while !buf.is_empty() {
            let skip = off as usize % WORD;
            let n = buf.len().min(BOUNCE - skip);
            let words = &mut bounce.0[..(skip + n).next_multiple_of(WORD)];
            words.fill(0);
            self.nor.read(off - skip as u32, words)?;
            let (head, rest) = buf.split_at_mut(n);
            head.copy_from_slice(&words[skip..skip + n]);
            buf = rest;
            off += n as u32;
        }
        Ok(())
    }
}

/// Only the state and the cells: a bug must not reach the kernel's image or the bootloader.
fn check(off: u32, len: usize) -> Result<()> {
    let len = u32::try_from(len).map_err(|_| Error::Flash)?;
    let end = off.checked_add(len).ok_or(Error::Flash)?;
    if off < STATE_BASE || end > CELLS_END {
        return Err(Error::Flash);
    }
    Ok(())
}

impl<N: Nor, P: FnMut()> Flash for NorFlash<N, P> {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()> {
        check(off, buf.len())?;
        self.fetch(off, buf)
    }

    fn erase_sector(&mut self, off: u32) -> Result<()> {
        check(off, SECTOR as usize)?;
        if !off.is_multiple_of(SECTOR) {
            return Err(Error::Flash);
        }
        let r = self.nor.erase_sector(off);
        (self.pulse)();
        r
    }

    /// The trait promises aligned offsets and lengths. `bytes` itself may be anywhere.
    fn write(&mut self, off: u32, bytes: &[u8]) -> Result<()> {
        check(off, bytes.len())?;
        if !off.is_multiple_of(WORD as u32) || !bytes.len().is_multiple_of(WORD) {
            return Err(Error::Flash);
        }
        let mut bounce = Bounce([0; BOUNCE]);
        for (i, part) in bytes.chunks(BOUNCE).enumerate() {
            let words = &mut bounce.0[..part.len()];
            words.copy_from_slice(part);
            self.nor.write(off + (i * BOUNCE) as u32, words)?;
        }
        Ok(())
    }

    /// The only access outside the range, and only a read. It asks the chip every time.
    fn alive(&mut self) -> Result<()> {
        let mut word = [0; WORD];
        let r = self.fetch(IMAGE, &mut word);
        (self.pulse)();
        r?;
        if word[0] == IMAGE_MAGIC {
            Ok(())
        } else {
            Err(Error::Flash)
        }
    }
}
