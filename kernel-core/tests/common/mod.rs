#![allow(dead_code)]
use kernel_core::flash::*;
use kernel_core::{Error, Hash, Result};

/// Covers the state and cell partitions. `cut_at = Some(n)` tears mutation number `n`
/// (half of it lands, or `land` bytes), then every operation fails until `power_on`.
#[derive(Clone)]
pub struct SimFlash {
    pub mem: Vec<u8>,
    pub mutations: usize,
    pub cut_at: Option<usize>,
    pub dead: bool,
    pub land: Option<usize>,
    pub bytes_read: usize,
    pub largest_read: usize,
}

impl SimFlash {
    pub fn new() -> Self {
        let len = (CELLS_END - STATE_BASE) as usize;
        Self {
            mem: vec![0xFF; len],
            mutations: 0,
            cut_at: None,
            dead: false,
            land: None,
            bytes_read: 0,
            largest_read: 0,
        }
    }
    pub fn power_on(&mut self) {
        self.dead = false;
        self.cut_at = None;
        self.land = None;
        self.mutations = 0;
    }
    fn at(off: u32) -> usize {
        (off - STATE_BASE) as usize
    }
    /// Returns how many of `len` bytes land.
    fn mutate(&mut self, len: usize) -> Result<usize> {
        if self.dead {
            return Err(Error::Flash);
        }
        let n = self.mutations;
        self.mutations += 1;
        if self.cut_at == Some(n) {
            self.dead = true;
            return Ok(self.land.unwrap_or(len / 2).min(len));
        }
        Ok(len)
    }
}

impl Flash for SimFlash {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()> {
        if self.dead {
            return Err(Error::Flash);
        }
        self.bytes_read += buf.len();
        self.largest_read = self.largest_read.max(buf.len());
        let a = Self::at(off);
        buf.copy_from_slice(&self.mem[a..a + buf.len()]);
        Ok(())
    }
    fn erase_sector(&mut self, off: u32) -> Result<()> {
        assert_eq!(off % SECTOR, 0);
        let n = self.mutate(SECTOR as usize)?;
        let a = Self::at(off);
        self.mem[a..a + n].fill(0xFF);
        if self.dead {
            Err(Error::Flash)
        } else {
            Ok(())
        }
    }
    fn write(&mut self, off: u32, bytes: &[u8]) -> Result<()> {
        assert_eq!((off % 4, bytes.len() % 4), (0, 0), "unaligned write");
        let n = self.mutate(bytes.len())?;
        let a = Self::at(off);
        for (m, b) in self.mem[a..a + n].iter_mut().zip(bytes) {
            assert_eq!(*m & *b, *b, "write without erase");
            *m &= *b;
        }
        if self.dead {
            Err(Error::Flash)
        } else {
            Ok(())
        }
    }
}

use fips204::ml_dsa_87;
use fips204::traits::{SerDes, Signer};
use kernel_core::manifest::{encode_body, Entry};
use kernel_core::owners::{encode_change, encode_claim, MAX_CHANGE, MAX_CLAIM, OWNERS_CTX};
use kernel_core::sig::OwnerKey;

pub const BOARD: [u8; 8] = *b"fnk0104\0";

pub struct Key {
    pub pk: [u8; 2592],
    sk: ml_dsa_87::PrivateKey,
}
impl Key {
    pub fn new() -> Self {
        let (pk, sk) = ml_dsa_87::try_keygen().unwrap();
        Self {
            pk: pk.into_bytes(),
            sk,
        }
    }
    pub fn sign(&self, msg: &[u8], ctx: &[u8]) -> Vec<u8> {
        self.sk.try_sign(msg, ctx).unwrap().to_vec()
    }
}

pub fn entry(n: u8, blob: &[u8]) -> Entry {
    Entry {
        core_hash: [n; 32],
        blob_hash: kernel_core::hash(blob),
        len: blob.len() as u32,
    }
}

/// Signed by `key`, or unsigned when `None`. The root is the last entry.
pub fn manifest(key: Option<&Key>, seq: u32, target: [u8; 8], entries: &[Entry]) -> Vec<u8> {
    manifest_for(entries.last().unwrap().core_hash, key, seq, target, entries)
}

