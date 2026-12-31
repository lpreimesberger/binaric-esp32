//! The board's devices, and the contracts that apps may use. The drivers come from
//! Binaric's `firmware/esp32s3` at the revision in Cargo.toml, where they ran on this board with
//! esp-hal 1.2. This port to esp-hal 1.3 runs on it; sound and LED are not tested yet.
//!
//! Freenove FNK0104: ILI9341 240x320 on SPI2 (SCK 12, MOSI 11, MISO 13, CS 10, DC 46, backlight
//! 45); FT6336G touch at I2C 0x38 (reset 18) and ES8311 codec at 0x18 (SDA 16, SCL 15); I2S MCLK
//! 4, BCLK 5, WS 7, DOUT 8; amplifier enable 1, active low; one WS2812 LED on 42.

use crate::{log, sys};
use binaric_embed::{EmbedHost, FontStyle, TEXT_MAX_BYTES, TextStyle, text_runs};
use esp_hal::Blocking;
use esp_hal::dma::DmaTxStreamBuf;
use esp_hal::dma_tx_stream_buffer;
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::i2c::master::{Config as I2cConfig, Error as I2cError, I2c, SoftwareTimeout};
use esp_hal::i2s::master::{Channels, DataFormat, I2s, I2sTxDmaTransfer, TdmConfig};
use esp_hal::peripherals as p;
use esp_hal::rmt::{PulseCode, Rmt, RmtConfig, TxChannel, TxConfig};
use esp_hal::spi::Mode as SpiMode;
use esp_hal::spi::master::{Config as SpiConfig, Spi};
use esp_hal::time::{Duration, Rate};
use firmware_logic::shadow::{Area, Shadow};
use firmware_logic::strip::Strip;
use firmware_logic::tick::{End, Tick};
use firmware_logic::watchdog::I2C_MS;
use kernel_core::proto::screen::{Head, Pixels, answer, part};
use static_cell::StaticCell;

const SAMPLE_RATE: u32 = 16_000;
/// About 0.5 s of 16-bit stereo.
const RING_BYTES: usize = 32_000;
/// 5 ms, one DMA descriptor. `available_bytes` counts only whole ones.
const RING_CHUNK: usize = (SAMPLE_RATE as usize / 200) * 4;
/// The silence that a (re)started stream begins with: time to queue the first tone.
const LEAD_BYTES: usize = 20 * RING_CHUNK;
/// `led_write` waits until this little audio is queued, so light and sound change together.
const LED_SYNC_BYTES: usize = 5 * RING_CHUNK;
const LED_PIXELS: usize = 1;
const ES8311_ADDR: u8 = 0x18;
const FT6336_ADDR: u8 = 0x38;
const LCD_W: i64 = firmware_logic::splash::WIDTH;
const LCD_H: i64 = firmware_logic::splash::HEIGHT;
/// BGR panel, portrait, columns mirrored so that text reads left to right and matches the touch
/// panel's coordinates.
const LCD_MADCTL: u8 = 0x48;

const EIO: i64 = 5;
const ENXIO: i64 = 6;
const EINVAL: i64 = 22;

/// One period of a sine, 64 steps, full scale.
const SINE: [i16; 64] = [
    0, 3212, 6393, 9512, 12539, 15446, 18204, 20787, 23170, 25329, 27245, 28898, 30273, 31356,
    32137, 32609, 32767, 32609, 32137, 31356, 30273, 28898, 27245, 25329, 23170, 20787, 18204,
    15446, 12539, 9512, 6393, 3212, 0, -3212, -6393, -9512, -12539, -15446, -18204, -20787, -23170,
    -25329, -27245, -28898, -30273, -31356, -32137, -32609, -32767, -32609, -32137, -31356, -30273,
    -28898, -27245, -25329, -23170, -20787, -18204, -15446, -12539, -9512, -6393, -3212,
];

