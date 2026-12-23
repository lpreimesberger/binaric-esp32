//! The firmware's run loop, on a simulated clock, with the real button and tick logic.

use firmware_logic::boot::Boot;
use firmware_logic::tick::{End, Tick};
use kernel_core::button::Press;

/// Tick lengths around the button's 1 s gap and the 2 s limit.
const TICKS: [u64; 11] = [5, 100, 500, 1000, 1010, 1200, 1500, 1900, 1990, 2100, 2500];
const LIMIT: u64 = 13_000;

struct App {
    tick_ms: u64,
    /// Calls a contract every 10 ms, which samples the button.
    contracts: bool,
    load_ms: u64,
}

struct Sim {
    app: App,
    boot: Boot,
    now: u64,
    /// When the button is down. Its contacts bounce for 8 ms at both ends.
    down: (u64, u64),
    /// When each tick began, and whether it was good.
    ticks: Vec<(u64, bool)>,
    loads: u32,
    reset: Option<u64>,
}

impl Sim {
    fn new(app: App) -> Self {
        Self {
            app,
            boot: Boot::new(),
            now: 0,
            down: (u64::MAX, u64::MAX),
            ticks: vec![],
            loads: 0,
            reset: None,
        }
    }
    fn sample(&mut self) {
        let (from, to) = self.down;
        let since = |t: u64| self.now.checked_sub(t);
        let bounce = |t: u64| matches!(since(t), Some(d) if d < 8 && d % 2 == 1);
        let down = (from..to).contains(&self.now) != (bounce(from) || bounce(to));
        self.boot.sample(down, self.now);
    }
    /// `Machine::pass`. True if a factory reset is due.
    fn pass(&mut self) -> bool {
        self.now += 1;
        self.sample();
        if self.boot.take_press() == Some(Press::Held10s) {
            self.reset = Some(self.now);
        }
        self.reset.is_some()
    }
    /// `Machine::run`, until `end` or a factory reset.
    fn run(&mut self, end: u64) {
        while self.now < end {
            self.loads += 1;
            self.now += self.app.load_ms;
            if self.run_app(end) {
                return;
            }
            // `idle`, before a failed app starts again.
            let until = self.now + 1_000;
            loop {
                if self.pass() || self.now >= end {
                    return;
                }
                if self.now >= until && self.boot.may_run(self.now) {
                    break;
                }
            }
        }
    }
    /// True for a factory reset or `end`, false if the app failed.
    fn run_app(&mut self, end: u64) -> bool {
        let mut next = 0;
        while self.now < end {
            if self.pass() {
                return true;
            }
            if self.now < next || !self.boot.may_run(self.now) {
                continue;
            }
            let (began, mut tick) = (self.now, Tick::begin(self.now));
            while self.now < began + self.app.tick_ms {
                self.now += 1;
                if self.app.contracts && self.now.is_multiple_of(10) {
                    self.sample();
                    if tick.over(self.now, self.boot.reset_wanted()) {
                        break;
                    }
                }
            }
            self.sample();
            if self.boot.reset_wanted() {
                continue;
            }
            let good = tick.end(self.now) == End::InTime;
            self.ticks.push((began, good));
            if !good {
                return false;
            }
            next = tick.next();
        }
        true
    }
}

fn app(tick_ms: u64, contracts: bool, load_ms: u64) -> App {
    App {
        tick_ms,
        contracts,
        load_ms,
    }
}

/// Also for apps that fail every tick (over 2 s) and for one that takes long to load.
#[test]
fn a_hold_always_ends_in_a_factory_reset() {
    let mut late = vec![];
    for tick_ms in TICKS {
        for (contracts, load_ms) in [(false, 20), (true, 20), (false, 1_500)] {
            // Every phase of a tick, of the pause after a failure, and of a load.
            for phase in (0..2 * tick_ms.max(50) + load_ms + 1_000).step_by(37) {
                let mut s = Sim::new(app(tick_ms, contracts, load_ms));
                let from = 20_000 + phase;
                s.down = (from, u64::MAX);
                s.run(from + 60_000);
                let took = s.reset.map(|t| t - from);
                if took.is_none_or(|t| !(9_900..=LIMIT).contains(&t)) {
                    late.push((tick_ms, contracts, load_ms, phase, took));
                }
            }
        }
    }
    let mut kinds: Vec<_> = late.iter().map(|l| (l.0, l.1, l.2)).collect();
    kinds.dedup();
    assert!(
        late.is_empty(),
        "{} holds failed or took over {LIMIT} ms. (tick, contracts, load): {kinds:?}. First: {:?}",
        late.len(),
        late[0]
    );
}

/// The button was down before the firmware started, or before an app did.
#[test]
fn a_hold_from_before_the_app_counts() {
    for tick_ms in TICKS {
        let mut s = Sim::new(app(tick_ms, false, 20));
        s.down = (0, u64::MAX);
        s.run(60_000);
        assert!(
            s.reset.is_some_and(|t| t <= LIMIT),
            "{tick_ms}: {:?}",
            s.reset
        );
        assert!(s.ticks.is_empty(), "{tick_ms}");
    }
}

/// The app goes on where it was, and the pause is neither a good tick nor a failed one.
#[test]
fn a_short_press_only_pauses_the_app() {
    for tick_ms in TICKS.into_iter().filter(|t| *t < 2_000) {
        for contracts in [false, true] {
            for phase in (0..2 * tick_ms).step_by(37) {
                let mut s = Sim::new(app(tick_ms, contracts, 20));
                let from = 20_000 + phase;
                let to = from + 300;
                s.down = (from, to);
                s.run(from + 10_000);
                let what = (tick_ms, contracts, phase);
                assert_eq!((s.reset, s.loads), (None, 1), "{what:?}");
                assert!(s.ticks.iter().all(|t| t.1), "{what:?}");
                let while_down = |t: &&(u64, bool)| (from + 10..to).contains(&t.0);
                assert_eq!(s.ticks.iter().find(while_down), None, "{what:?}");
                let next = s.ticks.iter().find(|t| t.0 >= to).unwrap().0;
                let soonest = to.max(from + tick_ms); // a tick may have been running
                assert!(next <= soonest + 50, "{what:?}: {next}");
            }
        }
    }
}
