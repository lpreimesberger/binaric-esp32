//! What each subcommand does, over any transport and clock.
//!
//! A lost reply or `Error::Flash` leaves open whether the device acted. Uploads are simply
//! repeated, but after a commit, claim or owner change the device's status decides what is said.

use crate::link::{LostReply, Transport};
use crate::pack::{check_owners, short, sign, sign_change, Package};
use anyhow::{anyhow, bail, ensure, Context, Result};
use binaric::bundle::BundleKeyFile;
use kernel_core::kernel::{AppState, Ownership};
use kernel_core::manifest::Manifest;
use kernel_core::owners::{encode_claim, format_fingerprint, Claim, MAX_CLAIM};
use kernel_core::proto::*;
use kernel_core::sig::{key_id, OwnerKey};
use kernel_core::{hash, Error};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

pub trait Clock {
    /// Wall clock, seconds since 1970.
    fn unix(&self) -> u64;
    /// Any clock that does not go back.
    fn now(&self) -> Duration;
    fn sleep(&mut self, d: Duration);
}

pub struct Cx<'a> {
    pub link: &'a mut dyn Transport,
    pub clock: &'a mut dyn Clock,
    pub out: &'a mut dyn Write,
}

const TRIES: usize = 3;
const POLL: Duration = Duration::from_millis(300);
/// A little more than the device's 30 seconds.
const CLAIM_WAIT: Duration = Duration::from_secs(35);
/// A trial is 100 ticks at least 10 ms apart. A slow app needs longer than this.
const TRIAL_WAIT: Duration = Duration::from_secs(15);
const RESET_WAIT: Duration = Duration::from_secs(600);
const YEAR_2026: u64 = 1_767_225_600;

/// Why a request did not work.
#[derive(Debug)]
enum Failure {
    /// The device said no, with this code.
    Refused(u8),
    /// There was no usable reply.
    Link(anyhow::Error),
}
use Failure::*;

impl Failure {
    fn is(&self, e: Error) -> bool {
        matches!(self, Refused(code) if *code == e as u8)
    }
    fn is_lost(&self) -> bool {
        matches!(self, Link(e) if e.is::<LostReply>())
    }
    /// The device may have acted all the same.
    fn is_unclear(&self) -> bool {
        matches!(self, Link(_)) || self.is(Error::Flash)
    }
}

impl From<Failure> for anyhow::Error {
    fn from(f: Failure) -> Self {
        match f {
            Refused(code) => anyhow!("refused by the device: {}", reason(code)),
            Link(e) => e,
        }
    }
}

fn reason(code: u8) -> String {
    let Some(e) = error_from_code(code) else {
        return format!("unknown reason {code}; is this charm older than the kernel?");
    };
    match e {
        Error::Malformed => "it cannot read the data",
        Error::WrongTarget => "the app was signed for another type of board",
        Error::UnknownKey => "it was not signed by an owner of this device",
        Error::Replay => "its sequence number is not newer than the last accepted one",
        Error::BadSignature => "the signature is wrong",
        Error::Unsigned => "the device is claimed, so the app must be signed (use --key)",
        Error::AlreadyClaimed => "the device is already claimed",
        Error::NotClaimed => "the device is not claimed",
        Error::Corrupt => "the device's state is corrupt; only a factory reset helps (charm reset)",
        Error::WrongDevice => "the change was made for another device",
        Error::UnexpectedCell => "it did not ask for this cell",
        Error::HashMismatch => "the data arrived damaged",
        Error::MissingCells => "some cells are missing",
        Error::NothingPending => "it has no manifest to act on",
        Error::BadImage => "a cell is not a valid program for this device",
        Error::PolicyDenied => "the app uses hardware or effects that are not allowed",
        Error::BadEntry => "the root does not have the signature of an app",
        Error::Flash => "its flash memory failed",
        Error::BadRequest => "it did not understand the request",
        Error::AwaitingPresence => "a claim is waiting for the BOOT button; try again later",
        Error::AppFailed => "the app failed",
        Error::TooSoon => "another claim ended a moment ago; wait a few seconds and try again",
    }
    .into()
}

// Requests.

