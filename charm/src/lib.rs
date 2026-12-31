//! Claims a Binaric kernel and sends it signed apps (§10). The binary only reads arguments and
//! files; everything else is here so that the tests can run it.

pub mod commands;
pub mod link;
pub mod output;
pub mod pack;
pub mod screen;
