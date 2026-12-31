//! Requests and replies over the serial port.

use crate::output::Clean;
use anyhow::{anyhow, bail, Context, Result};
use kernel_core::proto::{encode_frame, find_frame, MAX_FRAME, REPLY};
use serialport::{ClearBuffer, SerialPort, SerialPortInfo, SerialPortType};
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Sends one request and returns the payload of its reply.
pub trait Transport {
    fn request(&mut self, kind: u8, payload: &[u8]) -> Result<Vec<u8>>;
}

/// No reply came in time. The device may or may not have acted on the request.
#[derive(Debug)]
pub struct LostReply;

impl std::fmt::Display for LostReply {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the device did not answer")
    }
}
impl std::error::Error for LostReply {}

pub const REPLY_TIMEOUT: Duration = Duration::from_secs(3);

/// Frames over any byte stream whose reads return `TimedOut` when nothing comes.
pub struct Link<S> {
    stream: S,
    timeout: Duration,
    id: u8,
    /// Received and not yet looked at, or possibly the start of a frame.
    buf: Vec<u8>,
    /// Where the device's log text goes.
    log: Option<Clean<Box<dyn Write>>>,
    /// Held from a request to its reply, so that `charm push` works beside `charm screen --live`.
    turn: Option<File>,
}

impl<S: Read + Write> Link<S> {
    pub fn new(stream: S, timeout: Duration, log: Option<Box<dyn Write>>) -> Self {
        Self {
            stream,
            timeout,
            // Not always the same, so that a late reply to an earlier run is not taken for ours.
            id: std::process::id() as u8,
            buf: vec![],
            log: log.map(Clean::new),
            turn: None,
        }
    }

    fn send(&mut self, mut frame: &[u8], deadline: Instant) -> Result<()> {
        while !frame.is_empty() {
            match self.stream.write(frame) {
                Ok(0) => bail!("the device disconnected"),
                Ok(n) => frame = &frame[n..],
                Err(e) if !waiting(&e) => return Err(e).context("cannot write to the device"),
                Err(_) if Instant::now() >= deadline => bail!(LostReply),
                Err(_) => {}
            }
        }
        Ok(())
    }

    /// Finds our reply anywhere in `buf`, even behind something that only looks like the start
    /// of a frame. Everything before it is used up.
    fn take_reply(&mut self, kind: u8) -> Option<Vec<u8>> {
        let mut text = vec![];
        let mut at = 0;
        while at < self.buf.len() {
            let (noise, len) = find_frame(&self.buf[at..]);
            text.extend(&self.buf[at..at + noise]);
            at += noise;
            let Some(len) = len else {
                text.extend(self.buf.get(at));
                at += 1;
                continue;
            };
            let f = &self.buf[at..at + len];
            at += len;
            if f[2] == REPLY | kind && f[3] == self.id {
                let payload = f[6..len - 4].to_vec();
                self.buf.drain(..at);
                self.show(&text);
                return Some(payload);
            }
        }
        None
    }

    fn show(&mut self, text: &[u8]) {
        if let Some(log) = &mut self.log {
            let _ = log.write_all(text); // losing log text is no reason to stop
        }
    }
}

fn waiting(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
    )
}

impl<S: Read + Write> Transport for Link<S> {
    fn request(&mut self, kind: u8, payload: &[u8]) -> Result<Vec<u8>> {
        if let Some(turn) = &self.turn {
            turn.lock().context("cannot wait for the other charm")?;
        }
        let r = self.exchange(kind, payload);
        if let Some(turn) = &self.turn {
            let _ = turn.unlock();
        }
        r
    }
}

impl<S: Read + Write> Link<S> {
    fn exchange(&mut self, kind: u8, payload: &[u8]) -> Result<Vec<u8>> {
        self.id = self.id.wrapping_add(1);
        let mut frame = [0; MAX_FRAME];
        let n = encode_frame(&mut frame, kind, self.id, payload)
            .map_err(|_| anyhow!("a request of {} bytes is too long", payload.len()))?;
        let deadline = Instant::now() + self.timeout;
        self.send(&frame[..n], deadline)?;
        let mut chunk = [0; 4096];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => bail!("the device disconnected"),
                Ok(n) => {
                    self.buf.extend(&chunk[..n]);
                    if let Some(reply) = self.take_reply(kind) {
                        return Ok(reply);
                    }
                }
                Err(e) if waiting(&e) => {}
                Err(e) => return Err(e).context("cannot read from the device"),
            }
            if Instant::now() >= deadline {
                let text = std::mem::take(&mut self.buf);
                self.show(&text);
                bail!(LostReply);
            }
        }
    }
}

