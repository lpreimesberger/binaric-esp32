//! Who owns the device and what it runs (§6, §7). Every security decision ends here.

use crate::app::{self, Layout, ARENA};
use crate::cells;
use crate::flash::Flash;
use crate::manifest::{Manifest, MAX_CELLS};
use crate::owners::{Claim, OwnerChange};
use crate::sig::OwnerKey;
use crate::state::{Blob, Loaded, State, BANK};
use crate::{Error, Hash, Result};

/// Boots on trial before a rollback, and crashes in a row before idling.
const MAX_BOOTS: u8 = 3;
/// How long an app must run without trouble before its earlier crashes are forgotten: far more
/// than the 10 seconds that a factory reset needs.
pub const HEALTHY_MS: u64 = 600_000;
/// How often to read an app before a flash error counts.
const READS: u8 = 3;

pub struct Config {
    pub target: [u8; 8],
    /// The 6-byte MAC, then two zero bytes.
    pub device_id: [u8; 8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    Unclaimed,
    Claimed,
    /// Nobody knows who owns the device, so it runs nothing and accepts only a factory reset.
    Corrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppState {
    Idle,
    Trial,
    Confirmed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Booted {
    Normal,
    RolledBack,
}

/// About 70 KB: keep it in a static on the device.
///
/// Until `boot` succeeds it behaves as corrupt.
pub struct Kernel<F: Flash> {
    flash: F,
    config: Config,
    state: State,
    /// `Ok` if `state` came from flash, so that an empty owner set really means unclaimed.
    /// Otherwise the reason: `Corrupt`, or `Flash` if it could not be read.
    trusted: Result<()>,
    /// Run nothing until a commit, a reset or the next boot.
    halted: bool,
    /// The app that `state` calls active is in the arena.
    running: bool,
    /// When `healthy` was first called for the app in the arena.
    healthy_since: Option<u64>,
    /// The offered manifest, and which of its cells are not in flash yet.
    pending: Blob,
    missing: u64,
    last_error: Option<Error>,
    buf: [u8; BANK],
}

impl<F: Flash> Kernel<F> {
    pub const fn new(flash: F, config: Config) -> Self {
        Self {
            flash,
            config,
            state: State::new(),
            trusted: Err(Error::Corrupt),
            halted: true,
            running: false,
            healthy_since: None,
            pending: Blob::new(),
            missing: 0,
            last_error: None,
            buf: [0; BANK],
        }
    }

    /// Call once at reset, then `load`. Loads the state and advances or rolls back a trial.
    ///
    /// `crashes` counts watchdog and panic resets (`abnormal`) of a confirmed app. At 3, `load`
    /// gives None. The caller keeps it in RTC memory and zeroes it at power-on, and never
    /// otherwise: the kernel zeroes it when a new app or owner arrives, after a rollback or after `HEALTHY_MS`. Anything less
    /// would let an app that hangs over and over keep the user from ever resetting the device.
    ///
    /// After an error the device idles but must keep serving USB and the button; see `ready`.
    pub fn boot(&mut self, abnormal: bool, crashes: &mut u8) -> Result<Booted> {
        self.drop_pending();
        self.running = false;
        self.halted = true;
        let r = self.try_boot(abnormal, crashes);
        self.note(r)
    }

    fn try_boot(&mut self, abnormal: bool, crashes: &mut u8) -> Result<Booted> {
        match self.reload(true)? {
            Loaded::Corrupt => return Err(Error::Corrupt),
            Loaded::Fresh => self.save_both()?,
            Loaded::Valid if self.state.unsynced => self.save()?,
            Loaded::Valid => {}
        }
        if self.state.trial == 0 {
            // Only an app that was already confirmed: the trial counter covers the others.
            if abnormal && !self.state.active.is_empty() {
                *crashes = crashes.saturating_add(1);
            }
            self.halted = *crashes >= MAX_BOOTS;
            if self.halted {
                self.last_error = Some(Error::AppFailed);
            }
            return Ok(Booted::Normal);
        }
        // The count belongs to an app that was confirmed, not to this one. A commit normally
        // zeroes it, but not one that landed and then reported a flash error.
        *crashes = 0;
        if self.state.trial >= MAX_BOOTS {
            self.last_error = Some(Error::AppFailed);
            self.roll_back()?;
            self.halted = false;
            return Ok(Booted::RolledBack);
        }
        self.state.trial += 1;
        self.save()?; // or an app that hangs would be tried forever
        self.halted = false;
        Ok(Booted::Normal)
    }

    pub fn ownership(&self) -> Ownership {
        if self.trusted.is_err() {
            Ownership::Corrupt
        } else if self.state.owners().is_empty() {
            Ownership::Unclaimed
        } else {
            Ownership::Claimed
        }
    }
    pub fn app_state(&self) -> AppState {
        if self.running().is_none() {
            AppState::Idle
        } else if self.state.trial > 0 {
            AppState::Trial
        } else {
            AppState::Confirmed
        }
    }
    pub fn seq_floor(&self) -> u32 {
        self.state.seq_floor
    }
    pub fn owners(&self) -> &[OwnerKey] {
        self.state.owners()
    }
    /// The last failure of storage or of an app. A successful commit, claim or reset clears it.
    /// Refused uploads are not recorded: their senders get the error.
    pub fn last_error(&self) -> Option<Error> {
        self.last_error
    }
    /// The manifest of the app that the last `load` or `commit` put in the arena.
    pub fn running(&self) -> Option<Manifest<'_>> {
        if self.trusted.is_err() || !self.running {
            return None;
        }
        Manifest::parse(self.state.active.get()).ok()
    }

    /// What the running app changed: how many of its cells the app before it did not have, and
    /// their bytes. All of them if there is none before it, also after a rollback.
    pub fn changed(&self) -> Option<(usize, u32)> {
        let m = self.running()?;
        let new = m
            .entries()
            .filter(|e| !lists(&self.state.prev, &e.blob_hash));
        Some(new.fold((0, 0), |(n, bytes), e| (n + 1, bytes + e.len)))
    }

    /// Loads the app that should run. Tries active, then previous (§6). None means idle.
    ///
    /// Only a bad signature, hash or image makes the previous app take over. A flash that cannot
    /// be read proves nothing about the app, so the device idles and the next `load` tries again.
    /// A takeover zeroes `crashes`, the counter given to `boot`.
    pub fn load(&mut self, arena: &mut [u8; ARENA], crashes: &mut u8) -> Option<Layout> {
        self.running = false;
        self.healthy_since = None;
        if self.trusted.is_err() || self.halted {
            return None;
        }
        if !self.state.active.is_empty() {
            match read_checked(&mut self.flash, &self.state, &self.state.active, arena) {
                Ok(layout) => {
                    self.running = true;
                    if self.state.trial > 0 {
                        *crashes = 0; // as in `boot`, but without a restart in between
                    }
                    return Some(layout);
                }
                Err(e) => {
                    self.last_error = Some(e);
                    if e == Error::Flash {
                        return None;
                    }
                }
            }
        }
        if self.state.prev.is_empty() {
            return None;
        }
        let r = read_checked(&mut self.flash, &self.state, &self.state.prev, arena)
            .and_then(|layout| self.roll_back().map(|()| layout));
        let layout = self.note(r).ok()?;
        *crashes = 0;
        self.running = true;
        Some(layout)
    }

    /// Checks a manifest and keeps it as pending. Returns a bitmap of the cells to upload.
    /// Never writes to flash. A refused manifest changes nothing.
    pub fn offer(&mut self, manifest: &[u8]) -> Result<u64> {
        self.ready()?;
        let m = Manifest::parse(manifest)?;
        admit(&self.config, &self.state, &m)?;
        let mut missing = 0u64;
        for (i, e) in m.entries().enumerate() {
            if cells::find(&mut self.flash, &e)?.is_none() {
                missing |= 1 << i;
            }
        }
        self.pending.set(manifest)?;
        self.missing = missing;
        Ok(missing)
    }

    /// Stores one of the cells that `offer` called missing.
    pub fn put_cell(&mut self, bytes: &[u8]) -> Result<()> {
        self.ready()?;
        if self.pending.is_empty() {
            return Err(Error::NothingPending);
        }
        let m = Manifest::parse(self.pending.get())?;
        let hash = crate::hash(bytes);
        let mut wanted = (0..m.count())
            .filter(|i| self.missing & (1 << i) != 0 && m.entry(*i).blob_hash == hash);
        let i = wanted.next().ok_or(Error::UnexpectedCell)?;
        let keep = [&self.state.active, &self.state.prev, &self.pending];
        cells::write(&mut self.flash, &m.entry(i), bytes, |h| {
            keep.iter().any(|b| lists(b, h))
        })?;
        self.missing &= !(1 << i);
        Ok(())
    }

    /// Starts the pending app on trial. Overwrites the arena. On error, call `load` again to
    /// resume the old app; only `MissingCells` keeps the manifest pending.
    ///
    /// Zeroes `crashes`, the counter given to `boot`.
    pub fn commit(&mut self, arena: &mut [u8; ARENA], crashes: &mut u8) -> Result<Layout> {
        self.ready()?;
        if self.pending.is_empty() {
            return Err(Error::NothingPending);
        }
        if self.missing != 0 {
            return Err(Error::MissingCells);
        }
        let r = self.try_commit(arena);
        self.drop_pending();
        let layout = self.note(r)?;
        *crashes = 0;
        self.halted = false;
        self.running = true;
        self.healthy_since = None;
        self.last_error = None;
        Ok(layout)
    }

    fn try_commit(&mut self, arena: &mut [u8; ARENA]) -> Result<Layout> {
        let m = Manifest::parse(self.pending.get())?;
        // Again, because the owners and the floor may have changed since the offer.
        admit(&self.config, &self.state, &m)?;
        self.running = false;
        let layout = read_app(&mut self.flash, &m, arena)?;
        // An active app still on trial is not worth keeping: `prev` is the last confirmed one.
        if self.state.trial == 0 {
            self.state.prev.set(self.state.active.get())?;
        }
        self.state.active.set(self.pending.get())?;
        self.state.trial = 1;
        if !self.state.owners().is_empty() {
            self.state.seq_floor = m.seq();
        }
        self.save()?;
        Ok(layout)
    }

    pub fn drop_pending(&mut self) {
        self.pending.clear();
        self.missing = 0;
    }

    /// Call after every good tick, with any clock that only runs forward. Zeroes `crashes` once
    /// the app has run for `HEALTHY_MS` since it was loaded.
    pub fn healthy(&mut self, now_ms: u64, crashes: &mut u8) {
        if !self.running {
            return;
        }
        let since = *self.healthy_since.get_or_insert(now_ms);
        if now_ms.saturating_sub(since) >= HEALTHY_MS {
            *crashes = 0;
        }
    }

    /// Ends the trial. Call after 100 good ticks. Writes nothing if the app is already confirmed.
    /// It proves too little to zero the crash counter; see `healthy`.
    pub fn confirm(&mut self) -> Result<()> {
        self.ready()?;
        if self.state.trial == 0 {
            return Ok(());
        }
        if !self.running {
            return Err(Error::BadRequest); // nothing has run, so nothing has proved itself
        }
        self.state.trial = 0;
        let r = self.save();
        self.note(r)
    }

    /// Call after a VM error. True if it rolled back, which also zeroes `crashes`; otherwise the
    /// app was confirmed and may be restarted. Call `load` either way.
    pub fn app_failed(&mut self, crashes: &mut u8) -> Result<bool> {
        self.ready()?;
        self.last_error = Some(Error::AppFailed);
        if self.state.trial == 0 {
            return Ok(false);
        }
        let r = self.roll_back();
        self.note(r)?;
        *crashes = 0;
        Ok(true)
    }

    /// The fingerprint to show, if this claim could be accepted now. Changes nothing.
    pub fn check_claim(&self, claim: &[u8]) -> Result<[u8; 8]> {
        self.claimable(claim).map(|c| c.fingerprint())
    }

    fn claimable<'c>(&self, claim: &'c [u8]) -> Result<Claim<'c>> {
        self.ready()?;
        if !self.state.owners().is_empty() {
            return Err(Error::AlreadyClaimed);
        }
        Claim::parse(claim)
    }

