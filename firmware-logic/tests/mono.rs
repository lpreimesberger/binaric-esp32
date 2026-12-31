//! The picture for the black and white panel. cargo test -p firmware-logic --features rlcd42
#![cfg(feature = "rlcd42")]

use firmware_logic::mono::{Mono, PAIR, PAIRS};
use firmware_logic::shadow::{Area, Shadow};
use firmware_logic::splash::{HEIGHT, WIDTH};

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
fn the_shadow_and_a_fill_give_the_same_picture() {
    let (mut shadow, mut a, mut b) = (Box::new(Shadow::BLACK), Mono::BLACK, Mono::BLACK);
    let part = Area::clip(37, 41, 101, 63).unwrap();
    shadow.fill(part, 0x7BEF);
    a.fill(part, 0x7BEF);
    b.take(&mut shadow, all());
    assert!(a.rows(all()).1 == b.rows(all()).1);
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
