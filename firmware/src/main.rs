//! The Binaric kernel for the Freenove FNK0104, and with the feature `rlcd42` for the Waveshare
//! ESP32-S3-RLCD-4.2. Every security decision is made in `kernel-core`;
//! this connects it to the board and runs the app.

#![no_std]
#![no_main]
#![deny(clippy::mem_forget, clippy::undocumented_unsafe_blocks)]

#[cfg_attr(feature = "rlcd42", path = "rlcd42.rs")]
mod board;
mod flash;
mod room;
mod stack;
mod sys;
mod ui;
mod usb;

use board::Board;
use core::mem::MaybeUninit;
use core::ptr::addr_of_mut;
use esp_hal::clock::CpuClock;
use esp_hal::efuse;
use esp_hal::gpio::{Input, InputConfig, Pull};
use esp_hal::rtc_cntl::{Rtc, reset_reason};
use esp_hal::system::Cpu;
use firmware_logic::BOARD_ID;
use firmware_logic::boot::COUNTDOWN_MS;
use firmware_logic::carry::Carry;
use firmware_logic::port::{Intake, Taken};
use firmware_logic::strip::{Strip, Verdict};
use firmware_logic::tick::{End, TRIAL_TICKS};
use firmware_logic::watchdog::{Crashes, POWER_ON, TickGuard, abnormal};
use flash::Flash;
use kernel_core::Error;
use kernel_core::app::{ARENA, App, Layout, Scratch};
use room::Room;

use kernel_core::button::Press;
use kernel_core::kernel::{AppState, Booted, Config, Kernel, Ownership};
use kernel_core::proto::{
    Action, COMMIT, END, KEEP_STATE, MAX_FRAME, MAX_PAYLOAD, REPLY, SCREEN, Session, result_code,
};
use static_cell::StaticCell;
use ui::Screen;

esp_bootloader_esp_idf::esp_app_desc!();

/// tools/install.sh looks for this in the kernel.
const FOR_BOARD: &str = if cfg!(feature = "rlcd42") {
    "for the board rlcd42"
} else {
    "for the board fnk0104"
};
/// Before a failed app starts again.
const RESTART_MS: u64 = 1_000;
/// How long the start screen is shown before the app starts.
const SPLASH_MS: u64 = 2_000;

/// The cells of the running app. In the memory of the finished bootloader, which leaves more of
/// the main RAM for the stack.
#[esp_hal::ram(reclaimed)]
static mut CELLS: MaybeUninit<[u8; ARENA]> = MaybeUninit::uninit();

/// Zeroed at power-on by esp-hal, and kept through every other reset.
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut CRASHES: [u32; 2] = [0; 2];

/// As above.
#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut CARRY: [u32; 4] = [0; 4];

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    board::mute_after_panic();
    log!("{info}");
    // The watchdog ends this, and the crash counter sees why.
    loop {
        core::hint::spin_loop();
    }
}

/// Why the app, or the wait without one, ended. What it leads to happens in `run`, where no
/// `App` is on the stack.
enum Exit {
    /// Load again: the app may have changed, or lost its screen.
    Reload,
    /// BOOT was pressed for the claim on the screen.
    Accept,
    FactoryReset,
    /// `COMMIT` with this id waits for its reply. True: the new app gets the state.
    Commit(u8, bool),
    /// A VM error, or a tick took too long.
    Failed,
}

struct Machine {
    board: Board,
    kernel: &'static mut Kernel<Flash>,
    session: &'static mut Session,
    intake: &'static mut Intake,
    scratch: &'static mut Scratch,
    /// In RTC memory, so a change survives a crash right after it.
    crashes: &'static mut u8,
    /// In RTC memory too. What the next app starts with.
    carry: &'static mut Carry,
    /// The state of the app after its last good tick.
    state: i64,
    reply: &'static mut [u8; MAX_PAYLOAD],
    frame: &'static mut [u8; MAX_FRAME],
    screen: Screen,
    /// The last pass put off the tick to get the rest of a frame.
    extra_pass: bool,
    device_id: [u8; 8],
}