    /// Only call this once BOOT was pressed for the fingerprint of exactly these bytes.
    /// Removes any app, and zeroes `crashes`, the counter given to `boot`.
    pub fn accept_claim(&mut self, claim: &[u8], crashes: &mut u8) -> Result<()> {
        let c = self.claimable(claim)?;
        self.drop_pending();
        self.running = false;
        self.state.clear();
        self.state.set_owners(c.keys())?;
        self.state.seq_floor = c.min_seq();
        let r = self.save_both();
        self.note(r)?;
        *crashes = 0;
        self.halted = false;
        self.last_error = None;
        Ok(())
    }

    /// Replaces the owners. Drops any app that no new owner signed, so call `load` afterwards.
    /// Dropping the active app zeroes `crashes`, the counter given to `boot`.
    /// A refused change changes nothing.
    pub fn change_owners(&mut self, change: &[u8], crashes: &mut u8) -> Result<()> {
        self.ready()?;
        if self.state.owners().is_empty() {
            return Err(Error::NotClaimed);
        }
        let c = OwnerChange::parse(change)?;
        if c.device_id() != self.config.device_id {
            return Err(Error::WrongDevice);
        }
        if c.seq() <= self.state.seq_floor {
            return Err(Error::Replay);
        }
        c.verify(self.state.owners().iter())?;

        self.drop_pending();
        let signed = |b: &Blob| Manifest::parse(b.get()).and_then(|m| m.verify(c.keys()));
        let keep_active = signed(&self.state.active).is_ok();
        if signed(&self.state.prev).is_err() {
            self.state.prev.clear();
        }
        if !keep_active {
            self.running = false;
            self.promote_prev()?;
        }
        self.state.set_owners(c.keys())?;
        self.state.seq_floor = c.seq();
        let r = self.save_both();
        self.note(r)?;
        if !keep_active {
            // The app that crashed is gone.
            *crashes = 0;
            self.halted = false;
        }
        Ok(())
    }

