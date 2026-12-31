use super::{Status, BEGIN, COMMIT, DATA, END, MAX_PAYLOAD, STATUS, STATUS_LEN};
use crate::flash::Flash;
use crate::kernel::Kernel;
use crate::manifest::{MAX_CELL_LEN, MAX_MANIFEST};
use crate::owners::{MAX_CHANGE, MAX_CLAIM};
use crate::{Error, Hash, Result};

/// Upload kinds.
pub const MANIFEST: u8 = 1;
pub const CELL: u8 = 2;
pub const CLAIM: u8 = 3;
pub const OWNERS: u8 = 4;

/// The payload of a `COMMIT` that hands the state of the running app to the new one. Otherwise
/// `COMMIT` has none.
pub const KEEP_STATE: &[u8] = &[1];

/// Most bytes one `DATA` carries.
pub const MAX_DATA: usize = 1024;
const MAX_UPLOAD: usize = MAX_CHANGE; // the longest kind, see `limit`
const UPLOAD_IDLE_MS: u64 = 5_000;
const CLAIM_MS: u64 = 30_000;
/// How long no claim is taken after one ended without being accepted. Otherwise another one could
/// take its place on the screen just as the user decides to press.
const CLAIM_PAUSE_MS: u64 = 3_000;

/// What the run loop must do after a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Send the reply.
    None,
    /// There is no reply yet. Call `Kernel::commit` and reply with its `result_code`.
    Commit,
    /// Send the reply, draw the prompt with this fingerprint, call `prompt_shown`, and keep it up
    /// while `claim_bytes` returns something.
    ClaimRequested([u8; 8]),
    /// Send the reply, then `load` again: the app may be gone. Also after `Error::Flash`, when
    /// the change may or may not have happened.
    OwnersChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ClaimProgress {
    /// Also after a claim that could not be saved.
    None = 0,
    Waiting = 1,
    Accepted = 2,
    TimedOut = 3,
}

struct Upload {
    kind: u8,
    total: u32,
    hash: Hash,
    /// Bytes received, never more than `total`.
    got: u32,
    last_ms: u64,
}

/// The device's end of the protocol. About 15 KB: keep it in a static on the device.
///
/// `now_ms` is any clock that does not go back.
pub struct Session {
    board: [u8; 8],
    device_id: [u8; 8],
    /// Holds either a partial upload or the waiting claim, never both.
    buf: [u8; MAX_UPLOAD],
    upload: Option<Upload>,
    claim: ClaimProgress,
    claim_len: usize,
    claim_ms: u64,
    /// When the prompt for the waiting claim was on the screen.
    shown_ms: Option<u64>,
    /// When the last claim ended without being accepted.
    ended_ms: Option<u64>,
    /// How many cells the kernel's pending manifest still lacks, None without one. Only for
    /// refusing a hopeless `COMMIT` early; the kernel decides.
    lacking: Option<u32>,
}

/// Checked before anything is buffered.
fn limit(kind: u8) -> Option<usize> {
    match kind {
        MANIFEST => Some(MAX_MANIFEST),
        CELL => Some(MAX_CELL_LEN as usize),
        CLAIM => Some(MAX_CLAIM),
        OWNERS => Some(MAX_CHANGE),
        _ => None,
    }
}
const _: () = assert!(
    MAX_MANIFEST <= MAX_UPLOAD && MAX_CLAIM <= MAX_UPLOAD && MAX_CELL_LEN as usize <= MAX_UPLOAD,
    "every kind fits the buffer"
);

