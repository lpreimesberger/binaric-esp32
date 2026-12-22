mod common;
use common::*;
use kernel_core::manifest::{Manifest, CTX, ENTRY, HEAD, MAX_CELLS};
use kernel_core::owners::OWNERS_CTX;
use kernel_core::{sig, Error};

#[test]
fn round_trips_and_verifies() {
    let k = Key::new();
    let m = manifest(Some(&k), 7, BOARD, &[entry(1, b"aa"), entry(2, b"bbb")]);
    let p = Manifest::parse(&m).unwrap();
    assert_eq!((p.seq(), p.count(), p.target()), (7, 2, BOARD));
    assert_eq!(p.root(), [2; 32]);
    assert_eq!(p.entry(1), entry(2, b"bbb"));
    p.verify([&k.pk].into_iter()).unwrap();
}

#[test]
fn every_tampered_byte_is_refused() {
    let k = Key::new();
    let m = manifest(Some(&k), 7, BOARD, &[entry(1, b"aa")]);
    for i in 0..m.len() {
        let mut t = m.clone();
        t[i] ^= 1;
        let ok = Manifest::parse(&t)
            .and_then(|p| p.verify([&k.pk].into_iter()))
            .is_ok();
        assert!(!ok, "byte {i} is not covered");
    }
}

#[test]
fn strangers_and_unsigned_are_refused() {
    let (k, s) = (Key::new(), Key::new());
    let m = manifest(Some(&s), 7, BOARD, &[entry(1, b"aa")]);
    assert_eq!(
        Manifest::parse(&m).unwrap().verify([&k.pk].into_iter()),
        Err(Error::UnknownKey)
    );
    let m = manifest(None, 7, BOARD, &[entry(1, b"aa")]);
    assert_eq!(
        Manifest::parse(&m).unwrap().verify([&k.pk].into_iter()),
        Err(Error::Unsigned)
    );
}

#[test]
fn malformed_shapes_are_refused() {
    let good = manifest(None, 1, BOARD, &[entry(1, b"aa"), entry(2, b"bb")]);
    for n in 0..good.len() {
        assert!(Manifest::parse(&good[..n]).is_err(), "truncated to {n}");
    }
    let bad = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut m = good.clone();
        f(&mut m);
        assert_eq!(Manifest::parse(&m).err(), Some(Error::Malformed));
    };
    bad(&|m| m.push(0)); // trailing byte
    bad(&|m| m[4] = 2); // format
    bad(&|m| m[5] = 1); // unknown algorithm
    bad(&|m| m[6] = 0); // no cells
    bad(&|m| m[8] = 1); // key id on an unsigned manifest
    bad(&|m| m[28] = 1); // reserved
    bad(&|m| m[32] = 9); // root is not an entry
    bad(&|m| m[64..96].fill(2)); // duplicate core_hash
    bad(&|m| m[64..96].fill(3)); // out of order
    bad(&|m| m[128..132].fill(0)); // zero length
    bad(&|m| m[128..132].copy_from_slice(&32_705u32.to_le_bytes())); // too long
    bad(&|m| m[HEAD + 68] = 1); // entry reserved, first
    bad(&|m| m[HEAD + ENTRY + 71] = 1); // entry reserved, last
}

#[test]
fn total_size_is_capped() {
    let e = |n| kernel_core::manifest::Entry {
        core_hash: [n; 32],
        blob_hash: [n; 32],
        len: 32_704,
    };
    let mut out = [0; 8192];
    let two = kernel_core::manifest::encode_body(&mut out, None, BOARD, 1, &[1; 32], &[e(1), e(2)]);
    assert!(two.is_ok());
    let three =
        kernel_core::manifest::encode_body(&mut out, None, BOARD, 1, &[1; 32], &[e(1), e(2), e(3)]);
    assert_eq!(three, Err(Error::Malformed));
}

/// Built by hand: `encode_body` has its own limit.
#[test]
fn more_than_sixteen_cells_are_refused() {
    let build = |n: u8| {
        let mut m = vec![0; HEAD];
        m[..4].copy_from_slice(b"BMAN");
        m[4] = 1;
        m[6] = n;
        m[32..64].fill(1); // root: the first entry
        for i in 1..=n {
            let mut e = [0; ENTRY];
            e[..32].fill(i);
            e[64] = 1; // len
            m.extend(e);
        }
        m
    };
    assert_eq!(MAX_CELLS, 16);
    assert!(Manifest::parse(&build(16)).is_ok());
    assert_eq!(Manifest::parse(&build(17)).err(), Some(Error::Malformed));
}

#[test]
fn a_key_sharing_an_id_cannot_shadow_the_signer() {
    let k = Key::new();
    let m = manifest(Some(&k), 7, BOARD, &[entry(1, b"aa")]);
    let p = Manifest::parse(&m).unwrap();
    let mut twin = k.pk;
    twin[100] ^= 1;
    assert_eq!(sig::key_id(&twin), sig::key_id(&k.pk));
    assert_eq!(p.verify([&twin].into_iter()), Err(Error::BadSignature));
    p.verify([&twin, &k.pk].into_iter()).unwrap();
}

#[test]
fn the_signer_is_checked_without_the_signature() {
    let (k, s) = (Key::new(), Key::new());
    let mut m = manifest(Some(&k), 7, BOARD, &[entry(1, b"aa")]);
    *m.last_mut().unwrap() ^= 1;
    let p = Manifest::parse(&m).unwrap();
    assert_eq!(p.signer_known([&s.pk, &k.pk].into_iter()), Ok(()));
    assert_eq!(p.signer_known([&s.pk].into_iter()), Err(Error::UnknownKey));
    assert_eq!(p.signer_known([].into_iter()), Err(Error::UnknownKey));
    assert!(sig::knows([&k.pk].into_iter(), p.key_id()));
    assert!(!sig::knows([&s.pk].into_iter(), p.key_id()));
    let m = manifest(None, 7, BOARD, &[entry(1, b"aa")]);
    let p = Manifest::parse(&m).unwrap();
    assert_eq!(p.signer_known([&k.pk].into_iter()), Err(Error::Unsigned));
}

/// Changing either string orphans every signature already made.
#[test]
fn signature_contexts_are_fixed() {
    assert_eq!(CTX, b"binaric-manifest/1");
    assert_eq!(OWNERS_CTX, b"binaric-owners/1");
}
