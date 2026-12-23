//! Paints the start screen into memory.

use firmware_logic::splash::{draw, HEIGHT, WIDTH};

const ID: [u8; 6] = [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB];

fn paint(claimed: bool, build: &str) -> Vec<u16> {
    let mut screen = vec![0; (WIDTH * HEIGHT) as usize];
    draw(claimed, build, &ID, |x, y, w, h, colour| {
        // The board would cut it off without a word.
        assert!(
            x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= WIDTH && y + h <= HEIGHT,
            "{x} {y} {w} {h} is not on the screen"
        );
        for row in y..y + h {
            let at = (row * WIDTH + x) as usize;
            screen[at..at + w as usize].fill(colour);
        }
    });
    // For a look at it: SPLASH_DIR=/tmp cargo test -p firmware-logic --test splash
    if let Ok(dir) = std::env::var("SPLASH_DIR") {
        let mut ppm = format!("P6 {WIDTH} {HEIGHT} 255\n").into_bytes();
        for c in &screen {
            let (r, g, b) = (c >> 11, c >> 5 & 63, c & 31);
            ppm.extend([r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2].map(|v| v as u8));
        }
        let name = format!("{dir}/splash-{claimed}-{}.ppm", build.len());
        std::fs::write(name, ppm).unwrap();
    }
    screen
}

#[test]
fn everything_fits() {
    for build in [
        "v0.2.0  67e7d3c",
        "v10.20.30  67e7d3c+",
        "v10.20.30-beta.1  67e7d3c+",
    ] {
        for claimed in [false, true] {
            assert!(!paint(claimed, build).contains(&0), "a part is not painted");
        }
    }
}

#[test]
fn the_root_is_empty_until_claimed() {
    let at = |s: &[u16], x: i64, y: i64| s[(y * WIDTH + x) as usize];
    let open = paint(false, "v");
    let claimed = paint(true, "v");
    let background = at(&open, 0, 0);
    assert_eq!(at(&open, 120, 38), background);
    assert_ne!(at(&open, 104, 38), background);
    // Both are the colour of the bar with the status.
    assert_eq!(at(&open, 104, 38), at(&open, 0, 210));
    assert_eq!(at(&claimed, 120, 38), at(&claimed, 0, 210));
    assert_ne!(at(&open, 0, 210), at(&claimed, 0, 210));
}
