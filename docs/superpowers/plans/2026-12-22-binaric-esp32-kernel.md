# Binaric ESP32 Kernel v1 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Binaric kernel for the Freenove FNK0104 that can be claimed by owner keys, runs only their signed apps, and updates by sending only changed cells over USB.

**Architecture:** `kernel-core` holds every security decision as hardware-free `no_std` code, tested on the PC against simulated flash with power cuts. `firmware` adapts it to the ESP32-S3 and reuses the existing Binaric drivers. `charm` is the PC tool, sharing `kernel-core`'s formats so both ends use one codec.

**Tech Stack:** Rust; `binaric-embed`, `binaric`, `binaric-crypto-rt` (pinned git); `blake3`, `mldsa87-verify` (vendored mldsa-native; `fips204` in tests only); `esp-hal` 1.3, `esp-storage` 0.11; `serialport` 4; `espflash` 4.7.

**Spec:** `docs/superpowers/specs/2026-12-22-binaric-esp32-kernel-design.md`. Section numbers (§) below refer to it. The spec wins if the two disagree.

---

## Ground rules

- Work on branch `esp32-kernel-v1`, never on `main`. Do not push.
- `$BINARIC` means `~/orca/workspaces/binaric/porgy`. **Read-only.** Copy from it; never edit it.
- Never commit `*.bkey.json`. Never run `espefuse`, or any command that burns eFuses.
- Tasks 1-8 need no hardware. Do not open `/dev/ttyACM0` before Task 9.
- Only one process may use the serial port at a time, so board steps run in sequence.
- Give every command a timeout. Build host and firmware crates in parallel where possible: they use separate target directories.
- Firmware builds need `source ~/export-esp.sh` first.

## Verified before writing this plan

- `compile_to_bytecode(prog).to_exec_bytes()` works per bundle object, and `vm_exec` with `SliceResolver` runs a call between two such cells.
- `mldsa87_sign(seckey, msg, ctx)` verifies with `fips204` under our own context, and fails under `BOTA_CTX`.
- `esp-storage` and `blake3` (`pure`) build together for `xtensa-esp32s3-none-elf`, and so does `mldsa87-verify`.
- `espflash` accepts the partition table in Task 9.
- `XipImage` is about 2.1 KB (measured on a 64-bit PC), `VmScratch<160, 1024>` about 6.5 KB.

## File structure

```text
Cargo.toml                 workspace: kernel-core, charm, firmware-logic, mldsa87-verify (firmware excluded: other toolchain)
.gitignore
mldsa87-verify/            ML-DSA-87 verification in 15 KB of stack, from vendored C
kernel-core/src/
  lib.rs                   module list, Error
  flash.rs                 Flash trait, partition constants
  sig.rs                   ML-DSA-87 verify, key ids
  manifest.rs              BMAN parse, verify, encode (§4.1)
  owners.rs                BOWN, BCLM, fingerprint (§4.2, §4.3)
  state.rs                 two-bank snapshot (§5.1)
  cells.rs                 cell slots (§5.2)
  app.rs                   policy and entry-signature checks, RAM layout (§6.3, §8)
  kernel.rs                offer, fill, commit, trial, claim, reset (§6, §7)
  button.rs                debounced BOOT: accept a claim, or factory reset (§7)
  proto/                   frames, uploads, status block (§9)
kernel-core/tests/         common/mod.rs (SimFlash, fixtures), one file per module
charm/src/
  main.rs                  arguments, exit codes
  pack.rs                  bundle -> cells -> signed manifest
  link.rs                  serial port, framing, retries
  output.rs                the filter for everything printed
  commands.rs              status, claim, push, owners, reset
charm/tests/loopback.rs    charm against kernel-core in-process
firmware-logic/            what the firmware needs no hardware for, tested on the PC: flash range and
                           alignment, tick limit, watchdog times, crash counter, bounded USB I/O
firmware/                  standalone crate, channel "esp"
  partitions.csv
  src/main.rs              boot, run loop
  src/board.rs             drivers and EmbedHost (from $BINARIC)
  src/flash.rs             Flash over esp-storage
  src/usb.rs               non-blocking frame I/O
  src/ui.rs                claim prompt, reset countdown, idle screen
  src/sys.rs               clock, watchdog, BOOT button
  src/stack.rs             high-water mark
tools/stack.py             worst-case stack of functions in a firmware image
tools/emulator/run.sh      self-test, push and restart on an emulated ESP32-S3, no board needed
tools/install.sh           first install; --backup before it, --kernel-only after it
examples/                  demo apps for the acceptance run
```

---

### Task 1: Workspace, errors, simulated flash

**Files:** Create `Cargo.toml`, `.gitignore`, `kernel-core/Cargo.toml`, `kernel-core/src/{lib,flash}.rs`, `kernel-core/tests/common/mod.rs`, `kernel-core/tests/flash.rs`

- [ ] **Step 1: Branch and scaffold**

```bash
git switch -c esp32-kernel-v1
```

`.gitignore`:
```text
target/
backups/
*.bkey.json
```

`Cargo.toml` (add `"charm"` in Task 7):
```toml
[workspace]
resolver = "2"
members = ["kernel-core"]
exclude = ["firmware"]
```

`kernel-core/Cargo.toml`:
```toml
[package]
name = "kernel-core"
version = "0.1.0"
edition = "2021"
license = "MIT OR Apache-2.0"

[dependencies]
binaric-embed = { git = "https://github.com/lpreimesberger/Binaric.git", rev = "f4acac54ad641598661f8e832fc4a33cf232e1da" }
blake3 = { version = "1", default-features = false, features = ["pure"] }
fips204 = { version = "0.5", default-features = false, features = ["ml-dsa-87"] }

[dev-dependencies]
binaric = { git = "https://github.com/lpreimesberger/Binaric.git", rev = "f4acac54ad641598661f8e832fc4a33cf232e1da" }
binaric-crypto-rt = { git = "https://github.com/lpreimesberger/Binaric.git", rev = "f4acac54ad641598661f8e832fc4a33cf232e1da" }
fips204 = { version = "0.5", default-features = false, features = ["ml-dsa-87", "default-rng"] }

[profile.test]
opt-level = 2
```

Move `[profile.test]` to the workspace `Cargo.toml` (Cargo ignores profiles in members). If the
git fetch asks for credentials, set `CARGO_NET_GIT_FETCH_WITH_CLI=true`.

- [ ] **Step 2: Error and flash modules**

`kernel-core/src/lib.rs`:
```rust
#![no_std]
#![forbid(unsafe_code)]

pub mod flash;

/// Also the wire result codes (§9); 0 is success. Never renumber.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Error {
    Malformed = 1,
    WrongTarget = 2,
    UnknownKey = 3,
    Replay = 4,
    BadSignature = 5,
    Unsigned = 6,
    AlreadyClaimed = 7,
    NotClaimed = 8,
    Corrupt = 9,
    WrongDevice = 10,
    UnexpectedCell = 11,
    HashMismatch = 12,
    MissingCells = 13,
    NothingPending = 14,
    BadImage = 15,
    PolicyDenied = 16,
    BadEntry = 17,
    Flash = 18,
    BadRequest = 19,
    AwaitingPresence = 20,
    AppFailed = 21,
}

pub type Result<T> = core::result::Result<T, Error>;
pub type Hash = [u8; 32];

pub fn hash(bytes: &[u8]) -> Hash {
    *blake3::hash(bytes).as_bytes()
}
```

`kernel-core/src/flash.rs`:
```rust
use crate::Result;

pub const SECTOR: u32 = 4096;
pub const STATE_BASE: u32 = 0x61_0000;
pub const CELLS_BASE: u32 = 0x62_0000;
pub const CELLS_END: u32 = CELLS_BASE + 0x20_0000;

/// NOR flash. Offsets are absolute. Writes are 4-byte aligned in offset and length and can only
/// clear bits; erase sets one 4 KiB sector to 0xFF.
pub trait Flash {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()>;
    fn erase_sector(&mut self, off: u32) -> Result<()>;
    fn write(&mut self, off: u32, bytes: &[u8]) -> Result<()>;
    /// `Ok` only if the chip answers right now. A chip that lost its connection can read as all
    /// 0xFF and ignore writes, without any error. So read something known not to be blank, the
    /// same way `read` does and past any cache, and compare it.
    fn alive(&mut self) -> Result<()>;
}
```
(`alive` was added after Task 7. The listings of Tasks 1 and 4 below predate it; the code wins.)

