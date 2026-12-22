mod common;
use common::*;
use kernel_core::owners::*;
use kernel_core::sig::{OwnerKey, PK_LEN, SIG_LEN};
use kernel_core::{manifest, Error, Result};

/// Distinct keys for tests that never check a signature.
fn fake_keys(n: u8) -> Vec<OwnerKey> {
    (1..=n).map(|i| [i; PK_LEN]).collect()
}

fn check(change: &[u8], current: &[OwnerKey]) -> Result<()> {
    OwnerChange::parse(change)?.verify(current.iter())
}

#[test]
fn claim_round_trips() {
    for n in [1, 4] {
        let keys = fake_keys(n);
        let b = claim(0x0102_0304, &keys);
        assert_eq!(b.len(), 16 + keys.len() * PK_LEN);
        assert_eq!(b[..6], [b'B', b'C', b'L', b'M', 1, n]);
        assert_eq!(b[6..16], [0, 0, 4, 3, 2, 1, 0, 0, 0, 0]);
        let c = Claim::parse(&b).unwrap();
        assert_eq!((c.min_seq(), c.keys().len()), (0x0102_0304, keys.len()));
        assert!(c.keys().eq(keys.iter()));
    }
}

#[test]
fn claim_rejects_bad_shapes() {
    let good = claim(1, &fake_keys(2));
    for n in 0..good.len() {
        assert!(Claim::parse(&good[..n]).is_err(), "truncated to {n}");
    }
    let bad = |b: &[u8]| assert_eq!(Claim::parse(b).err(), Some(Error::Malformed));
    let edit = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut b = good.clone();
        f(&mut b);
        bad(&b);
    };
    edit(&|b| b.push(0)); // trailing byte
    for i in 0..4 {
        edit(&|b| b[i] ^= 1); // magic
    }
    edit(&|b| b[4] = 2); // format
    for i in [6, 7, 12, 13, 14, 15] {
        edit(&|b| b[i] = 1); // reserved
    }
    edit(&|b| b.copy_within(16..16 + PK_LEN, 16 + PK_LEN)); // duplicate key

    // Key counts out of range, with a length that agrees with the count.
    for n in [0, 5] {
        let mut b = good[..16].to_vec();
        b[5] = n;
        b.extend(fake_keys(n).concat());
        bad(&b);
    }
    // A duplicate that is not next to its twin.
    let mut b = claim(1, &fake_keys(4));
    b.copy_within(16..16 + PK_LEN, 16 + 3 * PK_LEN);
    bad(&b);
}

#[test]
fn keys_sharing_an_id_are_not_duplicates() {
    let mut keys = fake_keys(2);
    keys[1] = keys[0];
    keys[1][PK_LEN - 1] ^= 1;
    assert_eq!(Claim::parse(&claim(1, &keys)).unwrap().keys().len(), 2);
}

#[test]
fn encoders_refuse_what_parsers_refuse() {
    let mut out = [0; MAX_CHANGE];
    let two = fake_keys(2);
    for keys in [fake_keys(0), fake_keys(5), vec![two[0], two[0]]] {
        assert_eq!(encode_claim(&mut out, 1, &keys), Err(Error::Malformed));
        assert_eq!(
            encode_change(&mut out, &two[0], DEVICE, 1, &keys),
            Err(Error::Malformed)
        );
    }
    let (claim_len, body_len) = (16 + 2 * PK_LEN, 32 + 2 * PK_LEN);
    assert_eq!(
        encode_claim(&mut out[..claim_len - 1], 1, &two),
        Err(Error::Malformed)
    );
    assert_eq!(
        encode_change(&mut out[..body_len - 1], &two[0], DEVICE, 1, &two),
        Err(Error::Malformed)
    );
    assert_eq!(
        encode_change(&mut out, &two[0], [1; 8], 1, &two),
        Err(Error::Malformed)
    );
    // Room for the signature is the caller's business.
    assert_eq!(
        encode_change(&mut out[..body_len], &two[0], DEVICE, 1, &two),
        Ok(body_len)
    );
}

#[test]
fn fingerprint_covers_everything() {
    let good = claim(7, &fake_keys(2));
    let fp = Claim::parse(&good).unwrap().fingerprint();
    let expected = kernel_core::hash(&[b"binaric-claim/1", &good[..]].concat());
    assert_eq!(fp, expected[..8]);
    let mut b = good.clone();
    for i in 0..b.len() {
        b[i] ^= 1;
        if let Ok(c) = Claim::parse(&b) {
            assert_ne!(c.fingerprint(), fp, "byte {i} is not covered");
        }
        b[i] ^= 1;
    }
}

