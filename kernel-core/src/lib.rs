#![no_std]
#![forbid(unsafe_code)]

pub mod app;
pub mod button;
pub mod cells;
pub mod flash;
pub mod kernel;
pub mod manifest;
pub mod owners;
pub mod proto;
pub mod self_test;
pub mod sig;
pub mod state;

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
    TooSoon = 22,
}

pub type Result<T> = core::result::Result<T, Error>;
pub type Hash = [u8; 32];

pub fn hash(bytes: &[u8]) -> Hash {
    *blake3::hash(bytes).as_bytes()
}
