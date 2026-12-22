//! ML-DSA-87 signature verification (FIPS 204, pure mode with a context string) for devices
//! that cannot spare the 185 KB of stack the usual implementations take.
//!
//! The work is done by mldsa-native, built to generate the matrix one entry at a time. This
//! crate is the only place that calls it, so its users can keep `forbid(unsafe_code)`.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn, missing_docs)]

/// Length of an encoded public key.
pub const PK_LEN: usize = 2592;
/// Length of a signature.
pub const SIG_LEN: usize = 4627;

extern "C" {
    /// `int verify(const uint8_t sig[4627], const uint8_t *m, size_t mlen, const uint8_t *ctx,
    /// size_t ctxlen, const uint8_t pk[2592])`; 0 if valid, a negative code otherwise.
    fn MLDSA87_VERIFY_verify(
        sig: *const u8,
        m: *const u8,
        mlen: usize,
        ctx: *const u8,
        ctxlen: usize,
        pk: *const u8,
    ) -> core::ffi::c_int;
}

/// Whether `sig` is a valid signature of `msg` under `pk` and `ctx`.
/// A context longer than 255 bytes is never valid.
#[must_use]
pub fn verify(pk: &[u8; PK_LEN], msg: &[u8], ctx: &[u8], sig: &[u8; SIG_LEN]) -> bool {
    if ctx.len() > 255 {
        return false;
    }
    // SAFETY: every pointer comes from a live reference valid for reads of the length C is told
    // (`msg`, `ctx`) or assumes (`pk`, `sig`, fixed by their types). C only reads through them,
    // keeps none of them, and allocates nothing outside its own stack frames.
    let code = unsafe {
        MLDSA87_VERIFY_verify(
            sig.as_ptr(),
            msg.as_ptr(),
            msg.len(),
            ctx.as_ptr(),
            ctx.len(),
            pk.as_ptr(),
        )
    };
    code == 0
}