pub fn manifest_for(
    root: Hash,
    key: Option<&Key>,
    seq: u32,
    target: [u8; 8],
    entries: &[Entry],
) -> Vec<u8> {
    let mut out = vec![0; 8192];
    let n = encode_body(&mut out, key.map(|k| &k.pk), target, seq, &root, entries).unwrap();
    out.truncate(n);
    if let Some(k) = key {
        let sig = k.sign(&out, kernel_core::manifest::CTX);
        out.extend(sig);
    }
    out
}

/// A MAC, then the two zero bytes of §4.2.
pub const DEVICE: [u8; 8] = [0x24, 0x6f, 0x28, 1, 2, 3, 0, 0];

pub fn claim(min_seq: u32, keys: &[OwnerKey]) -> Vec<u8> {
    let mut out = vec![0; MAX_CLAIM];
    let n = encode_claim(&mut out, min_seq, keys).unwrap();
    out.truncate(n);
    out
}

/// Installs `keys` as the new owner set, signed by `signer`.
pub fn change(signer: &Key, device: [u8; 8], seq: u32, keys: &[OwnerKey]) -> Vec<u8> {
    let mut out = vec![0; MAX_CHANGE];
    let n = encode_change(&mut out, &signer.pk, device, seq, keys).unwrap();
    out.truncate(n);
    let sig = signer.sign(&out, OWNERS_CTX);
    out.extend(sig);
    out
}

/// A compiled app: its cells in manifest order.
#[derive(Clone)]
pub struct Cells {
    pub root: Hash,
    pub cells: Vec<(Hash, Vec<u8>)>,
}

impl Cells {
    pub fn entries(&self) -> Vec<Entry> {
        self.cells
            .iter()
            .map(|(h, b)| Entry {
                core_hash: *h,
                ..entry(0, b)
            })
            .collect()
    }
    pub fn manifest(&self, key: Option<&Key>, seq: u32) -> Vec<u8> {
        manifest_for(self.root, key, seq, BOARD, &self.entries())
    }
}

/// Compiles named `.sexpr` sources, callees first. The last one is the root.
pub fn compile(sources: &[(&str, &str)]) -> Cells {
    use binaric::{bundle::Bundle, bytecode::compile_to_bytecode, hash::canonicalize_and_hash};
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "store-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let store = binaric::store::Store::open(&dir).unwrap();
    for (name, src) in sources {
        let p = binaric::sexpr::parse_program_with_resolver(src, Some(&store))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let hash = store.put(&canonicalize_and_hash(&p).unwrap()).unwrap();
        store.bind_name(name, hash).unwrap();
    }
    let root = sources.last().unwrap().0.to_string();
    let (_, bundle) =
        Bundle::export_from_store(&store, std::slice::from_ref(&root), true, None).unwrap();
    let root = store.resolve_name(&root).unwrap().0;
    std::fs::remove_dir_all(&dir).unwrap();
    let cells = bundle.objects.iter();
    Cells {
        root,
        cells: cells
            .map(|(h, p)| (h.0, compile_to_bytecode(p).to_exec_bytes()))
            .collect(),
    }
}

/// A two-cell app: each tick adds `n` to its state.
pub fn counter(n: i64) -> Cells {
    let step = format!(
        "(program [] ((%x i64)) -> (i64) (%n (const i64 {n})) (%r (prim add %x %n)) (results %r))"
    );
    compile(&[("step", &step), ("root", COUNTER_ROOT)])
}
pub const COUNTER_ROOT: &str = "(program [] ((%t i64) (%s i64)) -> (bool i64 i64)
  (%ok (const bool true)) (%zero (const i64 0)) (%r (call @step %s)) (results %ok %zero %r))";

/// Hardware that always works and records what was asked of it.
#[derive(Default)]
pub struct Host {
    pub calls: Vec<&'static str>,
}

impl binaric_embed::EmbedHost for Host {
    fn stdout_write(&mut self, _: &str) {}
    fn kv_get(&mut self, _: &str) -> i64 {
        0
    }
    fn kv_put(&mut self, _: &str, _: i64) {}
    fn clock_now_ms(&mut self) -> i64 {
        0
    }
    fn led_write(&mut self, _: u16, _: &[u8]) -> (bool, i64) {
        self.calls.push("led");
        (true, 0)
    }
    fn tone_play(&mut self, _: u16, _: i64, _: i64, _: i64) -> (bool, i64) {
        self.calls.push("tone");
        (true, 0)
    }
    fn touch_read(&mut self, _: u16) -> (bool, i64, i64, i64, i64) {
        self.calls.push("touch");
        (true, 0, 0, 0, 0)
    }
}
