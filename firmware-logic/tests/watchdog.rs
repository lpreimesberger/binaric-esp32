use firmware_logic::tick::{End, Tick, LIMIT_MS, SPACING_MS};
use firmware_logic::watchdog::*;
use std::cell::RefCell;

#[test]
fn the_time_limit_latches() {
    let mut t = Tick::begin(1_000);
    assert!(!t.over(1_000 + LIMIT_MS - 1, false));
    assert_eq!(t.end(1_000 + LIMIT_MS - 1), End::InTime);
    assert!(t.over(1_000 + LIMIT_MS, false));
    assert_eq!(t.end(1_000 + LIMIT_MS), End::TooLong);
    assert!(t.over(1_000, false));
    assert_eq!(t.next(), 1_000 + SPACING_MS);
    assert!(!Tick::begin(5_000).over(4_000, false)); // a clock that steps back
}

#[test]
fn a_hold_ends_the_tick_at_once_and_for_good() {
    let mut t = Tick::begin(0);
    assert!(t.over(1, true));
    assert!(t.over(2, false));
}

struct Log<'a>(&'a RefCell<Vec<u32>>);
impl Watchdog for Log<'_> {
    fn restart(&mut self, limit_ms: u32) {
        self.0.borrow_mut().push(limit_ms);
    }
}

#[test]
fn every_way_out_of_a_tick_restores_the_long_limit() {
    let log = RefCell::new(vec![]);
    let run = |fail: bool| -> Result<(), ()> {
        let _guard = TickGuard::new(Log(&log));
        if fail {
            return Err(());
        }
        Ok(())
    };
    run(false).unwrap();
    run(true).unwrap_err();
    assert_eq!(*log.borrow(), [TICK_MS, LONG_MS, TICK_MS, LONG_MS]);
}

#[test]
fn only_watchdogs_are_crashes() {
    let crashes: Vec<u32> = (0..0x20).filter(|r| abnormal(*r)).collect();
    assert_eq!(crashes, [0x07, 0x08, 0x09, 0x0B, 0x0D, 0x10, 0x11, 0x12]);
    assert!(abnormal(RTC_WATCHDOG_CORE) && !abnormal(POWER_ON));
}

#[test]
fn only_a_loss_of_power_zeroes_the_crash_counter() {
    const USB: u32 = 0x15;
    const BROWNOUT: u32 = 0x0F;
    let mut c = Crashes::new();
    *c.start(POWER_ON) = 2;
    for reason in [RTC_WATCHDOG_CORE, 0x10, USB, BROWNOUT, 0x03] {
        assert_eq!(*c.start(reason), 2, "{reason:#x}");
    }
    assert_eq!(*c.start(POWER_ON), 0);
    // Memory that lost its contents.
    let mut c = Crashes::new();
    c.count = 0xA5;
    assert_eq!(*c.start(BROWNOUT), 0);
}