    /// Only call this after BOOT was held for 10 seconds. Works in every state. Cells go first,
    /// so an unclaimed device never holds old ones. If it fails, repeat it. Zeroes `crashes`.
    pub fn factory_reset(&mut self, crashes: &mut u8) -> Result<()> {
        self.drop_pending();
        self.running = false;
        if self.trusted.is_err() {
            // Finds the newest bank if a passing read error hid it, so that it is erased last.
            let _ = self.reload(false);
        }
        let r = cells::erase_all(&mut self.flash).and_then(|()| {
            self.state.clear();
            self.save_both()
        });
        self.note(r)?;
        self.trusted = Ok(());
        *crashes = 0;
        self.halted = false;
        self.last_error = None;
        Ok(())
    }

    /// Why the device accepts nothing but a factory reset, if so. `Corrupt`: only that helps.
    /// `Flash`: the state could not be read, so the owners and the app may still be there, and a
    /// restart comes first.
    pub fn ready(&self) -> Result<()> {
        self.trusted
    }
    fn note<T>(&mut self, r: Result<T>) -> Result<T> {
        if let Err(e) = r {
            self.last_error = Some(e);
        }
        r
    }

    /// The only place that decides whether `state` can be believed. Only `boot` may find a new
    /// device: later on, blank flash means that the state was lost or cannot be read.
    fn reload(&mut self, may_be_new: bool) -> Result<Loaded> {
        let mut unreadable = false;
        for attempt in 0..READS {
            match self.state.load(&mut self.flash, &mut self.buf) {
                Ok(Loaded::Corrupt) => {}
                // A chip that just failed may also read as blank, and that would mean unclaimed.
                Ok(Loaded::Fresh) if attempt > 0 || !may_be_new => unreadable = true,
                Ok(loaded) => {
                    self.trusted = Ok(());
                    return Ok(loaded);
                }
                Err(_) => unreadable = true,
            }
        }
        self.state.clear();
        if unreadable {
            self.trusted = Err(Error::Flash);
            return Err(Error::Flash);
        }
        self.trusted = Err(Error::Corrupt);
        Ok(Loaded::Corrupt)
    }

