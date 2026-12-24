#![allow(dead_code)]
use kernel_core::app::{App, Layout, Scratch, ARENA};
use kernel_core::flash::*;
use kernel_core::kernel::*;
use kernel_core::state::BANK;
use kernel_core::{Error, Hash, Result};
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::OnceLock;

/// Covers the state and cell partitions. `cut_at = Some(n)` tears mutation number `n`
/// (half of it lands, or `land` bytes), then every operation fails until `power_on`.
#[derive(Clone)]
pub struct SimFlash {
    pub mem: Vec<u8>,
    pub mutations: usize,
    pub cut_at: Option<usize>,
    pub dead: bool,
    pub land: Option<usize>,
    /// The next mutation fails without effect, and the flash goes on working.
    pub fail_next: bool,
    /// Mutation number `n` reports success without effect, like a worn chip.
    pub drop_at: Option<usize>,
    /// This many reads fail before the flash works again.
    pub fail_reads: usize,
    /// The first read after this many mutations fails.
    pub fail_reads_after: Option<usize>,
    pub bytes_read: usize,
    pub largest_read: usize,
    /// Reads, erases, writes and `alive` so far.
    pub ops: usize,
    /// During these operations the chip does not answer: reads give 0xFF and mutations do
    /// nothing, all with `Ok`. Only `alive` can tell.
    pub silent: Option<Range<usize>>,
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
            fail_next: false,
            drop_at: None,
            fail_reads: 0,
            fail_reads_after: None,
            bytes_read: 0,
            largest_read: 0,
            ops: 0,
            silent: None,
        }
    }
    pub fn power_on(&mut self) {
        self.dead = false;
        self.cut_at = None;
        self.land = None;
        self.drop_at = None;
        self.fail_reads = 0;
        self.fail_reads_after = None;
        self.mutations = 0;
        self.ops = 0;
        self.silent = None;
    }
    /// Counts one operation. True if the chip does not answer it.
    fn unheard(&mut self) -> bool {
        self.ops += 1;
        let silent = self.silent.as_ref();
        silent.is_some_and(|w| w.contains(&(self.ops - 1)))
    }
    fn at(off: u32) -> usize {
        (off - STATE_BASE) as usize
    }
    /// Returns how many of `len` bytes land.
    fn mutate(&mut self, len: usize) -> Result<usize> {
        let unheard = self.unheard();
        if self.dead || std::mem::take(&mut self.fail_next) {
            return Err(Error::Flash);
        }
        if unheard {
            return Ok(0);
        }
        let n = self.mutations;
        self.mutations += 1;
        if self.drop_at == Some(n) {
            return Ok(0);
        }
        if self.cut_at == Some(n) {
            self.dead = true;
            return Ok(self.land.unwrap_or(len / 2).min(len));
        }
        Ok(len)
    }
}

impl Flash for SimFlash {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()> {
        let unheard = self.unheard();
        if self.dead {
            return Err(Error::Flash);
        }
        if unheard {
            buf.fill(0xFF);
            return Ok(());
        }
        if self.fail_reads_after == Some(self.mutations) {
            self.fail_reads_after = None;
            return Err(Error::Flash);
        }
        if self.fail_reads > 0 {
            self.fail_reads -= 1;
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
            // After a lost erase the bits just mix, as on the chip.
            let erased = *m & *b == *b || self.drop_at.is_some() || self.silent.is_some();
            assert!(erased, "write without erase");
            *m &= *b;
        }
        if self.dead {
            Err(Error::Flash)
        } else {
            Ok(())
        }
    }
    fn alive(&mut self) -> Result<()> {
        if self.unheard() || self.dead {
            return Err(Error::Flash);
        }
        Ok(())
    }
}

use fips204::ml_dsa_87;
use fips204::traits::{SerDes, Signer};
use kernel_core::manifest::{encode_body, Entry, MAX_CELLS};
use kernel_core::owners::{encode_change, encode_claim, MAX_CHANGE, MAX_CLAIM, OWNERS_CTX};
use kernel_core::sig::{key_id, OwnerKey};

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

/// Flash the test can still reach while a kernel owns it.
#[derive(Clone)]
pub struct Shared(pub Rc<RefCell<SimFlash>>);

impl Flash for Shared {
    fn read(&mut self, off: u32, buf: &mut [u8]) -> Result<()> {
        self.0.borrow_mut().read(off, buf)
    }
    fn erase_sector(&mut self, off: u32) -> Result<()> {
        self.0.borrow_mut().erase_sector(off)
    }
    fn write(&mut self, off: u32, bytes: &[u8]) -> Result<()> {
        self.0.borrow_mut().write(off, bytes)
    }
    fn alive(&mut self) -> Result<()> {
        self.0.borrow_mut().alive()
    }
}

/// Making keys is slow, so every test in a binary shares these.
pub fn keys() -> &'static [Key; 3] {
    static KEYS: OnceLock<[Key; 3]> = OnceLock::new();
    KEYS.get_or_init(|| std::array::from_fn(|_| Key::new()))
}
pub fn alice() -> &'static Key {
    &keys()[0]
}
pub fn bob() -> &'static Key {
    &keys()[1]
}
pub fn stranger() -> &'static Key {
    &keys()[2]
}

