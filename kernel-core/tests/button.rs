use kernel_core::button::*;

/// A button sampled every 10 ms.
struct Rig {
    b: Button,
    now: u64,
    step: u64,
    prompt: Option<u64>,
}

impl Rig {
    /// After a second of being released.
    fn new() -> Self {
        let mut r = Self::cold();
        assert_eq!(r.up(1000), []);
        r
    }
    fn cold() -> Self {
        Self {
            b: Button::new(),
            now: 50_000,
            step: 10,
            prompt: None,
        }
    }
    fn run(&mut self, down: bool, ms: u64) -> Vec<Press> {
        let end = self.now + ms;
        let mut got = vec![];
        while self.now < end {
            self.now += self.step;
            got.extend(self.b.sample(down, self.now, self.prompt));
        }
        got
    }
    fn down(&mut self, ms: u64) -> Vec<Press> {
        self.run(true, ms)
    }
    fn up(&mut self, ms: u64) -> Vec<Press> {
        self.run(false, ms)
    }
    fn show(&mut self) {
        self.prompt = Some(self.now);
    }
}
use Press::*;

#[test]
fn a_short_press_counts_when_it_ends() {
    let mut r = Rig::new();
    r.show();
    assert_eq!(r.up(1000), []);
    assert_eq!(r.down(200), []);
    assert_eq!(r.up(200), [Pressed]);
    assert_eq!(r.up(5000), []);
    assert_eq!(r.down(200), []);
    assert_eq!(r.up(200), [Pressed]);
}

#[test]
fn a_press_without_a_prompt_means_nothing() {
    let mut r = Rig::new();
    assert_eq!((r.down(200), r.up(200)), (vec![], vec![]));
}

/// The first second belongs to whatever was on the screen before.
#[test]
fn a_press_must_begin_a_second_after_the_prompt() {
    for (wait, want) in [(0, vec![]), (980, vec![]), (1000, vec![Pressed])] {
        let mut r = Rig::new();
        r.show();
        assert_eq!(r.up(wait), []);
        assert_eq!(r.down(1500), []);
        assert_eq!(r.up(100), want, "{wait}");
    }
    // Pressed for one prompt, released under the next.
    let mut r = Rig::new();
    r.show();
    r.up(2000);
    r.down(1200);
    r.show();
    assert_eq!(r.up(100), []);
}

#[test]
fn a_button_held_since_before_the_prompt_must_be_released_first() {
    let mut r = Rig::new();
    r.down(300);
    r.show();
    assert_eq!(r.down(1500), []);
    assert_eq!(r.up(100), []);
    r.up(100);
    r.down(100);
    assert_eq!(r.up(100), [Pressed]);
}

#[test]
fn after_a_restart_a_release_comes_first() {
    let mut r = Rig::cold();
    r.prompt = Some(0);
    assert_eq!((r.down(500), r.up(100)), (vec![], vec![]));
    r.down(500);
    assert_eq!(r.up(100), [Pressed]);
}

#[test]
fn bouncing_contacts_make_one_press() {
    let mut r = Rig::new();
    r.prompt = Some(0);
    let mut got = vec![];
    for _ in 0..5 {
        got.extend(r.down(10));
        got.extend(r.up(10));
    }
    got.extend(r.up(100));
    assert_eq!(got, []); // noise alone is no press
    got.extend(r.down(300));
    for _ in 0..5 {
        got.extend(r.up(10));
        got.extend(r.down(10));
    }
    got.extend(r.up(300));
    assert_eq!(got, [Pressed]);
}

#[test]
fn holding_fires_once_and_accepts_nothing() {
    for prompt in [None, Some(0)] {
        let mut r = Rig::new();
        r.prompt = prompt;
        assert_eq!(r.down(9900), []);
        assert!((9800..9900).contains(&r.b.held_ms(r.now)));
        assert_eq!(r.down(200), [Held10s]);
        assert_eq!(r.b.held_ms(r.now), 0);
        assert_eq!(r.down(60_000), []);
        assert_eq!(r.up(500), []);
        assert_eq!(r.down(10_100), [Held10s]);
    }
}

/// Letting go during the countdown means no to both.
#[test]
fn a_broken_off_hold_accepts_nothing() {
    for (ms, want) in [(1900, vec![Pressed]), (2100, vec![]), (9900, vec![])] {
        let mut r = Rig::new();
        r.prompt = Some(0);
        assert_eq!(r.down(ms), []);
        assert_eq!(r.up(100), want, "{ms}");
        assert_eq!(r.down(5000), []); // the hold starts again
    }
}

#[test]
fn a_hold_may_begin_before_the_kernel_runs() {
    let mut r = Rig::cold();
    assert_eq!(r.down(9900), []);
    assert_eq!(r.down(200), [Held10s]);
}

/// Two samples far apart do not show that it was held in between.
#[test]
fn gaps_in_the_samples_never_help() {
    let mut r = Rig::new();
    r.prompt = Some(0);
    r.down(5000);
    r.now += 1001;
    assert_eq!(r.down(9900), []);
    assert_eq!(r.down(200), [Held10s]);
    // Nor that it was pressed only shortly.
    let mut r = Rig::new();
    r.prompt = Some(0);
    r.down(500);
    r.now += 1001;
    assert_eq!(r.up(500), []);
    // A clock that jumps back is a gap as well.
    r.down(500);
    r.now -= 400;
    assert_eq!(r.up(200), []);
}

#[test]
fn a_release_seen_only_once_still_ends_a_hold() {
    let mut r = Rig::new();
    r.step = 500;
    assert_eq!(r.down(9500), []);
    assert_eq!(r.up(500), []);
    assert_eq!(r.down(9500), []);
    assert_eq!(r.down(1000), [Held10s]);
}

/// After a gap the button must be seen released before a press counts, which takes 30 ms. A hold
/// that begins in that time is still a hold, but its end never answers a prompt.
#[test]
fn a_hold_right_after_a_gap_counts() {
    for up in [10, 20, 30, 40] {
        let mut r = Rig::new();
        r.now += 1_500;
        assert_eq!(r.up(up), []);
        assert_eq!(r.down(9_900), [], "{up}");
        assert_eq!(r.down(200), [Held10s], "{up}");
        // Once, even if the contacts chatter.
        assert_eq!((r.up(10), r.down(15_000)), (vec![], vec![]), "{up}");
    }
    let mut r = Rig::new();
    r.prompt = Some(0);
    r.now += 1_500;
    assert_eq!((r.up(10), r.down(300), r.up(300)), (vec![], vec![], vec![]));
}
