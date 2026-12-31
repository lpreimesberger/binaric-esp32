//! The Waveshare ESP32-S3-RLCD-4.2, and the contracts that apps may use. It has a screen, but no
//! touch panel and no LED, and its sound is not supported: those contracts return `ENXIO`. The
//! I2C bus (SDA 13, SCL 14) reaches only the SHTC3 sensor for temperature and humidity at 0x70 and
//! the PCF85063 clock at 0x51, not the codecs of speaker and microphones.
//!
//! ST7305, 400x300, black and white, reflective, on SPI2 (SCK 11, MOSI 12, CS 40, DC 5, reset 41).
//! The setup of the panel follows Waveshare's examples (Apache-2.0),
//! <https://github.com/waveshareteam/ESP32-S3-RLCD-4.2>.

use crate::{log, sys};
use binaric_embed::{EmbedHost, FontStyle, TEXT_MAX_BYTES, TextStyle, text_runs};
use esp_hal::Blocking;
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::i2c::master::{Config as I2cConfig, I2c, SoftwareTimeout};
use esp_hal::peripherals as p;
use esp_hal::spi::Mode as SpiMode;
use esp_hal::spi::master::{Config as SpiConfig, Spi};
use esp_hal::time::{Duration, Rate};
use firmware_logic::mono::Mono;
use firmware_logic::shadow::{Area, Shadow};
use firmware_logic::splash::{HEIGHT, WIDTH};
use firmware_logic::strip::{APP_HEIGHT, Strip};
use firmware_logic::tick::{End, Tick};
use firmware_logic::watchdog::I2C_MS;
use kernel_core::proto::screen::{Head, Pixels, answer, part};
use static_cell::ConstStaticCell;

const EIO: i64 = 5;
const ENXIO: i64 = 6;
const EINVAL: i64 = 22;

/// The devices on the I2C bus that apps may use.
const SENSORS: [i64; 2] = [0x70, 0x51];
/// Far more than the sensors need.
const I2C_BYTES: usize = 32;

/// Pixels that are drawn between two looks at the clock.
const STEP: i64 = 4_000;

/// The panel's setup up to the end of its sleep: command and data.
const SETUP: [(u8, &[u8]); 14] = [
    (0xD6, &[0x17, 0x02]),             // load its own settings
    (0xD1, &[0x01]),                   // booster on
    (0xC0, &[0x11, 0x04]),             // gate voltages
    (0xC1, &[0x69, 0x69, 0x69, 0x69]), // source voltages
    (0xC2, &[0x19, 0x19, 0x19, 0x19]),
    (0xC4, &[0x4B, 0x4B, 0x4B, 0x4B]),
    (0xC5, &[0x19, 0x19, 0x19, 0x19]),
    (0xD8, &[0x80, 0xE9]),
    (0xB2, &[0x02]), // frame rate
    (
        0xB3,
        &[0xE5, 0xF6, 0x05, 0x46, 0x77, 0x77, 0x77, 0x77, 0x76, 0x45],
    ),
    (0xB4, &[0x05, 0x46, 0x77, 0x77, 0x77, 0x77, 0x76, 0x45]),
    (0x62, &[0x32, 0x03, 0x1F]),
    (0xB7, &[0x13]),
    (0xB0, &[0x64]), // 400 lines
];
/// The rest, once it is awake.
const START: [(u8, &[u8]); 10] = [
    (0xC9, &[0x00]),
    (0x36, &[0x48]), // the order that `Mono` has
    (0x3A, &[0x11]), // one bit per pixel
    (0xB9, &[0x20]),
    (0xB8, &[0x29]),
    (0x21, &[]), // 1 is white
    (0x35, &[0x00]),
    (0xD0, &[0xFF]),
    (0x38, &[]), // full frame rate
    (0x29, &[]), // on
];

pub struct Wires {
    pub spi2: p::SPI2<'static>,
    pub lcd_dc: p::GPIO5<'static>,
    pub sck: p::GPIO11<'static>,
    pub mosi: p::GPIO12<'static>,
    pub lcd_cs: p::GPIO40<'static>,
    pub lcd_reset: p::GPIO41<'static>,
    pub i2c0: p::I2C0<'static>,
    pub sda: p::GPIO13<'static>,
    pub scl: p::GPIO14<'static>,
}

/// The board's `Wires` out of all peripherals.
macro_rules! wires {
    ($p:ident) => {
        crate::board::Wires {
            spi2: $p.SPI2,
            lcd_dc: $p.GPIO5,
            sck: $p.GPIO11,
            mosi: $p.GPIO12,
            lcd_cs: $p.GPIO40,
            lcd_reset: $p.GPIO41,
            i2c0: $p.I2C0,
            sda: $p.GPIO13,
            scl: $p.GPIO14,
        }
    };
}
pub(crate) use wires;

