use crate::flash::{Flash, CELLS_BASE, CELLS_END, SECTOR};
use crate::manifest::{Entry, MAX_CELLS, MAX_CELL_LEN};
use crate::{Error, Hash, Result};

/// Room for three apps that share nothing: the active, the previous and the pending one.
pub const SLOTS: u32 = 256;
pub const SLOT: u32 = 8 * 1024;
const HEAD: usize = 64; // magic, length, blob_hash at 8..40, zeros
const CHUNK: usize = 256;

const _: () = assert!(CELLS_BASE + SLOTS * SLOT == CELLS_END);
const _: () = assert!(SLOTS as usize >= 3 * MAX_CELLS);
const _: () = assert!(HEAD as u32 + MAX_CELL_LEN <= SLOT);

fn base(slot: u32) -> u32 {
    CELLS_BASE + slot * SLOT
}

/// The length of `e`, once it is known to fit a slot.
fn cell_len(e: &Entry) -> Result<usize> {
    (1..=MAX_CELL_LEN)
        .contains(&e.len)
        .then_some(e.len as usize)
        .ok_or(Error::Malformed)
}

fn header(e: &Entry) -> [u8; HEAD] {
    let mut h = [0; HEAD];
    h[..4].copy_from_slice(b"BCEL");
    h[4..8].copy_from_slice(&e.len.to_le_bytes());
    h[8..40].copy_from_slice(&e.blob_hash);
    h
}

fn read_header(f: &mut impl Flash, slot: u32) -> Result<[u8; HEAD]> {
    let mut h = [0; HEAD];
    f.read(base(slot), &mut h)?;
    Ok(h)
}

/// The slot whose header and content both match `e`. Damaged copies are passed over.
pub fn find(f: &mut impl Flash, e: &Entry) -> Result<Option<u32>> {
    let len = cell_len(e)?;
    for slot in 0..SLOTS {
        if holds(f, slot, e, len)? {
            return Ok(Some(slot));
        }
    }
    Ok(None)
}

/// `len` must come from `cell_len`. Comparing whole headers means no length from flash is used.
fn holds(f: &mut impl Flash, slot: u32, e: &Entry, len: usize) -> Result<bool> {
    Ok(read_header(f, slot)? == header(e) && content_hash(f, slot, len)? == e.blob_hash)
}

/// `len` must come from `cell_len`.
fn content_hash(f: &mut impl Flash, slot: u32, len: usize) -> Result<Hash> {
    let mut h = blake3::Hasher::new();
    let mut buf = [0; CHUNK];
    for at in (0..len).step_by(CHUNK) {
        let part = &mut buf[..CHUNK.min(len - at)];
        f.read(base(slot) + (HEAD + at) as u32, part)?;
        h.update(part);
    }
    Ok(*h.finalize().as_bytes())
}

/// Reads a found cell and checks the hash of the bytes in `out`, which must be exactly `e.len`
/// long. After an error, `out` holds nothing to be trusted.
pub fn read(f: &mut impl Flash, slot: u32, e: &Entry, out: &mut [u8]) -> Result<()> {
    if slot >= SLOTS || out.len() != cell_len(e)? {
        return Err(Error::Malformed);
    }
    f.read(base(slot) + HEAD as u32, out)?;
    if crate::hash(out) != e.blob_hash {
        return Err(Error::HashMismatch);
    }
    Ok(())
}

/// Stores `bytes` after checking them against `e`; does nothing if the cell is present.
///
/// Never touches a slot whose blob_hash is `in_use`, unless that slot carries `e.blob_hash`
/// itself and is damaged. `Error::Flash` if no slot is left, or if reading the cell back shows
/// that it did not land.
pub fn write(
    f: &mut impl Flash,
    e: &Entry,
    bytes: &[u8],
    in_use: impl Fn(&Hash) -> bool,
) -> Result<()> {
    let len = cell_len(e)?;
    if crate::hash(bytes) != e.blob_hash {
        return Err(Error::HashMismatch);
    }
    if bytes.len() != len {
        return Err(Error::Malformed);
    }
    if find(f, e)?.is_some() {
        return Ok(());
    }
    let slot = pick_slot(f, e, in_use)?;
    let base = base(slot);
    for off in (0..(HEAD + len) as u32).step_by(SECTOR as usize) {
        f.erase_sector(base + off)?;
    }
    let body = base + HEAD as u32;
    let (words, tail) = bytes.split_at(len - len % 4);
    if !words.is_empty() {
        f.write(body, words)?;
    }
    if !tail.is_empty() {
        let mut last = [0xFF; 4];
        last[..tail.len()].copy_from_slice(tail);
        f.write(body + words.len() as u32, &last)?;
    }
    f.write(base, &header(e))?; // last, so a header means the body was finished
    holds(f, slot, e, len)?.then_some(()).ok_or(Error::Flash)
}

/// Call only when `find` fails: a slot that already carries the hash is then damaged, and
/// comes first. Otherwise the first slot not in use.
fn pick_slot(f: &mut impl Flash, e: &Entry, in_use: impl Fn(&Hash) -> bool) -> Result<u32> {
    let mut free = None;
    for slot in 0..SLOTS {
        let head = read_header(f, slot)?;
        let mut held: Hash = [0; 32];
        held.copy_from_slice(&head[8..40]);
        if held == e.blob_hash {
            return Ok(slot);
        }
        if free.is_none() && !in_use(&held) {
            free = Some((slot, head));
        }
    }
    let (slot, head) = free.ok_or(Error::Flash)?;
    // If the chip did not answer, a slot in use looked free. Look again before erasing it.
    f.alive()?;
    if read_header(f, slot)? != head {
        return Err(Error::Flash);
    }
    Ok(slot)
}

/// Erases every sector that is not already blank, so repeating an interrupted call resumes it.
/// `Error::Flash` if a sector is not blank afterwards, or if the chip does not answer: then
/// everything looks blank.
pub fn erase_all(f: &mut impl Flash) -> Result<()> {
    for off in (CELLS_BASE..CELLS_END).step_by(SECTOR as usize) {
        if !is_blank(f, off)? {
            f.erase_sector(off)?;
        }
    }
    f.alive()?;
    for off in (CELLS_BASE..CELLS_END).step_by(SECTOR as usize) {
        if !is_blank(f, off)? {
            return Err(Error::Flash);
        }
    }
    f.alive()
}

fn is_blank(f: &mut impl Flash, sector: u32) -> Result<bool> {
    let mut buf = [0; CHUNK];
    for at in (0..SECTOR).step_by(CHUNK) {
        f.read(sector + at, &mut buf)?;
        if buf.iter().any(|b| *b != 0xFF) {
            return Ok(false);
        }
    }
    Ok(true)
}
