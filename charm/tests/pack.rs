mod support;
use binaric::bundle::{Bundle, SIG_ALG_ED25519, SIG_ALG_ML_DSA_87};
use charm::pack::*;
use kernel_core::manifest::Manifest;
use kernel_core::owners::OwnerChange;
use kernel_core::sig::SIG_LEN;
use support::*;

const BOARD: [u8; 8] = *b"fnk0104\0";

fn names(p: &Package) -> Vec<&str> {
    let mut n: Vec<_> = p.names.values().map(|n| &**n).collect();
    n.sort();
    n
}
fn refusal<T>(r: anyhow::Result<T>) -> String {
    format!("{:#}", r.err().expect("this must be refused"))
}
fn pack_source(src: &str) -> anyhow::Result<Package> {
    pack(&bundle(&[("main", src)], &["main"]), None, &[])
}

#[test]
fn only_the_closure_of_the_chosen_root_is_packed() {
    let b = four_cells(1);
    let p = pack(&b, Some("root"), &[]).unwrap();
    assert_eq!(p.cells.len(), 4);
    assert_eq!(names(&p), ["leaf", "mid", "root", "side"]);
    let p = pack(&b, Some("other"), &[]).unwrap();
    assert_eq!(p.cells.len(), 2);
    assert_eq!(names(&p), ["other", "side"]);
    assert_eq!(p.names[&p.root], "other");
}

#[test]
fn the_root_must_be_clear() {
    let b = four_cells(1);
    assert!(refusal(pack(&b, None, &[])).contains("--root"));
    assert!(refusal(pack(&b, Some("leaf"), &[])).contains("leaf"));
}

#[test]
fn damaged_bundles_are_refused() {
    let b = trap();
    for i in (0..b.len()).step_by(7) {
        let mut bad = b.clone();
        bad[i] ^= 1;
        // Names are not covered by the hashes, so a change there may pass.
        if let Ok(p) = pack(&bad, None, &[]) {
            assert_eq!(p.cells, pack(&b, None, &[]).unwrap().cells, "byte {i}");
        }
    }
    assert!(pack(&b[..b.len() - 1], None, &[]).is_err());
    assert!(pack(b"", None, &[]).is_err());
}

#[test]
fn only_a_trusted_author_is_accepted() {
    let (author, other) = (key(1), key(2));
    let trust = |k| [public_file(k).to_trusted().unwrap()];
    let plain = trap();
    let (alg, public, secret) = author.decoded_keys().unwrap();
    let (signed, _) = Bundle::sign_bundle_bytes(&plain, alg, &public, &secret).unwrap();
    pack(&signed, None, &trust(&author)).unwrap();
    pack(&signed, None, &[]).unwrap();
    assert!(refusal(pack(&signed, None, &trust(&other))).contains("trusted"));
    assert!(refusal(pack(&plain, None, &trust(&author))).contains("signature"));
}

#[test]
fn a_bad_cell_is_named() {
    let print = "(program [io] ((%o (cap stdout)) (%t i64)) -> ((cap stdout) bool i64)
      (%s (const str \"x\")) (%o1 (bedrock stdout_write %o %s)) (%ok (const bool true))
      (results %o1 %ok %t))";
    let pin = include_str!("../../kernel-core/tests/apps/rogue_pin.sexpr");
    for src in [print, pin] {
        let e = refusal(pack_source(src));
        assert!(e.contains("main") && e.contains("touch:0"), "{e}");
    }
}

#[test]
fn limits_are_checked_on_the_pc() {
    // Registers, in a cell that is not the root.
    let mut wide = "(program [] ((%t i64)) -> (i64) (%s0 (const i64 1))".to_string();
    for i in 1..170 {
        wide += &format!("(%s{i} (const i64 {}))", i + 1);
    }
    wide += "(%t0 (prim add %t %s0))";
    for i in 1..170 {
        wide += &format!("(%t{i} (prim add %t{} %s{i}))", i - 1);
    }
    wide += " (results %t169))";
    let main = "(program [] ((%t i64)) -> (bool i64)
      (%ok (const bool true)) (%r (call @wide %t)) (results %ok %r))";
    let b = bundle(&[("wide", &wide), ("main", main)], &["main"]);
    let e = refusal(pack(&b, None, &[]));
    assert!(e.contains("  wide: ") && e.contains("160 registers"), "{e}");

    // Size of a cell, which is the length of its text here.
    let text = |n| {
        let t = "x".repeat(n);
        format!(
            "(program [] ((%t i64)) -> (bool i64) (%s (const str \"{t}\")) (%ok (prim str_eq %s %s)) (results %ok %t))"
        )
    };
    let e = refusal(pack_source(&text(33_000)));
    assert!(e.contains("main") && e.contains("32704"), "{e}");

    // Number of cells.
    let cell = |n: usize, call: &str| {
        format!(
            "(program [] ((%x i64)) -> (i64) (%n (const i64 {n})) (%y (prim add %x %n)) {call})"
        )
    };
    let mut sources = vec![("c0".to_string(), cell(0, "(results %y)"))];
    for i in 1..16 {
        let call = format!("(%z (call @c{} %y)) (results %z)", i - 1);
        sources.push((format!("c{i}"), cell(i, &call)));
    }
    let entry = "(program [] ((%t i64)) -> (bool i64)
      (%ok (const bool true)) (%r (call @c15 %t)) (results %ok %r))";
    sources.push(("main".into(), entry.into()));
    let sources: Vec<_> = sources.iter().map(|(n, s)| (&**n, &**s)).collect();
    let e = refusal(pack(&bundle(&sources, &["main"]), None, &[]));
    assert!(e.contains("17 cells"), "{e}");
}