fn ask(link: &mut dyn Transport, kind: u8, payload: &[u8]) -> Result<Vec<u8>, Failure> {
    let reply = link.request(kind, payload).map_err(Link)?;
    match reply.split_first() {
        Some((0, rest)) => Ok(rest.to_vec()),
        Some((code, _)) => Err(Refused(*code)),
        None => Err(Link(anyhow!("the device sent an empty reply"))),
    }
}

/// Repeats something harmless when a reply is lost.
fn retry<T>(mut f: impl FnMut() -> Result<T, Failure>) -> Result<T, Failure> {
    for _ in 1..TRIES {
        match f() {
            Err(e) if e.is_lost() => {}
            r => return r,
        }
    }
    f()
}

fn query(link: &mut dyn Transport) -> Result<Status, Failure> {
    let b = retry(|| ask(link, STATUS, b""))?;
    Status::decode(&b).map_err(|_| {
        Link(anyhow!(
            "cannot read the device's status; is this charm older or newer than the kernel?"
        ))
    })
}

/// Everything but `END`. Nothing has happened on the device until then, so it can be repeated.
fn send(link: &mut dyn Transport, kind: u8, bytes: &[u8]) -> Result<(), Failure> {
    retry(|| {
        let begin = begin_payload(kind, bytes.len() as u32, &hash(bytes));
        ask(link, BEGIN, &begin)?;
        for (i, part) in bytes.chunks(MAX_DATA).enumerate() {
            let offset = (i * MAX_DATA) as u32;
            ask(link, DATA, &[&offset.to_le_bytes(), part].concat())?;
        }
        Ok(())
    })
}

// Words.

fn state(s: &Status) -> &'static str {
    match s.ownership {
        Ownership::Unclaimed => "unclaimed",
        Ownership::Claimed => "claimed",
        Ownership::Corrupt => "corrupt",
    }
}
fn running(s: &Status) -> String {
    match s.app {
        AppState::Idle => "no app".into(),
        AppState::Trial => format!("app {} on trial", short(&s.root)),
        AppState::Confirmed => format!("app {}", short(&s.root)),
    }
}
fn last_error(s: &Status) -> String {
    s.last_error
        .map_or("none".into(), |e| format!("{e:?}: {}", reason(e as u8)))
}
/// The device in one line, for messages.
fn now(s: &Status) -> String {
    format!(
        "The device is {}, runs {}, and its last error is: {}",
        state(s),
        running(s),
        last_error(s)
    )
}

/// Whether the last error is about storage, not about how an app behaved. An idle device may then
/// still have its app: it does not roll back because of a flash that cannot be read.
fn stored_app_failed(s: &Status) -> bool {
    !matches!(s.last_error, None | Some(Error::AppFailed))
}

fn warn(cx: &mut Cx, text: &str) -> Result<()> {
    writeln!(cx.out, "warning: {text}")?;
    Ok(())
}
const HALF_SAVED: &str = "the device reported a flash error while saving, but its status shows \
                          the change. Restart it so that it can finish";

/// Sequence numbers are times, so a wrong clock can shut an owner out or let old manifests in.
fn unix_seconds(cx: &mut Cx) -> Result<u32> {
    let now = cx.clock.unix();
    if now < YEAR_2026 {
        warn(cx, "this PC's clock is before 2026; please set it")?;
    }
    usable(u32::try_from(now).unwrap_or(u32::MAX))
}
/// Nothing could follow the last number.
fn usable(seq: u32) -> Result<u32> {
    ensure!(
        seq != u32::MAX,
        "the sequence numbers are used up; check this PC's clock, or factory reset the device"
    );
    Ok(seq)
}
fn next_seq(cx: &mut Cx, floor: u32) -> Result<u32> {
    usable(unix_seconds(cx)?.max(floor.saturating_add(1)))
}

// Commands.

