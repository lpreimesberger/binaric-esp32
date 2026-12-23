use crate::sig::{self, OwnerKey, ALG_MLDSA87, ALG_NONE, SIG_LEN};
use crate::{Error, Hash, Result};

pub const CTX: &[u8] = b"binaric-manifest/1";
pub const MAX_CELLS: usize = 16;
pub const MAX_CELL_LEN: u32 = 32_704;
pub const MAX_TOTAL: u32 = 65_536;
pub const HEAD: usize = 64;
pub const ENTRY: usize = 72;
pub const MAX_MANIFEST: usize = HEAD + MAX_CELLS * ENTRY + SIG_LEN;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub core_hash: Hash,
    pub blob_hash: Hash,
    pub len: u32,
}

/// A structurally valid manifest. Nothing in it is trusted until `verify` succeeds.
#[derive(Debug, Clone, Copy)]
pub struct Manifest<'a>(&'a [u8]);

fn arr<const N: usize>(b: &[u8], at: usize) -> [u8; N] {
    let mut out = [0; N];
    out.copy_from_slice(&b[at..at + N]);
    out
}

impl<'a> Manifest<'a> {
    pub fn parse(b: &'a [u8]) -> Result<Self> {
        if b.len() < HEAD + ENTRY || b[..4] != *b"BMAN" || b[4] != 1 {
            return Err(Error::Malformed);
        }
        let m = Self(b);
        let sig_len = match m.alg() {
            ALG_NONE if m.key_id() == [0; 8] => 0,
            ALG_MLDSA87 => SIG_LEN,
            _ => return Err(Error::Malformed),
        };
        let n = m.count();
        if n == 0
            || n > MAX_CELLS
            || b.len() != HEAD + n * ENTRY + sig_len
            || arr::<4>(b, 28) != [0; 4]
        {
            return Err(Error::Malformed);
        }
        let (mut total, mut has_root) = (0, false);
        for i in 0..n {
            let e = m.entry(i);
            if e.len == 0
                || e.len > MAX_CELL_LEN
                || arr::<4>(b, HEAD + i * ENTRY + 68) != [0; 4]
                || (i > 0 && m.entry(i - 1).core_hash >= e.core_hash)
            {
                return Err(Error::Malformed);
            }
            total += e.len;
            has_root |= e.core_hash == m.root();
        }
        if total > MAX_TOTAL || !has_root {
            return Err(Error::Malformed);
        }
        Ok(m)
    }

    pub fn alg(&self) -> u8 {
        self.0[5]
    }
    pub fn count(&self) -> usize {
        u16::from_le_bytes(arr(self.0, 6)) as usize
    }
    pub fn key_id(&self) -> [u8; 8] {
        arr(self.0, 8)
    }
    pub fn target(&self) -> [u8; 8] {
        arr(self.0, 16)
    }
    pub fn seq(&self) -> u32 {
        u32::from_le_bytes(arr(self.0, 24))
    }
    pub fn root(&self) -> Hash {
        arr(self.0, 32)
    }
    pub fn entry(&self, i: usize) -> Entry {
        let at = HEAD + i * ENTRY;
        Entry {
            core_hash: arr(self.0, at),
            blob_hash: arr(self.0, at + 32),
            len: u32::from_le_bytes(arr(self.0, at + 64)),
        }
    }
    pub fn entries(self) -> impl Iterator<Item = Entry> + 'a {
        (0..self.count()).map(move |i| self.entry(i))
    }
    /// The signer check of §6 without the signature check, so the caller can check the
    /// sequence number between this and `verify`.
    pub fn signer_known<'k>(&self, keys: impl Iterator<Item = &'k OwnerKey>) -> Result<()> {
        if self.alg() == ALG_NONE {
            return Err(Error::Unsigned);
        }
        sig::knows(keys, self.key_id())
            .then_some(())
            .ok_or(Error::UnknownKey)
    }
    pub fn verify<'k>(&self, keys: impl Iterator<Item = &'k OwnerKey>) -> Result<()> {
        if self.alg() == ALG_NONE {
            return Err(Error::Unsigned);
        }
        let (body, s) = self.0.split_at(HEAD + self.count() * ENTRY);
        sig::verify(keys, self.key_id(), body, s, CTX)
    }
}

/// Writes everything before the signature and returns its length. `entries` must be sorted.
/// With `signer`, the caller appends an ML-DSA-87 signature over exactly those bytes.
pub fn encode_body(
    out: &mut [u8],
    signer: Option<&OwnerKey>,
    target: [u8; 8],
    seq: u32,
    root: &Hash,
    entries: &[Entry],
) -> Result<usize> {
    let n = HEAD + entries.len() * ENTRY;
    if entries.is_empty() || entries.len() > MAX_CELLS || out.len() < n {
        return Err(Error::Malformed);
    }
    out[..n].fill(0);
    out[..4].copy_from_slice(b"BMAN");
    out[4] = 1;
    out[6..8].copy_from_slice(&(entries.len() as u16).to_le_bytes());
    out[16..24].copy_from_slice(&target);
    out[24..28].copy_from_slice(&seq.to_le_bytes());
    out[32..64].copy_from_slice(root);
    for (e, b) in entries.iter().zip(out[HEAD..n].as_chunks_mut::<ENTRY>().0) {
        b[..32].copy_from_slice(&e.core_hash);
        b[32..64].copy_from_slice(&e.blob_hash);
        b[64..68].copy_from_slice(&e.len.to_le_bytes());
    }
    Manifest::parse(&out[..n])?; // same rules for writer and reader
    if let Some(pk) = signer {
        out[5] = ALG_MLDSA87;
        out[8..16].copy_from_slice(&sig::key_id(pk));
    }
    Ok(n)
}