    /// After a failed write only flash knows whether the old or the new state holds.
    fn save(&mut self) -> Result<()> {
        let r = self.state.save(&mut self.flash, &mut self.buf);
        self.reload_after(r)
    }
    fn save_both(&mut self) -> Result<()> {
        let r = self.state.save_both(&mut self.flash, &mut self.buf);
        self.reload_after(r)
    }
    fn reload_after(&mut self, saved: Result<()>) -> Result<()> {
        if saved.is_err() {
            let _ = self.reload(false); // if this fails too, the state is untrusted
        }
        saved
    }

    /// The previous app becomes the active one and counts as confirmed. Does not save.
    fn promote_prev(&mut self) -> Result<()> {
        self.state.active.set(self.state.prev.get())?;
        self.state.prev.clear();
        self.state.trial = 0;
        Ok(())
    }
    /// Keeps `seq_floor`, so the failed app cannot be pushed again.
    fn roll_back(&mut self) -> Result<()> {
        self.running = false;
        self.promote_prev()?;
        self.save()
    }
}

/// The checks of §6 step 1, in that order.
fn admit(config: &Config, state: &State, m: &Manifest) -> Result<()> {
    if m.target() != config.target {
        return Err(Error::WrongTarget);
    }
    if state.owners().is_empty() {
        return Ok(()); // unclaimed: signed or not, and any sequence number
    }
    m.signer_known(state.owners().iter())?;
    if m.seq() <= state.seq_floor {
        return Err(Error::Replay);
    }
    m.verify(state.owners().iter())
}