pub fn status(cx: &mut Cx) -> Result<()> {
    let s = query(cx.link)?;
    let board = String::from_utf8_lossy(&s.board);
    let board = board.trim_end_matches('\0').escape_debug();
    let id: String = s.device_id.iter().map(|b| format!("{b:02x}")).collect();
    writeln!(cx.out, "state: {}", state(&s))?;
    writeln!(cx.out, "board: {board}")?;
    writeln!(cx.out, "device: {id}")?;
    for id in s.owners() {
        let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
        writeln!(cx.out, "owner: {id}")?;
    }
    writeln!(cx.out, "sequence: {}", s.seq_floor)?;
    let app = match s.app {
        AppState::Idle => "idle".into(),
        AppState::Trial => format!("trial {}", short(&s.root)),
        AppState::Confirmed => format!("confirmed {}", short(&s.root)),
    };
    writeln!(cx.out, "app: {app}")?;
    let claim = match s.claim {
        ClaimProgress::None => "none",
        ClaimProgress::Waiting => "waiting for the BOOT button",
        ClaimProgress::Accepted => "accepted",
        ClaimProgress::TimedOut => "timed out",
    };
    writeln!(cx.out, "claim: {claim}")?;
    writeln!(cx.out, "last error: {}", last_error(&s))?;
    Ok(())
}

/// Whether the device's owners are exactly `keys`, as of sequence number `seq`.
fn holds(s: &Status, keys: &[OwnerKey], seq: u32) -> bool {
    s.ownership == Ownership::Claimed
        && s.seq_floor == seq
        && s.owners().iter().copied().eq(keys.iter().map(key_id))
}

pub fn claim(cx: &mut Cx, keys: &[OwnerKey]) -> Result<()> {
    check_owners(keys)?;
    let min_seq = unix_seconds(cx)?;
    let mut bytes = vec![0; MAX_CLAIM];
    let n = encode_claim(&mut bytes, min_seq, keys)
        .map_err(|e| anyhow!("cannot build the claim ({e:?})"))?;
    bytes.truncate(n);
    let fingerprint = Claim::parse(&bytes)
        .map_err(|e| anyhow!("cannot build the claim ({e:?})"))?
        .fingerprint();

    send(cx.link, CLAIM, &bytes)?;
    match ask(cx.link, END, b"") {
        Err(e) if e.is(Error::AwaitingPresence) => {}
        Err(e) if e.is_lost() => {
            // All of our bytes arrived, so a claim that is waiting now is this one.
            let s = query(cx.link)?;
            ensure!(
                s.claim == ClaimProgress::Waiting || holds(&s, keys, min_seq),
                "the claim did not reach the device; try again. {}",
                now(&s)
            );
        }
        Err(e) => return Err(e.into()),
        Ok(_) => bail!("the device did not ask for the button; it may not be a Binaric kernel"),
    }
    let shown = format_fingerprint(fingerprint);
    writeln!(cx.out, "fingerprint: {}", String::from_utf8_lossy(&shown))?;
    writeln!(
        cx.out,
        "If the screen shows the same, press BOOT briefly within 30 seconds. If not, do not press it."
    )?;
    let start = cx.clock.now();
    loop {
        cx.clock.sleep(POLL);
        let late = cx.clock.now().saturating_sub(start) > CLAIM_WAIT;
        let s = match query(cx.link) {
            Err(e) if e.is_lost() && !late => continue, // it may be busy saving
            r => r.map_err(anyhow::Error::from).context(
                "it is not known whether the claim was accepted; run `charm status` to see",
            )?,
        };
        if holds(&s, keys, min_seq) {
            if s.last_error == Some(Error::Flash) {
                warn(cx, HALF_SAVED)?;
            }
            writeln!(cx.out, "claimed, with {} owner key(s)", keys.len())?;
            return Ok(());
        }
        match s.claim {
            ClaimProgress::Waiting if !late => {}
            ClaimProgress::Waiting | ClaimProgress::TimedOut => {
                bail!(
                    "BOOT was not pressed in time; the device is still {}",
                    state(&s)
                )
            }
            ClaimProgress::Accepted | ClaimProgress::None => {
                bail!("the claim did not take effect. {}", now(&s))
            }
        }
    }
}

