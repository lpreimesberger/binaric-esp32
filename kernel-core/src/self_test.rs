//! Known answers for the two algorithms that every decision rests on. A compiler can break them on
//! the device while all tests pass on the PC, and it has: see the `blake3` pin in Cargo.toml.

use crate::{hash, sig, Error, Hash, Result};
use core::hint::black_box;

/// From test_vectors.json of BLAKE3 1.8.7: the input is 0, 1, ..., 250, 0, 1, ... of this length.
/// BLAKE3 works in 64-byte blocks and 1024-byte chunks, and joins chunks two by two in a tree.
const HASHES: [(usize, Hash); 9] = [
    (
        64,
        hex(b"4eed7141ea4a5cd4b788606bd23f46e212af9cacebacdc7d1f4c6dc7f2511b98"),
    ),
    (
        65,
        hex(b"de1e5fa0be70df6d2be8fffd0e99ceaa8eb6e8c93a63f2d8d1c30ecb6b263dee"),
    ),
    (
        1024,
        hex(b"42214739f095a406f3fc83deb889744ac00df831c10daa55189b5d121c855af7"),
    ),
    (
        1025,
        hex(b"d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444"),
    ),
    (
        2048,
        hex(b"e776b6028c7cd22a4d0ba182a8bf62205d2ef576467e838ed6f2529b85fba24a"),
    ),
    (
        2049,
        hex(b"5f4d72f40d7a5f82b15ca2b2e44b1de3c2ef86c426c95c1af0b6879522563030"),
    ),
    (
        3073,
        hex(b"7124b49501012f81cc7f11ca069ec9226cecb8a2c850cfe644e327d22d3e1cd3"),
    ),
    (
        4097,
        hex(b"9b4052b38f1c5fc8b1f9ff7ac7b27cd242487b3d890d15c96a1c25b8aa0fb995"),
    ),
    (
        LONGEST,
        hex(b"628bd2cb2004694adaab7bbd778a25df25c47b9d4155a55f8fbd79f2fe154cff"),
    ),
];
const LONGEST: usize = 5121;

/// Public key, then signature: case 3 of mldsa_87_verify_test.json from Wycheproof (Apache-2.0),
/// commit 20b256949ea8f21a11375619b1825027ca0668bd.
static SIGNED: &[u8; sig::PK_LEN + sig::SIG_LEN] = include_bytes!("self_test.bin");
const MESSAGE: [u8; 11] = *b"Hello world";
const CONTEXT: &[u8] = b"Context";

/// Call at reset, before `Kernel::boot`. After an error, trust nothing: do not boot the kernel, and
/// leave the flash alone. `HashMismatch` means BLAKE3 is wrong, `BadSignature` ML-DSA-87.
///
/// Takes 8.2 KB of flash, and less stack than a signed push. Broken code may also panic or hang in
/// here (blake3 1.8.9 panics), so the watchdog must be running.
pub fn self_test() -> Result<()> {
    check_hashes()?;
    check_signature()
}

// Not inlined, so that the buffer is gone before the signature check needs its stack.
#[inline(never)]
fn check_hashes() -> Result<()> {
    let mut input = [0; LONGEST];
    for (i, b) in input.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    for (len, expected) in &HASHES {
        // `black_box`: test the code that the kernel runs, not a copy made for constant inputs.
        let input = black_box(&input[..*len]);
        // At once like a cell in RAM, a head first like the state, and in pieces like a cell in flash.
        let mut head_first = blake3::Hasher::new();
        head_first.update(&input[..16]);
        head_first.update(&input[16..]);
        let mut pieces = blake3::Hasher::new();
        for piece in input.chunks(1000) {
            pieces.update(piece);
        }
        if hash(input) != *expected
            || head_first.finalize().as_bytes() != expected
            || pieces.finalize().as_bytes() != expected
        {
            return Err(Error::HashMismatch);
        }
    }
    Ok(())
}

#[inline(never)]
fn check_signature() -> Result<()> {
    let (pk, signature) = SIGNED.split_first_chunk().ok_or(Error::BadSignature)?;
    let verify = |message: &[u8]| {
        let id = sig::key_id(pk);
        sig::verify([pk].into_iter(), id, black_box(message), signature, CONTEXT)
    };
    verify(&MESSAGE)?;
    let mut changed = MESSAGE;
    changed[5] ^= 1;
    match verify(&changed) {
        Err(Error::BadSignature) => Ok(()),
        _ => Err(Error::BadSignature),
    }
}

/// Runs only in the compiler, where a bad digit is an error.
const fn hex(digits: &[u8; 64]) -> Hash {
    const fn digit(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => panic!(),
        }
    }
    let mut out = [0; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = digit(digits[2 * i]) << 4 | digit(digits[2 * i + 1]);
        i += 1;
    }
    out
}
