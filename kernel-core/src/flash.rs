use crate::Result;

pub const SECTOR: u32 = 4096;
pub const STATE_BASE: u32 = 0x61_0000;
pub const CELLS_BASE: u32 = 0x62_0000;
pub const CELLS_END: u32 = CELLS_BASE + 0x20_0000;

/// NOR flash. Offsets are absolute. Writes are 4-byte aligned in offset and length and can only
/// clear bits; erase sets one 4 KiB sector to 0xFF.
pub trait Flash {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()>;
    fn erase_sector(&mut self, off: u32) -> Result<()>;
    fn write(&mut self, off: u32, bytes: &[u8]) -> Result<()>;
    /// `Ok` only if the chip answers right now. A chip that lost its connection can read as all
    /// 0xFF and ignore writes, without any error. So read something known not to be blank, the
    /// same way `read` does and past any cache, and compare it.
    fn alive(&mut self) -> Result<()>;
}