/// The panel did not do its work, or the tick's time was up.
struct Failed;

struct Lcd {
    spi: Spi<'static, Blocking>,
    dc: Output<'static>,
    cs: Output<'static>,
    _reset: Output<'static>,
    /// What the panel shows, apart from `unsent`.
    mono: &'static mut Mono,
    /// None until the PSRAM works.
    shadow: Option<&'static mut Shadow>,
    unsent: Option<Area>,
    /// Counts what `send` has sent.
    frame: u32,
}

impl Lcd {
    fn cmd(&mut self, cmd: u8, data: &[u8]) -> Result<(), Failed> {
        self.cs.set_low();
        self.dc.set_low();
        let r = self.spi.write(&[cmd]).and_then(|()| {
            self.dc.set_high();
            if data.is_empty() {
                Ok(())
            } else {
                self.spi.write(data)
            }
        });
        self.cs.set_high();
        r.map_err(|_| Failed)
    }

    fn init(&mut self) -> Result<(), Failed> {
        for (cmd, data) in SETUP {
            self.cmd(cmd, data)?;
        }
        self.cmd(0x11, &[])?; // sleep out
        sys::delay_ms(200);
        // The picture first: the panel's memory holds anything after power-on.
        for (cmd, data) in START {
            if cmd == 0x29 {
                self.changed(Area::clip(0, 0, WIDTH, HEIGHT));
                self.send()?;
            }
            self.cmd(cmd, data)?;
        }
        Ok(())
    }

    fn changed(&mut self, area: Option<Area>) {
        let Some(a) = area else { return };
        self.unsent = Some(self.unsent.map_or(a, |u| Area {
            x0: u.x0.min(a.x0),
            x1: u.x1.max(a.x1),
            y0: u.y0.min(a.y0),
            y1: u.y1.max(a.y1),
        }));
    }

    /// Shows everything drawn since the last time. The whole screen takes 12 ms.
    fn send(&mut self) -> Result<(), Failed> {
        let Some(area) = self.unsent else {
            return Ok(());
        };
        let (first, rows) = self.mono.rows(area);
        let last = first + rows.len() - 1;
        self.cmd(0x2A, &[0x12, 0x2A])?;
        self.cmd(0x2B, &[first as u8, last as u8])?;
        let (_, rows) = self.mono.rows(area);
        self.cs.set_low();
        self.dc.set_low();
        let r = self.spi.write(&[0x2C]).and_then(|()| {
            self.dc.set_high();
            self.spi.write(rows.as_flattened())
        });
        self.cs.set_high();
        r.map_err(|_| Failed)?;
        self.unsent = None;
        self.frame = self.frame.wrapping_add(1);
        Ok(())
    }