pub fn owners(cx: &mut Cx, key: &BundleKeyFile, keys: &[OwnerKey]) -> Result<()> {
    check_owners(keys)?;
    let before = query(cx.link)?;
    let seq = next_seq(cx, before.seq_floor)?;
    let bytes = sign_change(key, before.device_id, seq, keys)?;
    send(cx.link, OWNERS, &bytes)?;
    let r = ask(cx.link, END, b"");
    if let Err(e) = r {
        if !e.is_unclear() {
            return Err(e.into());
        }
        let flash = e.is(Error::Flash);
        let s = query(cx.link).map_err(anyhow::Error::from).context(
            "it is not known whether the owners were changed; run `charm status` to see",
        )?;
        ensure!(
            holds(&s, keys, seq),
            "the owners were not changed: {}. {}",
            anyhow::Error::from(e),
            now(&s)
        );
        if flash {
            warn(cx, HALF_SAVED)?;
        }
    }
    writeln!(cx.out, "the device now has {} owner key(s)", keys.len())?;
    if before.app != AppState::Idle {
        match query(cx.link) {
            Ok(s) if s.app == AppState::Idle && stored_app_failed(&s) => warn(
                cx,
                &format!(
                    "it runs no app now. Either no new owner had signed it, or it could not be \
                     loaded; restart the device to try again. {}",
                    now(&s)
                ),
            )?,
            Ok(s) if s.app == AppState::Idle => {
                writeln!(cx.out, "its app was removed: no new owner had signed it")?
            }
            Ok(_) => {}
            Err(_) => warn(cx, "the device stopped answering; run `charm status`")?,
        }
    }
    Ok(())
}

pub fn reset(cx: &mut Cx) -> Result<()> {
    let s = query(cx.link)?;
    writeln!(
        cx.out,
        "Hold BOOT for 10 seconds, until the countdown on the screen ends. This removes the \
         owners and the app."
    )?;
    if s.ownership == Ownership::Unclaimed {
        writeln!(
            cx.out,
            "The device is already unclaimed, so charm will not wait."
        )?;
        return Ok(());
    }
    let start = cx.clock.now();
    let mut last = s;
    loop {
        cx.clock.sleep(POLL);
        // It does not answer while it erases.
        match query(cx.link) {
            Ok(s) if s.ownership == Ownership::Unclaimed => break,
            Ok(s) => {
                // A reset that fails leaves the owners, but it may have erased the app.
                let changed = (s.last_error, s.app) != (last.last_error, last.app);
                if changed && stored_app_failed(&s) {
                    warn(
                        cx,
                        &format!(
                            "the reset may have failed; hold BOOT for 10 seconds again. {}",
                            now(&s)
                        ),
                    )?;
                }
                last = s;
            }
            Err(e) if !e.is_lost() => return Err(e.into()),
            Err(_) => {}
        }
        ensure!(
            cx.clock.now().saturating_sub(start) < RESET_WAIT,
            "the device was not reset. {}",
            now(&last)
        );
    }
    writeln!(cx.out, "unclaimed")?;
    Ok(())
}

pub struct Push {
    pub app: Package,
    pub key: Option<BundleKeyFile>,
    /// Keep a copy of the manifest here.
    pub save_manifest: Option<PathBuf>,
    /// Send this instead of making a manifest.
    pub raw_manifest: Option<Vec<u8>>,
}

pub fn push(cx: &mut Cx, p: &Push) -> Result<()> {
    let before = query(cx.link)?;
    let manifest = match &p.raw_manifest {
        Some(m) => m.clone(),
        None => {
            let seq = next_seq(cx, before.seq_floor)?;
            sign(&p.app, p.key.as_ref(), before.board, seq)?
        }
    };
    let m = Manifest::parse(&manifest).map_err(|_| anyhow!("the manifest is malformed"))?;
    if let Some(path) = &p.save_manifest {
        std::fs::write(path, &manifest)
            .with_context(|| format!("cannot write {}", path.display()))?;
    }
    fill(cx, &p.app, &manifest, &m)?;
    commit(cx, &before, &m)?;
    confirm(cx, &m)
}