- [ ] **Step 3: Simulated flash with power cuts**

`kernel-core/tests/common/mod.rs`:
```rust
#![allow(dead_code)]
use kernel_core::flash::*;
use kernel_core::{Error, Result};

/// Covers the state and cell partitions. `cut_at = Some(n)` tears mutation number `n`
/// (half of it lands), then every operation fails until `power_on`.
#[derive(Clone)]
pub struct SimFlash {
    pub mem: Vec<u8>,
    pub mutations: usize,
    pub cut_at: Option<usize>,
    pub dead: bool,
}

impl SimFlash {
    pub fn new() -> Self {
        let len = (CELLS_END - STATE_BASE) as usize;
        Self { mem: vec![0xFF; len], mutations: 0, cut_at: None, dead: false }
    }
    pub fn power_on(&mut self) {
        self.dead = false;
        self.cut_at = None;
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
            return Ok(len / 2);
        }
        Ok(len)
    }
}

impl Flash for SimFlash {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()> {
        if self.dead {
            return Err(Error::Flash);
        }
        let a = Self::at(off);
        buf.copy_from_slice(&self.mem[a..a + buf.len()]);
        Ok(())
    }
    fn erase_sector(&mut self, off: u32) -> Result<()> {
        assert_eq!(off % SECTOR, 0);
        let n = self.mutate(SECTOR as usize)?;
        let a = Self::at(off);
        self.mem[a..a + n].fill(0xFF);
        if self.dead { Err(Error::Flash) } else { Ok(()) }
    }
    fn write(&mut self, off: u32, bytes: &[u8]) -> Result<()> {
        assert_eq!((off % 4, bytes.len() % 4), (0, 0), "unaligned write");
        let n = self.mutate(bytes.len())?;
        let a = Self::at(off);
        for (m, b) in self.mem[a..a + n].iter_mut().zip(bytes) {
            assert_eq!(*m & *b, *b, "write without erase");
            *m &= *b;
        }
        if self.dead { Err(Error::Flash) } else { Ok(()) }
    }
}
```

- [ ] **Step 4: Test the simulator**

`kernel-core/tests/flash.rs`:
```rust
mod common;
use common::SimFlash;
use kernel_core::flash::*;

#[test]
fn a_cut_write_lands_half_and_kills_the_device() {
    let mut f = SimFlash::new();
    f.cut_at = Some(1);
    f.write(STATE_BASE, &[1; 8]).unwrap();
    assert!(f.write(STATE_BASE + 8, &[2; 8]).is_err());
    assert!(f.read(STATE_BASE, &mut [0; 4]).is_err());
    f.power_on();
    let mut b = [0; 16];
    f.read(STATE_BASE, &mut b).unwrap();
    assert_eq!(b, [1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 0xFF, 0xFF, 0xFF, 0xFF]);
}
```

Run: `timeout 110 cargo test -p kernel-core --test flash`. Expected: 1 passed.

- [ ] **Step 5: Commit** `feat(core): workspace, errors and simulated flash`

---

### Task 2: Manifest format

**Files:** Create `kernel-core/src/{sig,manifest}.rs`, `kernel-core/tests/manifest.rs`; modify `lib.rs`, `tests/common/mod.rs`

- [ ] **Step 1: Write the failing tests**

Add to `tests/common/mod.rs`:
```rust
use fips204::ml_dsa_87;
use fips204::traits::{SerDes, Signer};
use kernel_core::manifest::{encode_body, Entry};

pub const BOARD: [u8; 8] = *b"fnk0104\0";

pub struct Key {
    pub pk: [u8; 2592],
    sk: ml_dsa_87::PrivateKey,
}
impl Key {
    pub fn new() -> Self {
        let (pk, sk) = ml_dsa_87::try_keygen().unwrap();
        Self { pk: pk.into_bytes(), sk }
    }
    pub fn sign(&self, msg: &[u8], ctx: &[u8]) -> Vec<u8> {
        self.sk.try_sign(msg, ctx).unwrap().to_vec()
    }
}

pub fn entry(n: u8, blob: &[u8]) -> Entry {
    Entry { core_hash: [n; 32], blob_hash: kernel_core::hash(blob), len: blob.len() as u32 }
}

/// Signed by `key`, or unsigned when `None`. The root is the last entry.
pub fn manifest(key: Option<&Key>, seq: u32, target: [u8; 8], entries: &[Entry]) -> Vec<u8> {
    let mut out = vec![0; 8192];
    let root = entries.last().unwrap().core_hash;
    let n = encode_body(&mut out, key.map(|k| &k.pk), target, seq, &root, entries).unwrap();
    out.truncate(n);
    if let Some(k) = key {
        let sig = k.sign(&out, kernel_core::manifest::CTX);
        out.extend(sig);
    }
    out
}
```

`kernel-core/tests/manifest.rs`:
```rust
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
        let ok = Manifest::parse(&t).and_then(|p| p.verify([&k.pk].into_iter())).is_ok();
        assert!(!ok, "byte {i} is not covered");
    }
}

#[test]
fn strangers_and_unsigned_are_refused() {
    let (k, s) = (Key::new(), Key::new());
    let m = manifest(Some(&s), 7, BOARD, &[entry(1, b"aa")]);
    assert_eq!(Manifest::parse(&m).unwrap().verify([&k.pk].into_iter()), Err(Error::UnknownKey));
    let m = manifest(None, 7, BOARD, &[entry(1, b"aa")]);
    assert_eq!(Manifest::parse(&m).unwrap().verify([&k.pk].into_iter()), Err(Error::Unsigned));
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
    let e = |n| kernel_core::manifest::Entry { core_hash: [n; 32], blob_hash: [n; 32], len: 32_704 };
    let mut out = [0; 8192];
    let two = kernel_core::manifest::encode_body(&mut out, None, BOARD, 1, &[1; 32], &[e(1), e(2)]);
    assert!(two.is_ok());
    let three =
        kernel_core::manifest::encode_body(&mut out, None, BOARD, 1, &[1; 32], &[e(1), e(2), e(3)]);
    assert_eq!(three, Err(Error::Malformed));
}
```

Run: `timeout 110 cargo test -p kernel-core --test manifest`. Expected: does not compile (`manifest` missing).

- [ ] **Step 2: Implement**

`kernel-core/src/sig.rs`:
```rust
use crate::{Error, Result};
use fips204::ml_dsa_87::PublicKey;
use fips204::traits::{SerDes, Verifier};

pub const PK_LEN: usize = 2592;
pub const SIG_LEN: usize = 4627;
pub const ALG_NONE: u8 = 0;
pub const ALG_MLDSA87: u8 = 2;
pub type OwnerKey = [u8; PK_LEN];

pub fn key_id(pk: &OwnerKey) -> [u8; 8] {
    let mut id = [0; 8];
    id.copy_from_slice(&pk[..8]);
    id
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
        verdict = match PublicKey::try_from_bytes(*pk) {
            Ok(k) if k.verify(msg, sig, ctx) => return Ok(()),
            _ => Err(Error::BadSignature),
        };
    }
    verdict
}
```

