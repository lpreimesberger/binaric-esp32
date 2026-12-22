//! Compiles the test app on the PC, so the device checks hashes that another compiler computed.

use binaric::{bundle::Bundle, bytecode::compile_to_bytecode, hash::canonicalize_and_hash};
use kernel_core::manifest::{encode_body, Entry, MAX_MANIFEST};
use std::{env, fs, path::Path};

/// Adds 3 to its state in every tick, through a call to a second cell.
const STEP: &str = "(program [] ((%x i64)) -> (i64)
  (%n (const i64 3)) (%r (prim add %x %n)) (results %r))";
const ROOT: &str = "(program [] ((%t i64) (%s i64)) -> (bool i64 i64)
  (%ok (const bool true)) (%zero (const i64 0)) (%r (call @step %s)) (results %ok %zero %r))";

fn main() {
    println!("cargo:rustc-link-arg=-Tlinkall.x");
    println!("cargo:rerun-if-changed=build.rs");
    let out = env::var("OUT_DIR").unwrap();
    let out = Path::new(&out);

    let dir = out.join("store");
    let _ = fs::remove_dir_all(&dir);
    let store = binaric::store::Store::open(&dir).unwrap();
    for (name, source) in [("step", STEP), ("root", ROOT)] {
        let p = binaric::sexpr::parse_program_with_resolver(source, Some(&store)).unwrap();
        let hash = store.put(&canonicalize_and_hash(&p).unwrap()).unwrap();
        store.bind_name(name, hash).unwrap();
    }
    let (_, bundle) = Bundle::export_from_store(&store, &["root".into()], true, None).unwrap();
    let mut cells: Vec<_> = bundle
        .objects
        .iter()
        .map(|(h, p)| (h.0, compile_to_bytecode(p).to_exec_bytes()))
        .collect();
    cells.sort();

    let entries: Vec<_> = cells
        .iter()
        .map(|(h, b)| Entry {
            core_hash: *h,
            blob_hash: kernel_core::hash(b),
            len: b.len() as u32,
        })
        .collect();
    let root = store.resolve_name("root").unwrap().0;
    let mut manifest = [0; MAX_MANIFEST];
    let n = encode_body(&mut manifest, None, *b"emulator", 1, &root, &entries).unwrap();
    fs::write(out.join("manifest.bin"), &manifest[..n]).unwrap();
    assert_eq!(cells.len(), 2);
    for (i, (_, b)) in cells.iter().enumerate() {
        fs::write(out.join(format!("cell{i}.bin")), b).unwrap();
    }
}
