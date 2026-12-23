use crate::{Error, Result};

pub use mldsa87_verify::{PK_LEN, SIG_LEN};
pub const ALG_NONE: u8 = 0;
pub const ALG_MLDSA87: u8 = 2;
pub type OwnerKey = [u8; PK_LEN];

pub fn key_id(pk: &OwnerKey) -> [u8; 8] {
    let mut id = [0; 8];
    id.copy_from_slice(&pk[..8]);
    id
}

/// Whether any key has this id. It proves nothing about a signature.
pub fn knows<'k>(mut keys: impl Iterator<Item = &'k OwnerKey>, id: [u8; 8]) -> bool {
    keys.any(|k| key_id(k) == id)
}

/// Tries every key whose id matches, so a key sharing those 8 bytes cannot shadow another.
pub fn verify<'k>(
    keys: impl Iterator<Item = &'k OwnerKey>,
    id: [u8; 8],
    msg: &[u8],
    sig: &[u8],
    ctx: &[u8],
) -> Result<()> {
    let sig: &[u8; SIG_LEN] = sig.try_into().map_err(|_| Error::Malformed)?;
    let mut verdict = Err(Error::UnknownKey);
    for pk in keys.filter(|k| key_id(k) == id) {
        if mldsa87_verify::verify(pk, msg, ctx, sig) {
            return Ok(());
        }
        verdict = Err(Error::BadSignature);
    }
    verdict
}