`kernel-core/src/manifest.rs`:
```rust
use crate::sig::{self, OwnerKey, ALG_MLDSA87, ALG_NONE, SIG_LEN};
use crate::{Error, Hash, Result};

pub const CTX: &[u8] = b"binaric-manifest/1";
pub const MAX_CELLS: usize = 16;
pub const MAX_CELL_LEN: u32 = 32_704;
pub const MAX_TOTAL: u32 = 65_536;
pub const HEAD: usize = 64;
pub const ENTRY: usize = 72;
pub const MAX_MANIFEST: usize = HEAD + MAX_CELLS * ENTRY + SIG_LEN;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub core_hash: Hash,
    pub blob_hash: Hash,
    pub len: u32,
}

/// A structurally valid manifest. Nothing in it is trusted until `verify` succeeds.
#[derive(Debug, Clone, Copy)]
pub struct Manifest<'a>(&'a [u8]);

fn arr<const N: usize>(b: &[u8], at: usize) -> [u8; N] {
    let mut out = [0; N];
    out.copy_from_slice(&b[at..at + N]);
    out
}

impl<'a> Manifest<'a> {
    pub fn parse(b: &'a [u8]) -> Result<Self> {
        if b.len() < HEAD + ENTRY || b[..4] != *b"BMAN" || b[4] != 1 {
            return Err(Error::Malformed);
        }
        let m = Self(b);
        let sig_len = match m.alg() {
            ALG_NONE if m.key_id() == [0; 8] => 0,
            ALG_MLDSA87 => SIG_LEN,
            _ => return Err(Error::Malformed),
        };
        let n = m.count();
        if n == 0
            || n > MAX_CELLS
            || b.len() != HEAD + n * ENTRY + sig_len
            || arr::<4>(b, 28) != [0; 4]
        {
            return Err(Error::Malformed);
        }
        let (mut total, mut has_root) = (0, false);
        for i in 0..n {
            let e = m.entry(i);
            if e.len == 0
                || e.len > MAX_CELL_LEN
                || arr::<4>(b, HEAD + i * ENTRY + 68) != [0; 4]
                || (i > 0 && m.entry(i - 1).core_hash >= e.core_hash)
            {
                return Err(Error::Malformed);
            }
            total += e.len;
            has_root |= e.core_hash == m.root();
        }
        if total > MAX_TOTAL || !has_root {
            return Err(Error::Malformed);
        }
        Ok(m)
    }

    pub fn alg(&self) -> u8 {
        self.0[5]
    }
    pub fn count(&self) -> usize {
        u16::from_le_bytes(arr(self.0, 6)) as usize
    }
    pub fn key_id(&self) -> [u8; 8] {
        arr(self.0, 8)
    }
    pub fn target(&self) -> [u8; 8] {
        arr(self.0, 16)
    }
    pub fn seq(&self) -> u32 {
        u32::from_le_bytes(arr(self.0, 24))
    }
    pub fn root(&self) -> Hash {
        arr(self.0, 32)
    }
    pub fn entry(&self, i: usize) -> Entry {
        let at = HEAD + i * ENTRY;
        Entry {
            core_hash: arr(self.0, at),
            blob_hash: arr(self.0, at + 32),
            len: u32::from_le_bytes(arr(self.0, at + 64)),
        }
    }
    pub fn entries(self) -> impl Iterator<Item = Entry> + 'a {
        (0..self.count()).map(move |i| self.entry(i))
    }
    pub fn verify<'k>(&self, keys: impl Iterator<Item = &'k OwnerKey>) -> Result<()> {
        if self.alg() == ALG_NONE {
            return Err(Error::Unsigned);
        }
        let (body, s) = self.0.split_at(HEAD + self.count() * ENTRY);
        sig::verify(keys, self.key_id(), body, s, CTX)
    }
}

/// Writes everything before the signature and returns its length. `entries` must be sorted.
/// With `signer`, the caller appends an ML-DSA-87 signature over exactly those bytes.
pub fn encode_body(
    out: &mut [u8],
    signer: Option<&OwnerKey>,
    target: [u8; 8],
    seq: u32,
    root: &Hash,
    entries: &[Entry],
) -> Result<usize> {
    let n = HEAD + entries.len() * ENTRY;
    if entries.is_empty() || entries.len() > MAX_CELLS || out.len() < n {
        return Err(Error::Malformed);
    }
    out[..n].fill(0);
    out[..4].copy_from_slice(b"BMAN");
    out[4] = 1;
    out[6..8].copy_from_slice(&(entries.len() as u16).to_le_bytes());
    out[16..24].copy_from_slice(&target);
    out[24..28].copy_from_slice(&seq.to_le_bytes());
    out[32..64].copy_from_slice(root);
    for (e, b) in entries.iter().zip(out[HEAD..n].chunks_exact_mut(ENTRY)) {
        b[..32].copy_from_slice(&e.core_hash);
        b[32..64].copy_from_slice(&e.blob_hash);
        b[64..68].copy_from_slice(&e.len.to_le_bytes());
    }
    Manifest::parse(&out[..n])?; // same rules for writer and reader
    if let Some(pk) = signer {
        out[5] = ALG_MLDSA87;
        out[8..16].copy_from_slice(&sig::key_id(pk));
    }
    Ok(n)
}
```

Add `pub mod manifest; pub mod sig;` to `lib.rs`.

- [ ] **Step 3: Run.** `timeout 110 cargo test -p kernel-core --test manifest`. Expected: 5 passed.
- [ ] **Step 4: Commit** `feat(core): signed cell manifest`

---

### Task 3: Claims and owner changes

**Files:** Create `kernel-core/src/owners.rs`, `kernel-core/tests/owners.rs`; modify `lib.rs`, `tests/common/mod.rs`

- [ ] **Step 1: Failing tests** for this interface (§4.2, §4.3):

```rust
pub const MAX_OWNERS: usize = 4;
pub const OWNERS_CTX: &[u8] = b"binaric-owners/1";
pub struct Claim<'a>(/* bytes */);        // parse, min_seq(), keys(), fingerprint() -> [u8; 8]
pub struct OwnerChange<'a>(/* bytes */);  // parse, device_id(), seq(), keys(), verify(current_keys)
pub fn encode_claim(out: &mut [u8], min_seq: u32, keys: &[OwnerKey]) -> Result<usize>;
pub fn encode_change(out: &mut [u8], signer: &OwnerKey, device_id: [u8; 8], seq: u32, keys: &[OwnerKey]) -> Result<usize>;
pub fn format_fingerprint(fp: [u8; 8]) -> [u8; 19]; // ASCII "xxxx-xxxx-xxxx-xxxx"
```

`keys()` returns `impl ExactSizeIterator<Item = &'a OwnerKey>`: use `as_chunks` or
`chunks_exact(PK_LEN).map(|c| c.try_into().unwrap())`, whose length `parse` already checked.

Tests, each its own `#[test]`:
  - `claim_round_trips` with 1 and 4 keys.
  - `claim_rejects_bad_shapes`: 0 or 5 keys, duplicate keys, truncation, trailing byte, nonzero reserved, format 2.
  - `fingerprint_covers_everything`: flipping any one byte of the claim changes it or makes parsing fail.
  - `change_verifies_with_a_current_owner` and `change_by_new_key_only_is_refused` (`UnknownKey`).
  - `change_signature_is_not_a_manifest_signature`: a signature made with `manifest::CTX` gives `BadSignature`.
  - `change_tampering_is_refused`: flip one byte in each header field, in each key and in the signature.

- [ ] **Step 2: Run, expect a compile failure.** `timeout 110 cargo test -p kernel-core --test owners`
- [ ] **Step 3: Implement**, reusing `sig::verify`. As in `manifest.rs`, encoders finish by running the parser's checks.
- [ ] **Step 4: Run, expect all pass. Commit** `feat(core): claims and owner changes`

---

### Task 4: Power-safe state

**Files:** Create `kernel-core/src/state.rs`, `kernel-core/tests/state.rs`; modify `lib.rs`

- [ ] **Step 1: Failing tests**

