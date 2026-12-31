//! The picture on the screen, for `SCREEN`. It has more bytes than one reply takes.
//!
//! The request is the number of a part, `u16`. The reply is a `Head`, then that part of the
//! pixels, `PART` bytes or what is left. Part 0 comes first: a board may keep a copy of the
//! picture then, so that the other parts belong to the same one.

use crate::{Error, Result};

pub const PART: usize = 1024;
pub const HEAD: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Pixels {
    /// Two bytes each, RGB565, high byte first, row by row.
    Rgb565 = 1,
    /// One bit each, 1 is white: see `mono_at`.
    Mono = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    pub width: u16,
    pub height: u16,
    pub pixels: Pixels,
    /// Another number means another picture.
    pub frame: u32,
}

impl Head {
    pub fn encode(&self) -> [u8; HEAD] {
        let ([w0, w1], [h0, h1]) = (self.width.to_le_bytes(), self.height.to_le_bytes());
        let [f0, f1, f2, f3] = self.frame.to_le_bytes();
        [w0, w1, h0, h1, self.pixels as u8, f0, f1, f2, f3]
    }
    /// The head and the pixels after it.
    pub fn decode(b: &[u8]) -> Result<(Self, &[u8])> {
        let (&[w0, w1, h0, h1, pixels, f0, f1, f2, f3], rest) =
            b.split_first_chunk::<HEAD>().ok_or(Error::Malformed)?;
        let head = Self {
            width: u16::from_le_bytes([w0, w1]),
            height: u16::from_le_bytes([h0, h1]),
            pixels: match pixels {
                1 => Pixels::Rgb565,
                2 => Pixels::Mono,
                _ => return Err(Error::Malformed),
            },
            frame: u32::from_le_bytes([f0, f1, f2, f3]),
        };
        Ok((head, rest))
    }
    /// The bytes of all pixels.
    pub fn len(&self) -> usize {
        let (w, h) = (self.width as usize, self.height as usize);
        match self.pixels {
            Pixels::Rgb565 => w * h * 2,
            Pixels::Mono => w.div_ceil(2) * h.div_ceil(4),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Which part a request asks for.
pub fn part(payload: &[u8]) -> Result<usize> {
    let b: &[u8; 2] = payload.try_into().map_err(|_| Error::BadRequest)?;
    Ok(u16::from_le_bytes(*b).into())
}

/// Writes the reply's payload and returns its length. `all`: the bytes of all pixels.
pub fn answer(out: &mut [u8], head: &Head, part: usize, all: &[u8]) -> usize {
    let bytes = all.chunks(PART).nth(part);
    let end = 1 + HEAD + bytes.map_or(0, <[u8]>::len);
    match (bytes, out.get_mut(..end)) {
        (Some(bytes), Some(out)) => {
            out[0] = 0;
            out[1..=HEAD].copy_from_slice(&head.encode());
            out[1 + HEAD..].copy_from_slice(bytes);
            end
        }
        _ => {
            out[0] = Error::BadRequest as u8;
            1
        }
    }
}

/// Where the pixel at `x`, `y` is in `Pixels::Mono`: its byte, and its bit there. Two columns at a
/// time, each from the bottom to the top; a byte is a block of 2 x 4 pixels.
pub fn mono_at(height: usize, x: usize, y: usize) -> (usize, u8) {
    let up = height - 1 - y;
    let bit = 0x80 >> (up % 4 * 2 + x % 2);
    (x / 2 * height.div_ceil(4) + up / 4, bit)
}
