//! The USB serial port, which carries both log text and protocol frames (§9).

use core::fmt;
use kernel_core::proto::Decoder;

/// Most bytes taken from the PC in one pass. A hostile stream costs about 1 KB of hashing for
/// every 2 bytes, plus at most 276 KB once, so one pass hashes less than 800 KB.
pub const PER_PASS: usize = 1024;
/// A frame that got no byte for this long is given up.
pub const SILENCE_MS: u64 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// Type, id and payload length. The payload is `Intake::payload` until the next pass.
    Frame(u8, u8, usize),
    /// Out of budget in the middle of what may be a frame. A `DATA` frame is longer than one
    /// budget, so do one more pass before the next tick.
    More,
    /// Nothing more to do now.
    Quiet,
}

/// Finds requests in what the PC sends.
#[derive(Default)]
pub struct Intake {
    decoder: Decoder,
    last_byte: u64,
    /// Bytes came that did not yet complete a frame.
    started: bool,
}

impl Intake {
    pub const fn new() -> Self {
        Self {
            decoder: Decoder::new(),
            last_byte: 0,
            started: false,
        }
    }

    /// Takes what is there, up to the first frame. `read` gives the next byte if there is one.
    /// `now_ms` is called for every byte and while waiting, so it can sample the button too.
    /// Waits only for the rest of a frame that has started, and at most `SILENCE_MS`.
    pub fn pass(
        &mut self,
        mut read: impl FnMut() -> Option<u8>,
        mut now_ms: impl FnMut() -> u64,
    ) -> Taken {
        let began = now_ms();
        let mut now = began;
        let mut budget = PER_PASS;
        loop {
            if budget == 0 {
                return Taken::More;
            }
            if let Some(byte) = read() {
                budget -= 1;
                let found = self.decoder.push(byte);
                now = now_ms();
                self.last_byte = now;
                self.started = found.is_none();
                if let Some((kind, id, len)) = found {
                    return Taken::Frame(kind, id, len);
                }
                continue;
            }
            if now.saturating_sub(self.last_byte) >= SILENCE_MS {
                self.started = false;
                // Once here and again in every pass until a byte comes, so until it finds nothing.
                return match self.decoder.give_up() {
                    Some((kind, id, len)) => Taken::Frame(kind, id, len),
                    None => Taken::Quiet,
                };
            }
            if !self.started || now.saturating_sub(began) >= SILENCE_MS {
                return Taken::Quiet;
            }
            now = now_ms();
        }
    }

    pub fn payload(&self) -> &[u8] {
        self.decoder.payload()
    }
}

/// The sending side of the port. Neither function waits.
pub trait Wire {
    /// Returns how many bytes were taken, 0 if there is no room now.
    fn write(&mut self, bytes: &[u8]) -> usize;
    /// Sends off what was written. True once the PC has all of it.
    fn flush(&mut self) -> bool;
    fn now_ms(&mut self) -> u64;
}

/// Longest wait for a PC that takes nothing.
pub const STALL_MS: u64 = 100;
/// Longest time for one message, however slowly the PC takes it.
pub const SEND_MS: u64 = 500;

/// Sends whole messages, and gives up on a PC that is absent or does not read.
#[derive(Default)]
pub struct Sender {
    /// The last message could not be sent, so do not wait again until there is room.
    stalled: bool,
}

impl Sender {
    pub const fn new() -> Self {
        Self { stalled: false }
    }

    /// True if the PC has all of it. A message cut short is damage that both decoders skip.
    pub fn send(&mut self, w: &mut impl Wire, mut bytes: &[u8]) -> bool {
        let began = w.now_ms();
        let mut progress = began;
        loop {
            let n = w.write(bytes).min(bytes.len());
            bytes = &bytes[n..];
            if bytes.is_empty() && w.flush() {
                self.stalled = false;
                return true;
            }
            let now = w.now_ms();
            if n > 0 {
                self.stalled = false;
                progress = now;
            }
            if self.stalled
                || now.saturating_sub(progress) >= STALL_MS
                || now.saturating_sub(began) >= SEND_MS
            {
                self.stalled = true;
                return false;
            }
        }
    }
}

const LINE: usize = 200;

/// One line of log text. It holds only printable ASCII, so it can never contain the first byte of
/// a frame (0xB1), and ends in a newline. What does not fit is cut off.
pub struct Line {
    buf: [u8; LINE],
    len: usize,
}

impl Line {
    pub fn new(args: fmt::Arguments) -> Self {
        let mut line = Self {
            buf: [b'\n'; LINE],
            len: 0,
        };
        let _ = fmt::write(&mut line, args); // an error only means a cut-off line
        line
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..=self.len] // the rest of the buffer is newlines
    }
}

impl fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if self.len == LINE - 1 {
                return Err(fmt::Error);
            }
            self.buf[self.len] = match b {
                b' '..=b'~' => b,
                b'\n' => b' ',
                _ => b'?',
            };
            self.len += 1;
        }
        Ok(())
    }
}
