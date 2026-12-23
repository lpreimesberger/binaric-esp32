use crate::sig::{self, OwnerKey, ALG_MLDSA87, PK_LEN, SIG_LEN};
use crate::{Error, Result};

/// Most owner keys a device holds at once.
pub const MAX_OWNERS: usize = 4;
pub const OWNERS_CTX: &[u8] = b"binaric-owners/1";
pub const CLAIM_HEAD: usize = 16;
pub const CHANGE_HEAD: usize = 32;
pub const MAX_CLAIM: usize = CLAIM_HEAD + MAX_OWNERS * PK_LEN;
pub const MAX_CHANGE: usize = CHANGE_HEAD + MAX_OWNERS * PK_LEN + SIG_LEN;

fn arr<const N: usize>(b: &[u8], at: usize) -> [u8; N] {
    let mut out = [0; N];
    out.copy_from_slice(&b[at..at + N]);
    out
}

/// `b` must be exactly `count` keys, 1 to `MAX_OWNERS`, all different.
fn check_keys(b: &[u8], count: u8) -> Result<()> {
    let (keys, rest) = b.as_chunks::<PK_LEN>();
    let ok = (1..=MAX_OWNERS).contains(&keys.len())
        && keys.len() == count as usize
        && rest.is_empty()
        && (1..keys.len()).all(|i| !keys[..i].contains(&keys[i]));
    ok.then_some(()).ok_or(Error::Malformed)
}

/// A structurally valid claim. It is unsigned: only physical presence authorizes it.
#[derive(Debug, Clone, Copy)]
pub struct Claim<'a>(&'a [u8]);

impl<'a> Claim<'a> {
    pub fn parse(b: &'a [u8]) -> Result<Self> {
        if b.len() < CLAIM_HEAD
            || b[..4] != *b"BCLM"
            || b[4] != 1
            || b[6..8] != [0; 2]
            || b[12..16] != [0; 4]
        {
            return Err(Error::Malformed);
        }
        check_keys(&b[CLAIM_HEAD..], b[5])?;
        Ok(Self(b))
    }

    pub fn min_seq(&self) -> u32 {
        u32::from_le_bytes(arr(self.0, 8))
    }
    pub fn keys(&self) -> impl ExactSizeIterator<Item = &'a OwnerKey> {
        self.0[CLAIM_HEAD..].as_chunks::<PK_LEN>().0.iter()
    }
    /// What the user compares between the PC and the screen.
    pub fn fingerprint(&self) -> [u8; 8] {
        let mut h = blake3::Hasher::new();
        h.update(b"binaric-claim/1").update(self.0);
        arr(h.finalize().as_bytes(), 0)
    }
}

/// A structurally valid owner change. Nothing in it is trusted until `verify` succeeds.
#[derive(Debug, Clone, Copy)]
pub struct OwnerChange<'a> {
    body: &'a [u8],
    sig: &'a [u8],
}

/// Checks everything before the signature.
fn check_change_body(b: &[u8]) -> Result<()> {
    if b.len() < CHANGE_HEAD
        || b[..4] != *b"BOWN"
        || b[4] != 1
        || b[5] != ALG_MLDSA87
        || b[7] != 0
        || b[22..24] != [0; 2]
        || b[28..32] != [0; 4]
    {
        return Err(Error::Malformed);
    }
    check_keys(&b[CHANGE_HEAD..], b[6])
}

impl<'a> OwnerChange<'a> {
    pub fn parse(b: &'a [u8]) -> Result<Self> {
        let at = b.len().checked_sub(SIG_LEN).ok_or(Error::Malformed)?;
        let (body, sig) = b.split_at(at);
        check_change_body(body)?;
        Ok(Self { body, sig })
    }

    pub fn device_id(&self) -> [u8; 8] {
        arr(self.body, 16)
    }
    pub fn seq(&self) -> u32 {
        u32::from_le_bytes(arr(self.body, 24))
    }
    /// The complete new key set.
    pub fn keys(&self) -> impl ExactSizeIterator<Item = &'a OwnerKey> {
        self.body[CHANGE_HEAD..].as_chunks::<PK_LEN>().0.iter()
    }
    /// `current` is the set the device holds now, never `self.keys()`. The caller must also
    /// check `device_id` and `seq`.
    pub fn verify<'k>(&self, current: impl Iterator<Item = &'k OwnerKey>) -> Result<()> {
        sig::verify(current, arr(self.body, 8), self.body, self.sig, OWNERS_CTX)
    }
}

/// Writes a complete claim and returns its length.
pub fn encode_claim(out: &mut [u8], min_seq: u32, keys: &[OwnerKey]) -> Result<usize> {
    let out = start(out, CLAIM_HEAD, keys)?;
    out[..4].copy_from_slice(b"BCLM");
    out[4] = 1;
    out[5] = keys.len() as u8;
    out[8..12].copy_from_slice(&min_seq.to_le_bytes());
    Claim::parse(out)?; // same rules for writer and reader
    Ok(out.len())
}

/// Writes everything before the signature and returns its length. The caller appends an
/// ML-DSA-87 signature by `signer`, a current owner, over exactly those bytes with `OWNERS_CTX`.
pub fn encode_change(
    out: &mut [u8],
    signer: &OwnerKey,
    device_id: [u8; 8],
    seq: u32,
    keys: &[OwnerKey],
) -> Result<usize> {
    let out = start(out, CHANGE_HEAD, keys)?;
    out[..4].copy_from_slice(b"BOWN");
    out[4] = 1;
    out[5] = ALG_MLDSA87;
    out[6] = keys.len() as u8;
    out[8..16].copy_from_slice(&sig::key_id(signer));
    out[16..24].copy_from_slice(&device_id);
    out[24..28].copy_from_slice(&seq.to_le_bytes());
    check_change_body(out)?; // same rules for writer and reader
    Ok(out.len())
}

/// Cuts `out` to size: a zeroed header, then the keys.
fn start<'o>(out: &'o mut [u8], head: usize, keys: &[OwnerKey]) -> Result<&'o mut [u8]> {
    if keys.len() > MAX_OWNERS {
        return Err(Error::Malformed);
    }
    let n = head + keys.len() * PK_LEN;
    let out = out.get_mut(..n).ok_or(Error::Malformed)?;
    out[..head].fill(0);
    out[head..].copy_from_slice(keys.as_flattened());
    Ok(out)
}

/// ASCII `xxxx-xxxx-xxxx-xxxx`, lowercase hex.
pub fn format_fingerprint(fp: [u8; 8]) -> [u8; 19] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [b'-'; 19];
    for (i, b) in fp.iter().enumerate() {
        let at = i * 2 + i / 2; // a dash after every second byte
        out[at] = HEX[(b >> 4) as usize];
        out[at + 1] = HEX[(b & 15) as usize];
    }
    out
}