#[esp_hal::main]
fn main() -> ! {
    stack::paint();
    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    sys::start_watchdog(Rtc::new(p.RTC_TIMER).rwdt);
    let reason = reset_reason(Cpu::ProCpu).map_or(POWER_ON, |r| r as u32);
    usb::start(p.USB_DEVICE, p.GPIO20, p.GPIO19);
    log!(
        "binaric kernel {} ({}), reset reason {reason:#x}",
        env!("CARGO_PKG_VERSION"),
        env!("KERNEL_GIT")
    );
    log!("{FOR_BOARD}");
    let board = Board::new(board::wires!(p));
    let Some(mut board) = board else {
        halt("no display");
    };
    let mut device_id = [0; 8];
    device_id[..6].copy_from_slice(efuse::base_mac_address().as_bytes());

    // The watchdog is running: broken BLAKE3 code does not return an error, it panics.
    if let Err(e) = kernel_core::self_test::self_test() {
        ui::self_test_failed(&mut board);
        log!("self-test: {e:?}");
        halt("self-test failed");
    }
    let Some((room, shadow)) = Room::new(p.PSRAM) else {
        ui::self_test_failed(&mut board);
        halt("no PSRAM");
    };
    board.set_shadow(shadow);
    log!("self-test passed");
    stack::log("the self-test");

    sys::start_button(Input::new(
        p.GPIO0,
        InputConfig::default().with_pull(Pull::Up),
    ));
    let (kernel, session, intake, scratch, reply, frame) = memory(p.FLASH, device_id);
    session.identify(BOARD_ID, device_id);
    let machine = Machine {
        board,
        kernel,
        session,
        intake,
        scratch,
        crashes: crashes(reason),
        carry: carry(),
        state: 0,
        reply,
        frame,
        screen: Screen::App,
        extra_pass: false,
        device_id,
    };
    machine.run(cells(), room, abnormal(reason))
}

/// Nothing may run, and restarting would not help.
fn halt(why: &str) -> ! {
    let mut next = 0;
    loop {
        sys::feed();
        if sys::now_ms() >= next {
            log!("halted: {why}");
            next = sys::now_ms() + 5_000;
        }
    }
}

type Memory = (
    &'static mut Kernel<Flash>,
    &'static mut Session,
    &'static mut Intake,
    &'static mut Scratch,
    &'static mut [u8; MAX_PAYLOAD],
    &'static mut [u8; MAX_FRAME],
);

/// Builds the large objects in their places. Not inlined: a compiler that builds one of them on
/// the stack first must do that here, where the stack is almost empty and soon is again.
#[inline(never)]
fn memory(chip: esp_hal::peripherals::FLASH<'static>, device_id: [u8; 8]) -> Memory {
    static KERNEL: StaticCell<Kernel<Flash>> = StaticCell::new();
    static SESSION: StaticCell<Session> = StaticCell::new();
    static INTAKE: StaticCell<Intake> = StaticCell::new();
    static SCRATCH: StaticCell<Scratch> = StaticCell::new();
    static REPLY: StaticCell<[u8; MAX_PAYLOAD]> = StaticCell::new();
    static FRAME: StaticCell<[u8; MAX_FRAME]> = StaticCell::new();
    let config = Config {
        target: BOARD_ID,
        device_id,
    };
    (
        KERNEL.init_with(|| Kernel::new(flash::open(chip), config)),
        SESSION.init_with(Session::new),
        INTAKE.init_with(Intake::new),
        SCRATCH.init_with(Scratch::new),
        REPLY.init_with(|| [0; MAX_PAYLOAD]),
        FRAME.init_with(|| [0; MAX_FRAME]),
    )
}

/// Call once.
fn cells() -> &'static mut [u8; ARENA] {
    let p = addr_of_mut!(CELLS).cast::<[u8; ARENA]>();
    // SAFETY: only `main` calls this, once, so this is the only reference. The static has the
    // size and alignment of the array, and is initialised here, before the reference exists.
    unsafe {
        p.write_bytes(0, 1);
        &mut *p
    }
}

