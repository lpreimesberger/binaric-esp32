#![allow(dead_code)]
use kernel_core::flash::*;
use kernel_core::{Error, Result};

/// Covers the state and cell partitions. `cut_at = Some(n)` tears mutation number `n`
/// (half of it lands), then every operation fails until `power_on`.
#[derive(Clone)]
pub struct SimFlash {
    pub mem: Vec<u8>,
    pub mutations: usize,
    pub cut_at: Option<usize>,
    pub dead: bool,
}

impl SimFlash {
    pub fn new() -> Self {
        let len = (CELLS_END - STATE_BASE) as usize;
        Self {
            mem: vec![0xFF; len],
            mutations: 0,
            cut_at: None,
            dead: false,
        }
    }
    pub fn power_on(&mut self) {
        self.dead = false;
        self.cut_at = None;
        self.mutations = 0;
    }
    fn at(off: u32) -> usize {
        (off - STATE_BASE) as usize
    }
    /// Returns how many of `len` bytes land.
    fn mutate(&mut self, len: usize) -> Result<usize> {
        if self.dead {
            return Err(Error::Flash);
        }
        let n = self.mutations;
        self.mutations += 1;
        if self.cut_at == Some(n) {
            self.dead = true;
            return Ok(len / 2);
        }
        Ok(len)
    }
}

impl Flash for SimFlash {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()> {
        if self.dead {
            return Err(Error::Flash);
        }
        let a = Self::at(off);
        buf.copy_from_slice(&self.mem[a..a + buf.len()]);
        Ok(())
    }
    fn erase_sector(&mut self, off: u32) -> Result<()> {
        assert_eq!(off % SECTOR, 0);
        let n = self.mutate(SECTOR as usize)?;
        let a = Self::at(off);
        self.mem[a..a + n].fill(0xFF);
        if self.dead {
            Err(Error::Flash)
        } else {
            Ok(())
        }
    }
    fn write(&mut self, off: u32, bytes: &[u8]) -> Result<()> {
        assert_eq!((off % 4, bytes.len() % 4), (0, 0), "unaligned write");
        let n = self.mutate(bytes.len())?;
        let a = Self::at(off);
        for (m, b) in self.mem[a..a + n].iter_mut().zip(bytes) {
            assert_eq!(*m & *b, *b, "write without erase");
            *m &= *b;
        }
        if self.dead {
            Err(Error::Flash)
        } else {
            Ok(())
        }
    }
}