/// WS2812 bit timings in 12.5 ns ticks: 0 = 0.4/0.85 us, 1 = 0.8/0.45 us.
const WS_BIT0: PulseCode = PulseCode::new(Level::High, 32, Level::Low, 68);
const WS_BIT1: PulseCode = PulseCode::new(Level::High, 64, Level::Low, 36);

/// The peripherals and pins that belong to the board's devices.
pub struct Wires {
    pub spi2: p::SPI2<'static>,
    pub i2c0: p::I2C0<'static>,
    pub i2s0: p::I2S0<'static>,
    pub dma0: p::DMA_CH0<'static>,
    pub rmt: p::RMT<'static>,
    pub rmt_channel: p::RMT_CH0<'static>,
    pub amp: p::GPIO1<'static>,
    pub mclk: p::GPIO4<'static>,
    pub bclk: p::GPIO5<'static>,
    pub ws: p::GPIO7<'static>,
    pub dout: p::GPIO8<'static>,
    pub lcd_cs: p::GPIO10<'static>,
    pub mosi: p::GPIO11<'static>,
    pub sck: p::GPIO12<'static>,
    pub miso: p::GPIO13<'static>,
    pub scl: p::GPIO15<'static>,
    pub sda: p::GPIO16<'static>,
    pub touch_reset: p::GPIO18<'static>,
    pub led: p::GPIO42<'static>,
    pub backlight: p::GPIO45<'static>,
    pub lcd_dc: p::GPIO46<'static>,
}

/// The board's `Wires` out of all peripherals.
macro_rules! wires {
    ($p:ident) => {
        crate::board::Wires {
            spi2: $p.SPI2,
            i2c0: $p.I2C0,
            i2s0: $p.I2S0,
            dma0: $p.DMA_CH0,
            rmt: $p.RMT,
            rmt_channel: $p.RMT_CH0,
            amp: $p.GPIO1,
            mclk: $p.GPIO4,
            bclk: $p.GPIO5,
            ws: $p.GPIO7,
            dout: $p.GPIO8,
            lcd_cs: $p.GPIO10,
            mosi: $p.GPIO11,
            sck: $p.GPIO12,
            miso: $p.GPIO13,
            scl: $p.GPIO15,
            sda: $p.GPIO16,
            touch_reset: $p.GPIO18,
            led: $p.GPIO42,
            backlight: $p.GPIO45,
            lcd_dc: $p.GPIO46,
        }
    };
}
pub(crate) use wires;

/// Why a device did not do its work: it failed, or the tick's time was up.
struct Failed;