/// Call once.
fn crashes(reason: u32) -> &'static mut u8 {
    const _: () = assert!(
        size_of::<Crashes>() == size_of::<[u32; 2]>()
            && align_of::<Crashes>() == align_of::<[u32; 2]>()
    );
    let p = addr_of_mut!(CRASHES).cast::<Crashes>();
    // SAFETY: only `main` calls this, once, so this is the only reference. Size and alignment are
    // checked above, and `Crashes` consists of integers, which any bits are valid for.
    let c: &'static mut Crashes = unsafe { &mut *p };
    c.start(reason)
}

/// Call once.
fn carry() -> &'static mut Carry {
    const _: () = assert!(
        size_of::<Carry>() == size_of::<[u32; 4]>()
            && align_of::<Carry>() == align_of::<[u32; 4]>()
    );
    // SAFETY: as in `crashes`.
    unsafe { &mut *addr_of_mut!(CARRY).cast::<Carry>() }
}

impl Machine {
    fn run(mut self, cells: &'static mut [u8; ARENA], mut room: Room, abnormal: bool) -> ! {
        let booted = self.kernel.boot(abnormal, self.crashes);
        log!(
            "boot: {booted:?}, {:?}, crashes {}",
            self.kernel.ownership(),
            self.crashes
        );
        stack::log("boot");
        self.state = self.carry.state();
        let mut hung = abnormal && booted == Ok(Booted::Normal);
        // What a commit has loaded already, and how long a failed app has to wait.
        let mut loaded: Option<Layout> = None;
        let mut wait: Option<u64> = None;
        // Not after a crash: the app comes back at once, and `charm` waits only 15 s for a trial.
        let mut splash = (!abnormal).then(|| sys::now_ms() + SPLASH_MS);
        loop {
            let layout = match wait {
                Some(_) => None,
                None => loaded.take().or_else(|| {
                    let l = self.kernel.load(cells, self.crashes);
                    stack::log("load");
                    // Perhaps because of the state it was given.
                    if hung && self.kernel.app_state() == AppState::Confirmed {
                        self.carry.forget();
                    }
                    hung = false;
                    l
                }),
            };
            // The app is loaded already, so that `STATUS` tells the truth meanwhile.
            let early = match (&layout, splash.take()) {
                (Some(_), Some(until)) => self.splash(until),
                _ => None,
            };
            let exit = match (early, &layout) {
                (Some(exit), _) => exit,
                (None, Some(l)) => self.run_app(cells, &mut room, l),
                (None, None) => self.idle(wait.take()),
            };
            self.board.quiet();
            match exit {
                Exit::Reload => {}
                Exit::Accept => self.accept(),
                Exit::FactoryReset => self.factory_reset(),
                Exit::Commit(id, keep_state) => {
                    if keep_state {
                        self.carry.keep(self.state);
                    } else {
                        self.carry.forget();
                    }
                    let r = self.kernel.commit(cells, self.crashes);
                    stack::log("commit");
                    let code = result_code(r.map(|_| ()));
                    usb::reply(self.frame, REPLY | COMMIT, id, &[code]);
                    log!("commit: {:?}", r.map(|_| ()));
                    loaded = r.ok();
                }
                Exit::Failed => {
                    let r = self.kernel.app_failed(self.crashes);
                    log!("app failed, rolled back: {r:?}");
                    if r != Ok(true) {
                        self.carry.forget();
                        wait = Some(sys::now_ms() + RESTART_MS);
                    }
                }
            }
        }
    }

    fn accept(&mut self) {
        let now = sys::now_ms();
        let Some(claim) = self.session.claim_bytes(now) else {
            return; // it ended while the button came up
        };
        let r = self.kernel.accept_claim(claim, self.crashes);
        self.carry.forget();
        self.session.finish_claim(r.is_ok(), sys::now_ms());
        log!("claim: {r:?}");
    }