/// A `BEGIN` payload is the kind, the size and the hash.
const BEGIN_LEN: usize = 37;

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    pub const fn new() -> Self {
        Self {
            board: [0; 8],
            device_id: [0; 8],
            buf: [0; MAX_UPLOAD],
            upload: None,
            claim: ClaimProgress::None,
            claim_len: 0,
            claim_ms: 0,
            shown_ms: None,
            ended_ms: None,
            lacking: None,
        }
    }

    /// Call once at startup with the values given to the kernel. `STATUS` reports them.
    pub fn identify(&mut self, board: [u8; 8], device_id: [u8; 8]) {
        self.board = board;
        self.device_id = device_id;
    }

    /// Answers one request. Returns the length of the reply's payload. `crashes` is the counter
    /// given to `Kernel::boot`.
    pub fn handle<F: Flash>(
        &mut self,
        k: &mut Kernel<F>,
        crashes: &mut u8,
        kind: u8,
        payload: &[u8],
        now_ms: u64,
        reply: &mut [u8; MAX_PAYLOAD],
    ) -> (usize, Action) {
        self.expire(now_ms);
        if kind == STATUS && payload.is_empty() {
            let s = Status::of(k, self.board, self.device_id, self.claim);
            reply[0] = 0;
            reply[1..=STATUS_LEN].copy_from_slice(&s.encode());
            return (1 + STATUS_LEN, Action::None);
        }
        let (result, action) = self.request(k, crashes, kind, payload, now_ms);
        reply[0] = result.err().map_or(0, |e| e as u8);
        match (action, result) {
            (Action::Commit, _) => (0, action),
            (_, Ok(Some(missing))) => {
                reply[1..9].copy_from_slice(&missing.to_le_bytes());
                (9, action)
            }
            _ => (1, action),
        }
    }

    /// Call when the prompt for a new claim is completely drawn. Until then no press accepts it.
    pub fn prompt_shown(&mut self, now_ms: u64) {
        if self.claim_bytes(now_ms).is_some() && self.shown_ms.is_none() {
            self.shown_ms = Some(now_ms);
        }
    }

    /// Since when the prompt of the waiting claim is on the screen, for `Button::sample`.
    pub fn prompt_since(&mut self, now_ms: u64) -> Option<u64> {
        self.claim_bytes(now_ms)?;
        self.shown_ms
    }

    /// The claim to accept on `Press::Pressed`, or None if none is waiting (any more). Keep
    /// the prompt up while this returns something. Call `finish_claim` after acting on it.
    pub fn claim_bytes(&mut self, now_ms: u64) -> Option<&[u8]> {
        self.expire(now_ms);
        if self.claim != ClaimProgress::Waiting {
            return None;
        }
        self.buf.get(..self.claim_len)
    }

    /// `accepted` is whether `Kernel::accept_claim` succeeded.
    pub fn finish_claim(&mut self, accepted: bool, now_ms: u64) {
        self.reset(now_ms);
        if accepted {
            self.claim = ClaimProgress::Accepted;
            self.ended_ms = None;
        }
    }

    /// Call after `Kernel::factory_reset`, even one that failed. Forgets uploads and claims.
    pub fn reset(&mut self, now_ms: u64) {
        if self.claim == ClaimProgress::Waiting {
            self.ended_ms = Some(now_ms);
        }
        self.upload = None;
        self.claim = ClaimProgress::None;
        self.lacking = None;
    }

    fn expire(&mut self, now_ms: u64) {
        let since = |then: u64| now_ms.saturating_sub(then);
        if self.claim == ClaimProgress::Waiting && since(self.claim_ms) >= CLAIM_MS {
            self.claim = ClaimProgress::TimedOut;
            // Not when it was due: the prompt was on the screen until now.
            self.ended_ms = Some(now_ms);
        }
        if matches!(&self.upload, Some(u) if since(u.last_ms) >= UPLOAD_IDLE_MS) {
            self.upload = None;
        }
    }

    /// Everything but `STATUS`. The value is the bitmap of missing cells after a manifest.
    fn request<F: Flash>(
        &mut self,
        k: &mut Kernel<F>,
        crashes: &mut u8,
        kind: u8,
        payload: &[u8],
        now_ms: u64,
    ) -> (Result<Option<u64>>, Action) {
        let refuse = |e| (Err(e), Action::None);
        if self.claim == ClaimProgress::Waiting {
            return refuse(Error::AwaitingPresence); // `buf` is what the screen shows
        }
        if let Err(e) = k.ready() {
            return refuse(e); // `Corrupt`, or `Flash` if a restart may help
        }
        // A refused request also ends the upload, so the sender always restarts from `BEGIN`.
        let upload = self.upload.take();
        match kind {
            BEGIN => match begin(payload, now_ms) {
                Ok(u) => {
                    self.upload = Some(u);
                    (Ok(None), Action::None)
                }
                Err(e) => refuse(e),
            },
            DATA => match upload.ok_or(Error::BadRequest).and_then(|u| {
                let u = append(u, &mut self.buf, payload)?;
                Ok(Upload {
                    last_ms: now_ms,
                    ..u
                })
            }) {
                Ok(u) => {
                    self.upload = Some(u);
                    (Ok(None), Action::None)
                }
                Err(e) => refuse(e),
            },
            END if payload.is_empty() => match upload {
                Some(u) if u.got == u.total => self.finish(k, crashes, &u, now_ms),
                _ => refuse(Error::BadRequest),
            },
            COMMIT if payload.is_empty() || payload == KEEP_STATE => match self.lacking {
                None => refuse(Error::NothingPending),
                Some(0) => {
                    self.lacking = None; // the kernel drops it, whatever comes of it
                    (Ok(None), Action::Commit)
                }
                Some(_) => refuse(Error::MissingCells),
            },
            _ => refuse(Error::BadRequest),
        }
    }

    fn finish<F: Flash>(
        &mut self,
        k: &mut Kernel<F>,
        crashes: &mut u8,
        u: &Upload,
        now_ms: u64,
    ) -> (Result<Option<u64>>, Action) {
        let bytes = &self.buf[..u.total as usize]; // `begin` checked it against `limit`
        if crate::hash(bytes) != u.hash {
            return (Err(Error::HashMismatch), Action::None);
        }
        match u.kind {
            MANIFEST => {
                let r = k.offer(bytes);
                if let Ok(missing) = r {
                    self.lacking = Some(missing.count_ones());
                }
                (r.map(Some), Action::None)
            }
            CELL => {
                let r = k.put_cell(bytes);
                if r.is_ok() {
                    self.lacking = self.lacking.map(|n| n.saturating_sub(1));
                }
                (r.map(|()| None), Action::None)
            }
            CLAIM if matches!(self.ended_ms, Some(t) if now_ms.saturating_sub(t) < CLAIM_PAUSE_MS) => {
                (Err(Error::TooSoon), Action::None)
            }
            CLAIM => match k.check_claim(bytes) {
                Ok(fingerprint) => {
                    self.claim = ClaimProgress::Waiting;
                    self.claim_len = bytes.len();
                    self.claim_ms = now_ms;
                    self.shown_ms = None;
                    let action = Action::ClaimRequested(fingerprint);
                    (Err(Error::AwaitingPresence), action)
                }
                Err(e) => (Err(e), Action::None),
            },
            OWNERS => {
                let r = k.change_owners(bytes, crashes);
                // Every other refusal comes before the kernel touches anything.
                let changed = matches!(r, Ok(()) | Err(Error::Flash));
                if changed {
                    self.reset(now_ms);
                }
                let action = if changed {
                    Action::OwnersChanged
                } else {
                    Action::None
                };
                (r.map(|()| None), action)
            }
            _ => (Err(Error::BadRequest), Action::None),
        }
    }
}

