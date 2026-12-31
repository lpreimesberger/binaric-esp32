//! The parts of the firmware that decide something and need no hardware, so that they can be
//! tested on the PC. The `firmware` crate connects them to the board.

#![no_std]
#![forbid(unsafe_code)]

pub mod boot;
pub mod carry;
#[cfg(feature = "rlcd42")]
pub mod mono;
pub mod nor;
pub mod port;
pub mod screen;
pub mod shadow;
pub mod splash;
pub mod strip;
pub mod tick;
pub mod watchdog;

/// The type of board, padded with zeros: what `charm --board` names and an app is signed for.
#[cfg(not(feature = "rlcd42"))]
pub const BOARD_ID: [u8; 8] = *b"fnk0104\0";
#[cfg(feature = "rlcd42")]
pub const BOARD_ID: [u8; 8] = *b"rlcd42\0\0";

/// `BOARD_ID` as text.
pub const BOARD: &str = {
    let mut n = 0;
    while n < 8 && BOARD_ID[n] != 0 {
        n += 1;
    }
    match core::str::from_utf8(BOARD_ID.split_at(n).0) {
        Ok(s) => s,
        Err(_) => panic!("a board name is ASCII"),
    }
};