/// Offers the manifest and sends the cells the device lacks.
fn fill(cx: &mut Cx, app: &Package, manifest: &[u8], m: &Manifest) -> Result<()> {
    let mut sent = vec![false; m.count()];
    // After a lost reply, offering again tells which cells arrived.
    let r = retry(|| {
        send(cx.link, MANIFEST, manifest)?;
        let reply = ask(cx.link, END, b"")?;
        let missing = <[u8; 2]>::try_from(&*reply)
            .map(u16::from_le_bytes)
            .map_err(|_| Link(anyhow!("the device sent a malformed reply")))?;
        for (i, e) in m.entries().enumerate() {
            if missing & (1 << i) == 0 {
                continue;
            }
            let cell = app.cells.iter().find(|(c, _)| c.blob_hash == e.blob_hash);
            let (_, bytes) = cell.ok_or_else(|| {
                let name = short(&e.core_hash);
                Link(anyhow!(
                    "the device needs cell {name}, which is not in this bundle"
                ))
            })?;
            send(cx.link, CELL, bytes)?;
            sent[i] = true;
            ask(cx.link, END, b"")?;
        }
        Ok(())
    });
    r?;
    let (mut count, mut bytes, mut total) = (0, 0, 0);
    for (e, sent) in m.entries().zip(sent) {
        let word = if sent { "sent" } else { "kept" };
        writeln!(
            cx.out,
            "{word}  {:>5} bytes  {}",
            e.len,
            app.label(&e.core_hash)
        )?;
        total += e.len;
        if sent {
            count += 1;
            bytes += e.len;
        }
    }
    let n = m.count();
    writeln!(
        cx.out,
        "sent {count} of {n} cells, {bytes} of {total} bytes"
    )?;
    Ok(())
}

/// Returns only if the device took the app. Never sends `COMMIT` twice.
fn commit(cx: &mut Cx, before: &Status, m: &Manifest) -> Result<()> {
    let e = match ask(cx.link, COMMIT, b"") {
        Ok(_) => return Ok(()),
        Err(e) if e.is_unclear() => e,
        Err(e) => return Err(e.into()),
    };
    let flash = e.is(Error::Flash);
    let s = query(cx.link)
        .map_err(anyhow::Error::from)
        .context("it is not known whether the app was installed; run `charm status` to see")?;
    ensure!(
        s.ownership != Ownership::Unclaimed || s.app != AppState::Idle || !stored_app_failed(&s),
        "it is not known whether the app was installed: the device runs none after a storage error. Restart \
         it, then run `charm status`. {}",
        now(&s)
    );
    // A claimed device moves its floor to our number, and keeps it there if the app is rolled
    // back. An unclaimed one leaves only the app to go by.
    let took = match s.ownership {
        Ownership::Claimed => s.seq_floor == m.seq() && before.seq_floor != m.seq(),
        Ownership::Unclaimed => s.root == m.root(),
        Ownership::Corrupt => false,
    };
    ensure!(
        took,
        "the app was not installed, or did not last: {}. {}",
        anyhow::Error::from(e),
        now(&s)
    );
    let what = if flash {
        "the device reported a flash error"
    } else {
        "the reply to the commit was lost"
    };
    if s.ownership == Ownership::Unclaimed && before.root == m.root() {
        warn(cx, &format!("{what}; it runs this app, as it did before"))
    } else {
        warn(cx, &format!("{what}, but its status shows the new app"))
    }
}

/// Waits a little for the end of the trial.
fn confirm(cx: &mut Cx, m: &Manifest) -> Result<()> {
    let start = cx.clock.now();
    loop {
        cx.clock.sleep(POLL);
        let late = cx.clock.now().saturating_sub(start) > TRIAL_WAIT;
        let s = match query(cx.link) {
            Err(e) if e.is_lost() && !late => continue,
            r => r
                .map_err(anyhow::Error::from)
                .context("the app was installed, but the device stopped answering")?,
        };
        ensure!(
            s.app != AppState::Idle || !stored_app_failed(&s),
            "the app was installed, but the device now runs none because it could not load it. \
             Restart it, then run `charm status`. {}",
            now(&s)
        );
        ensure!(s.root == m.root(), "the app was rolled back. {}", now(&s));
        // Without this, a copy of the same app that ran before would look like success.
        ensure!(
            s.last_error != Some(Error::AppFailed),
            "the app failed. {}",
            now(&s)
        );
        match s.app {
            AppState::Confirmed => {
                writeln!(cx.out, "confirmed: the app runs")?;
                return Ok(());
            }
            _ if late => {
                writeln!(
                    cx.out,
                    "still on trial; run `charm status` later to see the result"
                )?;
                return Ok(());
            }
            _ => {}
        }
    }
}