`kernel-core/tests/state.rs`:
```rust
mod common;
use common::SimFlash;
use kernel_core::state::*;

fn load(f: &mut SimFlash) -> (Loaded, Box<State>) {
    let (mut s, mut buf) = (Box::new(State::new()), vec![0; BANK]);
    let l = s.load(f, &mut buf).unwrap();
    (l, s)
}

#[test]
fn blank_flash_is_fresh() {
    assert_eq!(load(&mut SimFlash::new()).0, Loaded::Fresh);
}

#[test]
fn saves_and_reloads() {
    let mut f = SimFlash::new();
    let (_, mut s) = load(&mut f);
    let mut buf = vec![0; BANK];
    for floor in 1..=5 {
        s.seq_floor = floor;
        s.set_owners([[floor as u8; 2592]].iter());
        s.active.set(&[floor as u8; 100]);
        s.save(&mut f, &mut buf).unwrap();
        let (l, r) = load(&mut f);
        assert_eq!((l, r.seq_floor, r.active.get()), (Loaded::Valid, floor, &[floor as u8; 100][..]));
        assert_eq!(r.owners(), &[[floor as u8; 2592]]);
    }
}

#[test]
fn any_power_cut_leaves_old_or_new() {
    let mut base = SimFlash::new();
    let (_, mut s) = load(&mut base);
    let mut buf = vec![0; BANK];
    s.seq_floor = 1;
    s.save_both(&mut base, &mut buf).unwrap();
    let mut count = base.clone();
    count.power_on();
    let mut t = load(&mut count).1;
    t.seq_floor = 2;
    t.save_both(&mut count, &mut buf).unwrap();
    for cut in 0..count.mutations {
        let mut f = base.clone();
        f.power_on();
        let mut t = load(&mut f).1;
        f.cut_at = Some(cut);
        t.seq_floor = 2;
        assert!(t.save_both(&mut f, &mut buf).is_err());
        f.power_on();
        let (l, r) = load(&mut f);
        assert_eq!(l, Loaded::Valid, "cut {cut}");
        assert!(r.seq_floor == 1 || r.seq_floor == 2, "cut {cut}");
    }
}

#[test]
fn a_half_finished_ownership_write_asks_for_sync() {
    let mut f = SimFlash::new();
    let mut buf = vec![0; BANK];
    let mut s = State::new();
    s.save_both(&mut f, &mut buf).unwrap();
    assert!(!load(&mut f).1.unsynced);
    f.power_on();
    f.cut_at = Some(10); // 8 erases, body and header of the first bank, then the second bank
    s.set_owners([[7; 2592]].iter());
    assert!(s.save_both(&mut f, &mut buf).is_err());
    f.power_on();
    let (l, mut r) = load(&mut f);
    assert_eq!((l, r.owners().len(), r.unsynced), (Loaded::Valid, 1, true));
    r.save(&mut f, &mut buf).unwrap();
    assert!(!load(&mut f).1.unsynced);
}

#[test]
fn damage_during_an_update_is_corrupt_not_fresh() {
    let mut f = SimFlash::new();
    let mut buf = vec![0; BANK];
    let mut s = State::new();
    s.set_owners([[7; 2592]].iter());
    s.save_both(&mut f, &mut buf).unwrap(); // the second write went to bank 1
    f.mem[..BANK].fill(0xFF); // power lost after erasing the older bank
    assert_eq!(load(&mut f).0, Loaded::Valid);
    f.mem[BANK + 100] ^= 1;
    assert_eq!(load(&mut f).0, Loaded::Corrupt);
}

#[test]
fn damage_after_a_claim_is_corrupt_not_fresh() {
    let mut f = SimFlash::new();
    let mut s = State::new();
    let mut buf = vec![0; BANK];
    s.set_owners([[7; 2592]].iter());
    s.save_both(&mut f, &mut buf).unwrap();
    f.mem[100] ^= 1;
    let (l, r) = load(&mut f); // one good bank is enough
    assert_eq!((l, r.owners().len()), (Loaded::Valid, 1));
    f.mem[BANK + 100] ^= 1;
    assert_eq!(load(&mut f).0, Loaded::Corrupt);
}
```

Run: `timeout 110 cargo test -p kernel-core --test state`. Expected: does not compile.

- [ ] **Step 2: Implement** `kernel-core/src/state.rs`

```rust
use crate::flash::{Flash, SECTOR, STATE_BASE};
use crate::manifest::MAX_MANIFEST;
use crate::owners::MAX_OWNERS;
use crate::sig::{OwnerKey, PK_LEN};
use crate::{Error, Result};

pub const BANK: usize = 32 * 1024;
const HEAD: usize = 64; // magic, format, generation, body length, BLAKE3 at 16..48, zeros
const FIXED: usize = 12; // seq_floor u32, trial u8, owners u8, active len u16, prev len u16, unsynced u8, 0

/// A stored manifest, or nothing when empty.
pub struct Blob {
    len: usize,
    bytes: [u8; MAX_MANIFEST],
}

impl Blob {
    pub const fn new() -> Self {
        Self { len: 0, bytes: [0; MAX_MANIFEST] }
    }
    pub fn get(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// `b` must be at most `MAX_MANIFEST` bytes; a parsed manifest always is.
    pub fn set(&mut self, b: &[u8]) {
        self.bytes[..b.len()].copy_from_slice(b);
        self.len = b.len();
    }
    pub fn clear(&mut self) {
        self.len = 0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loaded {
    Fresh,
    Valid,
    Corrupt,
}

/// About 22 KB: keep it in a static on the device.
pub struct State {
    generation: u32,
    bank: u32,
    pub seq_floor: u32,
    /// 0: confirmed. 1..=3: boots so far on trial, counting the one that committed it.
    pub trial: u8,
    /// The other bank still holds older ownership: `save` once more before doing anything else.
    pub unsynced: bool,
    owner_count: usize,
    owner_keys: [OwnerKey; MAX_OWNERS],
    pub active: Blob,
    pub prev: Blob,
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn u16_at(b: &[u8], at: usize) -> usize {
    u16::from_le_bytes([b[at], b[at + 1]]) as usize
}

fn checksum(buf: &[u8], end: usize) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&buf[..16]);
    h.update(&buf[HEAD..end]);
    *h.finalize().as_bytes()
}

/// The end of the body if `buf` holds a valid bank.
fn valid_end(buf: &[u8]) -> Option<usize> {
    if buf[..4] != *b"BSTA" || u32_at(buf, 4) != 1 {
        return None;
    }
    let end = HEAD + u32_at(buf, 12) as usize;
    if end < HEAD + FIXED || end > BANK || buf[16..48] != checksum(buf, end) {
        return None;
    }
    let b = &buf[HEAD..end];
    let (owners, active, prev) = (b[5] as usize, u16_at(b, 6), u16_at(b, 8));
    let ok = owners <= MAX_OWNERS
        && active <= MAX_MANIFEST
        && prev <= MAX_MANIFEST
        && b[4] <= 3
        && b.len() == (FIXED + owners * PK_LEN + active + prev).next_multiple_of(4);
    ok.then_some(end)
}

impl State {
    pub const fn new() -> Self {
        Self {
            generation: 0,
            bank: 1,
            seq_floor: 0,
            trial: 0,
            unsynced: false,
            owner_count: 0,
            owner_keys: [[0; PK_LEN]; MAX_OWNERS],
            active: Blob::new(),
            prev: Blob::new(),
        }
    }

    pub fn owners(&self) -> &[OwnerKey] {
        &self.owner_keys[..self.owner_count]
    }
    /// At most `MAX_OWNERS` keys; a parsed claim or change always is.
    pub fn set_owners<'k>(&mut self, keys: impl Iterator<Item = &'k OwnerKey>) {
        self.owner_count = 0;
        for k in keys {
            self.owner_keys[self.owner_count] = *k;
            self.owner_count += 1;
        }
    }
    /// Forgets everything except which bank to write next.
    pub fn clear(&mut self) {
        self.seq_floor = 0;
        self.trial = 0;
        self.unsynced = false;
        self.owner_count = 0;
        self.active.clear();
        self.prev.clear();
    }

    pub fn load(&mut self, f: &mut impl Flash, buf: &mut [u8]) -> Result<Loaded> {
        let buf = &mut buf[..BANK];
        let (mut best, mut fresh) = (None, true);
        for bank in 0..2 {
            f.read(STATE_BASE + bank * BANK as u32, buf)?;
            fresh &= buf[..HEAD].iter().all(|b| *b == 0xFF);
            if valid_end(buf).is_some() {
                let g = u32_at(buf, 8);
                if best.is_none_or(|(_, b)| g > b) {
                    best = Some((bank, g));
                }
            }
        }
        self.clear();
        let Some((bank, generation)) = best else {
            (self.generation, self.bank) = (0, 1);
            return Ok(if fresh { Loaded::Fresh } else { Loaded::Corrupt });
        };
        f.read(STATE_BASE + bank * BANK as u32, buf)?;
        let end = valid_end(buf).ok_or(Error::Flash)?;
        let b = &buf[HEAD..end];
        (self.generation, self.bank) = (generation, bank);
        self.seq_floor = u32_at(b, 0);
        self.trial = b[4];
        self.unsynced = b[10] != 0;
        let keys_end = FIXED + b[5] as usize * PK_LEN;
        for (dst, src) in self.owner_keys.iter_mut().zip(b[FIXED..keys_end].chunks_exact(PK_LEN)) {
            dst.copy_from_slice(src);
        }
        self.owner_count = b[5] as usize;
        let active_end = keys_end + u16_at(b, 6);
        self.active.set(&b[keys_end..active_end]);
        self.prev.set(&b[active_end..active_end + u16_at(b, 8)]);
        Ok(Loaded::Valid)
    }

    /// Writes the older bank, header last. On error, reload before trusting `self` again.
    pub fn save(&mut self, f: &mut impl Flash, buf: &mut [u8]) -> Result<()> {
        self.write(f, buf, false)
    }

    fn write(&mut self, f: &mut impl Flash, buf: &mut [u8], unsynced: bool) -> Result<()> {
        let buf = &mut buf[..BANK];
        buf.fill(0);
        let mut at = HEAD + FIXED;
        let mut put = |bytes: &[u8]| {
            buf[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        };
        for k in &self.owner_keys[..self.owner_count] {
            put(k);
        }
        put(self.active.get());
        put(self.prev.get());
        let end = at.next_multiple_of(4);
        let b = &mut buf[HEAD..];
        b[..4].copy_from_slice(&self.seq_floor.to_le_bytes());
        b[4] = self.trial;
        b[5] = self.owner_count as u8;
        b[6..8].copy_from_slice(&(self.active.len as u16).to_le_bytes());
        b[8..10].copy_from_slice(&(self.prev.len as u16).to_le_bytes());
        b[10] = u8::from(unsynced);
        let generation = self.generation + 1;
        buf[..4].copy_from_slice(b"BSTA");
        buf[4] = 1;
        buf[8..12].copy_from_slice(&generation.to_le_bytes());
        buf[12..16].copy_from_slice(&((end - HEAD) as u32).to_le_bytes());
        let sum = checksum(buf, end);
        buf[16..48].copy_from_slice(&sum);

        let bank = self.bank ^ 1;
        let base = STATE_BASE + bank * BANK as u32;
        for s in 0..BANK as u32 / SECTOR {
            f.erase_sector(base + s * SECTOR)?;
        }
        f.write(base + HEAD as u32, &buf[HEAD..end])?;
        f.write(base, &buf[..HEAD])?;
        (self.generation, self.bank, self.unsynced) = (generation, bank, unsynced);
        Ok(())
    }

    /// For ownership transitions: leaves no older bank to fall back to.
    pub fn save_both(&mut self, f: &mut impl Flash, buf: &mut [u8]) -> Result<()> {
        self.write(f, buf, true)?;
        self.write(f, buf, false)
    }
}
```

