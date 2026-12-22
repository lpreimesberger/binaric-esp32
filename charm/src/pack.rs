//! Bundle to cells to signed manifest, and the signed owner change.

use anyhow::{anyhow, bail, ensure, Context, Result};
use binaric::bundle::{Bundle, BundleKeyFile, BundlePubKeyFile, TrustedPubKey, SIG_ALG_ML_DSA_87};
use binaric::bytecode::compile_to_bytecode;
use kernel_core::app::{App, Layout};
use kernel_core::manifest::{
    self, encode_body, Entry, Manifest, MAX_CELLS, MAX_CELL_LEN, MAX_MANIFEST, MAX_TOTAL,
};
use kernel_core::owners::{encode_change, OwnerChange, MAX_CHANGE, MAX_OWNERS, OWNERS_CTX};
use kernel_core::sig::OwnerKey;
use kernel_core::{hash, Error, Hash};
use std::collections::{BTreeMap, HashMap};
use std::ops::Deref;

/// An app the device would accept: its cells in manifest order.
#[derive(Debug)]
pub struct Package {
    pub cells: Vec<(Entry, Vec<u8>)>,
    pub root: Hash,
    /// Only for cells the bundle names.
    pub names: HashMap<Hash, String>,
}

pub fn short(h: &[u8]) -> String {
    h.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

impl Package {
    pub fn total(&self) -> usize {
        self.cells.iter().map(|(_, b)| b.len()).sum()
    }
    pub fn entries(&self) -> Vec<Entry> {
        self.cells.iter().map(|(e, _)| *e).collect()
    }
    /// The short hash, then the name if there is one.
    pub fn label(&self, core_hash: &Hash) -> String {
        match self.names.get(core_hash) {
            // The bundle may be from a stranger, so keep control characters off the terminal.
            Some(name) => format!("{}  {}", short(core_hash), name.escape_debug()),
            None => short(core_hash),
        }
    }
}

/// Checks the bundle, compiles the call closure of one root and applies every limit the device
/// has. With `trust`, one of those authors must have signed the bundle.
pub fn pack(bnr: &[u8], root: Option<&str>, trust: &[TrustedPubKey]) -> Result<Package> {
    let bundle = Bundle::from_bytes(bnr).context("cannot read the bundle")?;
    if !trust.is_empty() {
        bundle.verify_against_trusted(trust)?;
    }
    let (root, _, _) = bundle.select_root(root)?;
    let mut cells = BTreeMap::new(); // sorted by hash, as the manifest must be
    let mut queue = vec![root.hash];
    while let Some(h) = queue.pop() {
        if cells.contains_key(&h.0) {
            continue;
        }
        let p = bundle
            .objects
            .get(&h)
            .ok_or_else(|| anyhow!("the bundle lacks cell {}", short(&h.0)))?;
        cells.insert(h.0, compile_to_bytecode(p).to_exec_bytes());
        queue.extend(p.program.call_targets());
    }
    let mut names = HashMap::new();
    for (h, name) in bundle.known_names_map() {
        if cells.contains_key(&h.0) {
            names.insert(h.0, name);
        }
    }
    let cells = cells.into_iter().map(|(core_hash, b)| {
        let e = Entry {
            core_hash,
            blob_hash: hash(&b),
            len: b.len() as u32,
        };
        (e, b)
    });
    let p = Package {
        cells: cells.collect(),
        root: root.hash.0,
        names,
    };
    check_limits(&p)?;
    check_app(&p)?;
    Ok(p)
}

fn check_limits(p: &Package) -> Result<()> {
    for (e, b) in &p.cells {
        ensure!(
            b.len() <= MAX_CELL_LEN as usize,
            "cell {} compiles to {} bytes; the device takes at most {MAX_CELL_LEN} per cell",
            p.label(&e.core_hash),
            b.len()
        );
    }
    ensure!(
        p.cells.len() <= MAX_CELLS,
        "the app has {} cells; the device takes at most {MAX_CELLS}",
        p.cells.len()
    );
    ensure!(
        p.total() <= MAX_TOTAL as usize,
        "the app is {} bytes; the device takes at most {MAX_TOTAL}",
        p.total()
    );
    Ok(())
}

/// Runs the device's own checks, first on each cell alone so that a bad one can be named.
fn check_app(p: &Package) -> Result<()> {
    for cell in &p.cells {
        match validate(std::slice::from_ref(cell), &cell.0.core_hash) {
            // Only the root needs the entry signature, and it is checked last, so the cell is fine.
            Ok(()) | Err(Error::BadEntry) => {}
            Err(e) => bail!("cell {}: {}", p.label(&cell.0.core_hash), explain(e)),
        }
    }
    validate(&p.cells, &p.root).map_err(|e| anyhow!("root {}: {}", p.label(&p.root), explain(e)))
}

fn explain(e: Error) -> String {
    match e {
        Error::BadImage => "exceeds a limit of the device's VM (160 registers, 32 nested channel \
                            types, sum type size)"
            .into(),
        Error::PolicyDenied => "uses hardware or an effect that apps are not granted; allowed are \
                                touch:0, audio:0, led:0 and display:0"
            .into(),
        Error::BadEntry => {
            "has the wrong signature for an app; it must be \
                            (caps..., i64 tick[, i64 state]) -> (same caps, bool, i64[, i64 state])"
                .into()
        }
        e => format!("would be refused by the device ({e:?})"),
    }
}

fn validate(cells: &[(Entry, Vec<u8>)], root: &Hash) -> kernel_core::Result<()> {
    let entries: Vec<Entry> = cells.iter().map(|(e, _)| *e).collect();
    let mut body = [0; MAX_MANIFEST];
    let n = encode_body(&mut body, None, [0; 8], 0, root, &entries)?;
    let mut arena = vec![];
    let mut layout = Layout {
        spans: [(0, 0); MAX_CELLS],
        count: cells.len(),
        root: entries
            .iter()
            .position(|e| e.core_hash == *root)
            .ok_or(Error::Malformed)?,
    };
    for (span, (_, b)) in layout.spans.iter_mut().zip(cells) {
        *span = (arena.len() as u32, b.len() as u32);
        arena.extend(b);
    }
    App::validate(&arena, &layout, &Manifest::parse(&body[..n])?).map(|_| ())
}

const WRONG_ALG: &str =
    "owner keys must be ML-DSA-87; make one with `binaric bundle keygen --alg ml-dsa-87 -o <prefix>`";

fn owner_bytes(alg: u16, pubkey: &[u8]) -> Result<OwnerKey> {
    ensure!(alg == SIG_ALG_ML_DSA_87, WRONG_ALG);
    pubkey
        .try_into()
        .map_err(|_| anyhow!("the public key is {} bytes, not 2592", pubkey.len()))
}

/// The key to put on a device.
pub fn owner_key(file: &BundlePubKeyFile) -> Result<OwnerKey> {
    let k = file.to_trusted()?;
    owner_bytes(k.alg, &k.pubkey)
}

/// The same limits as the device, with words instead of `Malformed`.
pub fn check_owners(keys: &[OwnerKey]) -> Result<()> {
    ensure!(!keys.is_empty(), "at least one owner key is needed");
    ensure!(
        keys.len() <= MAX_OWNERS,
        "a device holds at most {MAX_OWNERS} owner keys, not {}",
        keys.len()
    );
    ensure!(
        (1..keys.len()).all(|i| !keys[..i].contains(&keys[i])),
        "the same owner key is given twice"
    );
    Ok(())
}

fn signer(key: &BundleKeyFile) -> Result<(OwnerKey, impl Deref<Target = Vec<u8>>)> {
    let (alg, public, secret) = key.decoded_keys()?;
    Ok((owner_bytes(alg, &public)?, secret))
}

fn add_signature(body: &mut Vec<u8>, secret: &[u8], ctx: &[u8]) -> Result<()> {
    let sig = binaric_crypto_rt::mldsa87_sign(secret, body, ctx)
        .map_err(|e| anyhow!("cannot sign: {e}"))?;
    body.extend(sig);
    Ok(())
}

const MISMATCH: &str = "the public and secret halves of the key file do not match";

/// The manifest to offer. Unsigned without a key, which only an unclaimed device accepts.
pub fn sign(
    p: &Package,
    key: Option<&BundleKeyFile>,
    target: [u8; 8],
    seq: u32,
) -> Result<Vec<u8>> {
    let key = key.map(signer).transpose()?;
    let mut out = vec![0; MAX_MANIFEST];
    let public = key.as_ref().map(|(public, _)| public);
    let n = encode_body(&mut out, public, target, seq, &p.root, &p.entries())
        .map_err(|e| anyhow!("cannot build the manifest ({e:?})"))?;
    out.truncate(n);
    if let Some((public, secret)) = &key {
        add_signature(&mut out, secret, manifest::CTX)?;
        Manifest::parse(&out)
            .and_then(|m| m.verify([public].into_iter()))
            .map_err(|_| anyhow!(MISMATCH))?;
    }
    Ok(out)
}

/// A signed change of the owners of one device to `keys`.
pub fn sign_change(
    key: &BundleKeyFile,
    device_id: [u8; 8],
    seq: u32,
    keys: &[OwnerKey],
) -> Result<Vec<u8>> {
    check_owners(keys)?;
    let (public, secret) = signer(key)?;
    let mut out = vec![0; MAX_CHANGE];
    let n = encode_change(&mut out, &public, device_id, seq, keys)
        .map_err(|e| anyhow!("cannot build the owner change ({e:?})"))?;
    out.truncate(n);
    add_signature(&mut out, &secret, OWNERS_CTX)?;
    OwnerChange::parse(&out)
        .and_then(|c| c.verify([&public].into_iter()))
        .map_err(|_| anyhow!(MISMATCH))?;
    Ok(out)
}