/// A board, driven the way the firmware's run loop does it.
pub struct Dev {
    pub flash: Shared,
    pub k: Box<Kernel<Shared>>,
    pub arena: Box<[u8; ARENA]>,
    pub layout: Option<Layout>,
    /// The RTC crash counter.
    pub crashes: u8,
    pub booted: Result<Booted>,
}

/// Everything about a device that must survive a power cut in one piece.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub ownership: Ownership,
    pub owners: Vec<[u8; 8]>,
    pub floor: u32,
    pub app: AppState,
    /// What the loaded app computes, which tells the apps apart.
    pub answer: Option<i64>,
}

impl Dev {
    pub fn kernel(flash: &Shared) -> Box<Kernel<Shared>> {
        let config = Config {
            target: BOARD,
            device_id: DEVICE,
        };
        Box::new(Kernel::new(flash.clone(), config))
    }
    /// Powers up a board that has this flash.
    pub fn on(mut flash: SimFlash) -> Self {
        flash.power_on();
        let flash = Shared(Rc::new(RefCell::new(flash)));
        let mut d = Self {
            k: Self::kernel(&flash),
            flash,
            arena: vec![0; ARENA].into_boxed_slice().try_into().unwrap(),
            layout: None,
            crashes: 0,
            booted: Err(Error::Corrupt),
        };
        d.reset(false);
        d
    }
    pub fn blank() -> Self {
        Self::on(SimFlash::new())
    }
    /// A device owned by Alice, with floor 10.
    pub fn alices() -> Self {
        let mut d = Self::blank();
        d.k.accept_claim(&claim(10, &[alice().pk]), &mut d.crashes)
            .unwrap();
        d
    }
    /// Alice's device with a confirmed `counter(n)` of this sequence number.
    pub fn running(n: i64, seq: u32) -> Self {
        let mut d = Self::alices();
        d.push_counter(n, seq).unwrap();
        d.k.confirm().unwrap();
        d
    }
    /// Restarts the chip: RAM is lost, but not the crash counter.
    pub fn reset(&mut self, abnormal: bool) {
        self.k = Self::kernel(&self.flash);
        self.booted = self.k.boot(abnormal, &mut self.crashes);
        self.load();
    }
    pub fn load(&mut self) -> bool {
        self.layout = self.k.load(&mut self.arena, &mut self.crashes);
        self.layout.is_some()
    }
    pub fn fill(&mut self, m: &[u8], c: &Cells) -> Result<()> {
        let missing = self.k.offer(m)?;
        for (i, (_, b)) in c.cells.iter().enumerate() {
            if missing & (1 << i) != 0 {
                self.k.put_cell(b)?;
            }
        }
        Ok(())
    }
    pub fn commit(&mut self) -> Result<()> {
        let r = self.k.commit(&mut self.arena, &mut self.crashes);
        match r {
            Ok(l) => self.layout = Some(l),
            Err(_) => {
                self.load();
            }
        }
        r.map(|_| ())
    }
    pub fn push(&mut self, m: &[u8], c: &Cells) -> Result<()> {
        self.fill(m, c)?;
        self.commit()
    }
    /// Pushes `counter(n)`, signed by Alice.
    pub fn push_counter(&mut self, n: i64, seq: u32) -> Result<()> {
        let c = counter(n);
        self.push(&c.manifest(Some(alice()), seq), &c)
    }
    /// The result of one tick of the app now in memory.
    pub fn answer(&self) -> Option<i64> {
        let mut room = vec![None; MAX_CELLS];
        let (layout, m) = (self.layout.as_ref()?, self.k.running()?);
        let app = App::validate(&self.arena[..], layout, &m, &mut room);
        let mut scratch = Box::new(Scratch::new());
        let r = app.unwrap().tick(&mut Host::default(), &mut scratch, 0, 0);
        Some(r.unwrap().2)
    }
    /// Loads the app again, then asks it.
    pub fn reloaded(&mut self) -> Option<i64> {
        self.load();
        self.answer()
    }
    pub fn view(&self) -> View {
        View {
            ownership: self.k.ownership(),
            owners: self.k.owners().iter().map(key_id).collect(),
            floor: self.k.seq_floor(),
            app: self.k.app_state(),
            answer: self.answer(),
        }
    }
    pub fn mutations(&self) -> usize {
        self.flash.0.borrow().mutations
    }
    pub fn snapshot(&self) -> SimFlash {
        self.flash.0.borrow().clone()
    }
    /// Flips one bit in the first stored copy of `bytes`.
    pub fn damage(&self, bytes: &[u8]) {
        let mem = &mut self.flash.0.borrow_mut().mem;
        let at = mem.windows(bytes.len()).position(|w| w == bytes).unwrap();
        mem[at + bytes.len() / 2] ^= 1;
    }
    /// Damages both state banks.
    pub fn corrupt(&self) {
        let mem = &mut self.flash.0.borrow_mut().mem;
        mem[100] ^= 1;
        mem[BANK + 100] ^= 1;
    }
}
