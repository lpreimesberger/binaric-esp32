use super::ClaimProgress;
use crate::flash::Flash;
use crate::kernel::{AppState, Kernel, Ownership};
use crate::owners::MAX_OWNERS;
use crate::sig::key_id;
use crate::{Error, Hash, Result};

/// 2: the reply to a manifest names 64 cells, not 16.
pub const VERSION: u8 = 2;
pub const STATUS_LEN: usize = 20 + MAX_OWNERS * 8 + 4 + 32 + 2;

/// The status block of §9.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub board: [u8; 8],
    pub device_id: [u8; 8],
    pub ownership: Ownership,
    pub claim: ClaimProgress,
    pub owner_count: u8,
    /// Unused places are zero.
    pub key_ids: [[u8; 8]; MAX_OWNERS],
    pub seq_floor: u32,
    /// The running app, or zeros.
    pub root: Hash,
    pub app: AppState,
    pub last_error: Option<Error>,
}

/// The wire code of a result: 0 is success.
pub fn result_code(r: Result<()>) -> u8 {
    r.err().map_or(0, |e| e as u8)
}

/// None for 0 and for codes this version does not know.
pub fn error_from_code(code: u8) -> Option<Error> {
    use Error::*;
    [
        Malformed,
        WrongTarget,
        UnknownKey,
        Replay,
        BadSignature,
        Unsigned,
        AlreadyClaimed,
        NotClaimed,
        Corrupt,
        WrongDevice,
        UnexpectedCell,
        HashMismatch,
        MissingCells,
        NothingPending,
        BadImage,
        PolicyDenied,
        BadEntry,
        Flash,
        BadRequest,
        AwaitingPresence,
        AppFailed,
        TooSoon,
    ]
    .into_iter()
    .find(|e| *e as u8 == code)
}

fn take<const N: usize>(b: &mut &[u8]) -> Result<[u8; N]> {
    let (head, rest) = b.split_first_chunk().ok_or(Error::Malformed)?;
    *b = rest;
    Ok(*head)
}

impl Status {
    pub(super) fn of<F: Flash>(
        k: &Kernel<F>,
        board: [u8; 8],
        device_id: [u8; 8],
        claim: ClaimProgress,
    ) -> Self {
        let mut key_ids = [[0; 8]; MAX_OWNERS];
        for (id, key) in key_ids.iter_mut().zip(k.owners()) {
            *id = key_id(key);
        }
        Self {
            board,
            device_id,
            ownership: k.ownership(),
            claim,
            owner_count: k.owners().len() as u8,
            key_ids,
            seq_floor: k.seq_floor(),
            root: k.running().map_or([0; 32], |m| m.root()),
            app: k.app_state(),
            last_error: k.last_error(),
        }
    }

    /// The key ids of the owners.
    pub fn owners(&self) -> &[[u8; 8]] {
        &self.key_ids[..MAX_OWNERS.min(self.owner_count as usize)]
    }

    pub fn encode(&self) -> [u8; STATUS_LEN] {
        let mut out = [0; STATUS_LEN];
        let mut at = 0;
        let mut put = |b: &[u8]| {
            out[at..at + b.len()].copy_from_slice(b);
            at += b.len();
        };
        put(&[VERSION]);
        put(&self.board);
        put(&self.device_id);
        put(&[
            match self.ownership {
                Ownership::Unclaimed => 0,
                Ownership::Claimed => 1,
                Ownership::Corrupt => 2,
            },
            self.claim as u8,
            self.owner_count,
        ]);
        put(self.key_ids.as_flattened());
        put(&self.seq_floor.to_le_bytes());
        put(&self.root);
        put(&[
            match self.app {
                AppState::Idle => 0,
                AppState::Trial => 1,
                AppState::Confirmed => 2,
            },
            self.last_error.map_or(0, |e| e as u8),
        ]);
        out
    }

    pub fn decode(mut b: &[u8]) -> Result<Self> {
        let b = &mut b;
        if take(b)? != [VERSION] {
            return Err(Error::Malformed);
        }
        let (board, device_id) = (take(b)?, take(b)?);
        let [ownership, claim, owner_count] = take(b)?;
        let mut key_ids = [[0; 8]; MAX_OWNERS];
        for id in &mut key_ids {
            *id = take(b)?;
        }
        let (floor, root) = (take(b)?, take(b)?);
        let [app, last_error] = take(b)?;
        if !b.is_empty() || owner_count as usize > MAX_OWNERS {
            return Err(Error::Malformed);
        }
        Ok(Self {
            board,
            device_id,
            ownership: match ownership {
                0 => Ownership::Unclaimed,
                1 => Ownership::Claimed,
                2 => Ownership::Corrupt,
                _ => return Err(Error::Malformed),
            },
            claim: match claim {
                0 => ClaimProgress::None,
                1 => ClaimProgress::Waiting,
                2 => ClaimProgress::Accepted,
                3 => ClaimProgress::TimedOut,
                _ => return Err(Error::Malformed),
            },
            owner_count,
            key_ids,
            seq_floor: u32::from_le_bytes(floor),
            root,
            app: match app {
                0 => AppState::Idle,
                1 => AppState::Trial,
                2 => AppState::Confirmed,
                _ => return Err(Error::Malformed),
            },
            last_error: match last_error {
                0 => None,
                code => Some(error_from_code(code).ok_or(Error::Malformed)?),
            },
        })
    }
}