    fn factory_reset(&mut self) {
        self.show(Screen::Resetting);
        let r = self.kernel.factory_reset(self.crashes);
        self.carry.forget();
        self.session.reset(sys::now_ms()); // even if it failed
        log!("factory reset: {r:?}");
    }

    fn show(&mut self, new: Screen) {
        ui::show(&mut self.board, &mut self.screen, new, &self.device_id);
    }

    /// One app, from tick 0 until something ends it.
    #[inline(never)]
    fn run_app(&mut self, cells: &[u8; ARENA], room: &mut Room, layout: &Layout) -> Exit {
        let checked = match self.kernel.running() {
            Some(m) => App::validate(cells, layout, &m, room.empty()),
            None => Err(Error::AppFailed),
        };
        let app = match &checked {
            Ok(app) => app,
            // `load` or `commit` accepted the same bytes a moment ago.
            Err(e) => {
                log!("app: {e:?}");
                return Exit::Failed;
            }
        };
        log!("app: started, {:?}", self.kernel.app_state());
        self.show(Screen::App);
        self.show_strip();
        self.board.clear();
        self.state = self.carry.state();
        let (mut tick, mut good, mut next) = (0i64, 0u32, 0u64);
        let mut last_err = None;
        loop {
            match self.pass() {
                Err(exit) => return exit,
                Ok(false) => continue,
                // Not while BOOT is down, or slow ticks would break off every hold.
                Ok(true) if sys::now_ms() < next || !sys::may_run() => continue,
                Ok(true) => {}
            }
            let r = {
                let _short = TickGuard::new(sys::Hardware);
                self.board.begin_tick(sys::now_ms());
                app.tick(&mut self.board, self.scratch, tick, self.state)
            };
            let now = sys::sample();
            if sys::reset_wanted() {
                continue; // `pass` takes it. The app is not to blame for the tick's end.
            }
            let (end, at) = self.board.end_tick(now);
            next = at;
            let (ok, err, new_state) = match r {
                Ok(out) if end == End::InTime => out,
                _ => {
                    log!("tick {tick}: {end:?}, {:?}", r.err());
                    return Exit::Failed;
                }
            };
            // Only when it changes: an app may do this in every tick.
            let failure = (!ok).then_some(err);
            if failure.is_some() && failure != last_err {
                log!("tick {tick}: not ok, errno {err}");
            }
            last_err = failure;
            (tick, self.state) = (tick.wrapping_add(1), new_state);
            self.kernel.healthy(now, self.crashes);
            good = good.wrapping_add(1);
            // Again every 100 ticks, in case the flash fails. Does nothing once it is confirmed.
            if good.is_multiple_of(TRIAL_TICKS) {
                if let Err(e) = self.kernel.confirm() {
                    log!("confirm: {e:?}");
                    if self.kernel.ready().is_err() {
                        return Exit::Reload; // which now runs nothing
                    }
                }
                self.carry.forget(); // from here on, a restart begins from 0
                self.show_strip();
            }
        }
    }

    fn show_strip(&mut self) {
        let Some((app, (changed, _))) = self.kernel.running().zip(self.kernel.changed()) else {
            return;
        };
        self.board.set_strip(Strip {
            root: app.root(),
            cells: app.count(),
            changed,
            verdict: match (self.kernel.app_state(), self.kernel.last_error()) {
                (AppState::Trial, _) => Verdict::Trial,
                (_, Some(Error::AppFailed)) => Verdict::RolledBack,
                _ => Verdict::Confirmed,
            },
        });
    }

    /// Before the first app. None: the time is up.
    fn splash(&mut self, until: u64) -> Option<Exit> {
        loop {
            match self.pass() {
                Err(exit) => return Some(exit),
                Ok(false) => {}
                Ok(true) if sys::now_ms() >= until && sys::may_run() => return None,
                Ok(true) => self.show_splash(),
            }
        }
    }

