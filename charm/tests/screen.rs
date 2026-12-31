//! `charm screen` against a board made of a few closures, and its web page.
use anyhow::Result;
use charm::link::Transport;
use charm::screen::{fetch, serve, Mirror, Picture};
use kernel_core::proto::screen::{answer, mono_at, part, Head, Pixels};
use kernel_core::proto::{MAX_PAYLOAD, SCREEN};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

struct Board {
    head: Head,
    bytes: Vec<u8>,
    asked: usize,
    /// The picture changes before this many requests.
    changes: Vec<usize>,
}
impl Board {
    fn new(pixels: Pixels) -> Self {
        let head = Head {
            width: 40,
            height: 300,
            pixels,
            frame: 7,
        };
        let bytes = (0..head.len()).map(|i| (i % 253) as u8).collect();
        Self {
            head,
            bytes,
            asked: 0,
            changes: vec![],
        }
    }
}
impl Transport for Board {
    fn request(&mut self, kind: u8, payload: &[u8]) -> Result<Vec<u8>> {
        assert_eq!(kind, SCREEN);
        if self.changes.contains(&self.asked) {
            self.head.frame += 1;
            self.bytes[0] ^= 0xFF;
        }
        self.asked += 1;
        let mut out = vec![0; MAX_PAYLOAD];
        let n = answer(&mut out, &self.head, part(payload).unwrap(), &self.bytes);
        out.truncate(n);
        Ok(out)
    }
}

fn decode(png: &[u8]) -> (u32, u32, Vec<u8>) {
    let mut r = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .unwrap();
    let mut b = vec![0; r.output_buffer_size().unwrap()];
    let i = r.next_frame(&mut b).unwrap();
    (i.width, i.height, b)
}

#[test]
fn a_picture_arrives_whole_and_only_when_it_changed() {
    let mut b = Board::new(Pixels::Mono);
    let p = fetch(&mut b, None).unwrap().unwrap();
    assert_eq!((p.head, &p.bytes), (b.head, &b.bytes));
    let asked = b.asked;
    assert_eq!(fetch(&mut b, Some(&p)).unwrap(), None);
    assert_eq!(b.asked, asked + 1, "one request tells");
    b.head.frame += 1;
    assert!(fetch(&mut b, Some(&p)).unwrap().is_some());
}

#[test]
fn parts_of_two_pictures_are_never_mixed() {
    let mut b = Board::new(Pixels::Mono);
    b.changes = vec![1];
    let p = fetch(&mut b, None).unwrap().unwrap();
    assert_eq!((p.head.frame, &p.bytes), (8, &b.bytes));
    b.changes = (0..100).collect();
    assert!(fetch(&mut b, None).is_err());
}

#[test]
fn the_png_has_the_pixels() {
    let p = |pixels| fetch(&mut Board::new(pixels), None).unwrap().unwrap();
    let (mono, rgb) = (p(Pixels::Mono), p(Pixels::Rgb565));
    let (w, h, b) = decode(&mono.png().unwrap());
    assert_eq!((w, h), (40, 300));
    for (x, y) in [(0, 0), (39, 0), (0, 299), (39, 299), (17, 123)] {
        let (at, bit) = mono_at(300, x, y);
        assert_eq!(b[y * 40 + x] == 255, mono.bytes[at] & bit != 0);
    }
    let (.., b) = decode(&rgb.png().unwrap());
    // 0x0001 is the darkest blue, the second pixel 0x0203.
    assert_eq!(b[..6], [0, 0, 8, 0, 65, 24]);
}

#[test]
fn an_old_kernel_and_a_lying_one_are_refused() {
    struct Says(Vec<u8>);
    impl Transport for Says {
        fn request(&mut self, _: u8, _: &[u8]) -> Result<Vec<u8>> {
            Ok(self.0.clone())
        }
    }
    let huge = Head {
        width: u16::MAX,
        height: u16::MAX,
        pixels: Pixels::Rgb565,
        frame: 0,
    };
    let e = fetch(&mut Says(vec![kernel_core::Error::BadRequest as u8]), None);
    assert!(e.unwrap_err().to_string().contains("v0.5.0"));
    let huge = [&[0][..], &huge.encode(), &[0; 1024]].concat();
    for reply in [vec![], vec![0], vec![99], huge] {
        assert!(fetch(&mut Says(reply), None).is_err());
    }
}

fn get(port: u16, path: &str, host: &str) -> (String, Vec<u8>) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(s, "GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let mut b = vec![];
    s.read_to_end(&mut b).unwrap();
    let end = b.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    (
        String::from_utf8(b[..end].into()).unwrap(),
        b[end + 4..].into(),
    )
}

#[test]
fn the_page_gets_the_screen_and_other_names_do_not() {
    let mirror = Arc::new(Mirror::default());
    let file = std::env::temp_dir().join(format!("charm-beside-{}", std::process::id()));
    std::fs::write(&file, "+<b>new</b>\n").unwrap();
    let port = serve(0, mirror.clone(), Some(file.clone())).unwrap();
    let host = format!("127.0.0.1:{port}");
    let p: Picture = fetch(&mut Board::new(Pixels::Mono), None).unwrap().unwrap();
    mirror.show(&p).unwrap();

    let (head, body) = get(port, "/screen/0", &host);
    assert!(head.starts_with("HTTP/1.1 200") && head.contains("X-Number: 1"));
    assert_eq!(body, p.png().unwrap());
    let (head, body) = get(port, "/beside", &format!("localhost:{port}"));
    assert!(head.contains("text/plain") && head.contains("nosniff"));
    assert_eq!(body, b"+<b>new</b>\n");
    assert!(get(port, "/", &host).1.starts_with(b"<!doctype html>"));
    for evil in ["evil.example", "", "127.0.0.1"] {
        let (head, body) = get(port, "/screen/0", evil);
        assert!(head.starts_with("HTTP/1.1 403") && body.is_empty());
    }
    assert!(get(port, "/../Cargo.toml", &host)
        .0
        .starts_with("HTTP/1.1 404"));
    std::fs::remove_file(file).unwrap();
}
