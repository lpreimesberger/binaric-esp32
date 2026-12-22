mod common;
use common::*;
use kernel_core::{manifest::Manifest, Error};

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