/// Reads a stored app after checking its signature again, if the device is claimed.
fn read_checked(
    flash: &mut impl Flash,
    state: &State,
    manifest: &Blob,
    arena: &mut [u8; ARENA],
) -> Result<Layout> {
    let m = Manifest::parse(manifest.get())?;
    if !state.owners().is_empty() {
        m.verify(state.owners().iter())?;
    }
    // A chip that does not answer makes cells look missing. So believe that an app is bad only
    // after seeing it twice, with the chip alive in between.
    let mut seen = None;
    for _ in 0..READS {
        match read_app(flash, &m, arena) {
            Err(Error::Flash) => {}
            Err(e) if flash.alive().is_ok() => {
                if seen == Some(e) {
                    return Err(e);
                }
                seen = Some(e);
            }
            Err(_) => {}
            ok => return ok,
        }
    }
    Err(Error::Flash)
}

/// Fills the arena from flash and checks everything about the app except who signed it.
fn read_app(flash: &mut impl Flash, m: &Manifest, arena: &mut [u8; ARENA]) -> Result<Layout> {
    let mut layout = Layout {
        spans: [(0, 0); MAX_CELLS],
        count: m.count(),
        root: 0,
    };
    let mut rest = &mut arena[..];
    let mut at = 0;
    for (i, e) in m.entries().enumerate() {
        let slot = cells::find(flash, &e)?.ok_or(Error::MissingCells)?;
        let (cell, tail) = rest
            .split_at_mut_checked(e.len as usize)
            .ok_or(Error::Malformed)?;
        cells::read(flash, slot, &e, cell)?;
        layout.spans[i] = (at, e.len);
        if e.core_hash == m.root() {
            layout.root = i;
        }
        at += e.len;
        rest = tail;
    }
    app::check(arena, &layout, m)?;
    Ok(layout)
}

fn lists(manifest: &Blob, blob_hash: &Hash) -> bool {
    Manifest::parse(manifest.get()).is_ok_and(|m| m.entries().any(|e| e.blob_hash == *blob_hash))
}