#[test]
fn a_root_that_is_no_app_is_refused() {
    let b = bundle(
        &[("f", "(program [] ((%x i64)) -> (i64) (results %x))")],
        &["f"],
    );
    let e = refusal(pack(&b, None, &[]));
    assert!(e.contains("root") && e.contains("i64 tick"), "{e}");
}

#[test]
fn a_signed_manifest_verifies_and_only_the_signature_varies() {
    let p = pack(&four_cells(1), Some("root"), &[]).unwrap();
    let k = key(1);
    let a = sign(&p, Some(&k), BOARD, 77).unwrap();
    let again = pack(&four_cells(1), Some("root"), &[]).unwrap();
    let b = sign(&again, Some(&k), BOARD, 77).unwrap();
    let body = a.len() - SIG_LEN;
    assert_eq!(a[..body], b[..body]);
    let m = Manifest::parse(&a).unwrap();
    assert_eq!((m.seq(), m.target(), m.root()), (77, BOARD, p.root));
    m.verify([public(&k)].iter()).unwrap();
    assert!(m.verify([public(&key(2))].iter()).is_err());

    let unsigned = sign(&p, None, BOARD, 77).unwrap();
    assert_eq!(unsigned, sign(&again, None, BOARD, 77).unwrap());
    assert!(m
        .entries()
        .eq(Manifest::parse(&unsigned).unwrap().entries()));
}

#[test]
fn only_whole_mldsa_keys_can_own() {
    let p = pack(&trap(), None, &[]).unwrap();
    let (public_key, secret) = binaric_crypto_rt::ed25519_keygen_from_seed(&[1; 32]);
    let ed = key_file(SIG_ALG_ED25519, &public_key, &secret);
    assert!(refusal(sign(&p, Some(&ed), BOARD, 1)).contains("ML-DSA-87"));
    assert!(refusal(owner_key(&public_file(&ed))).contains("ML-DSA-87"));
    let short = key_file(SIG_ALG_ML_DSA_87, &public_key, &secret);
    assert!(refusal(owner_key(&public_file(&short))).contains("2592"));

    let mut mixed = key(1);
    mixed.pubkey_hex = key(2).pubkey_hex.clone();
    assert!(refusal(sign(&p, Some(&mixed), BOARD, 1)).contains("do not match"));
    let r = sign_change(&mixed, [0; 8], 1, &[public(&key(3))]);
    assert!(refusal(r).contains("do not match"));
}

#[test]
fn an_owner_change_is_signed_for_one_device() {
    let (old, new) = (key(1), public(&key(2)));
    let b = sign_change(&old, [9, 8, 7, 6, 5, 4, 0, 0], 5, &[new]).unwrap();
    let c = OwnerChange::parse(&b).unwrap();
    assert_eq!((c.device_id(), c.seq()), ([9, 8, 7, 6, 5, 4, 0, 0], 5));
    c.verify([public(&old)].iter()).unwrap();
    assert!(refusal(sign_change(&old, [0; 8], 5, &[new, new])).contains("twice"));
    assert!(refusal(sign_change(&old, [0; 8], 5, &[new; 5])).contains("at most 4"));
    assert!(sign_change(&old, [0; 8], 5, &[]).is_err());
}