struct Lcd {
    spi: Spi<'static, Blocking>,
    dc: Output<'static>,
    cs: Output<'static>,
    /// None until the PSRAM works.
    shadow: Option<&'static mut Shadow>,
    /// Counts the changes to the screen.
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
        self.cmd(0x01, &[])?; // software reset
        sys::delay_ms(150);
        self.cmd(0x11, &[])?; // sleep out
        sys::delay_ms(120);
        self.cmd(0x3A, &[0x55])?; // 16 bits per pixel
        self.cmd(0x36, &[LCD_MADCTL])?;
        self.cmd(0x29, &[])?; // display on
        sys::delay_ms(20);
        Ok(())
    }

    /// Clips `[x, x + w) x [y, y + h)` to the panel and fills what is left. Asks `stop` before
    /// every 480 bytes.
    fn fill(
        &mut self,
        (x, y, w, h): (i64, i64, i64, i64),
        rgb565: u16,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<(), Failed> {
        let Some(area) = Area::clip(x, y, w, h) else {
            return Ok(());
        };
        if let Some(shadow) = &mut self.shadow {
            shadow.fill(area, rgb565);
        }
        self.frame = self.frame.wrapping_add(1);
        let mut line = [0u8; 480];
        for px in line.as_chunks_mut::<2>().0 {
            *px = rgb565.to_be_bytes();
        }
        let mut left = ((area.x1 - area.x0) * (area.y1 - area.y0)) as usize * 2;
        self.write(area, |spi| {
            while left > 0 {
                if stop() {
                    return Err(Failed);
                }
                let n = left.min(line.len());
                spi.write(&line[..n]).map_err(|_| Failed)?;
                left -= n;
            }
            Ok(())
        })
    }

    /// Lets `pixels` send the pixels of `area`, row by row.
    fn write(
        &mut self,
        area: Area,
        pixels: impl FnOnce(&mut Spi<'static, Blocking>) -> Result<(), Failed>,
    ) -> Result<(), Failed> {
        let span = |a: i64, b: i64| {
            let ([ah, al], [bh, bl]) = ((a as u16).to_be_bytes(), (b as u16 - 1).to_be_bytes());
            [ah, al, bh, bl]
        };
        self.cmd(0x2A, &span(area.x0, area.x1))?;
        self.cmd(0x2B, &span(area.y0, area.y1))?;
        self.cs.set_low();
        self.dc.set_low();
        let mut r = self.spi.write(&[0x2C]).map_err(|_| Failed); // memory write
        self.dc.set_high();
        if r.is_ok() {
            r = pixels(&mut self.spi);
        }
        self.cs.set_high();
        r
    }

    /// Smooth text: blends it into the shadow, then sends the box around it. One write for each
    /// of its many short spans would be slower.
    fn text_px(
        &mut self,
        x: i64,
        y: i64,
        text: &str,
        style: FontStyle,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<(), Failed> {
        self.paint(|shadow| shadow.text(x, y, text, style), stop)
    }

    /// Lets `draw` change the shadow, then sends the area that it returns.
    fn paint(
        &mut self,
        draw: impl FnOnce(&mut Shadow) -> Option<Area>,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<(), Failed> {
        let shadow = self.shadow.take().ok_or(Failed)?;
        self.frame = self.frame.wrapping_add(1);
        let r = match draw(shadow) {
            Some(area) => self.write(area, |spi| {
                for y in area.y0..area.y1 {
                    if stop() {
                        return Err(Failed);
                    }
                    let row = shadow.row(area, y).as_flattened();
                    spi.write(row).map_err(|_| Failed)?;
                }
                Ok(())
            }),
            None => Ok(()),
        };
        self.shadow = Some(shadow);
        r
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

type Transfer = I2sTxDmaTransfer<'static, Blocking, DmaTxStreamBuf>;

/// Sound out. Runs dry and stops when nobody plays anything.
struct Audio {
    /// None after a stream could not be restarted.
    stream: Option<Transfer>,
    /// Phase accumulator (its top 6 bits index `SINE`), continuous across tones to avoid clicks.
    phase: u32,
}

impl Audio {
    /// Drops what is queued and starts again with a little silence.
    fn restart(&mut self) -> Result<(), Failed> {
        let (i2s, mut ring) = self.stream.take().ok_or(Failed)?.stop();
        lead_in(&mut ring);
        self.stream = Some(i2s.write(ring).map_err(|_| Failed)?);
        Ok(())
    }

    /// Bytes queued and not played yet.
    fn queued(&mut self) -> usize {
        match &mut self.stream {
            Some(s) if !s.is_done() => RING_BYTES.saturating_sub(s.available_bytes()),
            _ => 0,
        }
    }

    /// Queues `frames` stereo frames of a sine. Waits for room in the ring.
    fn play(
        &mut self,
        freq_hz: u32,
        frames: u32,
        volume_bp: i32,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<(), Failed> {
        let step = ((u64::from(freq_hz) << 32) / u64::from(SAMPLE_RATE)) as u32;
        let mut left = frames as usize;
        while left > 0 {
            if stop() {
                return Err(Failed);
            }
            // It ran dry since the last tone. What is pushed now would never be played.
            if self.stream.as_ref().ok_or(Failed)?.is_done() {
                self.restart()?;
            }
            let phase = &mut self.phase;
            let stream = self.stream.as_mut().ok_or(Failed)?;
            if stream.available_bytes() < 4 {
                continue;
            }
            let pushed = stream.push_with(|buf| {
                // At most 32 ms of sound at a time, so that `stop` is asked often.
                let n = (buf.len() / 4).min(left).min(512);
                for frame in buf[..n * 4].as_chunks_mut::<4>().0 {
                    let s = if step == 0 {
                        0
                    } else {
                        (i32::from(SINE[(*phase >> 26) as usize]) * volume_bp / 10_000) as i16
                    };
                    *phase = phase.wrapping_add(step);
                    let [lo, hi] = s.to_le_bytes();
                    *frame = [lo, hi, lo, hi];
                }
                n * 4
            });
            left -= pushed / 4;
        }
        Ok(())
    }
}

fn lead_in(ring: &mut DmaTxStreamBuf) {
    ring.push_with(|buf| {
        let n = buf.len().min(LEAD_BYTES);
        buf[..n].fill(0);
        n
    });
}

pub struct Board {
    lcd: Lcd,
    _backlight: Output<'static>,
    /// Low: the amplifier is on.
    amp: Output<'static>,
    i2c: Option<I2c<'static, Blocking>>,
    _touch_reset: Output<'static>,
    /// None without a working codec.
    audio: Option<Audio>,
    led: Option<TxChannel<'static, Blocking>>,
    tick: Tick,
}

impl Board {
    /// Err: no display, and claiming needs it. Everything else that fails is logged, and its
    /// contract returns `EIO`. Nothing makes a sound or lights up.
    pub fn new(w: Wires) -> Option<Self> {
        let amp = Output::new(w.amp, Level::High, OutputConfig::default());
        let mut touch_reset = Output::new(w.touch_reset, Level::Low, OutputConfig::default());
        let mut led = led(w.rmt, w.rmt_channel, w.led);
        if !led.as_mut().is_some_and(|ch| latch(ch, [0; 3])) {
            log!("led: failed");
        }

        let spi = Spi::new(
            w.spi2,
            SpiConfig::default()
                .with_frequency(Rate::from_mhz(40))
                .with_mode(SpiMode::_0),
        )
        .ok()?;
        let mut lcd = Lcd {
            spi: spi.with_sck(w.sck).with_mosi(w.mosi).with_miso(w.miso),
            dc: Output::new(w.lcd_dc, Level::High, OutputConfig::default()),
            cs: Output::new(w.lcd_cs, Level::High, OutputConfig::default()),
            shadow: None,
            frame: 0,
        };
        lcd.init().ok()?;
        lcd.fill((0, 0, LCD_W, LCD_H), 0, &mut || false).ok()?;
        let backlight = Output::new(w.backlight, Level::High, OutputConfig::default());

        // The touch controller has been in reset for 300 ms now, and needs as much to answer.
        touch_reset.set_high();
        let limit = Duration::from_millis(I2C_MS.into());
        let config = I2cConfig::default()
            .with_frequency(Rate::from_khz(400))
            .with_software_timeout(SoftwareTimeout::Transaction(limit));
        let mut i2c = match I2c::new(w.i2c0, config) {
            Ok(i) => Some(i.with_sda(w.sda).with_scl(w.scl)),
            Err(e) => {
                log!("i2c: {e:?}");
                None
            }
        };
        // The codec needs its master clock, so the stream comes first.
        let stream = stream(w.i2s0, w.dma0, w.mclk, w.bclk, w.ws, w.dout);
        let codec = i2c.as_mut().map(es8311_init);
        let audio = match (stream, codec) {
            (Some(s), Some(Ok(()))) => Some(Audio {
                stream: Some(s),
                phase: 0,
            }),
            (_, codec) => {
                log!("audio: failed ({codec:?}); tone_play returns EIO");
                None
            }
        };
        sys::delay_ms(300);
        let mut id = [0];
        match i2c
            .as_mut()
            .map(|i| i.write_read(FT6336_ADDR, &[0xA8], &mut id))
        {
            Some(Ok(())) => log!("touch: ready, vendor {:#04x}", id[0]),
            e => log!("touch: failed ({e:?}); touch_read returns EIO"),
        }
        Some(Self {
            lcd,
            _backlight: backlight,
            amp,
            i2c,
            _touch_reset: touch_reset,
            audio,
            led,
            tick: Tick::begin(0),
        })
    }

    /// Silent and dark. Call whenever an app stops, however it stopped.
    pub fn quiet(&mut self) {
        self.amp.set_high(); // at once, whatever is still queued
        // Or the next app would begin with the last one's sound.
        if self.audio.as_mut().is_some_and(|a| a.restart().is_err()) {
            log!("audio: cannot restart; tone_play returns EIO");
            self.audio = None;
        }
        if let Some(ch) = &mut self.led
            && !(latch(ch, [0; 3]) || latch(ch, [0; 3]))
        {
            log!("led: cannot switch it off");
        }
        if !self.amp.is_set_high() {
            log!("amplifier: still on");
        }
    }

    /// Needed for smooth text. Clears the screen, so that both are the same.
    pub fn set_shadow(&mut self, shadow: &'static mut Shadow) {
        self.lcd.shadow = Some(shadow);
        self.clear();
    }

    /// This screen has no room for it.
    pub fn set_strip(&mut self, _: Strip) {}

    /// Answers `SCREEN`. No copy is kept, so parts of a picture that changes meanwhile may not
    /// belong together.
    pub fn screen(&mut self, request: &[u8], reply: &mut [u8]) -> usize {
        let head = Head {
            width: LCD_W as u16,
            height: LCD_H as u16,
            pixels: Pixels::Rgb565,
            frame: self.lcd.frame,
        };
        match (part(request), &self.lcd.shadow) {
            (Ok(n), Some(shadow)) => answer(reply, &head, n, shadow.bytes()),
            _ => answer(reply, &head, 0, &[]),
        }
    }

    pub fn begin_tick(&mut self, now_ms: u64) {
        self.tick = Tick::begin(now_ms);
    }
    /// The verdict on the tick, and when the next one may start.
    pub fn end_tick(&self, now_ms: u64) -> (End, u64) {
        (self.tick.end(now_ms), self.tick.next())
    }

    pub fn fill(&mut self, x: i64, y: i64, w: i64, h: i64, rgb565: u16) {
        let _ = self.lcd.fill((x, y, w, h), rgb565, &mut || false);
    }
    pub fn clear(&mut self) {
        self.fill(0, 0, LCD_W, LCD_H, 0);
    }
    /// Shows what `draw` paints, all at once. Needs the shadow.
    pub fn paint(&mut self, draw: impl FnOnce(&mut Shadow)) {
        let all = Area::clip(0, 0, LCD_W, LCD_H);
        let draw = |shadow: &mut Shadow| {
            draw(shadow);
            all
        };
        let _ = self.lcd.paint(draw, &mut || false);
    }
    pub fn show_text(&mut self, x: i64, y: i64, text: &str, style: TextStyle) {
        let _ = self.lcd.text(x, y, text, style, &mut || false);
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
        done(lcd.text_px(x, y, text, style, &mut || over(tick)))
    }

    fn touch_read(&mut self, panel: u16) -> (bool, i64, i64, i64, i64) {
        if panel != 0 {
            return (false, 0, 0, 0, ENXIO);
        }
        if over(&mut self.tick) {
            return (false, 0, 0, 0, EIO);
        }
        // TD_STATUS, P1_XH, P1_XL, P1_YH, P1_YL: one burst from register 0x02.
        let mut b = [0u8; 5];
        let read = self
            .i2c
            .as_mut()
            .map(|i| i.write_read(FT6336_ADDR, &[0x02], &mut b));
        if !matches!(read, Some(Ok(()))) {
            return (false, 0, 0, 0, EIO);
        }
        let at = |hi: u8, lo: u8| i64::from(hi & 0x0F) << 8 | i64::from(lo);
        // The controller tracks at most two fingers; any other count is a glitch.
        match b[0] & 0x0F {
            n @ 1..=2 => (true, n.into(), at(b[1], b[2]), at(b[3], b[4]), 0),
            _ => (true, 0, 0, 0, 0),
        }
    }

    fn led_write(&mut self, strip: u16, rgb: &[u8]) -> (bool, i64) {
        if strip != 0 {
            return (false, ENXIO);
        }
        if !rgb.len().is_multiple_of(3) || rgb.len() / 3 > LED_PIXELS {
            return (false, EINVAL);
        }
        let Some(px) = rgb.first_chunk::<3>() else {
            return (true, 0);
        };
        loop {
            if over(&mut self.tick) {
                return (false, EIO);
            }
            if self.audio.as_mut().map_or(0, Audio::queued) <= LED_SYNC_BYTES {
                break;
            }
        }
        if self.led.as_mut().is_some_and(|ch| latch(ch, *px)) {
            (true, 0)
        } else {
            (false, EIO)
        }
    }

    fn tone_play(
        &mut self,
        out: u16,
        freq_hz: i64,
        duration_ms: i64,
        volume_bp: i64,
    ) -> (bool, i64) {
        if out != 0 {
            return (false, ENXIO);
        }
        if !(0..=20_000).contains(&freq_hz)
            || !(0..=10_000).contains(&duration_ms)
            || !(0..=10_000).contains(&volume_bp)
        {
            return (false, EINVAL);
        }
        // Above half the sample rate is silence, not another tone.
        let freq = if freq_hz as u32 >= SAMPLE_RATE / 2 {
            0
        } else {
            freq_hz as u32
        };
        let frames = duration_ms as u32 * SAMPLE_RATE / 1000;
        let Self {
            audio, tick, amp, ..
        } = self;
        let Some(audio) = audio else {
            return (false, EIO);
        };
        if over(tick) {
            return (false, EIO);
        }
        if freq != 0 && volume_bp != 0 && frames != 0 {
            amp.set_low(); // off until an app really plays something
        }
        done(audio.play(freq, frames, volume_bp as i32, &mut || over(tick)))
    }
}

/// Switches the amplifier off while nothing else works any more.
pub fn mute_after_panic() {
    // SAFETY: only the panic handler calls this. It never returns, so nothing uses the other
    // handle to this pin again.
    let pin = unsafe { p::GPIO1::steal() };
    let _still_driven = Output::new(pin, Level::High, OutputConfig::default());
}

/// The LED's data line, dark until the first pixel.
fn led(
    rmt: p::RMT<'static>,
    channel: p::RMT_CH0<'static>,
    pin: p::GPIO42<'static>,
) -> Option<TxChannel<'static, Blocking>> {
    static RMT: StaticCell<Rmt<'static, Blocking>> = StaticCell::new();
    let rmt = RMT.init(Rmt::new(rmt, RmtConfig::default()).ok()?);
    // `WS_BIT0` and `WS_BIT1` count in these ticks.
    let config = TxConfig::default().with_tick_rate(Rate::from_mhz(80));
    Some(rmt.tx_channel(channel, config).ok()?.with_pin(pin))
}

/// Sends one pixel, which takes 30 us.
fn latch(ch: &mut TxChannel<'static, Blocking>, [r, g, b]: [u8; 3]) -> bool {
    let mut codes = [PulseCode::end_marker(); 25];
    let bits = [g, r, b]
        .into_iter()
        .flat_map(|byte| (0..8).map(move |bit| byte & (0x80 >> bit) != 0));
    for (code, bit) in codes.iter_mut().zip(bits) {
        *code = if bit { WS_BIT1 } else { WS_BIT0 };
    }
    ch.transmit(&codes).is_ok()
}

/// I2S0 as master: 16 kHz, 16-bit stereo Philips, MCLK 256 times the sample rate.
fn stream(
    i2s: p::I2S0<'static>,
    dma: p::DMA_CH0<'static>,
    mclk: p::GPIO4<'static>,
    bclk: p::GPIO5<'static>,
    ws: p::GPIO7<'static>,
    dout: p::GPIO8<'static>,
) -> Option<Transfer> {
    let config = TdmConfig::new_tdm_philips()
        .with_sample_rate(Rate::from_hz(SAMPLE_RATE))
        .with_data_format(DataFormat::Data16Channel16)
        .with_channels(Channels::STEREO);
    let i2s = I2s::new(i2s, dma, config).ok()?.with_mclk(mclk);
    let tx = i2s
        .i2s_tx
        .with_bclk(bclk)
        .with_ws(ws)
        .with_dout(dout)
        .build();
    let mut ring = dma_tx_stream_buffer!(RING_BYTES, RING_CHUNK);
    lead_in(&mut ring);
    tx.write(ring).ok()
}

/// ES8311 as slave, MCLK = 256 * fs from the pin, 16-bit I2S, DAC on. The register sequence
/// follows Espressif's es8311 driver, as in Freenove's FNK0104 sketch. Read-modify-write steps
/// keep the reset defaults of the bits they do not own.
fn es8311_init(i2c: &mut I2c<'static, Blocking>) -> Result<(), I2cError> {
    type Bus = I2c<'static, Blocking>;
    let wr = |i2c: &mut Bus, reg: u8, val: u8| i2c.write(ES8311_ADDR, &[reg, val]);
    // Keeps the bits in `keep` and sets those in `set`.
    let change = |i2c: &mut Bus, reg: u8, keep: u8, set: u8| {
        let mut b = [0u8];
        i2c.write_read(ES8311_ADDR, &[reg], &mut b)?;
        i2c.write(ES8311_ADDR, &[reg, (b[0] & keep) | set])
    };
    wr(i2c, 0x00, 0x1F)?; // reset
    sys::delay_ms(20);
    wr(i2c, 0x00, 0x00)?;
    wr(i2c, 0x00, 0x80)?; // power on
    wr(i2c, 0x01, 0x3F)?; // all clocks on, MCLK from pin
    change(i2c, 0x06, 0xDF, 0)?; // BCLK not inverted
    // Coefficients for MCLK = 256 * fs: pre_div 1, pre_multi x1, adc/dac div 1, single-speed,
    // LRCK div 256 (0x00ff), BCLK div 4, OSR 0x10.
    change(i2c, 0x02, 0x07, 0)?;
    wr(i2c, 0x03, 0x10)?;
    wr(i2c, 0x04, 0x10)?;
    wr(i2c, 0x05, 0x00)?;
    change(i2c, 0x06, 0xE0, 0x03)?;
    change(i2c, 0x07, 0xC0, 0)?;
    wr(i2c, 0x08, 0xFF)?;
    change(i2c, 0x00, 0xBF, 0)?; // slave mode
    wr(i2c, 0x09, 0x0C)?; // SDP in: I2S, 16-bit
    wr(i2c, 0x0A, 0x0C)?; // SDP out: I2S, 16-bit
    wr(i2c, 0x0D, 0x01)?; // analog power up
    wr(i2c, 0x0E, 0x02)?;
    wr(i2c, 0x12, 0x00)?; // DAC power up
    wr(i2c, 0x13, 0x10)?; // output to HP drive
    wr(i2c, 0x1C, 0x6A)?;
    wr(i2c, 0x37, 0x08)?; // DAC ramp
    wr(i2c, 0x32, 0xBF)?; // DAC volume 0 dB
    change(i2c, 0x31, 0x9F, 0) // unmute
}