/// The USB ids of the ESP32-S3's built-in USB-Serial-JTAG peripheral.
const ESPRESSIF: u16 = 0x303A;
const USB_SERIAL_JTAG: u16 = 0x1001;

/// The port the user named, or the only board there is.
fn choose(wanted: Option<&str>, ports: &[SerialPortInfo]) -> Result<String> {
    if let Some(p) = wanted {
        return Ok(p.into());
    }
    let ours = |p: &&SerialPortInfo| {
        matches!(&p.port_type, SerialPortType::UsbPort(u)
            if (u.vid, u.pid) == (ESPRESSIF, USB_SERIAL_JTAG))
    };
    let names: Vec<_> = ports.iter().filter(ours).map(|p| &*p.port_name).collect();
    match names[..] {
        [] => bail!("no board found (USB id 303a:1001); connect one or give --port"),
        [one] => Ok(one.into()),
        _ => bail!(
            "several boards found ({}); choose one with --port",
            names.join(", ")
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Dtr,
    Rts,
}

/// Sets both control lines without resetting the board.
///
/// The USB-Serial-JTAG peripheral has no real DTR and RTS wires. It watches the two bits the PC
/// sends and resets the chip when it sees RTS on with DTR off. If it saw DTR on with RTS off
/// before that, the chip starts in download mode. espflash's `UsbJtagSerialReset` does it on
/// purpose: (DTR, RTS) goes (0,0), (1,0), (1,1), (0,1) = reset, (0,0). Its reset after flashing
/// is (0,0), (0,1) = reset, (0,0).
///
/// So the one state to avoid is DTR off with RTS on. Linux turns both on in a single message
/// when a port is opened, and both off in a single message when it is closed; neither passes
/// through that state. We therefore keep both on. On Linux these two calls then change nothing
/// and nothing is sent. Where the lines start out off, turning on DTR first passes through
/// (1,0), which does nothing without a reset, and never through (0,1). Turning them off
/// instead would be the dangerous choice: clearing DTR first is exactly the reset above.
fn hold_lines(mut set: impl FnMut(Line, bool)) {
    set(Line::Dtr, true);
    set(Line::Rts, true);
}

/// The file whose lock says which `charm` may talk to the board on port `name`.
fn turn(name: &str) -> Result<File> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    let name: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let path = dir.join(format!("charm{name}.lock"));
    File::options()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))
}

