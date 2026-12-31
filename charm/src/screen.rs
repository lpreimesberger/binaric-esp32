//! The picture on the board's screen: as a file, or live on a web page that only this PC sees.

use crate::link::{LostReply, Transport};
use anyhow::{anyhow, bail, ensure, Context, Result};
use kernel_core::proto::error_from_code;
use kernel_core::proto::screen::{mono_at, Head, Pixels, PART};
use kernel_core::proto::SCREEN;
use kernel_core::Error;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

/// Larger than any screen that a board may have, so that a lying one cannot make us ask forever.
const MAX_SIDE: u16 = 1024;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Picture {
    pub head: Head,
    pub bytes: Vec<u8>,
}

fn part(link: &mut dyn Transport, n: usize) -> Result<(Head, Vec<u8>)> {
    let reply = link.request(SCREEN, &(n as u16).to_le_bytes())?;
    let malformed = || anyhow!("the device sent a malformed picture");
    let (code, rest) = reply.split_first().ok_or_else(malformed)?;
    match error_from_code(*code) {
        Some(Error::BadRequest) => {
            bail!("this kernel cannot send its screen; it needs v0.5.0 or later")
        }
        Some(e) => bail!("refused by the device: {e:?}"),
        None => ensure!(*code == 0, "refused by the device: reason {code}"),
    }
    let (head, bytes) = Head::decode(rest).map_err(|_| malformed())?;
    let sane = (1..=MAX_SIDE).contains(&head.width) && (1..=MAX_SIDE).contains(&head.height);
    let want = head.len().saturating_sub(n * PART).min(PART);
    ensure!(sane && bytes.len() == want, malformed());
    Ok((head, bytes.to_vec()))
}

/// The picture, or None if it is still `last`.
pub fn fetch(link: &mut dyn Transport, last: Option<&Picture>) -> Result<Option<Picture>> {
    // A restart in between changes the number, and so does another mirror's copy.
    for _ in 0..5 {
        let (head, mut bytes) = part(link, 0)?;
        if last.is_some_and(|l| l.head == head && l.bytes.starts_with(&bytes)) {
            return Ok(None);
        }
        let mut whole = true;
        for n in 1..head.len().div_ceil(PART) {
            let (h, more) = part(link, n)?;
            whole = h == head || h.pixels == Pixels::Rgb565 && h.len() == head.len();
            if !whole {
                break;
            }
            bytes.extend(more);
        }
        if whole {
            return Ok(Some(Picture { head, bytes }));
        }
    }
    bail!("the screen changes too fast to get one whole picture; try again")
}

impl Picture {
    pub fn png(&self) -> Result<Vec<u8>> {
        let (w, h) = (self.head.width as usize, self.head.height as usize);
        let mut out = vec![];
        let mut png = png::Encoder::new(&mut out, w as u32, h as u32);
        let data = match self.head.pixels {
            Pixels::Rgb565 => {
                png.set_color(png::ColorType::Rgb);
                let rgb = |b: &[u8; 2]| {
                    let c = u16::from_be_bytes(*b);
                    let (r, g, b) = (c >> 11, c >> 5 & 63, c & 31);
                    [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2].map(|v| v as u8)
                };
                self.bytes.as_chunks().0.iter().flat_map(rgb).collect()
            }
            Pixels::Mono => {
                png.set_color(png::ColorType::Grayscale);
                let at = |i: usize| {
                    let (byte, bit) = mono_at(h, i % w, i / w);
                    if self.bytes[byte] & bit == 0 {
                        0
                    } else {
                        255
                    }
                };
                (0..w * h).map(at).collect::<Vec<u8>>()
            }
        };
        png.set_depth(png::BitDepth::Eight);
        png.write_header()?.write_image_data(&data)?;
        Ok(out)
    }
}

pub fn save(link: &mut dyn Transport, path: &Path) -> Result<Head> {
    let p = fetch(link, None)?.context("no picture")?;
    std::fs::write(path, p.png()?).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(p.head)
}