#[test]
fn fingerprint_format() {
    let text = format_fingerprint([0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
    assert_eq!(&text, b"0123-4567-89ab-cdef");
}

#[test]
fn change_round_trips() {
    let k = Key::new();
    for n in [1, 4] {
        let keys = fake_keys(n);
        let b = change(&k, DEVICE, 0x0102_0304, &keys);
        assert_eq!(b.len(), 32 + keys.len() * PK_LEN + SIG_LEN);
        assert_eq!(b[..8], [b'B', b'O', b'W', b'N', 1, 2, n, 0]);
        assert_eq!((&b[8..16], &b[16..24]), (&k.pk[..8], &DEVICE[..]));
        assert_eq!(b[24..32], [4, 3, 2, 1, 0, 0, 0, 0]);
        let c = OwnerChange::parse(&b).unwrap();
        assert_eq!((c.device_id(), c.seq()), (DEVICE, 0x0102_0304));
        assert_eq!(c.keys().len(), keys.len());
        assert!(c.keys().eq(keys.iter()));
    }
}

#[test]
fn change_rejects_bad_shapes() {
    // `parse` does not look at the signature, so zeros will do.
    let mut good = vec![0; MAX_CHANGE];
    let keys = fake_keys(2);
    let n = encode_change(&mut good, &keys[0], DEVICE, 1, &keys).unwrap();
    good.truncate(n + SIG_LEN);
    OwnerChange::parse(&good).unwrap();
    for n in 0..good.len() {
        assert!(OwnerChange::parse(&good[..n]).is_err(), "truncated to {n}");
    }
    let bad = |b: &[u8]| assert_eq!(OwnerChange::parse(b).err(), Some(Error::Malformed));
    let edit = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut b = good.clone();
        f(&mut b);
        bad(&b);
    };
    edit(&|b| b.push(0)); // trailing byte
    edit(&|b| b[0] = b'X'); // magic
    edit(&|b| b[4] = 2); // format
    edit(&|b| b[5] = 0); // unsigned is never allowed here
    edit(&|b| b[5] = 1); // unknown algorithm
    for i in [7, 22, 23, 28, 29, 30, 31] {
        edit(&|b| b[i] = 1); // reserved, and the zero tail of device_id
    }
    edit(&|b| b.copy_within(32..32 + PK_LEN, 32 + PK_LEN)); // duplicate key
    for n in [0, 5] {
        let mut b = good[..32].to_vec();
        b[6] = n;
        b.extend(fake_keys(n).concat());
        b.extend([0; SIG_LEN]);
        bad(&b);
    }
}

#[test]
fn change_verifies_with_a_current_owner() {
    let (a, b, new) = (Key::new(), Key::new(), Key::new());
    for signer in [&a, &b] {
        let c = change(signer, DEVICE, 9, &[new.pk]);
        assert_eq!(check(&c, &[a.pk, b.pk]), Ok(()));
    }
}

#[test]
fn change_by_new_key_only_is_refused() {
    let (current, new) = (Key::new(), Key::new());
    let c = change(&new, DEVICE, 9, &[current.pk, new.pk]);
    assert_eq!(check(&c, &[current.pk]), Err(Error::UnknownKey));
    assert_eq!(check(&c, &[]), Err(Error::UnknownKey));
}

#[test]
fn change_signature_is_not_a_manifest_signature() {
    let k = Key::new();
    let mut c = change(&k, DEVICE, 9, &[k.pk]);
    let body = c.len() - SIG_LEN;
    let sig = k.sign(&c[..body], manifest::CTX);
    c[body..].copy_from_slice(&sig);
    assert_eq!(check(&c, &[k.pk]), Err(Error::BadSignature));
}

#[test]
fn change_tampering_is_refused() {
    let (k, new) = (Key::new(), Key::new());
    let good = change(&k, DEVICE, 9, &[k.pk, new.pk]);
    assert_eq!(check(&good, &[k.pk]), Ok(()));
    let refused = |i: usize, want: Error| {
        let mut b = good.clone();
        b[i] ^= 1;
        assert_eq!(check(&b, &[k.pk]), Err(want), "byte {i}");
    };
    for i in 0..32 {
        refused(
            i,
            match i {
                8..=15 => Error::UnknownKey,              // signer
                16..=21 | 24..=27 => Error::BadSignature, // MAC, seq
                _ => Error::Malformed,
            },
        );
    }
    let sig = good.len() - SIG_LEN;
    let second = 32 + PK_LEN;
    for i in [32, second - 1, second, sig - 1, sig, sig + SIG_LEN / 2] {
        refused(i, Error::BadSignature);
    }
    refused(good.len() - 1, Error::BadSignature);
}
