//! The demo apps in `examples/` do what the acceptance run on the board expects of them.
mod common;
use binaric_embed::{EmbedHost, TextStyle};
use common::*;
use kernel_core::app::*;
use kernel_core::manifest::{Manifest, MAX_CELLS};
use kernel_core::Result;

macro_rules! app {
    ($dir:literal: $($cell:literal),+) => {
        compile(&[$(($cell, include_str!(concat!("../../examples/", $dir, "/", $cell, ".sexpr")))),+])
    };
}
fn counter_v1() -> Cells {
    app!("counter": "pad", "theme", "header", "count", "hundreds", "counter")
}
fn counter_v2() -> Cells {
    app!("counter-v2": "pad", "theme", "header", "count", "hundreds", "counter")
}

/// A screen that keeps the text drawn on it.
#[derive(Default)]
struct Screen(Vec<String>);
impl EmbedHost for Screen {
    fn stdout_write(&mut self, _: &str) {}
    fn kv_get(&mut self, _: &str) -> i64 {
        0
    }
    fn kv_put(&mut self, _: &str, _: i64) {}
    fn clock_now_ms(&mut self) -> i64 {
        0
    }
    fn fill_rect(&mut self, _: u16, _: i64, _: i64, w: i64, h: i64, _: i64) -> (bool, i64) {
        self.0.push(format!("fill {w}x{h}"));
        (true, 0)
    }
    fn draw_text(&mut self, _: u16, x: i64, y: i64, s: &str, st: TextStyle) -> (bool, i64) {
        assert!(st.is_valid());
        assert!(x + 6 * st.scale * s.len() as i64 <= 240 && y + 8 * st.scale <= 320);
        self.0.push(s.into());
        (true, 0)
    }
}

/// The result of a tick, and what it drew.
type Ticked = (Result<(bool, i64, i64)>, Vec<String>);

/// Runs the given ticks.
fn run(c: &Cells, ticks: &[i64]) -> Vec<Ticked> {
    let mut arena = vec![];
    let mut layout = Layout {
        spans: [(0, 0); MAX_CELLS],
        count: c.cells.len(),
        root: c.cells.iter().position(|(h, _)| *h == c.root).unwrap(),
    };
    for (span, (_, b)) in layout.spans.iter_mut().zip(&c.cells) {
        *span = (arena.len() as u32, b.len() as u32);
        arena.extend(b);
    }
    let manifest = c.manifest(None, 1);
    let m = Manifest::parse(&manifest).unwrap();
    let mut room = vec![None; MAX_CELLS];
    let app = App::validate(&arena, &layout, &m, &mut room).unwrap();
    let mut scratch = Box::new(Scratch::new());
    let mut one = |&t| {
        let mut s = Screen::default();
        (app.tick(&mut s, &mut scratch, t, 0), s.0)
    };
    ticks.iter().map(&mut one).collect()
}

#[test]
fn the_counter_counts() {
    let r = run(&counter_v1(), &[0, 1, 100, 1234567]);
    assert!(r.iter().all(|(r, _)| *r == Ok((true, 0, 0))), "{r:?}");
    let drawn: Vec<_> = r.into_iter().map(|(_, d)| d).collect();
    assert_eq!(
        drawn[0],
        ["fill 240x320", "HELLO v1", "000000", "hundreds 000000"]
    );
    assert_eq!(drawn[1], ["000001"]);
    assert_eq!(drawn[2], ["000100", "hundreds 000001"]);
    assert_eq!(drawn[3], ["1234567"]);
    assert_eq!(run(&counter_v2(), &[0])[0].1[1], "HELLO v2");
}

#[test]
fn version_2_changes_only_the_path_to_the_theme() {
    let (a, b) = (counter_v1(), counter_v2());
    assert_eq!((a.cells.len(), b.cells.len()), (6, 6));
    let new = b.cells.iter().filter(|c| !a.cells.contains(c)).count();
    assert_eq!(new, 3, "theme, header and counter");
}

#[test]
fn the_black_and_white_board_counts() {
    let hello = app!("rlcd42": "rlcd_frame", "rlcd_digit", "rlcd_number", "rlcd_hello");
    let r = run(&hello, &[1, 80, 10]);
    assert!(r.iter().all(|(r, _)| *r == Ok((true, 0, 0))), "{r:?}");
    // An 8 has seven bars, a 0 six and a 1 two. The first fill clears the old number.
    let fills: Vec<_> = r.iter().map(|(_, d)| d.len()).collect();
    assert_eq!(fills, [0, 1 + 3 * 6 + 7, 1 + 3 * 6 + 2]);
}

#[test]
fn the_trap_fails_on_its_first_tick() {
    let r = run(&app!("trap": "trap"), &[0]);
    assert!(r[0].0.is_err());
}

/// They must stay inside the fuel limit: the point is that fuel does not bound time.
#[test]
fn slow_and_hang_are_good_ticks_to_the_vm() {
    for (app, name) in [
        (app!("slow": "burn", "slow"), "SLOW"),
        (app!("hang": "burn", "hang"), "HANG"),
    ] {
        let r = run(&app, &[0, 1]);
        assert_eq!(
            r[0],
            (Ok((true, 0, 0)), vec!["fill 240x320".into(), name.into()])
        );
        assert_eq!(r[1], (Ok((true, 0, 0)), vec![]));
    }
}

#[test]
fn late_hang_behaves_until_tick_200() {
    let app = app!("late-hang": "burn", "late-hang");
    for (r, drawn) in run(&app, &[0, 199, 200]) {
        assert_eq!(r, Ok((true, 0, 0)));
        assert!(drawn.last().unwrap().starts_with("LATE "));
    }
}