    /// Clips `[x, x + w) x [y, y + h)` to the panel and fills what is left.
    fn fill(
        &mut self,
        (x, y, w, h): (i64, i64, i64, i64),
        rgb565: u16,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<(), Failed> {
        let Some(area) = Area::clip(x, y, w, h) else {
            return Ok(());
        };
        self.changed(Some(area));
        for part in parts(area) {
            if stop() {
                return Err(Failed);
            }
            if let Some(shadow) = &mut self.shadow {
                shadow.fill(part, rgb565);
            }
            self.mono.fill(part, rgb565);
        }
        Ok(())
    }

    /// Lets `draw` change the shadow, then takes over the area that it returns.
    fn paint(
        &mut self,
        draw: impl FnOnce(&mut Shadow) -> Option<Area>,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<(), Failed> {
        let shadow = self.shadow.as_mut().ok_or(Failed)?;
        let area = draw(shadow);
        for part in area.into_iter().flat_map(parts) {
            if stop() {
                return Err(Failed);
            }
            self.mono.take(shadow, part);
        }
        self.changed(area);
        Ok(())
    }

    /// Paints with the rasterizer that the simulator uses too.
    fn text(
        &mut self,
        x: i64,
        y: i64,
        text: &str,
        style: TextStyle,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<(), Failed> {
        let mut r = Ok(());
        text_runs(text, x, y, style, |rx, ry, rw, rh, c| {
            if r.is_ok() {
                r = self.fill((rx, ry, rw, rh), c, stop);
            }
        });
        r
    }
}

/// Cuts `a` into strips of at most `STEP` pixels.
fn parts(a: Area) -> impl Iterator<Item = Area> {
    let rows = STEP / (a.x1 - a.x0); // the screen is 400 wide, so at least 10
    (a.y0..a.y1).step_by(rows as usize).map(move |y0| Area {
        y0,
        y1: (y0 + rows).min(a.y1),
        ..a
    })
}

pub struct Board {
    lcd: Lcd,
    i2c: Option<I2c<'static, Blocking>>,
    strip: Option<Strip>,
    /// What `screen` gives away, and its number.
    copy: (&'static mut Mono, u32),
    tick: Tick,
}

impl Board {
    /// None: no display, and claiming needs it. The panel cannot answer, so this notices only
    /// what fails in the chip.
    pub fn new(w: Wires) -> Option<Self> {
        static MONO: ConstStaticCell<Mono> = ConstStaticCell::new(Mono::BLACK);
        let mut reset = Output::new(w.lcd_reset, Level::High, OutputConfig::default());
        sys::delay_ms(50);
        reset.set_low();
        sys::delay_ms(20);
        reset.set_high();
        sys::delay_ms(50);
        let spi = Spi::new(
            w.spi2,
            SpiConfig::default()
                .with_frequency(Rate::from_mhz(10))
                .with_mode(SpiMode::_0),
        )
        .ok()?;
        let mut lcd = Lcd {
            spi: spi.with_sck(w.sck).with_mosi(w.mosi),
            dc: Output::new(w.lcd_dc, Level::High, OutputConfig::default()),
            cs: Output::new(w.lcd_cs, Level::High, OutputConfig::default()),
            _reset: reset,
            mono: MONO.take(),
            shadow: None,
            unsent: None,
            frame: 0,
        };
        lcd.init().ok()?;
        let limit = Duration::from_millis(I2C_MS.into());
        let config = I2cConfig::default()
            .with_frequency(Rate::from_khz(400))
            .with_software_timeout(SoftwareTimeout::Transaction(limit));
        let i2c = I2c::new(w.i2c0, config).map(|i| i.with_sda(w.sda).with_scl(w.scl));
        if let Err(e) = &i2c {
            log!("i2c: {e:?}; i2c_xfer returns EIO");
        }
        static COPY: ConstStaticCell<Mono> = ConstStaticCell::new(Mono::BLACK);
        Some(Self {
            lcd,
            i2c: i2c.ok(),
            strip: None,
            copy: (COPY.take(), 0),
            tick: Tick::begin(0),
        })
    }

    /// Nothing here makes a sound or lights up.
    pub fn quiet(&mut self) {}

    /// Needed for smooth text. Clears the screen, so that both are the same.
    pub fn set_shadow(&mut self, shadow: &'static mut Shadow) {
        self.lcd.shadow = Some(shadow);
        self.clear();
    }

    /// Shown under the app from the next tick on. An app can paint over it, but never shows that:
    /// `end_tick` puts it back before anything is sent.
    pub fn set_strip(&mut self, strip: Strip) {
        if self.strip != Some(strip) {
            self.strip = Some(strip);
            self.lcd.changed(Area::clip(0, APP_HEIGHT, WIDTH, HEIGHT));
        }
    }

    /// Answers `SCREEN`.
    pub fn screen(&mut self, request: &[u8], reply: &mut [u8]) -> usize {
        let wanted = part(request);
        if wanted == Ok(0) {
            self.copy.0.clone_from(self.lcd.mono);
            self.copy.1 = self.lcd.frame;
        }
        let head = Head {
            width: WIDTH as u16,
            height: HEIGHT as u16,
            pixels: Pixels::Mono,
            frame: self.copy.1,
        };
        match wanted {
            Ok(n) => answer(reply, &head, n, self.copy.0.bytes()),
            Err(_) => answer(reply, &head, 0, &[]),
        }
    }

    pub fn begin_tick(&mut self, now_ms: u64) {
        self.tick = Tick::begin(now_ms);
    }
    /// Shows what the app has drawn, all at once. The verdict on the tick, and when the next one
    /// may start.
    pub fn end_tick(&mut self, now_ms: u64) -> (End, u64) {
        if self.lcd.unsent.is_some_and(|a| a.y1 > APP_HEIGHT)
            && let Some(strip) = self.strip
        {
            let _ = self
                .lcd
                .paint(|shadow| Some(strip.paint(shadow)), &mut || false);
        }
        self.show();
        (self.tick.end(now_ms), self.tick.next())
    }

    fn show(&mut self) {
        if self.lcd.send().is_err() {
            log!("display: failed");
        }
    }

    pub fn clear(&mut self) {
        let _ = self.lcd.fill((0, 0, WIDTH, HEIGHT), 0, &mut || false);
        self.show();
        if self.strip.is_some() {
            self.lcd.changed(Area::clip(0, APP_HEIGHT, WIDTH, HEIGHT));
        }
    }
    /// Shows what `draw` paints, all at once. Needs the shadow.
    pub fn paint(&mut self, draw: impl FnOnce(&mut Shadow)) {
        let all = Area::clip(0, 0, WIDTH, HEIGHT);
        let draw = |shadow: &mut Shadow| {
            draw(shadow);
            all
        };
        let _ = self.lcd.paint(draw, &mut || false);
        self.show();
    }
    pub fn show_text(&mut self, x: i64, y: i64, text: &str, style: TextStyle) {
        let _ = self.lcd.text(x, y, text, style, &mut || false);
        self.show();
    }
}

/// Whether the tick has to end. Samples BOOT.
fn over(tick: &mut Tick) -> bool {
    let now = sys::sample();
    tick.over(now, sys::reset_wanted())
}

fn done(r: Result<(), Failed>) -> (bool, i64) {
    match r {
        Ok(()) => (true, 0),
        Err(Failed) => (false, EIO),
    }
}

/// The contracts of the policy (`kernel_core::app::GRANTS`). All others keep the VM's
/// defaults, which refuse with ENOSYS or do nothing. The policy keeps apps away from them anyway.
impl EmbedHost for Board {
    fn stdout_write(&mut self, _: &str) {}
    fn kv_get(&mut self, _: &str) -> i64 {
        0
    }
    fn kv_put(&mut self, _: &str, _: i64) {}
    fn clock_now_ms(&mut self) -> i64 {
        0
    }
    /// The default would spin. Without a clock there is nothing to wait for.
    fn idle_until(&mut self, _: i64) {}

    fn fill_rect(
        &mut self,
        display: u16,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        rgb565: i64,
    ) -> (bool, i64) {
        if display != 0 {
            return (false, ENXIO);
        }
        let Ok(colour) = u16::try_from(rgb565) else {
            return (false, EINVAL);
        };
        if w < 0 || h < 0 {
            return (false, EINVAL);
        }
        let Self { lcd, tick, .. } = self;
        if over(tick) {
            return (false, EIO);
        }
        done(lcd.fill((x, y, w, h), colour, &mut || over(tick)))
    }

    fn draw_text(
        &mut self,
        display: u16,
        x: i64,
        y: i64,
        text: &str,
        style: TextStyle,
    ) -> (bool, i64) {
        if display != 0 {
            return (false, ENXIO);
        }
        if !style.is_valid() || text.len() > TEXT_MAX_BYTES {
            return (false, EINVAL);
        }
        let Self { lcd, tick, .. } = self;
        if over(tick) {
            return (false, EIO);
        }
        done(lcd.text(x, y, text, style, &mut || over(tick)))
    }

    fn draw_text_px(
        &mut self,
        display: u16,
        x: i64,
        y: i64,
        text: &str,
        style: FontStyle,
    ) -> (bool, i64) {
        if display != 0 {
            return (false, ENXIO);
        }
        if !style.is_valid() || text.len() > TEXT_MAX_BYTES {
            return (false, EINVAL);
        }
        let Self { lcd, tick, .. } = self;
        if over(tick) {
            return (false, EIO);
        }
        let Some(shadow) = &mut lcd.shadow else {
            return (false, EIO);
        };
        let area = shadow.text(x, y, text, style);
        lcd.mono.text(x, y, text, style);
        lcd.changed(area);
        (true, 0)
    }

    /// Writes, then reads if `out` has room.
    fn i2c_xfer(
        &mut self,
        bus: u16,
        addr: i64,
        write: &[u8],
        out: &mut [u8],
    ) -> (bool, usize, i64) {
        if bus != 0 || !SENSORS.contains(&addr) {
            return (false, 0, ENXIO);
        }
        if write.len() > I2C_BYTES || out.len() > I2C_BYTES || write.len() + out.len() == 0 {
            return (false, 0, EINVAL);
        }
        if over(&mut self.tick) {
            return (false, 0, EIO);
        }
        let addr = addr as u8;
        let r = self.i2c.as_mut().map(|i| match (write, &mut *out) {
            (w, []) => i.write(addr, w),
            ([], r) => i.read(addr, r),
            (w, r) => i.write_read(addr, w, r),
        });
        match r {
            Some(Ok(())) => (true, out.len(), 0),
            _ => (false, 0, EIO),
        }
    }

    fn touch_read(&mut self, _: u16) -> (bool, i64, i64, i64, i64) {
        (false, 0, 0, 0, ENXIO)
    }
    fn led_write(&mut self, _: u16, _: &[u8]) -> (bool, i64) {
        (false, ENXIO)
    }
    fn tone_play(&mut self, _: u16, _: i64, _: i64, _: i64) -> (bool, i64) {
        (false, ENXIO)
    }
}

/// Nothing here can make a sound.
pub fn mute_after_panic() {}
