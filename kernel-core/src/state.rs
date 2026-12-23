use crate::flash::{Flash, SECTOR, STATE_BASE};
use crate::manifest::MAX_MANIFEST;
use crate::owners::MAX_OWNERS;
use crate::sig::{OwnerKey, PK_LEN};
use crate::{Error, Result};

pub const BANK: usize = 32 * 1024;
const HEAD: usize = 64; // magic, format, generation, body length, BLAKE3 at 16..48, zeros
const CHUNK: usize = 256;
const MAX_TRIAL: u8 = 3;
/// How often a bank is read before it counts as blank or damaged.
const LOOKS: u8 = 3;
/// The last generation that is written or loaded.
const MAX_GENERATION: u32 = u32::MAX - 3;
const FIXED: usize = 12; // seq_floor u32, trial u8, owners u8, active len u16, prev len u16, unsynced u8, 0

/// A stored manifest, or nothing when empty.
pub struct Blob {
    len: usize,
    bytes: [u8; MAX_MANIFEST],
}

impl Default for Blob {
    fn default() -> Self {
        Self::new()
    }
}

impl Blob {
    pub const fn new() -> Self {
        Self {
            len: 0,
            bytes: [0; MAX_MANIFEST],
        }
    }
    pub fn get(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// Stores `b`, or changes nothing if it is longer than `MAX_MANIFEST`.
    pub fn set(&mut self, b: &[u8]) -> Result<()> {
        let dst = self.bytes.get_mut(..b.len()).ok_or(Error::Malformed)?;
        dst.copy_from_slice(b);
        self.len = b.len();
        Ok(())
    }
    pub fn clear(&mut self) {
        self.len = 0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loaded {
    Fresh,
    Valid,
    Corrupt,
}

/// About 22 KB: keep it in a static on the device.
pub struct State {
    generation: u32,
    bank: u32,
    pub seq_floor: u32,
    /// 0: confirmed. 1..=3: boots so far on trial, counting the one that committed it.
    pub trial: u8,
    /// The other bank still holds older ownership: `save` once more before doing anything else.
    pub unsynced: bool,
    owner_count: usize,
    owner_keys: [OwnerKey; MAX_OWNERS],
    pub active: Blob,
    pub prev: Blob,
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn u16_at(b: &[u8], at: usize) -> usize {
    u16::from_le_bytes([b[at], b[at + 1]]) as usize
}

fn checksum(buf: &[u8], end: usize) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&buf[..16]);
    h.update(&buf[HEAD..end]);
    *h.finalize().as_bytes()
}

/// The end of the body if `buf` holds a valid bank.
fn valid_end(buf: &[u8]) -> Option<usize> {
    if buf[..4] != *b"BSTA" || u32_at(buf, 4) != 1 {
        return None;
    }
    if u32_at(buf, 8) > MAX_GENERATION {
        return None;
    }
    // Bounded before any arithmetic: a torn header can hold 0xFFFFFFFF, and usize is 32 bits.
    let len = u32_at(buf, 12) as usize;
    if !(FIXED..=BANK - HEAD).contains(&len) {
        return None;
    }
    let end = HEAD + len;
    if buf[16..48] != checksum(buf, end) {
        return None;
    }
    let b = &buf[HEAD..end];
    let (owners, active, prev) = (b[5] as usize, u16_at(b, 6), u16_at(b, 8));
    let ok = owners <= MAX_OWNERS
        && active <= MAX_MANIFEST
        && prev <= MAX_MANIFEST
        && b[4] <= MAX_TRIAL
        && b.len() == (FIXED + owners * PK_LEN + active + prev).next_multiple_of(4);
    ok.then_some(end)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Bank {
    Valid,
    Blank,
    Damaged,
}

/// Reads a bank into `buf`. A valid one proves itself by its checksum. Anything else could be a
/// chip that does not answer, which reads as all 0xFF, and an older bank or no owner at all must
/// not win because of that. So it takes several equal looks, with the chip alive around each.
fn look(f: &mut impl Flash, base: u32, buf: &mut [u8]) -> Result<Bank> {
    let mut seen = None;
    for _ in 0..LOOKS {
        f.alive()?;
        f.read(base, buf)?;
        let now = if valid_end(buf).is_some() {
            return Ok(Bank::Valid);
        } else if buf[..HEAD].iter().all(|b| *b == 0xFF) {
            Bank::Blank
        } else {
            Bank::Damaged
        };
        if *seen.get_or_insert(now) != now {
            return Err(Error::Flash);
        }
    }
    f.alive()?;
    seen.ok_or(Error::Flash)
}

/// Whether flash now holds `want`. It reads in small pieces, because the only buffer the size of
/// a bank holds `want` itself.
fn reads_back(f: &mut impl Flash, base: u32, want: &[u8]) -> Result<bool> {
    let mut got = [0; CHUNK];
    for (i, want) in want.chunks(CHUNK).enumerate() {
        let got = &mut got[..want.len()];
        f.read(base + (i * CHUNK) as u32, got)?;
        if got != want {
            return Ok(false);
        }
    }
    Ok(true)
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub const fn new() -> Self {
        Self {
            generation: 0,
            bank: 1,
            seq_floor: 0,
            trial: 0,
            unsynced: false,
            owner_count: 0,
            owner_keys: [[0; PK_LEN]; MAX_OWNERS],
            active: Blob::new(),
            prev: Blob::new(),
        }
    }

    pub fn owners(&self) -> &[OwnerKey] {
        &self.owner_keys[..self.owner_count]
    }
    /// Replaces the owner set, or changes nothing if there are more than `MAX_OWNERS` keys.
    pub fn set_owners<'k>(&mut self, keys: impl Iterator<Item = &'k OwnerKey>) -> Result<()> {
        // References only: a copy of the keys would not fit comfortably on the device's stack.
        let mut new = [None; MAX_OWNERS];
        let mut count = 0;
        for k in keys {
            *new.get_mut(count).ok_or(Error::Malformed)? = Some(k);
            count += 1;
        }
        for (dst, src) in self.owner_keys.iter_mut().zip(new.into_iter().flatten()) {
            *dst = *src;
        }
        self.owner_count = count;
        Ok(())
    }
    /// Forgets everything except which bank to write next.
    pub fn clear(&mut self) {
        self.seq_floor = 0;
        self.trial = 0;
        self.unsynced = false;
        self.owner_count = 0;
        self.active.clear();
        self.prev.clear();
    }

    /// Replaces `self` with the newest valid bank.
    ///
    /// After `Err` or `Ok(Loaded::Corrupt)` the state is empty and must NOT be read as
    /// unclaimed: only `Ok(Loaded::Fresh)` and `Ok(Loaded::Valid)` say who owns the device.
    /// `Fresh` says it only at boot: a device that had a state a moment ago is not new.
    pub fn load(&mut self, f: &mut impl Flash, buf: &mut [u8]) -> Result<Loaded> {
        self.clear();
        let buf = &mut buf[..BANK];
        let (mut best, mut fresh) = (None, true);
        for bank in 0..2 {
            let found = look(f, STATE_BASE + bank * BANK as u32, buf)?;
            fresh &= found == Bank::Blank;
            if found == Bank::Valid {
                let g = u32_at(buf, 8);
                if best.is_none_or(|(_, b)| g > b) {
                    best = Some((bank, g));
                }
            }
        }
        let Some((bank, generation)) = best else {
            (self.generation, self.bank) = (0, 1);
            return Ok(if fresh {
                Loaded::Fresh
            } else {
                Loaded::Corrupt
            });
        };
        f.read(STATE_BASE + bank * BANK as u32, buf)?;
        let end = valid_end(buf).ok_or(Error::Flash)?;
        let b = &buf[HEAD..end];
        (self.generation, self.bank) = (generation, bank);
        self.seq_floor = u32_at(b, 0);
        self.trial = b[4];
        self.unsynced = b[10] != 0;
        let keys_end = FIXED + b[5] as usize * PK_LEN;
        for (dst, src) in self
            .owner_keys
            .iter_mut()
            .zip(b[FIXED..keys_end].as_chunks::<PK_LEN>().0)
        {
            dst.copy_from_slice(src);
        }
        self.owner_count = b[5] as usize;
        let active_end = keys_end + u16_at(b, 6);
        self.active.set(&b[keys_end..active_end])?;
        self.prev.set(&b[active_end..active_end + u16_at(b, 8)])?;
        Ok(Loaded::Valid)
    }

    /// Writes the older bank, header last, and reads it back. On error, reload before trusting `self` again.
    pub fn save(&mut self, f: &mut impl Flash, buf: &mut [u8]) -> Result<()> {
        self.write(f, buf, false)
    }

    fn write(&mut self, f: &mut impl Flash, buf: &mut [u8], unsynced: bool) -> Result<()> {
        if self.trial > MAX_TRIAL {
            return Err(Error::Malformed); // `valid_end` would reject the bank
        }
        if self.generation >= MAX_GENERATION {
            return Err(Error::Corrupt); // `valid_end` would reject the next one
        }
        let generation = self.generation + 1;
        let buf = &mut buf[..BANK];
        buf.fill(0);
        let mut at = HEAD + FIXED;
        let mut put = |bytes: &[u8]| {
            buf[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        };
        for k in &self.owner_keys[..self.owner_count] {
            put(k);
        }
        put(self.active.get());
        put(self.prev.get());
        let end = at.next_multiple_of(4);
        let b = &mut buf[HEAD..];
        b[..4].copy_from_slice(&self.seq_floor.to_le_bytes());
        b[4] = self.trial;
        b[5] = self.owner_count as u8;
        b[6..8].copy_from_slice(&(self.active.len as u16).to_le_bytes());
        b[8..10].copy_from_slice(&(self.prev.len as u16).to_le_bytes());
        b[10] = u8::from(unsynced);
        buf[..4].copy_from_slice(b"BSTA");
        buf[4] = 1;
        buf[8..12].copy_from_slice(&generation.to_le_bytes());
        buf[12..16].copy_from_slice(&((end - HEAD) as u32).to_le_bytes());
        let sum = checksum(buf, end);
        buf[16..48].copy_from_slice(&sum);

        let bank = self.bank ^ 1;
        let base = STATE_BASE + bank * BANK as u32;
        for s in 0..BANK as u32 / SECTOR {
            f.erase_sector(base + s * SECTOR)?;
        }
        f.write(base + HEAD as u32, &buf[HEAD..end])?;
        f.write(base, &buf[..HEAD])?;
        if !reads_back(f, base, &buf[..end])? {
            return Err(Error::Flash);
        }
        (self.generation, self.bank, self.unsynced) = (generation, bank, unsynced);
        Ok(())
    }

    /// For ownership transitions: leaves no older bank to fall back to. Unlike `save`, it never
    /// runs out of generations.
    pub fn save_both(&mut self, f: &mut impl Flash, buf: &mut [u8]) -> Result<()> {
        if self.generation > MAX_GENERATION - 2 {
            // No room for two more, so start again from 1. The old bank keeps winning until the
            // second write erases its header, so a power cut still leaves old or new.
            self.generation = 0;
        }
        self.write(f, buf, true)?;
        self.write(f, buf, false)
    }
}
