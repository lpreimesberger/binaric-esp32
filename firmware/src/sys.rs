//! What every part of the firmware shares: the clock, the watchdog and the BOOT button.
//!
//! The firmware has one thread and enables no interrupts, so each of these is only ever used from
//! one place at a time. The critical sections satisfy the compiler and cost almost nothing.

use core::cell::{Cell, RefCell};
use critical_section::Mutex;
use esp_hal::gpio::Input;
use esp_hal::rtc_cntl::{Rwdt, RwdtStage, RwdtStageAction, SocResetReason};
use esp_hal::time::{Duration, Instant};
use firmware_logic::watchdog::{LONG_MS, POWER_ON, RTC_WATCHDOG_CORE, Watchdog};
use kernel_core::button::{Button, Press};

/// Milliseconds since startup. Never goes back: upstream saw the raw timer do that on this board.
pub fn now_ms() -> u64 {
    static LAST: Mutex<Cell<u64>> = Mutex::new(Cell::new(0));
    let raw = Instant::now().duration_since_epoch().as_millis();
    critical_section::with(|cs| {
        let last = LAST.borrow(cs);
        last.set(last.get().max(raw));
        last.get()
    })
}

/// Not esp-hal's `Delay`, which panics if the timer steps back.
pub fn delay_ms(ms: u64) {
    let end = now_ms() + ms + 1;
    while now_ms() < end {}
}

// firmware-logic tests which reset reasons count as crashes, by number.
const _: () = assert!(SocResetReason::CoreRtcWdt as u32 == RTC_WATCHDOG_CORE);
const _: () = assert!(SocResetReason::ChipPowerOn as u32 == POWER_ON);

static WATCHDOG: Mutex<RefCell<Option<Rwdt>>> = Mutex::new(RefCell::new(None));

/// Starts the watchdog. From here on something has to feed it.
pub fn start_watchdog(mut w: Rwdt) {
    w.set_timeout(RwdtStage::Stage0, Duration::from_millis(LONG_MS.into()));
    w.enable();
    // `enable` chooses a reset of the whole system. The crash counter is in RTC memory, and this
    // reset is the one that leaves the RTC domain alone. Its reason is `RTC_WATCHDOG_CORE`.
    w.set_stage_action(RwdtStage::Stage0, RwdtStageAction::ResetCore);
    w.feed();
    critical_section::with(|cs| WATCHDOG.borrow_ref_mut(cs).replace(w));
}

pub fn feed() {
    critical_section::with(|cs| {
        if let Some(w) = WATCHDOG.borrow_ref_mut(cs).as_mut() {
            w.feed();
        }
    });
}

/// The hardware watchdog, for `TickGuard`.
pub struct Hardware;
impl Watchdog for Hardware {
    fn restart(&mut self, limit_ms: u32) {
        critical_section::with(|cs| {
            if let Some(w) = WATCHDOG.borrow_ref_mut(cs).as_mut() {
                // First, or a shorter limit could already have passed.
                w.feed();
                w.set_timeout(RwdtStage::Stage0, Duration::from_millis(limit_ms.into()));
                w.feed();
            }
        });
    }
}

struct Boot {
    /// GPIO0, low while pressed.
    pin: Option<Input<'static>>,
    button: Button,
    /// `Session::prompt_since`, as of the run loop's last pass.
    prompt: Option<u64>,
    /// `Button` reports a press once, so it stays here until the run loop takes it.
    press: Option<Press>,
}
static BOOT: Mutex<RefCell<Boot>> = Mutex::new(RefCell::new(Boot {
    pin: None,
    button: Button::new(),
    prompt: None,
    press: None,
}));

pub fn start_button(pin: Input<'static>) {
    critical_section::with(|cs| BOOT.borrow_ref_mut(cs).pin = Some(pin));
}

/// Tells `sample` which prompt a press answers. The run loop does this in every pass, so it is
/// None during ticks and flash writes. It may outlive its claim by a moment; whoever acts on the
/// press asks the session again.
pub fn set_prompt(prompt: Option<u64>) {
    critical_section::with(|cs| BOOT.borrow_ref_mut(cs).prompt = prompt);
}

/// Samples BOOT and returns the time. Everything that takes long or waits calls this, because a
/// gap of a second would break off a hold.
pub fn sample() -> u64 {
    let now = now_ms();
    critical_section::with(|cs| {
        let boot = &mut *BOOT.borrow_ref_mut(cs);
        let down = boot.pin.as_ref().is_some_and(|p| p.is_low());
        match boot.button.sample(down, now, boot.prompt) {
            // Nothing may replace a factory reset that the run loop has not seen yet.
            Some(p) if boot.press != Some(Press::Held10s) => boot.press = Some(p),
            _ => {}
        }
    });
    now
}

/// What the button did, once.
pub fn take_press() -> Option<Press> {
    critical_section::with(|cs| BOOT.borrow_ref_mut(cs).press.take())
}

/// Whether a factory reset waits for the run loop.
pub fn reset_wanted() -> bool {
    critical_section::with(|cs| BOOT.borrow_ref(cs).press == Some(Press::Held10s))
}

pub fn held_ms() -> u64 {
    let now = now_ms();
    critical_section::with(|cs| BOOT.borrow_ref(cs).button.held_ms(now))
}

/// Runs after every erase and every `alive` of the flash.
pub fn pulse() {
    feed();
    sample();
}
