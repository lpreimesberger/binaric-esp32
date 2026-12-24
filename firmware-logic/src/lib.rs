//! The parts of the firmware that decide something and need no hardware, so that they can be
//! tested on the PC. The `firmware` crate connects them to the board.

#![no_std]
#![forbid(unsafe_code)]

pub mod boot;
pub mod nor;
pub mod port;
pub mod screen;
pub mod shadow;
pub mod splash;
pub mod tick;
pub mod watchdog;
