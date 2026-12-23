//! The only way text leaves this program.
//!
//! Bundles and devices may be hostile, and their names, messages and log text reach the terminal.
//! `Cx`, `Link` and `main` write through `Clean`, so no message has to remember to be careful.

use std::io::{Result, Write};

/// Passes text on with everything escaped that a terminal could act on or that does not show:
/// control characters (C1 ones too) other than newline and tab, bidirectional and other format
/// characters, and bytes that are not UTF-8.
pub struct Clean<W: Write> {
    to: W,
    /// The start of a character whose other bytes have not come yet. At most 3 bytes, which are
    /// lost without a `flush`.
    held: Vec<u8>,
}

fn push(out: &mut String, c: char) {
    match c {
        '\n' | '\t' | '"' | '\'' | '\\' => out.push(c),
        _ => out.extend(c.escape_debug()), // leaves only what is printable
    }
}
fn push_bytes(out: &mut String, bytes: &[u8]) {
    for b in bytes {
        *out += &format!("\\x{b:02x}");
    }
}

impl<W: Write> Clean<W> {
    pub fn new(to: W) -> Self {
        Self { to, held: vec![] }
    }
}

impl<W: Write> Write for Clean<W> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        let mut bytes = std::mem::take(&mut self.held);
        bytes.extend(buf);
        let mut rest = &bytes[..];
        let mut out = String::new();
        while !rest.is_empty() {
            let (good, bad) = match std::str::from_utf8(rest) {
                Ok(_) => (rest.len(), Some(0)),
                Err(e) => (e.valid_up_to(), e.error_len()),
            };
            let text = String::from_utf8_lossy(&rest[..good]);
            text.chars().for_each(|c| push(&mut out, c));
            rest = &rest[good..];
            let Some(bad) = bad else {
                self.held = rest.to_vec();
                break;
            };
            push_bytes(&mut out, &rest[..bad]);
            rest = &rest[bad..];
        }
        self.to.write_all(out.as_bytes())?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> Result<()> {
        let mut out = String::new();
        push_bytes(&mut out, &std::mem::take(&mut self.held));
        self.to.write_all(out.as_bytes())?;
        self.to.flush()
    }
}

/// Prints the error that ends the program. It is one line, so quoted text cannot add another that
/// looks like ours.
pub fn report(e: &anyhow::Error, to: impl Write) {
    let line = format!("{e:#}").replace('\n', "\\n");
    let _ = writeln!(Clean::new(to), "error: {line}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(pieces: &[&[u8]]) -> String {
        let mut out = vec![];
        let mut c = Clean::new(&mut out);
        for p in pieces {
            c.write_all(p).unwrap();
        }
        c.flush().unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn ordinary_text_passes_unchanged() {
        let text = "tick 1\n\tok: \"it's\" C:\\dir äöü 漢字 ±N\n";
        assert_eq!(clean(&[text.as_bytes()]), text);
    }

    #[test]
    fn nothing_a_terminal_acts_on_passes() {
        assert_eq!(
            clean(&[b"\x1b[2J\x07\x08\r\0\x7f"]),
            "\\u{1b}[2J\\u{7}\\u{8}\\r\\0\\u{7f}"
        );
        let hidden = "\u{85}\u{9b}\u{9d}\u{ad}\u{61c}\u{200b}\u{200e}\u{200f}\u{2028}\u{202a}\
                      \u{202e}\u{2066}\u{2069}\u{feff}\u{e000}\u{e0041}";
        for c in hidden.chars() {
            let got = clean(&[c.to_string().as_bytes()]);
            assert_eq!(got, format!("\\u{{{:x}}}", c as u32));
        }
        // All control characters, and that cleaning again changes nothing.
        for c in (0..=0x2FFFF).filter_map(char::from_u32) {
            let got = clean(&[c.to_string().as_bytes()]);
            assert!(got
                .chars()
                .all(|c| !c.is_control() || c == '\n' || c == '\t'));
            assert_eq!(clean(&[got.as_bytes()]), got);
        }
    }

    #[test]
    fn broken_and_split_characters_are_handled() {
        assert_eq!(clean(&[b"a\xffb\xc2"]), "a\\xffb\\xc2");
        assert_eq!(clean(&["ä".as_bytes(), b"\xe6\xbc", b"\xa2!"]), "ä漢!");
        assert_eq!(clean(&[b"\xc2", b"\x9b31m"]), "\\u{9b}31m"); // C1 in two writes
        assert_eq!(clean(&[b"\xe6", b"x"]), "\\xe6x");
    }

    #[test]
    fn an_error_is_one_clean_line() {
        let mut out = vec![];
        let e = anyhow::anyhow!("root 'x\n\x1b[1Aconfirmed' not found").context("cannot pack");
        report(&e, &mut out);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "error: cannot pack: root 'x\\n\\u{1b}[1Aconfirmed' not found\n"
        );
    }
}