- [ ] **Step 3: Run, expect 6 passed. Commit** `feat(core): two-bank power-safe state`

---

### Task 5: Cell store

**Files:** Create `kernel-core/src/cells.rs`, `kernel-core/tests/cells.rs`; modify `lib.rs`

- [ ] **Step 1: Failing tests** for this interface (§5.2):

```rust
pub const SLOTS: u32 = 64;
pub const SLOT: u32 = 32 * 1024;
/// The slot whose header and content both match, checking content in 256-byte chunks.
pub fn find(f: &mut impl Flash, e: &Entry) -> Result<Option<u32>>;
/// Reads a found cell and checks the hash of the bytes in `out` (not of the flash).
pub fn read(f: &mut impl Flash, slot: u32, e: &Entry, out: &mut [u8]) -> Result<()>;
/// Checks `bytes` against `e` first. Never touches a slot whose blob_hash is `in_use`,
/// unless that slot carries `e.blob_hash` itself and its content is damaged.
pub fn write(f: &mut impl Flash, e: &Entry, bytes: &[u8], in_use: impl Fn(&Hash) -> bool) -> Result<()>;
pub fn erase_all(f: &mut impl Flash) -> Result<()>;
```

Tests:
  - `write_then_find_and_read`, with lengths 1, 3, 4,032, 4,033 and 32,704 (alignment and sector edges).
  - `wrong_bytes_never_reach_flash`: `HashMismatch`, and `SimFlash.mutations` is unchanged.
  - `writing_a_present_cell_is_free`: a second write performs no mutations.
  - `in_use_cells_survive`: fill all 64 slots, mark 48 in use, write 200 new cells, and check all 48 still read back.
  - `a_full_store_is_an_error`: all 64 in use gives `Error::Flash`.
  - `every_power_cut_is_absent_or_whole`: cut at each mutation, then `find` returns `None` or a cell that reads back, and all in-use cells survive.
  - `damaged_content_is_absent_and_repairable`: flip one content byte; `find` is `None`; write again; `find` succeeds.

- [ ] **Step 2: Implement.** Order in `write`: hash check; return early if `find` succeeds; choose a slot (same `blob_hash` first, then not in use); erase `(64 + len)` rounded up to sectors; write the body padded with `0xFF` to 4 bytes; write the header last. Copy the final partial word through a 4-byte buffer.
- [ ] **Step 3: Run, expect all pass. Commit** `feat(core): content-addressed cell slots`

---

### Task 6: The kernel state machine

The security core. **Files:** Create `kernel-core/src/{app,kernel}.rs`, `kernel-core/tests/{app,kernel,power}.rs`; modify `lib.rs`, `tests/common/mod.rs`

- [ ] **Step 1: App checks, failing tests first.** Interface (`app.rs`, §6 step 3 and §8):

```rust
pub const ARENA: usize = 65_536;
pub const EFFECTS: u64 = binaric_embed::EFFECT_HW;
pub const GRANTS: HwGrants = HwGrants { touch: 1, audio: 1, led: 1, display: 1, ..HwGrants::NONE };

/// Where each cell sits in the arena, in manifest order.
#[derive(Clone, Copy)]
pub struct Layout { pub spans: [(u32, u32); MAX_CELLS], pub count: usize, pub root: usize }

/// The validated images; index `layout.root` is the entry. Unused places repeat image 0.
pub struct App<'a> { images: [XipImage<'a>; MAX_CELLS], count: usize, root: usize, has_state: bool }
impl<'a> App<'a> {
    pub fn validate(arena: &'a [u8], layout: &Layout, m: &Manifest) -> Result<Self>;
    /// One tick: returns (ok, err, next state). Any VM error is Error::AppFailed.
    pub fn tick<const R: usize, const S: usize>(&self, host: &mut dyn EmbedHost,
        scratch: &mut VmScratch<R, S>, tick: i64, state: i64) -> Result<(bool, i64, i64)>;
}
```

`validate`, per image: `XipImage::validate(bytes, EFFECTS)` (`EffectPolicyDenied` becomes
`PolicyDenied`, others `BadImage`); `core_hash` equals the manifest entry, else `HashMismatch`;
`check_grants(&GRANTS)`, else `PolicyDenied`; `num_regs` at most 160 (the firmware's
`VmScratch<160, 1024>`), else `BadImage`. Then the root signature must match §8 exactly,
else `BadEntry`. `tick` builds `HostArg`s from the root's own `arg_types`, uses 100,000 fuel and
`SliceResolver(&images[..count])`, and checks the shape of the results.

