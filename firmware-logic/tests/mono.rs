//! The picture for the black and white panel. cargo test -p firmware-logic --features rlcd42
#![cfg(feature = "rlcd42")]

use binaric_embed::FontStyle;
use firmware_logic::mono::{Mono, PAIR, PAIRS};
use firmware_logic::shadow::{Area, Shadow};
use firmware_logic::splash::{HEIGHT, WIDTH};
use firmware_logic::strip::{Strip, Verdict, APP_HEIGHT};

fn all() -> Area {
    Area::clip(0, 0, WIDTH, HEIGHT).unwrap()
}

fn white(m: &Mono) -> u32 {
    let (_, rows) = m.rows(all());
    rows.as_flattened().iter().map(|b| b.count_ones()).sum()
}

/// Waveshare's `InitLandscapeLUT`.
fn theirs(x: usize, y: usize) -> (usize, u8) {
    let inv_y = 300 - 1 - y;
    let (byte_x, block_y) = (x >> 1, inv_y >> 2);
    let bit = 7 - (((inv_y & 3) << 1) | (x & 1));
    (byte_x * (300 >> 2) + block_y, 1 << bit)
}

#[test]
fn every_pixel_is_where_waveshares_driver_puts_it() {
    let mut m = Mono::BLACK;
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let one = Area::clip(x, y, 1, 1).unwrap();
            m.fill(one, 0xFFFF);
            let (first, rows) = m.rows(one);
            assert_eq!(rows.len(), 1);
            let (at, bit) = theirs(x as usize, y as usize);
            assert_eq!(first, at / PAIR);
            assert_eq!(rows[0][at % PAIR], bit);
            assert_eq!(rows[0].iter().map(|b| b.count_ones()).sum::<u32>(), 1);
            m.fill(one, 0);
        }
    }
    assert_eq!(white(&m), 0);
}

#[test]
fn black_and_white_have_no_pattern_and_shades_do() {
    let pixels = (WIDTH * HEIGHT) as u32;
    let mut last = 0;
    for (grey, least, most) in [
        (0x0000, 0, 0),
        (0x4208, pixels / 5, pixels / 3),
        (0x8410, pixels * 2 / 5, pixels * 3 / 5),
        (0xC618, pixels * 2 / 3, pixels * 4 / 5),
        (0xFFFF, pixels, pixels),
    ] {
        let mut m = Mono::BLACK;
        m.fill(all(), grey);
        let n = white(&m);
        assert!((least..=most).contains(&n), "{grey:#x}: {n}");
        assert!(n >= last);
        last = n;
    }
}

#[test]
fn the_kernels_own_screens_are_sharp() {
    let (mut shadow, mut a, mut b) = (Box::new(Shadow::BLACK), Mono::BLACK, Mono::BLACK);
    let part = Area::clip(37, 41, 101, 63).unwrap();
    shadow.fill(part, 0x9CF3); // brighter than the middle
    a.fill(part, 0xFFFF);
    b.take(&mut shadow, all());
    assert!(a.rows(all()).1 == b.rows(all()).1);
}

#[test]
fn text_is_black_or_white_and_leaves_the_rest_alone() {
    let style = |bg| FontStyle {
        font: 1,
        size_px: 30,
        fg: 0,
        bg,
    };
    let mut m = Mono::BLACK;
    m.fill(all(), 0x8410);
    let before = m.clone();
    m.text(20, 20, "Hi", style(-1));
    let changed = (before.bytes().iter().zip(m.bytes())).map(|(b, a)| {
        assert_eq!(a & !b, 0, "black text only takes white away");
        (a ^ b).count_ones()
    });
    assert!((50..600).contains(&changed.sum::<u32>()));
    // On its own background nothing of the pattern is left.
    let mut n = m.clone();
    m.text(20, 20, "Hi", style(0xFFFF));
    n.fill(all(), 0xFFFF);
    n.text(20, 20, "Hi", style(-1));
    let (at, bit) = kernel_core::proto::screen::mono_at(300, 22, 40);
    assert_eq!(m.bytes()[at] & bit, n.bytes()[at] & bit);
    m.text(far(), far(), "far", style(-1));
}
fn far() -> i64 {
    i64::MAX
}

#[test]
fn the_strip_is_only_at_the_bottom() {
    let mut s = Box::new(Shadow::BLACK);
    s.fill(all(), 0xFFFF);
    let strip = Strip {
        root: [0x12; 32],
        cells: 64,
        changed: 63,
        verdict: Verdict::Confirmed,
    };
    let area = strip.paint(&mut s);
    assert_eq!((area.y0, area.y1), (APP_HEIGHT, HEIGHT));
    let above = Area {
        y0: 0,
        y1: APP_HEIGHT,
        ..all()
    };
    for y in above.y0..above.y1 {
        assert!(s.row(above, y).iter().all(|px| *px == [0xFF; 2]));
    }
    // The three texts do not touch: wider gaps than between words.
    let empty = (0..WIDTH)
        .map(|x| (area.y0..area.y1).all(|y| s.row(all(), y)[x as usize] == [0; 2]))
        .collect::<Vec<_>>();
    let gaps = empty
        .chunk_by(|a, b| a == b)
        .filter(|g| g[0] && g.len() >= 14);
    assert_eq!(gaps.count(), 2, "between them");
}

#[test]
fn only_the_touched_rows_are_sent() {
    let m = Mono::BLACK;
    let rows = |x, w| {
        let (first, rows) = m.rows(Area::clip(x, 10, w, 5).unwrap());
        (first, rows.len())
    };
    assert_eq!(rows(0, WIDTH), (0, PAIRS));
    assert_eq!(rows(5, 1), (2, 1));
    assert_eq!(rows(5, 2), (2, 2));
    assert_eq!(rows(399, 1), (199, 1));
}
