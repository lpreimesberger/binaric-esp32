use crate::{Error, Result};

/// Request types. A reply has the type `REPLY | request`.
pub const STATUS: u8 = 1;
pub const BEGIN: u8 = 2;
pub const DATA: u8 = 3;
pub const END: u8 = 4;
pub const COMMIT: u8 = 5;
/// Part of the picture on the screen, see `screen`. The firmware answers it, not `Session`.
pub const SCREEN: u8 = 6;
pub const REPLY: u8 = 0x80;

pub const MAX_PAYLOAD: usize = 1040;
const MAGIC: [u8; 2] = [0xB1, 0x4E];
/// Magic, type, id and length.
const HEAD: usize = 6;
const CHECK: usize = 4;
pub const MAX_FRAME: usize = HEAD + MAX_PAYLOAD + CHECK;

fn check(b: &[u8]) -> [u8; CHECK] {
    let h = crate::hash(b);
    [h[0], h[1], h[2], h[3]]
}

/// Writes one frame and returns its length.
pub fn encode_frame(out: &mut [u8], kind: u8, id: u8, payload: &[u8]) -> Result<usize> {
    let end = HEAD + payload.len();
    if payload.len() > MAX_PAYLOAD || out.len() < end + CHECK {
        return Err(Error::BadRequest);
    }
    out[..2].copy_from_slice(&MAGIC);
    out[2] = kind;
    out[3] = id;
    out[4..HEAD].copy_from_slice(&(payload.len() as u16).to_le_bytes());
    out[HEAD..end].copy_from_slice(payload);
    let sum = check(&out[2..end]);
    out[end..end + CHECK].copy_from_slice(&sum);
    Ok(end + CHECK)
}

/// Looks for the first frame in `b`. Returns how many bytes come before it, which are log text
/// or damage, and its length once all of it is there. Without a length, the bytes from there on
/// may still become a frame.
pub fn find_frame(b: &[u8]) -> (usize, Option<usize>) {
    for at in 0..b.len() {
        let f = &b[at..];
        let n = f.len().min(MAGIC.len());
        if f[..n] != MAGIC[..n] {
            continue;
        }
        if f.len() < HEAD {
            return (at, None);
        }
        let end = HEAD + u16::from_le_bytes([f[4], f[5]]) as usize;
        if end > HEAD + MAX_PAYLOAD {
            continue;
        }
        if f.len() < end + CHECK {
            return (at, None);
        }
        if f[end..end + CHECK] == check(&f[2..end]) {
            return (at, Some(end + CHECK));
        }
    }
    (b.len(), None)
}

/// Finds frames in a stream, a byte at a time. After noise or a bad check it looks for the next
/// frame in the bytes it already has, so damage never costs an undamaged frame.
///
/// That can make one byte expensive: if it completes a full buffer of nested false frames, each
/// of them is hashed. Impossible lengths are skipped, and magics cannot overlap, so that is less
/// than 525 hashes of together less than 276 KB, and then the buffer is empty again. A hostile
/// stream can cost about 1 KB of hashing for every 2 bytes, so the caller must limit how many
/// bytes it pushes before it does other work and feeds the watchdog.
pub struct Decoder {
    buf: [u8; MAX_FRAME],
    len: usize,
    /// Length of the frame last returned, which is still at the start of `buf`.
    done: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub const fn new() -> Self {
        Self {
            buf: [0; MAX_FRAME],
            len: 0,
            done: 0,
        }
    }

    /// Returns type, id and payload length when this byte completes a frame.
    pub fn push(&mut self, byte: u8) -> Option<(u8, u8, usize)> {
        self.discard(self.done);
        if self.len == MAX_FRAME {
            self.discard(1); // cannot happen: `find` never leaves a full buffer
        }
        self.buf[self.len] = byte;
        self.len += 1;
        self.find()
    }

    /// Call when no byte came for 200 ms. A frame that started is then never going to be
    /// finished, but a whole one may be waiting behind its start: call again until None.
    pub fn give_up(&mut self) -> Option<(u8, u8, usize)> {
        self.discard(self.done.max(1));
        self.find()
    }

    /// The payload of the frame just returned. Valid until the next call that changes `self`.
    pub fn payload(&self) -> &[u8] {
        &self.buf[HEAD..self.done.max(HEAD + CHECK) - CHECK]
    }

    fn find(&mut self) -> Option<(u8, u8, usize)> {
        let (noise, frame) = find_frame(&self.buf[..self.len]);
        self.discard(noise);
        self.done = frame?;
        Some((self.buf[2], self.buf[3], self.payload().len()))
    }

    fn discard(&mut self, n: usize) {
        let n = n.min(self.len);
        self.buf.copy_within(n..self.len, 0);
        self.len -= n;
        self.done = 0;
    }
}