Fixtures: add `compile(&[(&str, &str)]) -> Vec<(Hash, Vec<u8>)>` to `tests/common/mod.rs`. It
writes named `.sexpr` sources into a temporary `binaric::store::Store`, callees first, exports
with `Bundle::export_from_store`, and compiles each of `bundle.objects` with
`compile_to_bytecode(p).to_exec_bytes()`. See `$BINARIC/tests/phase20d_v09b_spawn_embed.rs` for
existing store and embedded-VM test setup.

Tests: a two-cell app runs and carries state across ticks; `sketch_tick`, `ode_tick`,
`disco_tick`, `piano_tick` and `keys_tick` (copy the `.sexpr` files to `kernel-core/tests/apps/`)
validate; `rogue_pin` and `breathe_tick` are `PolicyDenied`; a duplicate cap, a missing tick, a
result that drops state, and swapped result caps are `BadEntry`; a cell with an edited header
`core_hash` is `HashMismatch`; an infinite `theta` is `AppFailed`; a missing callee is
`AppFailed`, not a panic.

- [ ] **Step 2: Kernel behaviour, failing tests first.** Interface (`kernel.rs`, §6 and §7):

```rust
pub struct Config { pub target: [u8; 8], pub device_id: [u8; 8] }
pub enum Ownership { Unclaimed, Claimed, Corrupt }
pub enum AppState { Idle, Trial, Confirmed }
pub enum Booted { Normal, RolledBack }

/// Large (about 60 KB with its scratch bank): lives in a static on the device.
pub struct Kernel<F: Flash> { /* flash, config, State, pending Blob + missing u16, bank buffer */ }

impl<F: Flash> Kernel<F> {
    pub const fn new(flash: F, config: Config) -> Self;
    /// Call once at reset. Loads state and advances or rolls back a trial. `crashes` is the RTC
    /// counter: updated here when `abnormal` (watchdog or panic reset); at 3, `load` gives None.
    pub fn boot(&mut self, abnormal: bool, crashes: &mut u8) -> Result<Booted>;
    pub fn ownership(&self) -> Ownership;
    pub fn app_state(&self) -> AppState;
    pub fn seq_floor(&self) -> u32;
    pub fn owners(&self) -> &[OwnerKey];
    pub fn last_error(&self) -> Option<Error>;
    /// Loads the app that should run. Tries active, then previous (§6). None means idle.
    pub fn load(&mut self, arena: &mut [u8; ARENA], crashes: &mut u8) -> Option<Layout>;
    pub fn running(&self) -> Option<Manifest<'_>>;

    pub fn offer(&mut self, manifest: &[u8]) -> Result<u16>;   // bitmap of missing cells
    pub fn put_cell(&mut self, bytes: &[u8]) -> Result<()>;
    /// Overwrites the arena. On error, call `load` again to resume the old app.
    pub fn commit(&mut self, arena: &mut [u8; ARENA]) -> Result<Layout>;
    pub fn drop_pending(&mut self);

    pub fn confirm(&mut self) -> Result<()>;      // after 100 good ticks; no write if confirmed
    pub fn app_failed(&mut self) -> Result<bool>; // true if it rolled back

    pub fn check_claim(&self, claim: &[u8]) -> Result<[u8; 8]>; // fingerprint; changes nothing
    pub fn accept_claim(&mut self, claim: &[u8], crashes: &mut u8) -> Result<()>; // caller has seen BOOT pressed
    pub fn change_owners(&mut self, change: &[u8], crashes: &mut u8) -> Result<()>;
    pub fn factory_reset(&mut self, crashes: &mut u8) -> Result<()>;
}
```

Rules that are easy to get wrong:
  1. Every method except `boot` and `factory_reset` returns `Corrupt` when state is corrupt; `load` returns `None`.
  2. `offer` checks in the order of §6 step 1 and performs **no** flash mutation. Claimed: verify and require `seq > floor`. Unclaimed: skip both.
  3. `commit` first repeats `offer`'s signer and sequence checks against current state. It re-hashes cells from flash into the arena, runs `App::validate`, and only then saves: `prev` = old `active`, `active` = pending, `trial = 1`, `seq_floor = seq` (claimed only).
     If the old `active` was still on trial, keep the existing `prev` instead: the last confirmed app must stay reachable.
  4. After any failed save, reload `State` from flash before returning.
  5. `boot` first handles `unsynced` (save once more) and `Fresh` (`save_both` an empty state). Then, `boot` with `trial` 1 or 2 increments and saves; with 3 it rolls back. A rollback sets `active = prev`, clears `prev`, sets `trial = 0`, and keeps `seq_floor`.
  6. If `active` fails its boot check but `prev` passes, make the same rollback persistent.
  7. `accept_claim` re-parses, requires `Unclaimed`, clears apps and pending, sets owners and floor, then `save_both`.
  8. `change_owners` checks device, signer, `seq > floor` and signature; drops any app the new set cannot verify, promoting a verifiable `prev`; drops pending; then `save_both`.
  9. `factory_reset` drops pending, runs `cells::erase_all`, then clears the state and calls `save_both`. This order means an unclaimed device never holds old cells.
  10. `boot` counts a crash only if the app was confirmed **before** this boot. Only power-on, a new app or owner, a factory reset, a rollback and `HEALTHY_MS` of healthy running zero the counter. The idle state it causes is not persisted.
  11. `erase_all` skips blank slots, so an interrupted reset makes progress when repeated.
  12. `in_use` for `cells::write` covers active, previous **and** pending.

Tests in `kernel.rs`, one `#[test]` each:
  - unclaimed runs unsigned; claimed refuses unsigned, stranger, wrong board, replay (same and lower seq), and a tampered manifest, all with `mutations` unchanged and the old app still loading;
  - `put_cell` without an offer, with an unlisted cell, and with wrong bytes;
  - `commit` with missing cells, and with a policy-breaking app: the old app still loads;
  - changing one leaf of a four-cell app reports exactly the changed path as missing;
  - trial: confirm; `app_failed` rolls back; third boot rolls back; no previous app means idle; two bad pushes in a row still return to the last confirmed app; the floor never drops;
  - crashes: a trial app that hangs on three boots ends up **running** the previous app, not idle; a confirmed app that crashes three times idles, and a new commit recovers it; `confirm` on a confirmed app performs no mutation;
  - claim wipes the app; a second claim is `AlreadyClaimed`; a manifest signed before reset is `Replay` after reset and re-claim with a later `min_seq`;
  - owner change adds, rotates and removes keys, is refused on another `device_id`, and drops the removed owner's app;
  - a manifest offered and filled before a claim, an owner change or a reset cannot be committed after it (`NothingPending`);
  - corrupt state refuses everything, and `factory_reset` recovers it;
  - 200 alternating updates succeed.

- [ ] **Step 3: Power-cut tests** (`power.rs`). For claim, first push, update push, confirm, rollback, owner change, and reset from valid and from corrupt state: count mutations on a clean run, then repeat with a cut at each one, power on, and `boot` + `load`. Assert ownership and app are exactly the before or after state, with two exceptions: an interrupted reset may leave the device owned with no app, and an interrupted very first boot may be corrupt. Assert that repeating the operation (or `factory_reset`, if corrupt) succeeds.
  Reuse keys and signed manifests across cuts, and split operations into separate `#[test]`s so they run in parallel. Target: under a minute in total.
- [ ] **Step 4: Implement until green**

Run in one call, in parallel once built:
```bash
timeout 110 cargo test -p kernel-core --no-run
for t in app kernel power; do timeout 110 cargo test -q -p kernel-core --test $t & done; wait
```

