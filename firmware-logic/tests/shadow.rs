use binaric::interp::RecordingHost;
use binaric_embed::FontStyle;
use firmware_logic::shadow::{Area, Shadow};
use firmware_logic::splash::{HEIGHT, WIDTH};

const ALL: Area = Area {
    x0: 0,
    x1: WIDTH,
    y0: 0,
    y1: HEIGHT,
};

fn pixels(s: &mut Shadow) -> Vec<u16> {
    (0..HEIGHT)
        .flat_map(|y| s.row(ALL, y).to_vec())
        .map(u16::from_be_bytes)
        .collect()
}

/// What a screen `width` wide shows of the simulator's 240 x 320, as far as both reach: all of it
/// on the FNK0104.
fn common(pixels: &[u16], width: i64) -> Vec<u16> {
    let rows = pixels.chunks(width as usize).take(HEIGHT.min(320) as usize);
    rows.flat_map(|row| &row[..240]).copied().collect()
}

/// Every pixel as in Binaric's simulator, and none changed outside of the returned box.
#[test]
fn text_and_rectangles_look_as_in_the_simulator() {
    let mut shadow = Box::new(Shadow::BLACK);
    let mut sim = RecordingHost::default().periph;
    let far = i64::MAX;
    for (x, y, w, h, c) in [
        (0, 0, WIDTH, HEIGHT, 0x10A5),
        (30, 100, 180, 60, 0x001F),
        (-5, 300, 20, 100, 0xF800),
        (239, 0, far, 1, 0x07E0),
        (far, far, far, far, 0xFFFF),
        (0, 0, 0, 9, 0xFFFF),
    ] {
        if let Some(a) = Area::clip(x, y, w, h) {
            shadow.fill(a, c);
        }
        sim.fill_rect(0, x, y, w, h, c.into());
    }
    assert_eq!(
        common(&pixels(&mut shadow), WIDTH),
        common(&sim.framebuffer, 240)
    );

    for (x, y, text, size_px, bg) in [
        (40, 110, "Touch me", 16, -1),
        (10, 10, "g\u{e9}\u{2713}\u{4e00}Wj|", 64, -1),
        (100, 200, "opaque", 13, 0x4208),
        (-20, -9, "over the corner", 24, -1),
        (200, 305, "over the other", 31, 0xFFFF),
        (0, 0, "", 8, 0),
        (-5000, 50, "left", 20, 0),
        (far, far, "far", 64, 0),
        (i64::MIN, i64::MIN, "far", 64, -1),
        (20, 105, "again", 40, -1),
    ] {
        let style = FontStyle {
            font: 1,
            size_px,
            fg: 0xFDA5,
            bg,
        };
        assert!(style.is_valid());
        let before = pixels(&mut shadow);
        let changed = shadow.text(x, y, text, style);
        assert!(sim.draw_text_px(0, x, y, text, style).0);
        let after = pixels(&mut shadow);
        assert_eq!(
            common(&after, WIDTH),
            common(&sim.framebuffer, 240),
            "{text}"
        );
        for (i, _) in before
            .iter()
            .zip(&after)
            .enumerate()
            .filter(|(_, (b, a))| b != a)
        {
            let (x, y) = (i as i64 % WIDTH, i as i64 / WIDTH);
            let a = changed.expect("a box");
            assert!(
                (a.x0..a.x1).contains(&x) && (a.y0..a.y1).contains(&y),
                "{text}"
            );
        }
    }
}
