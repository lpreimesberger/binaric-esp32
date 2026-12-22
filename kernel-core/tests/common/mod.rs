#![allow(dead_code)]
use kernel_core::flash::*;
use kernel_core::{Error, Result};

/// Covers the state and cell partitions. `cut_at = Some(n)` tears mutation number `n`
/// (half of it lands, or `land` bytes), then every operation fails until `power_on`.
#[derive(Clone)]
pub struct SimFlash {
    pub mem: Vec<u8>,
    pub mutations: usize,
    pub cut_at: Option<usize>,
    pub dead: bool,
    pub land: Option<usize>,
    pub bytes_read: usize,
    pub largest_read: usize,
}

impl SimFlash {
    pub fn new() -> Self {
        let len = (CELLS_END - STATE_BASE) as usize;
        Self {
            mem: vec![0xFF; len],
            mutations: 0,
            cut_at: None,
            dead: false,
            land: None,
            bytes_read: 0,
            largest_read: 0,
        }
    }
    pub fn power_on(&mut self) {
        self.dead = false;
        self.cut_at = None;
        self.land = None;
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
            return Ok(self.land.unwrap_or(len / 2).min(len));
        }
        Ok(len)
    }
}

impl Flash for SimFlash {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()> {
        if self.dead {
            return Err(Error::Flash);
        }
        self.bytes_read += buf.len();
        self.largest_read = self.largest_read.max(buf.len());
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

use fips204::ml_dsa_87;
use fips204::traits::{SerDes, Signer};
use kernel_core::manifest::{encode_body, Entry};
use kernel_core::owners::{encode_change, encode_claim, MAX_CHANGE, MAX_CLAIM, OWNERS_CTX};
use kernel_core::sig::OwnerKey;

pub const BOARD: [u8; 8] = *b"fnk0104\0";

pub struct Key {
    pub pk: [u8; 2592],
    sk: ml_dsa_87::PrivateKey,
}
impl Key {
    pub fn new() -> Self {
        let (pk, sk) = ml_dsa_87::try_keygen().unwrap();
        Self {
            pk: pk.into_bytes(),
            sk,
        }
    }
    pub fn sign(&self, msg: &[u8], ctx: &[u8]) -> Vec<u8> {
        self.sk.try_sign(msg, ctx).unwrap().to_vec()
    }
}

pub fn entry(n: u8, blob: &[u8]) -> Entry {
    Entry {
        core_hash: [n; 32],
        blob_hash: kernel_core::hash(blob),
        len: blob.len() as u32,
    }
}

/// Signed by `key`, or unsigned when `None`. The root is the last entry.
pub fn manifest(key: Option<&Key>, seq: u32, target: [u8; 8], entries: &[Entry]) -> Vec<u8> {
    let mut out = vec![0; 8192];
    let root = entries.last().unwrap().core_hash;
    let n = encode_body(&mut out, key.map(|k| &k.pk), target, seq, &root, entries).unwrap();
    out.truncate(n);
    if let Some(k) = key {
        let sig = k.sign(&out, kernel_core::manifest::CTX);
        out.extend(sig);
    }
    out
}

/// A MAC, then the two zero bytes of §4.2.
pub const DEVICE: [u8; 8] = [0x24, 0x6f, 0x28, 1, 2, 3, 0, 0];

pub fn claim(min_seq: u32, keys: &[OwnerKey]) -> Vec<u8> {
    let mut out = vec![0; MAX_CLAIM];
    let n = encode_claim(&mut out, min_seq, keys).unwrap();
    out.truncate(n);
    out
}

/// Installs `keys` as the new owner set, signed by `signer`.
pub fn change(signer: &Key, device: [u8; 8], seq: u32, keys: &[OwnerKey]) -> Vec<u8> {
    let mut out = vec![0; MAX_CHANGE];
    let n = encode_change(&mut out, &signer.pk, device, seq, keys).unwrap();
    out.truncate(n);
    let sig = signer.sign(&out, OWNERS_CTX);
    out.extend(sig);
    out
}