- [ ] **Step 5: Commit** `feat(core): claim, update, trial and reset state machine`
- [ ] **Step 6: Independent security review** of `kernel-core` against §1 and §6-7 (@superpowers:requesting-code-review). Fix findings with a failing test first.

---

### Task 7: Protocol and the `charm` tool

**Files:** Create `kernel-core/src/proto.rs`, `kernel-core/tests/proto.rs`, `charm/Cargo.toml`, `charm/src/{main,pack,link,commands}.rs`, `charm/tests/loopback.rs`; modify `Cargo.toml`, `lib.rs`

- [ ] **Step 1: Protocol, tests first** (§9):

```rust
pub const MAX_PAYLOAD: usize = 1040;
pub const MAX_FRAME: usize = 6 + MAX_PAYLOAD + 4;
pub fn encode_frame(out: &mut [u8], kind: u8, id: u8, payload: &[u8]) -> Result<usize>;
/// Byte-at-a-time; resynchronizes on `B1 4E` after noise or a bad check.
pub struct Decoder { /* MAX_FRAME buffer */ }
impl Decoder { pub fn push(&mut self, byte: u8) -> Option<(u8, u8, usize)>; pub fn payload(&self) -> &[u8]; }

pub enum Action { None, Commit, ClaimRequested([u8; 8]), OwnersChanged }
/// Upload buffer (32,704 bytes) plus claim progress. `now_ms` drives the timeouts.
pub struct Session { /* .. */ }
impl Session {
    pub fn handle<F: Flash>(&mut self, k: &mut Kernel<F>, crashes: &mut u8, kind: u8, payload: &[u8], now_ms: u64,
        reply: &mut [u8; MAX_PAYLOAD]) -> (usize, Action);
    pub fn prompt_shown(&mut self, now_ms: u64);
    pub fn prompt_since(&mut self, now_ms: u64) -> Option<u64>;     // for Button::sample
    pub fn claim_bytes(&mut self, now_ms: u64) -> Option<&[u8]>;
    pub fn finish_claim(&mut self, accepted: bool, now_ms: u64);
    pub fn reset(&mut self, now_ms: u64);                           // after a factory reset
}
pub struct Status { /* the §9 fields */ }  // encode, decode
```

`COMMIT` returns `Action::Commit`; the run loop performs it between ticks and then replies.
Tests: round trip; log text and a corrupted frame between good frames; every length; an upload
with a gap, an overlap, an overrun, a wrong hash, an oversized `BEGIN` or a 5-second stall; a claim
times out after 30 seconds and refuses everything but `STATUS` while it waits; accepting a claim or
owner change drops partial uploads; status round trip; 100,000 pseudo-random bytes (fixed seed) never panic.

- [ ] **Step 2: Packing, tests first** (`charm/src/pack.rs`):

```rust
pub struct Package { pub cells: Vec<(Entry, Vec<u8>)>, pub root: Hash, pub names: HashMap<Hash, String> }
pub fn pack(bnr: &[u8], root: Option<&str>, trust: &[TrustedPubKey]) -> anyhow::Result<Package>;
pub fn sign(p: &Package, key: Option<&BundleKeyFile>, target: [u8; 8], seq: u32) -> anyhow::Result<Vec<u8>>;
```

`pack` loads with `Bundle::from_bytes`, applies `verify_against_trusted` when `trust` is not
empty, and walks the chosen root's call closure (a bundle may have several roots) with
`Bundle::select_root` and `CommittedProgram::call_targets()`, as `Bundle::from_bytes` does. It reports device limits by cell name (count, size, total), and
runs `App::validate` so a bad app fails on the PC. `sign` uses `binaric_crypto_rt::mldsa87_sign`
with `manifest::CTX`, and refuses Ed25519 keys with a clear message.
Tests: only the chosen root's closure is packed; an untrusted author is refused; the output is
deterministic apart from the signature; the signed manifest verifies.

- [ ] **Step 3: Commands over a transport trait**

```rust
pub trait Transport { fn request(&mut self, kind: u8, payload: &[u8]) -> anyhow::Result<Vec<u8>>; }
```

`link.rs` implements it with `serialport`: 3-second reply timeout, no automatic retry of
`COMMIT` (query `STATUS` instead), and log text copied to stderr with `--verbose`. The default
port is the only USB device with id `303a:1001`; with several, require `--port`. **Opening the
port must not reset the board**: check how DTR and RTS behave on the USB-Serial-JTAG peripheral
and set both explicitly.

`tests/loopback.rs` implements `Transport` with a real `Session` + `Kernel<SimFlash>` and runs the
real command functions: claim, push, push again (nothing sent), change one leaf (only the path
sent), stranger refused, owner rotation, reset.

- [ ] **Step 4: Run everything, commit** `feat(charm): claim, push and owner management over USB framing`

Run: `timeout 110 cargo test --workspace && timeout 110 cargo clippy --workspace --all-targets -- -D warnings`

---

### Task 8: Firmware

**Files:** Create everything under `firmware/`

- [ ] **Step 1: Copy the base.** From `$BINARIC/firmware/esp32s3`: `Cargo.toml`, `Cargo.lock`, `build.rs`, `rust-toolchain.toml`, `.cargo/config.toml`, **`.cargo/esp-config.toml`** (the build fails without it), but not `patches/`: with `esp-hal` 1.3.0 and `xtensa-lx-rt` 0.24.0 the patched reset code is upstream, and the emulator boots without the patch. Point `binaric-embed` at the pinned git revision, add `kernel-core = { path = "../kernel-core" }` and `esp-storage = { version = "0.11.0", features = ["esp32s3"] }`, and remove `embedded-sdmmc`.
- [ ] **Step 2: Extract drivers.** Move the LCD, touch, codec, audio, LED and `EmbedHost` code from `$BINARIC/firmware/esp32s3/src/bin/main.rs` to `src/board.rs`. Drop the SD card, demo apps, OTA code and event watchers. A failed codec or touch controller must log and make its contract return `EIO`, not halt. A failed display still halts: claiming needs it. Add the 2-second tick deadline (§8): every contract and every internal wait checks it, samples BOOT, and returns `EIO` once it has passed; the run loop then treats the tick as failed.
- [ ] **Step 3: Flash adapter** over `FlashStorage::{read_nor, write_nor, erase}`. Refuse any offset outside `STATE_BASE..CELLS_END`, so a kernel bug cannot overwrite the kernel. Handle `esp-storage`'s alignment rules with a small word-aligned bounce buffer.
  `alive()` reads the first word at `0x10000` and returns `Error::Flash` unless its first byte is `0xE9`, the magic of the kernel image. It must use the same `read_nor` path as `read`, not the memory-mapped cache, which would answer even if the chip does not, and it must not remember an earlier result. Clear the buffer to 0 before every read. This is the only access outside the range, and no write or erase gets such an exception. The kernel relies on it before it believes that flash is blank (spec §5.1), so never stub it with `Ok(())`.
- [ ] **Step 4: USB and screens.** `usb.rs`: feed available bytes to `Decoder` without blocking; once a frame has started, keep reading for at most 200 ms. `println!` and replies share the port, so write each frame whole from the main loop. `ui.rs`: idle screen (ownership, app state), claim prompt with fingerprint, reset countdown, corrupt notice.
- [ ] **Step 5: Run loop**

```text
init board; enable the 10 s watchdog; self_test(), and stop here if it fails; kernel.boot()
    # boot gets the reset reason and the RTC-memory crash counter; set that to 0 at power-on
loop:                                      # one app lifetime
    layout = kernel.load(arena)            # None -> idle screen
    app = App::validate(arena, layout)
    tick = 0, state = 0
    loop:
        feed watchdog; push at most 1 KB of USB data to the Decoder -> Session.handle
        ClaimRequested  -> draw the prompt completely, then session.prompt_shown(now)
        press = button.sample(BOOT is low, now, session.prompt_since(now))
        Pressed         -> kernel.accept_claim(session.claim_bytes(now)); session.finish_claim(ok, now);
                           restart outer
        Held10s         -> kernel.factory_reset; session.reset(now), even if it failed; restart outer
        claim_bytes(now) is Some -> keep the prompt, or the countdown from button.held_ms(now); no ticks
        Commit          -> leave the inner loop (frees the arena), kernel.commit, reply, restart outer
        OwnersChanged   -> restart outer
        BOOT is down, or was in the last 30 ms -> no tick (Boot::may_run)
        app.tick(..)    -> with the watchdog at 2.6 s instead of 10 s
                           Ok: tick += 1, healthy(now), confirm() at 100 good ticks,
                           next tick starts at least 10 ms after this one
                           Err: app_failed(); if not rolled back, wait 1 s without blocking USB; restart outer
```

