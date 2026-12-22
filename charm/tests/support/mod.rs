#![allow(dead_code)]
use binaric::bundle::*;
use binaric::hash::canonicalize_and_hash;
use binaric::store::Store;
use kernel_core::sig::OwnerKey;
use std::sync::atomic::{AtomicU32, Ordering};

/// Always the same key for the same seed.
pub fn key(seed: u8) -> BundleKeyFile {
    let (public, secret) = binaric_crypto_rt::mldsa87_keygen_from_seed(&[seed; 32]);
    key_file(SIG_ALG_ML_DSA_87, &public, &secret)
}
pub fn key_file(alg_id: u16, public: &[u8], secret: &[u8]) -> BundleKeyFile {
    BundleKeyFile {
        format: "binaric-key-v1".into(),
        alg: binaric_crypto_rt::alg_name(alg_id).unwrap().into(),
        alg_id,
        pubkey_hex: encode_hex_bytes(public),
        pubkey_sha256: String::new(),
        seckey_hex: encode_hex_bytes(secret),
    }
}
pub fn public_file(k: &BundleKeyFile) -> BundlePubKeyFile {
    BundlePubKeyFile {
        format: "binaric-pubkey-v1".into(),
        alg: k.alg.clone(),
        alg_id: k.alg_id,
        pubkey_hex: k.pubkey_hex.clone(),
        pubkey_sha256: k.pubkey_sha256.clone(),
    }
}
pub fn public(k: &BundleKeyFile) -> OwnerKey {
    charm::pack::owner_key(&public_file(k)).unwrap()
}

/// A `.bnr` with names, from `.sexpr` sources with callees first.
pub fn bundle(sources: &[(&str, &str)], roots: &[&str]) -> Vec<u8> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "bundle-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let store = Store::open(&dir).unwrap();
    for (name, src) in sources {
        let p = binaric::sexpr::parse_program_with_resolver(src, Some(&store))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let hash = store.put(&canonicalize_and_hash(&p).unwrap()).unwrap();
        store.bind_name(name, hash).unwrap();
    }
    let roots: Vec<String> = roots.iter().map(|r| r.to_string()).collect();
    let (bytes, _) = Bundle::export_from_store(&store, &roots, false, None).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    bytes
}

fn add(n: i64, then: &str) -> String {
    let (call, result) = match then {
        "" => (String::new(), "%y"),
        callee => (format!("(%z (call @{callee} %y))"), "%z"),
    };
    format!(
        "(program [] ((%x i64)) -> (i64) (%n (const i64 {n})) (%y (prim add %x %n)) {call}
           (results {result}))"
    )
}

/// `root` calls `mid` and `side`, and `mid` calls `leaf`. Each tick adds `leaf` + 110 to the
/// state. `other` is a second root that shares only `side`.
pub fn four_cells(leaf: i64) -> Vec<u8> {
    let root = |a: &str, b: &str| {
        format!(
            "(program [] ((%t i64) (%s i64)) -> (bool i64 i64)
               (%ok (const bool true)) (%zero (const i64 0))
               (%a (call @{a} %s)) (%b (call @{b} %a)) (results %ok %zero %b))"
        )
    };
    bundle(
        &[
            ("leaf", &add(leaf, "")),
            ("mid", &add(10, "leaf")),
            ("side", &add(100, "")),
            ("root", &root("mid", "side")),
            ("other", &root("side", "side")),
        ],
        &["root", "other"],
    )
}

/// Runs out of fuel in its first tick.
pub fn trap() -> Vec<u8> {
    let src = "(program [] ((%t i64)) -> (bool i64)
      (%r (theta ((%x i64 %t)) (%again (const bool true)) (results %again %x)))
      (%ok (const bool true)) (results %ok %r))";
    bundle(&[("trap", src)], &["trap"])
}
