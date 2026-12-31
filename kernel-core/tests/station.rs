//! Runs every version of `examples/station` as the kernel does, on made-up sensors.
mod common;
use binaric_embed::{EmbedHost, FontStyle, TextStyle};
use common::*;
use kernel_core::app::*;
use kernel_core::manifest::{Manifest, MAX_CELLS};
use std::collections::BTreeMap;
use std::path::Path;

/// The five versions. Each is the one before plus the cells in its directory.
fn versions() -> Vec<Cells> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/station");
    let mut cells = BTreeMap::new();
    [
        "1-temperature",
        "2-humidity",
        "3-graph",
        "4-clock",
        "5-mistake",
    ]
    .iter()
    .map(|stage| {
        for f in std::fs::read_dir(dir.join(stage)).unwrap() {
            let f = f.unwrap().path();
            let name = f.file_stem().unwrap().to_str().unwrap().to_string();
            cells.insert(name, std::fs::read_to_string(f).unwrap());
        }
        in_order(&cells)
    })
    .collect()
}
/// `compile` wants callees first, and the root last.
fn in_order(cells: &BTreeMap<String, String>) -> Cells {
    let mut done: Vec<(&str, &str)> = vec![];
    while done.len() < cells.len() {
        let before = done.len();
        for (name, text) in cells {
            let ready = cells
                .keys()
                .all(|c| !text.contains(&format!("@{c} ")) || done.iter().any(|(d, _)| d == c));
            if ready && done.iter().all(|(d, _)| d != name) {
                done.push((name, text));
            }
        }
        assert!(done.len() > before, "a cell is missing");
    }
    assert_eq!(done.last().unwrap().0, "station");
    compile(&done)
}

#[derive(Default)]
struct Board {
    no_sensor: bool,
    /// What the sensor was told since the last reading.
    asked: Vec<u8>,
    texts: Vec<String>,
    /// The bars of the graph.
    bars: Vec<(i64, i64)>,
}
impl EmbedHost for Board {
    fn stdout_write(&mut self, _: &str) {}
    fn kv_get(&mut self, _: &str) -> i64 {
        0
    }
    fn kv_put(&mut self, _: &str, _: i64) {}
    fn clock_now_ms(&mut self) -> i64 {
        0
    }
    fn i2c_xfer(&mut self, _: u16, at: i64, w: &[u8], out: &mut [u8]) -> (bool, usize, i64) {
        if self.no_sensor {
            return (false, 0, 5);
        }
        match (at, w) {
            (0x70, []) => {
                assert_eq!(self.asked, [0x35, 0x17, 0x78, 0x66]);
                self.asked.clear();
                // What the board's sensor said: 25.1 degrees before the correction, and 45 %.
                out.copy_from_slice(&[0x66, 0x87, 0, 0x74, 0xE7, 0]);
            }
            (0x70, w) => self.asked.extend(w),
            (0x51, [4]) => out.copy_from_slice(&[0x97, 0x34, 0x12]),
            _ => panic!("{at}: {w:?}"),
        }
        (true, out.len(), 0)
    }
    fn fill_rect(&mut self, _: u16, x: i64, y: i64, w: i64, h: i64, _: i64) -> (bool, i64) {
        assert!(
            x >= 0 && y >= 0 && x + w <= 400 && y + h <= 276,
            "{x} {y} {w} {h}"
        );
        if w == 3 {
            assert_eq!(y + h, 268);
            self.bars.push((x, h));
        }
        (true, 0)
    }
    fn draw_text(&mut self, _: u16, x: i64, y: i64, s: &str, f: TextStyle) -> (bool, i64) {
        assert!(f.is_valid(), "{s}");
        let len = s.trim_end().len() as i64;
        assert!(x + 6 * f.scale * len <= 400 && y + 8 * f.scale <= 134);
        self.texts.push(s.into());
        (true, 0)
    }
    fn draw_text_px(&mut self, _: u16, x: i64, _: i64, s: &str, f: FontStyle) -> (bool, i64) {
        assert!(f.is_valid(), "{s}");
        assert!(x + s.chars().count() as i64 * f.size_px * 602 / 1000 <= 400);
        self.texts.push(s.into());
        (true, 0)
    }
}

/// Runs `ticks` ticks with a count of `state` so far.
fn run(c: &Cells, b: &mut Board, ticks: i64, mut state: i64) -> kernel_core::Result<i64> {
    let mut arena = vec![];
    let mut layout = Layout {
        spans: [(0, 0); MAX_CELLS],
        count: c.cells.len(),
        root: c.cells.iter().position(|(h, _)| *h == c.root).unwrap(),
    };
    for (span, (_, bytes)) in layout.spans.iter_mut().zip(&c.cells) {
        *span = (arena.len() as u32, bytes.len() as u32);
        arena.extend(bytes);
    }
    let manifest = c.manifest(None, 1);
    let m = Manifest::parse(&manifest).unwrap();
    let mut room = vec![None; MAX_CELLS];
    let app = App::validate(&arena, &layout, &m, &mut room).unwrap();
    let mut scratch = Box::new(Scratch::new());
    for tick in 0..ticks {
        let (ok, err, next) = app.tick(b, &mut scratch, tick, state)?;
        assert_eq!((ok, err), (true, 0));
        state = next;
    }
    Ok(state)
}

#[test]
fn every_patch_adds_something_to_the_screen() {
    let all = versions();
    let mut want = vec!["Binaric station", "reading 1234", "21.0", "°C"];
    let more: [&[&str]; 4] = [&[], &["humidity", "45% "], &[], &["clock on for 12:34:17"]];
    for (n, more) in more.iter().enumerate() {
        want.extend(*more);
        let mut b = Board::default();
        assert_eq!(run(&all[n], &mut b, 50, 1233), Ok(1234));
        assert_eq!(b.texts, want);
        let bars: &[_] = if n < 2 {
            &[]
        } else {
            &[(16 + 4 * (1233 % 92), 45)]
        };
        assert_eq!(b.bars, bars);
    }
}

#[test]
fn a_patch_is_small() {
    let new = |a: &Cells, b: &Cells| b.cells.iter().filter(|c| !a.cells.contains(c)).count();
    let all = versions();
    let sizes: Vec<_> = all.windows(2).map(|w| new(&w[0], &w[1])).collect();
    assert_eq!(sizes, [3, 3, 4, 3]);
}

#[test]
fn the_mistake_fails_at_its_first_reading() {
    let (all, mut b) = (versions(), Board::default());
    assert_eq!(run(&all[4], &mut b, 4, 0), Ok(0));
    assert!(run(&all[4], &mut Board::default(), 5, 0).is_err());
}

/// A sensor that does not answer is no reason to roll back.
#[test]
fn it_goes_on_without_sensors() {
    let mut b = Board {
        no_sensor: true,
        ..Board::default()
    };
    assert_eq!(run(&versions()[3], &mut b, 100, 0), Ok(2));
    assert!(b.texts.iter().any(|t| t == "--.-"));
}