    fn show_splash(&mut self) {
        let claimed = self.kernel.ownership() == Ownership::Claimed;
        self.show(Screen::Splash { claimed });
    }

    /// No app runs. `until`: only for so long, because a failed app starts again.
    fn idle(&mut self, until: Option<u64>) -> Exit {
        loop {
            match self.pass() {
                Err(exit) => return exit,
                Ok(false) => {}
                Ok(true) => {
                    if until.is_some_and(|t| sys::now_ms() >= t) && sys::may_run() {
                        return Exit::Reload;
                    }
                    let (ready, last_error) = (self.kernel.ready(), self.kernel.last_error());
                    if ready.is_ok() && last_error.is_none() && until.is_none() {
                        self.show_splash();
                    } else {
                        self.show(Screen::Idle {
                            ownership: self.kernel.ownership(),
                            ready,
                            last_error,
                            restarting: until.is_some(),
                        });
                    }
                }
            }
        }
    }

    /// Serves the button and at most one request. `Ok(true)`: the screen is the app's, and no
    /// request keeps it from its next tick.
    fn pass(&mut self) -> Result<bool, Exit> {
        sys::feed();
        sys::set_prompt(self.session.prompt_since(sys::now_ms()));
        let now = sys::sample();
        match sys::take_press() {
            Some(Press::Held10s) => return Err(Exit::FactoryReset),
            Some(Press::Pressed) => return Err(Exit::Accept),
            None => {}
        }
        let taken = self.intake.pass(usb::read, sys::sample);
        if let Taken::Frame(kind, id, _) = taken {
            self.request(kind, id)?;
        }

        let held = sys::held_ms();
        if held >= COUNTDOWN_MS {
            let left = kernel_core::button::HOLD_MS.saturating_sub(held);
            if !matches!(self.screen, Screen::Countdown(_)) {
                self.board.quiet(); // the app has to wait, and must not sound on
                log!("BOOT: held for {held} ms, countdown starts");
            }
            self.show(Screen::Countdown(left.div_ceil(1000)));
            return Ok(false);
        }
        if let Some(claim) = self.session.claim_bytes(now) {
            // Only a countdown can have covered the prompt.
            if let Ok(fingerprint) = self.kernel.check_claim(claim) {
                self.show(Screen::Claim(fingerprint));
            }
            return Ok(false);
        }
        if matches!(self.screen, Screen::Claim(_) | Screen::Countdown(_)) {
            if matches!(self.screen, Screen::Countdown(_)) {
                log!("BOOT: let go, countdown ends");
            }
            self.screen = Screen::App; // nobody's yet, so that whoever comes next draws
            return Err(Exit::Reload); // an app begins again from tick 0
        }
        // One more pass for the rest of a long frame, but not for a PC that never stops.
        self.extra_pass = taken == Taken::More && !self.extra_pass;
        Ok(!self.extra_pass)
    }

    fn request(&mut self, kind: u8, id: u8) -> Result<(), Exit> {
        if kind == SCREEN {
            let len = self.board.screen(self.intake.payload(), self.reply);
            usb::reply(self.frame, REPLY | kind, id, &self.reply[..len]);
            return Ok(());
        }
        let now = sys::now_ms();
        let (len, action) = self.session.handle(
            self.kernel,
            self.crashes,
            kind,
            self.intake.payload(),
            now,
            self.reply,
        );
        if action == Action::Commit {
            return Err(Exit::Commit(id, self.intake.payload() == KEEP_STATE));
        }
        usb::reply(self.frame, REPLY | kind, id, &self.reply[..len]);
        if kind == END {
            stack::log("an upload"); // it may have checked a signature
        }
        match action {
            Action::ClaimRequested(fingerprint) => {
                self.board.quiet();
                self.show(Screen::Claim(fingerprint));
                self.session.prompt_shown(sys::now_ms());
                Ok(())
            }
            Action::OwnersChanged => Err(Exit::Reload),
            Action::None | Action::Commit => Ok(()),
        }
    }
}