fn begin(payload: &[u8], now_ms: u64) -> Result<Upload> {
    let b: &[u8; BEGIN_LEN] = payload.try_into().map_err(|_| Error::BadRequest)?;
    let total = u32::from_le_bytes([b[1], b[2], b[3], b[4]]);
    let mut hash = [0; 32];
    hash.copy_from_slice(&b[5..]);
    let kind = b[0];
    let max = limit(kind).ok_or(Error::BadRequest)?;
    if total == 0 || total > max as u32 {
        return Err(Error::BadRequest);
    }
    Ok(Upload {
        kind,
        total,
        hash,
        got: 0,
        last_ms: now_ms,
    })
}

fn append(u: Upload, buf: &mut [u8; MAX_UPLOAD], payload: &[u8]) -> Result<Upload> {
    let (offset, bytes) = payload.split_first_chunk().ok_or(Error::BadRequest)?;
    let room = (u.total - u.got) as usize;
    if u32::from_le_bytes(*offset) != u.got
        || bytes.is_empty()
        || bytes.len() > MAX_DATA
        || bytes.len() > room
    {
        return Err(Error::BadRequest);
    }
    let at = u.got as usize;
    buf[at..at + bytes.len()].copy_from_slice(bytes);
    Ok(Upload {
        got: u.got + bytes.len() as u32,
        ..u
    })
}

/// The payload of a `BEGIN`.
pub fn begin_payload(kind: u8, total: u32, hash: &Hash) -> [u8; BEGIN_LEN] {
    let mut out = [0; BEGIN_LEN];
    out[0] = kind;
    out[1..5].copy_from_slice(&total.to_le_bytes());
    out[5..].copy_from_slice(hash);
    out
}