All decisions about the button are in `kernel_core::button` and `Session`; the firmware only samples
the pin. Contracts and internal waits sample it too, with no prompt, and end the tick on
`Held10s`, which is returned only once. Samples must never be more than a second apart, or a hold starts again.
After `kernel.ready()` fails with `Flash`, the screen says to restart the device; with `Corrupt`, to
hold BOOT for a factory reset. A hostile USB stream can cost 1 KB of hashing for every 2 bytes, which is
why the Decoder gets a limited number of bytes per pass.

The button is active low on GPIO0. The app pauses while a prompt is on screen, and restarts from
tick 0 afterwards so it can redraw. Erasing all cell slots takes longer than the watchdog, so
`factory_reset` needs a feed: give the flash adapter a hook that feeds it after every erase
and every `alive()`: a reset also reads all the slots twice.

Memory. Worst cases on the device, from `tools/stack.py` (opt-level `s`, fat LTO) and confirmed with
a painted stack in Espressif's emulator:

| Bytes | What |
|---|---|
| 34,320 | `App`, the images: in the run loop's frame while an app runs (33.5 KiB) |
| 87,856 | `Kernel::load` (`commit` is 87,808): `App::validate` holds a second `App` |
| 87,056 | `App::validate` called from the run loop, including the caller's `App` |
| 17,920 | `Session::handle`, on top of the running `App`; 14,784 of it is the ML-DSA-87 check |
| 11,120 | `App::tick`, on top of the `App`, without the drivers it calls |

The stack needs 88 KB for the deepest of these, about 14 KB for the VM's recursion over types at its
table limits (an estimate: the tool counts one round), 4 KB for interrupts, 8 KB for the run loop
and drivers, and the 16 KiB that must remain (Task 9). That makes **128 KiB**. So:
  - keep one app's lifetime (`App::validate` and the tick loop) in its own `#[inline(never)]`
    function, and call `load` and `commit` outside it. Otherwise its `App` is on the stack during
    `commit` too, and the peak is 122 KB before any allowance;
  - put the arena in an uninitialized `#[esp_hal::ram(reclaimed)]` static (65,552 bytes on the S3, 16 more than the arena).
    It is still needed. Of the 342 KB main segment, `Kernel` takes 61 KB, `Session` 33 KB,
    `VmScratch` 6 KB, and the existing firmware's code in RAM, audio ring and driver data 48 KB. That
    leaves about 186 KiB for the stack, but only about 122 KiB if the arena is in there too;
  - put `Kernel`, `Session` and `VmScratch` in `StaticCell`s, initialized in place at startup before
    the stack is deep. `Kernel` needs the MAC, which is only known at run time;
  - after building, compute the stack left from the section sizes. Require at least 128 KiB;
  - run `tools/stack.py --allow-indirect` on the image for the functions that handle USB requests,
    load, commit and tick, and compare with the table;
  - at boot, paint the free stack, and log the high-water mark after each commit and signature check.

- [ ] **Step 6: Build and commit** `feat(firmware): FNK0104 kernel`

```bash
cd firmware && source ~/export-esp.sh && timeout 118 cargo build --release
timeout 118 cargo clippy --release -- -D warnings
```

---

### Task 9: On the board

Hardware steps run one at a time. Button steps need the user: say exactly what to press, then wait.

- [ ] **Step 1: Save the factory firmware, before any write**

```bash
tools/install.sh --backup   # espflash read-flash 0x0 0x820000, and a .sha256; never overwrites
stat -c %s backups/fnk0104-factory.bin   # 8519680
```

Without a full-size backup that matches its `.sha256`, `tools/install.sh` refuses to continue. Run it in
the background. Restore with `espflash write-bin 0x0 backups/fnk0104-factory.bin`. In the backup,
check everything from `0x400000` up (beyond the factory partitions): if it is not all `0xFF`, stop
and ask the user, because the next step erases part of it.

- [ ] **Step 2: Flash.** `firmware/partitions.csv`:

```text
# Name,Type,SubType,Offset,Size,Flags
otadata,data,ota,0xe000,0x2000,
ota_0,app,ota_0,0x10000,0x300000,
ota_1,app,ota_1,0x310000,0x300000,
bnr_state,data,undefined,0x610000,0x10000,
bnr_cells,data,undefined,0x620000,0x200000,
```

Run `tools/install.sh`: `espflash flash --chip esp32s3 --flash-size 16mb --partition-table partitions.csv
--partition-table-offset 0x8000`, then `espflash erase-region` for only `otadata`, `bnr_state` and `bnr_cells`.
Without that offset, espflash 4.7 puts the table at 0xD000 and the bootloader does not find it. The kernel goes
first because writing, unlike erasing, makes espflash stop the watchdog that a running kernel left on. Expect the
idle screen, and `charm status` to say `unclaimed`. **Erasing `bnr_state` is an install step
only**: use `--target-app-partition ota_0`, and `tools/install.sh --kernel-only` skips the erases, or it would un-charm the device.

- [ ] **Step 3: Demo app.** In `examples/`, make a silent app of at least four cells (root, two helpers, one shared leaf) that draws a labelled counter, plus `v2` with one leaf changed, and `trap`, which fails on tick 0. Author them with @binaric. Create test owner, backup and stranger keys with `binaric bundle keygen` in a directory outside the repository.
- [ ] **Step 4: Acceptance** (§13). Record the command, output and timing of each:
  1. Push the demo unsigned: it runs.
  2. `charm claim` with the owner and backup keys. The user compares fingerprints and presses BOOT.
  3. Push signed; unplug and replug; it still runs. Push again while it runs, and read the logged stack high-water mark: **at least 16 KiB must remain**, or stop and fix memory first.
  4. Push `v2`: only the changed path is `sent`. Record bytes sent against the full size.
  5. Push with the stranger key, push unsigned, and replay an old manifest (`charm push` gets hidden `--save-manifest` and `--raw-manifest` options for this in Task 7): refused, and the app keeps running.
  6. Push `trap`: it rolls back to `v2`.
  7. Unplug during a push, three times at different points: the old or the new app runs.
  8. Rotate owners using the backup key, with `--device` from `charm status`.
  9. The user holds BOOT for 10 seconds: unclaimed, and the app is gone. Note how long the reset takes, also when all slots are blank already.
  10. The same while an app runs whose ticks compute for about 1.5 seconds without a contract: reset within 13 seconds of pressing. `charm status` is answered while that app runs.
  11. Push an app that never finishes a tick (a loop without fuel or contracts). Expect reset reason `0x9` in the log. On trial, it rolls back to the app before it, or to idle if there is none. To test the crash counter, use an app that is confirmed first and hangs later (after 200 ticks): three resets, the counter going up in the log, then idle with USB and BOOT working.
  12. Hold BOOT through one of those resets: the kernel must start, not the chip's download mode. If it does not, write that down as a limit of the factory reset.
- [ ] **Step 5: Soak** for 10 minutes in the background with an app running and a `STATUS` every 5 seconds: no resets, no lost replies.
- [ ] **Step 6: Document.** `README.md`: what it is, build, flash, claim, push, recovery, and the threat model in plain words, including that v1 does not stop someone holding the board. Copy the measured numbers. Commit `docs: usage and acceptance results`.

Finish with @superpowers:verification-before-completion, then @superpowers:finishing-a-development-branch.