/// What the page shows.
#[derive(Default)]
struct Shown {
    /// Counts up with every new picture. 0: none yet.
    number: u64,
    png: Arc<Vec<u8>>,
}

/// Shared by the thread that asks the board and those that serve the page.
#[derive(Default)]
pub struct Mirror {
    shown: Mutex<Shown>,
    changed: Condvar,
}

impl Mirror {
    pub fn show(&self, p: &Picture) -> Result<()> {
        let png = Arc::new(p.png()?);
        let mut s = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        s.number += 1;
        s.png = png;
        self.changed.notify_all();
        Ok(())
    }

    /// Waits a while for a picture other than `after`.
    fn next(&self, after: u64) -> Option<(u64, Arc<Vec<u8>>)> {
        let s = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        let (s, _) = self
            .changed
            .wait_timeout_while(s, Duration::from_secs(5), |s| {
                s.number == after || s.number == 0
            })
            .unwrap_or_else(PoisonError::into_inner);
        (s.number != after && s.number != 0).then(|| (s.number, s.png.clone()))
    }
}

/// Asks the board for its picture until something but a missing reply goes wrong.
pub fn watch(link: &mut dyn Transport, mirror: &Mirror) -> Result<()> {
    let mut last: Option<Picture> = None;
    loop {
        match fetch(link, last.as_ref()) {
            Ok(Some(p)) => {
                mirror.show(&p)?;
                last = Some(p);
            }
            Ok(None) => {}
            Err(e) if e.is::<LostReply>() => {} // it restarts, or is busy
            Err(e) => return Err(e),
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// Serves the page to this PC only. `beside`: a text file to show next to the screen.
pub fn serve(port: u16, mirror: Arc<Mirror>, beside: Option<PathBuf>) -> Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .with_context(|| format!("cannot use port {port}; choose another one with --at"))?;
    let port = listener.local_addr()?.port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (mirror, beside) = (mirror.clone(), beside.clone());
            std::thread::spawn(move || {
                let _ = answer(stream, port, &mirror, beside.as_deref()); // the browser left
            });
        }
    });
    Ok(port)
}

fn answer(
    mut stream: TcpStream,
    port: u16,
    mirror: &Mirror,
    beside: Option<&Path>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut lines = BufReader::new((&stream).take(16_384)).lines();
    let request = lines.next().unwrap_or(Ok(String::new()))?;
    let mut host = String::new();
    for line in lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("host") {
                host = value.trim().into();
            }
        }
    }
    // Other names could be a web site that points its own name here to read the screen.
    let ours = [format!("127.0.0.1:{port}"), format!("localhost:{port}")].contains(&host);
    let path = request
        .strip_prefix("GET ")
        .and_then(|r| r.split(' ').next());
    let (status, kind, more, body): (_, _, _, Arc<Vec<u8>>) = match path {
        Some(_) if !ours => ("403 Forbidden", "text/plain", String::new(), Arc::default()),
        Some("/") => {
            let page = include_bytes!("screen.html").to_vec();
            ("200 OK", "text/html", String::new(), Arc::new(page))
        }
        Some("/beside") => match beside {
            Some(file) => {
                let text = std::fs::read(file).unwrap_or_default();
                ("200 OK", "text/plain", String::new(), Arc::new(text))
            }
            None => (
                "204 No Content",
                "text/plain",
                String::new(),
                Arc::default(),
            ),
        },
        Some(p) if p.starts_with("/screen/") => {
            let after = p["/screen/".len()..].parse().unwrap_or(0);
            match mirror.next(after) {
                Some((n, png)) => ("200 OK", "image/png", format!("X-Number: {n}\r\n"), png),
                None => (
                    "204 No Content",
                    "text/plain",
                    String::new(),
                    Arc::default(),
                ),
            }
        }
        _ => ("404 Not Found", "text/plain", String::new(), Arc::default()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{more}Connection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}
