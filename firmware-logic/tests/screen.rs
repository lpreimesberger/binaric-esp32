//! Paints the kernel's screens into memory.

use firmware_logic::screen::{paint, Screen};
use firmware_logic::shadow::{Area, Shadow};
use firmware_logic::splash::{HEIGHT, WIDTH};
use kernel_core::kernel::Ownership;
use kernel_core::Error;

const ID: [u8; 8] = [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF];
const BUILDS: [&str; 3] = [
    "v0.2.0  67e7d3c",
    "v10.20.30  67e7d3c+",
    "v10.20.30-beta.1  67e7d3c+",
];

/// On a screen that had one colour before.
fn over(before: u16, name: &str, screen: Screen, build: &str) -> Vec<u16> {
    let all = Area::clip(0, 0, WIDTH, HEIGHT).unwrap();
    let mut shadow = Box::new(Shadow::BLACK);
    shadow.fill(all, before);
    paint(&mut shadow, screen, build, &ID);
    let pixels: Vec<u16> = (0..HEIGHT)
        .flat_map(|y| shadow.row(all, y).to_vec())
        .map(u16::from_be_bytes)
        .collect();
    // For a look at it: SCREEN_DIR=/tmp cargo test -p firmware-logic --test screen
    if let Ok(dir) = std::env::var("SCREEN_DIR") {
        let mut ppm = format!("P6 {WIDTH} {HEIGHT} 255\n").into_bytes();
        for c in &pixels {
            let (r, g, b) = (c >> 11, c >> 5 & 63, c & 31);
            ppm.extend([r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2].map(|v| v as u8));
        }
        std::fs::write(format!("{dir}/{name}.ppm"), ppm).unwrap();
    }
    pixels
}

fn screens() -> Vec<(String, Screen, &'static str)> {
    let idle = |ownership, ready, last_error, restarting| Screen::Idle {
        ownership,
        ready,
        last_error,
        restarting,
    };
    let (open, owned) = (Ownership::Unclaimed, Ownership::Claimed);
    let mut all = vec![
        ("idle", idle(open, Ok(()), None, false)),
        ("restarting", idle(owned, Ok(()), None, true)),
        ("failed", idle(open, Ok(()), Some(Error::AppFailed), false)),
        ("error", idle(owned, Ok(()), Some(Error::BadImage), false)),
        ("flash", idle(open, Err(Error::Flash), None, false)),
        ("damaged", idle(open, Err(Error::AppFailed), None, false)),
        ("claim", Screen::Claim(ID)),
        ("countdown", Screen::Countdown(10)),
        ("resetting", Screen::Resetting),
    ]
    .into_iter()
    .map(|(name, screen)| (name.to_string(), screen, BUILDS[0]))
    .collect::<Vec<_>>();
    for build in BUILDS {
        for claimed in [false, true] {
            let name = format!("splash-{claimed}-{}", build.len());
            all.push((name, Screen::Splash { claimed }, build));
        }
    }
    all
}

#[test]
fn everything_is_covered_and_fits() {
    let empty = over(0, "ground", Screen::Resetting, "");
    for (name, screen, build) in screens() {
        let pixels = over(0, &name, screen, build);
        assert!(
            pixels == over(0xFFFF, &name, screen, build),
            "{name}: something of the last screen is left"
        );
        // The text keeps off both sides. The splash's glow does not reach them either.
        for y in 0..HEIGHT {
            for x in (0..3).chain(WIDTH - 3..WIDTH) {
                let at = (y * WIDTH + x) as usize;
                assert_eq!(pixels[at], empty[at], "{name}: {x} {y}");
            }
        }
    }
}

#[test]
fn an_app_keeps_its_screen() {
    assert!(over(0x1234, "app", Screen::App, "")
        .iter()
        .all(|&c| c == 0x1234));
}

#[test]
fn the_root_is_empty_until_claimed() {
    let at = |s: &[u16], x: i64, y: i64| s[(y * WIDTH + x) as usize];
    let splash = |claimed| over(0, "root", Screen::Splash { claimed }, "v");
    let (open, claimed) = (splash(false), splash(true));
    // The root's edge has the colour of the bar with the status; its middle only with an owner.
    let (edge, middle, bar) = if cfg!(feature = "rlcd42") {
        ((72, 94), (92, 86), (188, 146))
    } else {
        ((100, 46), (120, 38), (24, 238))
    };
    for s in [&open, &claimed] {
        assert_eq!(at(s, edge.0, edge.1), at(s, bar.0, bar.1));
    }
    assert_ne!(at(&open, middle.0, middle.1), at(&open, bar.0, bar.1));
    assert_eq!(at(&claimed, middle.0, middle.1), at(&claimed, bar.0, bar.1));
    // Black and white has no colours for it.
    assert_eq!(
        at(&open, bar.0, bar.1) == at(&claimed, bar.0, bar.1),
        cfg!(feature = "rlcd42")
    );
}