pub fn open(port: Option<&str>, verbose: bool) -> Result<Link<Box<dyn SerialPort>>> {
    let ports = if port.is_none() {
        serialport::available_ports().context("cannot list the serial ports")?
    } else {
        vec![]
    };
    let name = choose(port, &ports)?;
    // Before opening: that throws away what has arrived, perhaps a reply to another charm.
    let turn = turn(&name)?;
    turn.lock().context("cannot wait for the other charm")?;
    // The speed means nothing over USB, but 0 would make Linux turn DTR off. `dtr_on_open` stays
    // unset: `hold_lines` is the only place that touches the lines.
    let mut port = serialport::new(&name, 115_200)
        .timeout(Duration::from_millis(50))
        .exclusive(false) // `turn` keeps two of us apart, and espflash still stays out
        .open()
        .with_context(|| format!("cannot open {name}"))?;
    hold_lines(|line, on| {
        // A failure leaves the line as it was, and a pseudo-terminal has no lines at all.
        let _ = match line {
            Line::Dtr => port.write_data_terminal_ready(on),
            Line::Rts => port.write_request_to_send(on),
        };
    });
    let _ = port.clear(ClearBuffer::Input); // old log text
    let _ = turn.unlock();
    let log = verbose.then(|| Box::new(std::io::stderr()) as Box<dyn Write>);
    let mut link = Link::new(port, REPLY_TIMEOUT, log);
    link.turn = Some(turn);
    Ok(link)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kernel_core::proto::STATUS;
    use serialport::UsbPortInfo;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    /// Each read returns the next piece, made from the id of the last request.
    struct Script {
        id: u8,
        pieces: VecDeque<fn(u8) -> Vec<u8>>,
    }
    impl Read for Script {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let b = self.pieces.pop_front().map(|f| f(self.id));
            let b = b.ok_or(ErrorKind::TimedOut)?;
            buf[..b.len()].copy_from_slice(&b);
            Ok(b.len())
        }
    }
    impl Write for Script {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.id = buf[3];
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct Log(Rc<RefCell<Vec<u8>>>);
    impl Write for Log {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.borrow_mut().extend(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn frame(kind: u8, id: u8, payload: &[u8]) -> Vec<u8> {
        let mut b = vec![0; MAX_FRAME];
        let n = encode_frame(&mut b, kind, id, payload).unwrap();
        b.truncate(n);
        b
    }
    fn ask(pieces: &[fn(u8) -> Vec<u8>], timeout: Duration) -> (Result<Vec<u8>>, Vec<u8>) {
        let log = Log::default();
        let stream = Script {
            id: 0,
            pieces: pieces.iter().copied().collect(),
        };
        let mut link = Link::new(stream, timeout, Some(Box::new(log.clone())));
        let r = link.request(STATUS, b"");
        let log = log.0.borrow().clone();
        (r, log)
    }
    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn a_reply_is_found_among_log_text() {
        let (r, log) = ask(
            &[
                |_| b"tick 1\x1b[2J\n".to_vec(),
                |id| [b"tick 2\n", &frame(0x81, id, b"yes")[..5]].concat(),
                |id| [&frame(0x81, id, b"yes")[5..], b"later"].concat(),
            ],
            LONG,
        );
        assert_eq!(r.unwrap(), b"yes");
        assert_eq!(log, b"tick 1\\u{1b}[2J\ntick 2\n");
    }

    #[test]
    fn a_reply_to_another_request_is_ignored() {
        let (r, _) = ask(
            &[
                |id| frame(0x81, id.wrapping_sub(1), b"late"),
                |id| frame(0x85, id, b"other kind"),
                |id| frame(0x01, id, b"echo"),
                |id| frame(0x81, id, b"yes"),
            ],
            LONG,
        );
        assert_eq!(r.unwrap(), b"yes");
    }

    #[test]
    fn a_reply_is_found_behind_a_false_start() {
        // Looks like the start of a 1000-byte frame that never comes.
        let (r, _) = ask(
            &[|id| [&b"\xB1\x4E\x01\x01\xE8\x03"[..], &frame(0x81, id, b"yes")].concat()],
            LONG,
        );
        assert_eq!(r.unwrap(), b"yes");
    }

    #[test]
    fn silence_and_damage_are_a_lost_reply() {
        let damaged = |id| {
            let mut f = frame(0x81, id, b"yes");
            f[7] ^= 1;
            f
        };
        for pieces in [&[][..], &[damaged as fn(u8) -> Vec<u8>]] {
            let (r, _) = ask(pieces, Duration::ZERO);
            assert!(r.unwrap_err().is::<LostReply>());
        }
    }

    #[test]
    fn a_disconnect_is_not_a_lost_reply() {
        let (r, _) = ask(&[|_| vec![]], LONG);
        assert!(!r.unwrap_err().is::<LostReply>());
    }

    /// Models what the peripheral does with the lines, from every state it can be in.
    #[test]
    fn setting_the_lines_never_resets_the_board() {
        for start in [(false, false), (true, false), (true, true)] {
            let (mut dtr, mut rts) = start;
            hold_lines(|line, on| {
                match line {
                    Line::Dtr => dtr = on,
                    Line::Rts => rts = on,
                }
                assert!(dtr || !rts, "reset, starting from {start:?}");
            });
            assert!(dtr && rts);
        }
    }

    #[test]
    fn the_only_board_is_the_default_port() {
        let port = |name: &str, vid, pid| SerialPortInfo {
            port_name: name.into(),
            port_type: SerialPortType::UsbPort(UsbPortInfo {
                vid,
                pid,
                serial_number: None,
                manufacturer: None,
                product: None,
            }),
        };
        let (a, b) = (port("a", 0x303A, 0x1001), port("b", 0x303A, 0x1001));
        let other = port("c", 0x303A, 0x1002);
        let one = [other.clone(), a.clone()];
        assert_eq!(choose(None, &one).unwrap(), "a");
        assert_eq!(choose(Some("z"), &one).unwrap(), "z");
        assert!(choose(None, &[other]).is_err());
        let e = choose(None, &[a, b]).unwrap_err().to_string();
        assert!(e.contains("a, b") && e.contains("--port"), "{e}");
    }
}
