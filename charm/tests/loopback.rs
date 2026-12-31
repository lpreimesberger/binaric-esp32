//! The real commands and the real framing, against a real kernel on simulated flash.

#[path = "../../kernel-core/tests/common/mod.rs"]
mod common;
mod support;

use binaric::bundle::BundleKeyFile;
use charm::commands::{self, Clock, Cx, Push};
use charm::link::Link;
use charm::output::Clean;
use charm::pack::pack;
use common::{Dev, Host, BOARD, DEVICE};
use kernel_core::app::App;
use kernel_core::button::{Button, Press};
use kernel_core::kernel::{AppState, Ownership};
use kernel_core::proto::*;
use kernel_core::Error;
use std::cell::RefCell;
use std::io::{ErrorKind, Read, Write};
use std::rc::Rc;
use std::time::Duration;
use support::*;

/// 2026-12-22.
const TODAY: u64 = 1_797_897_600;

/// What goes wrong with one request.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Fault {
    /// The device never sees it.
    LoseRequest,
    /// The device acts on it, but its reply never arrives.
    LoseReply,
    /// The next change to flash fails.
    FlashFails,
    /// Change number n of flash, counting from here, is silently lost.
    FlashDrops(usize),
    /// The device succeeds but says its flash failed.
    ClaimsFlashError,
}

/// A device with the run loop of the firmware, and its end of the cable.
struct Board {
    d: Dev,
    s: Box<Session>,
    rx: Decoder,
    tx: Vec<u8>,
    now: u64,
    unix: u64,
    /// The app's state and good ticks, as the run loop counts them.
    app: (i64, u32),
    /// Press BOOT this long after a prompt appears.
    press_after: Option<u64>,
    button: Button,
    prompts: Vec<[u8; 8]>,
    /// Begin to hold BOOT for a little over 10 seconds at this time.
    reset_at: Option<u64>,
    /// Hits the n-th request of this type.
    fault: Option<(u8, usize, Fault)>,
    /// Types of all requests seen, with upload kinds for `BEGIN`.
    seen: Vec<(u8, u8)>,
    silent: bool,
    /// The app's next tick is a VM error.
    crash: bool,
    /// A broken device accepts this claim instead of the one it was sent.
    swapped_claim: Option<Vec<u8>>,
}

#[derive(Clone)]
struct Cable(Rc<RefCell<Board>>);

impl Board {
    fn on(d: Dev) -> Cable {
        let mut s = Box::new(Session::new());
        s.identify(BOARD, DEVICE);
        Cable(Rc::new(RefCell::new(Board {
            d,
            s,
            rx: Decoder::new(),
            tx: vec![],
            now: 0,
            unix: TODAY,
            app: (0, 0),
            press_after: Some(2000),
            button: Button::new(),
            prompts: vec![],
            reset_at: None,
            fault: None,
            seen: vec![],
            silent: false,
            crash: false,
            swapped_claim: None,
        })))
    }

    fn restart_app(&mut self) {
        self.d.load();
        self.app = (0, 0);
    }

    fn receive(&mut self, bytes: &[u8]) {
        for b in bytes {
            if let Some((kind, id, _)) = self.rx.push(*b) {
                let payload = self.rx.payload().to_vec();
                self.request(kind, id, &payload);
            }
        }
    }

    fn request(&mut self, kind: u8, id: u8, payload: &[u8]) {
        let upload = if kind == BEGIN { payload[0] } else { 0 };
        self.seen.push((kind, upload));
        let fault = match &mut self.fault {
            Some((k, 0, f)) if *k == kind => {
                let f = *f;
                self.fault = None;
                Some(f)
            }
            Some((k, n, _)) if *k == kind => {
                *n -= 1;
                None
            }
            _ => None,
        };
        if self.silent || fault == Some(Fault::LoseRequest) {
            return;
        }
        {
            let mut flash = self.d.flash.0.borrow_mut();
            flash.fail_next = fault == Some(Fault::FlashFails);
            if let Some(Fault::FlashDrops(n)) = fault {
                flash.drop_at = Some(flash.mutations + n);
            }
        }
        let mut reply = [0; MAX_PAYLOAD];
        let (mut n, action) = self.s.handle(
            &mut self.d.k,
            &mut self.d.crashes,
            kind,
            payload,
            self.now,
            &mut reply,
        );
        match action {
            Action::None => {}
            Action::Commit => {
                reply[0] = result_code(self.d.commit());
                n = 1;
                self.app = (0, 0);
            }
            Action::ClaimRequested(fp) => {
                self.prompts.push(fp);
                self.s.prompt_shown(self.now);
            }
            Action::OwnersChanged => self.restart_app(),
        }
        if fault == Some(Fault::ClaimsFlashError) {
            assert_eq!(reply[0], 0, "the device was to succeed");
            reply[0] = Error::Flash as u8;
        }
        if fault == Some(Fault::LoseReply) {
            return;
        }
        let mut f = [0; MAX_FRAME];
        let n = encode_frame(&mut f, REPLY | kind, id, &reply[..n]).unwrap();
        self.tx.extend(b"some log text\r\n");
        self.tx.extend(&f[..n]);
    }

    fn run(&mut self, ms: u64) {
        for _ in 0..ms / 10 {
            self.now += 10;
            let prompt = self.s.prompt_since(self.now);
            let within = |t: Option<u64>, ms| t.is_some_and(|t| (t..t + ms).contains(&self.now));
            let press = prompt.zip(self.press_after).map(|(p, after)| p + after);
            let down = within(self.reset_at, 10_100) || within(press, 200);
            match self.button.sample(down, self.now, prompt) {
                Some(Press::Held10s) => {
                    // As in the firmware, a failed reset is shown and left for the user to repeat.
                    let _ = self.d.k.factory_reset(&mut self.d.crashes);
                    self.s.reset(self.now);
                    self.restart_app();
                }
                Some(Press::Pressed) => {
                    let claim = self.s.claim_bytes(self.now).unwrap();
                    let claim = self.swapped_claim.as_deref().unwrap_or(claim);
                    let r = self.d.k.accept_claim(claim, &mut self.d.crashes);
                    self.s.finish_claim(r.is_ok(), self.now);
                    self.restart_app();
                }
                None => {}
            }
            if self.s.claim_bytes(self.now).is_some() {
                continue; // the app pauses under a prompt
            }
            self.tick();
        }
    }

    fn tick(&mut self) {
        let (Some(layout), Some(m)) = (&self.d.layout, self.d.k.running()) else {
            return;
        };
        let mut room = vec![None; m.count()];
        let app = App::validate(&self.d.arena[..], layout, &m, &mut room).unwrap();
        let mut scratch = Box::new(kernel_core::app::Scratch::new());
        let (state, good) = self.app;
        let r = app.tick(&mut Host::default(), &mut scratch, good.into(), state);
        let crashed = std::mem::take(&mut self.crash);
        match r.and_then(|r| {
            if crashed {
                Err(Error::AppFailed)
            } else {
                Ok(r)
            }
        }) {
            Ok((_, _, next)) => {
                self.app = (next, good + 1);
                self.d.k.healthy(self.now, &mut self.d.crashes);
                if good + 1 == 100 {
                    self.d.k.confirm().unwrap();
                }
            }
            Err(_) => {
                self.d.k.app_failed(&mut self.d.crashes).unwrap();
                self.restart_app();
            }
        }
    }
}

impl Read for Cable {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut b = self.0.borrow_mut();
        if b.tx.is_empty() {
            b.run(3000); // `Link` has no patience here, but the device should notice the wait
            return Err(ErrorKind::TimedOut.into());
        }
        let n = b.tx.len().min(buf.len());
        buf[..n].copy_from_slice(&b.tx[..n]);
        b.tx.drain(..n);
        Ok(n)
    }
}
impl Write for Cable {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut b = self.0.borrow_mut();
        // At least the time the bytes take, and never all of a frame at once.
        b.run(10);
        let n = buf.len().min(700);
        b.receive(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Clock for Cable {
    fn unix(&self) -> u64 {
        let b = self.0.borrow();
        b.unix + b.now / 1000
    }
    fn now(&self) -> Duration {
        Duration::from_millis(self.0.borrow().now)
    }
    fn sleep(&mut self, d: Duration) {
        self.0.borrow_mut().run(d.as_millis() as u64);
    }
}

/// The result of a command: what it printed, and its error if it failed.
type Said = (String, Result<(), String>);

impl Cable {
    fn command(&self, f: impl FnOnce(&mut Cx) -> anyhow::Result<()>) -> Said {
        let mut out = vec![];
        let mut link = Link::new(self.clone(), Duration::ZERO, None);
        let r = f(&mut Cx {
            link: &mut link,
            clock: &mut self.clone(),
            out: Clean::new(&mut out),
        });
        let r = r.map_err(|e| format!("{e:#}"));
        (String::from_utf8(out).unwrap(), r)
    }
    fn status(&self) -> String {
        let (out, r) = self.command(commands::status);
        r.unwrap();
        out
    }
    fn claim(&self, keys: &[&BundleKeyFile]) -> Said {
        let keys: Vec<_> = keys.iter().map(|k| public(k)).collect();
        self.command(|cx| commands::claim(cx, &keys))
    }
    fn owners(&self, key: &BundleKeyFile, keys: &[&BundleKeyFile]) -> Said {
        let keys: Vec<_> = keys.iter().map(|k| public(k)).collect();
        self.command(|cx| commands::owners(cx, commands::Device(DEVICE), key, &keys, false))
    }
    fn push_with(&self, bnr: &[u8], root: Option<&str>, f: impl FnOnce(&mut Push)) -> Said {
        let mut p = Push {
            app: pack(bnr, root, &[]).unwrap(),
            board: commands::Board(BOARD),
            allow_future_seq: false,
            key: None,
            save_manifest: None,
            raw_manifest: None,
            keep_state: false,
        };
        f(&mut p);
        self.command(|cx| commands::push(cx, &p))
    }
    /// Pushes `four_cells(leaf)`.
    fn push(&self, leaf: i64, key: Option<&BundleKeyFile>) -> Said {
        self.push_with(&four_cells(leaf), Some("root"), |p| p.key = key.cloned())
    }
    fn trap(&self, key: Option<&BundleKeyFile>) -> Said {
        self.push_with(&trap(), None, |p| p.key = key.cloned())
    }
    fn fault(&self, kind: u8, nth: usize, f: Fault) {
        self.0.borrow_mut().fault = Some((kind, nth, f));
    }
    /// What the app adds to its state in each tick, which identifies it.
    fn answer(&self) -> Option<i64> {
        self.0.borrow().d.answer()
    }
    fn seen(&self, kind: u8) -> usize {
        self.0
            .borrow()
            .seen
            .iter()
            .filter(|(k, _)| *k == kind)
            .count()
    }
    fn uploads(&self, kind: u8) -> usize {
        let b = self.0.borrow();
        b.seen.iter().filter(|s| **s == (BEGIN, kind)).count()
    }
    fn set(&self, f: impl FnOnce(&mut Board)) {
        f(&mut self.0.borrow_mut());
    }
    fn ownership(&self) -> Ownership {
        self.0.borrow().d.k.ownership()
    }
    fn floor(&self) -> u32 {
        self.0.borrow().d.k.seq_floor()
    }
}

fn blank() -> Cable {
    Board::on(Dev::blank())
}
/// Owned by key 1.
fn claimed() -> Cable {
    let c = blank();
    c.claim(&[&key(1)]).1.unwrap();
    c.set(|b| b.seen.clear());
    c
}
/// Owned by key 1 and running `four_cells(1)`.
fn in_use() -> Cable {
    let c = claimed();
    c.push(1, Some(&key(1))).1.unwrap();
    c.set(|b| b.seen.clear());
    c
}

#[track_caller]
fn has(text: &str, parts: &[&str]) {
    for p in parts {
        assert!(text.contains(p), "no {p:?} in:\n{text}");
    }
}
#[track_caller]
fn worked((out, r): Said, parts: &[&str]) {
    assert_eq!(r, Ok(()), "{out}");
    has(&out, parts);
}
#[track_caller]
fn failed((out, r): Said, parts: &[&str]) {
    has(&r.expect_err(&out), parts);
}
/// The lines that report cells, as "sent name".
fn cells(out: &str) -> Vec<String> {
    let line = |l: &str| {
        let w: Vec<_> = l.split_whitespace().collect();
        (w.len() == 5 && w[2] == "bytes").then(|| format!("{} {}", w[0], w[4]))
    };
    let mut v: Vec<_> = out.lines().filter_map(line).collect();
    v.sort();
    v
}

// The scenarios of the plan.

#[test]
fn an_unclaimed_device_takes_an_unsigned_app() {
    let c = blank();
    has(
        &c.status(),
        &["state: unclaimed\n", "board: fnk0104\n", "app: idle\n"],
    );
    worked(c.push(1, None), &["sent 4 of 4 cells", "confirmed"]);
    assert_eq!(c.answer(), Some(111));
    has(&c.status(), &["state: unclaimed\n", "app: confirmed "]);
}

#[test]
fn a_claim_shows_the_fingerprint_that_is_on_the_screen() {
    let c = blank();
    let said = c.claim(&[&key(1), &key(2)]);
    let shown = c.0.borrow().prompts[0];
    let shown = kernel_core::owners::format_fingerprint(shown);
    let shown = std::str::from_utf8(&shown).unwrap();
    worked(
        said,
        &[
            shown,
            "claimed, with 2 owner key(s)\ndevice: 246f28010203\n",
            "Note the device id",
        ],
    );
    let id = |k: u8| format!("owner: {}\n", &key(k).pubkey_hex[..16]);
    has(&c.status(), &["state: claimed\n", &id(1), &id(2)]);
    assert!(u64::from(c.floor()) >= TODAY);
    failed(c.claim(&[&key(3)]), &["already claimed"]);
}

#[test]
fn a_claim_needs_the_button() {
    let c = blank();
    c.set(|b| b.press_after = None);
    failed(c.claim(&[&key(1)]), &["not pressed", "unclaimed"]);
    assert_eq!(c.ownership(), Ownership::Unclaimed);
    failed(c.claim(&[&key(1)]), &["a moment ago"]);
    c.set(|b| {
        b.run(3000);
        b.press_after = Some(29_000);
    });
    c.claim(&[&key(1)]).1.unwrap();
}

#[test]
fn only_what_changed_is_sent() {
    let c = claimed();
    let k = key(1);
    let (out, r) = c.push(1, Some(&k));
    r.unwrap();
    assert_eq!(
        cells(&out),
        ["sent leaf", "sent mid", "sent root", "sent side"]
    );
    let total: usize = pack(&four_cells(1), Some("root"), &[]).unwrap().total();
    has(
        &out,
        &[&format!("sent 4 of 4 cells, {total} of {total} bytes")],
    );

    c.set(|b| b.seen.clear());
    let (out, r) = c.push(1, Some(&k));
    r.unwrap();
    assert_eq!(
        cells(&out),
        ["kept leaf", "kept mid", "kept root", "kept side"]
    );
    has(&out, &[&format!("sent 0 of 4 cells, 0 of {total} bytes")]);
    assert_eq!(c.uploads(CELL), 0);

    let (out, r) = c.push(2, Some(&k));
    r.unwrap();
    assert_eq!(
        cells(&out),
        ["kept side", "sent leaf", "sent mid", "sent root"]
    );
    assert_eq!((c.uploads(CELL), c.answer()), (3, Some(112)));
}

#[test]
fn strangers_and_unsigned_apps_are_refused() {
    let c = in_use();
    let floor = c.floor();
    failed(c.push(2, Some(&key(3))), &["not signed by an owner"]);
    failed(c.push(2, None), &["--key"]);
    failed(c.owners(&key(3), &[&key(3)]), &["not signed by an owner"]);
    assert_eq!((c.answer(), c.floor()), (Some(111), floor));
    assert_eq!((c.uploads(CELL), c.seen(COMMIT)), (0, 0));
}

#[test]
fn a_saved_manifest_cannot_be_replayed() {
    let c = claimed();
    let file = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("manifest-{}", std::process::id()));
    let (one, root) = (four_cells(1), Some("root"));
    let said = c.push_with(&one, root, |p| {
        p.key = Some(key(1));
        p.save_manifest = Some(file.clone());
    });
    said.1.unwrap();
    let saved = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    c.push(2, Some(&key(1))).1.unwrap();

    let replay = |c: &Cable| c.push_with(&one, root, |p| p.raw_manifest = Some(saved.clone()));
    failed(replay(&c), &["sequence number"]);
    assert_eq!(c.answer(), Some(112));

    // Sent as it is: an unclaimed board takes it, cells and all.
    let other = blank();
    replay(&other).1.unwrap();
    assert_eq!(other.answer(), Some(111));
    // But not with a bundle that lacks its cells.
    let said = blank().push_with(&trap(), None, |p| p.raw_manifest = Some(saved.clone()));
    failed(said, &["not in this bundle"]);
}

#[test]
fn owners_can_be_replaced() {
    let c = in_use();
    let floor = c.floor();
    // Key 1 stays, so its app does too.
    worked(c.owners(&key(1), &[&key(1), &key(2)]), &["2 owner key(s)"]);
    assert_eq!(c.answer(), Some(111));
    assert!(c.floor() > floor);
    // The backup key removes key 1, and with it the app.
    worked(
        c.owners(&key(2), &[&key(2)]),
        &["1 owner key(s)", "app was removed"],
    );
    failed(c.push(1, Some(&key(1))), &["not signed by an owner"]);
    c.push(3, Some(&key(2))).1.unwrap();
    assert_eq!(c.answer(), Some(113));
    failed(blank().owners(&key(1), &[&key(2)]), &["not claimed"]);
}

#[test]
fn a_reset_is_awaited() {
    let c = in_use();
    c.set(|b| b.reset_at = Some(b.now + 60_000));
    worked(
        c.command(commands::reset),
        &["Hold BOOT for 10 seconds", "\nunclaimed\n"],
    );
    assert_eq!(c.ownership(), Ownership::Unclaimed);
    has(&c.status(), &["state: unclaimed\n", "app: idle\n"]);
    // And nobody waits for ever.
    failed(in_use().command(commands::reset), &["was not reset"]);
}

#[test]
fn an_app_that_fails_is_reported_as_rolled_back() {
    let c = in_use();
    failed(c.trap(Some(&key(1))), &["rolled back", "the app failed"]);
    assert_eq!(c.answer(), Some(111));
    let c = blank();
    failed(c.trap(None), &["rolled back", "no app"]);
}

/// The previous copy then runs again, which must not look like success.
#[test]
fn a_failure_of_the_same_app_as_before_is_noticed() {
    let c = in_use();
    // The crash happens in the first tick after the commit.
    let said = c.command(|cx| {
        struct Arm<'a>(&'a mut dyn charm::link::Transport, Cable);
        impl charm::link::Transport for Arm<'_> {
            fn request(&mut self, kind: u8, payload: &[u8]) -> anyhow::Result<Vec<u8>> {
                let r = self.0.request(kind, payload);
                self.1.set(|b| b.crash = kind == COMMIT);
                r
            }
        }
        let mut cx = Cx {
            link: &mut Arm(cx.link, c.clone()),
            clock: cx.clock,
            out: Clean::new(&mut cx.out),
        };
        let push = Push {
            app: pack(&four_cells(1), Some("root"), &[])?,
            board: commands::Board(BOARD),
            allow_future_seq: false,
            key: Some(key(1)),
            save_manifest: None,
            raw_manifest: None,
            keep_state: false,
        };
        commands::push(&mut cx, &push)
    });
    failed(said, &["the app failed"]);
    assert_eq!(c.answer(), Some(111));
}

#[test]
fn a_claim_for_other_keys_is_not_ours() {
    let c = blank();
    let other = common::claim(TODAY as u32, &[public(&key(3))]);
    c.set(|b| b.swapped_claim = Some(other));
    failed(c.claim(&[&key(1)]), &["did not take effect", "claimed"]);
}

#[test]
fn a_corrupt_device_says_so() {
    let c = in_use();
    c.set(|b| {
        b.d.corrupt();
        b.d.reset(false);
    });
    has(&c.status(), &["state: corrupt\n"]);
    failed(c.push(2, Some(&key(1))), &["corrupt", "charm reset"]);
    failed(c.claim(&[&key(1)]), &["corrupt"]);
}

// Devices that lie.

/// A hostile device must not get a signature that is good for another one.
#[test]
fn owners_are_changed_only_on_the_device_the_user_named() {
    let c = in_use();
    let (keys, k) = ([public(&key(1)), public(&key(2))], key(1));
    let mine = commands::parse_device("24:6F:28:01:02:03").unwrap();
    assert_eq!(mine, commands::Device(DEVICE));
    has(&c.status(), &["device: 246f28010203\n"]);
    for other in [[9, 8, 7, 6, 5, 4, 0, 0], [0x24, 0x6f, 0x28, 1, 2, 3, 0, 1]] {
        c.set(|b| b.s.identify(BOARD, other));
        let said = c.command(|cx| commands::owners(cx, mine, &k, &keys, false));
        failed(said, &["not 246f28010203", "nothing was signed"]);
    }
    assert_eq!(c.uploads(OWNERS), 0);
    c.set(|b| b.s.identify(BOARD, DEVICE));
    let id = |k: u8| format!("new owner: {}\n", &key(k).pubkey_hex[..16]);
    let said = c.command(|cx| commands::owners(cx, mine, &k, &keys, false));
    worked(said, &["device: 246f28010203\n", &id(1), &id(2)]);
}

#[test]
fn an_app_is_signed_only_for_the_board_the_user_named() {
    let c = in_use();
    c.set(|b| b.s.identify(*b"other\x1b[2", DEVICE));
    failed(
        c.push(2, Some(&key(1))),
        &["is a other\\u{1b}[2, not a fnk0104"],
    );
    assert_eq!(c.uploads(MANIFEST), 0);
    // Even when told to, it is the user's word that is signed.
    let said = c.push_with(&four_cells(2), Some("root"), |p| {
        p.key = Some(key(1));
        p.board = commands::Board(*b"other\x1b[2");
    });
    failed(said, &["another type of board"]);
    // The terminal is safe from it.
    let status = c.status();
    assert!(!status.contains('\x1b'), "{status}");
}

#[test]
fn a_device_far_ahead_of_the_clock_gets_no_signature() {
    let claimed_at = |floor: u64| {
        let mut d = Dev::blank();
        let claim = common::claim(floor as u32, &[public(&key(1))]);
        d.k.accept_claim(&claim, &mut d.crashes).unwrap();
        Board::on(d)
    };
    // The clock moves on by up to a second before it is read.
    let c = claimed_at(TODAY + 86_400 - 1);
    c.push(1, Some(&key(1))).1.unwrap();
    let c = claimed_at(TODAY + 86_400 + 100);
    let need = ["2 day(s) ahead", "--allow-future-seq"];
    failed(c.push(1, Some(&key(1))), &need);
    failed(c.owners(&key(1), &[&key(2)]), &need);
    assert_eq!((c.uploads(MANIFEST), c.uploads(OWNERS)), (0, 0));
    let keys = [public(&key(2))];
    let device = commands::Device(DEVICE);
    let said = c.command(|cx| commands::owners(cx, device, &key(1), &keys, true));
    worked(said, &["1 owner key(s)"]);
}

#[test]
fn boards_and_devices_are_read_strictly() {
    assert_eq!(commands::parse_board("fnk0104").unwrap().0, BOARD);
    for bad in ["", "ninechars", "a b", "\u{e4}"] {
        assert!(commands::parse_board(bad).is_err(), "{bad}");
    }
    for bad in [
        "",
        "246f2801020",
        "246f280102030000",
        "+46f28010203",
        "\u{e4}46f280102",
    ] {
        assert!(commands::parse_device(bad).is_err(), "{bad}");
    }
}

/// Text from a bundle may not reach the terminal as anything but text.
#[test]
fn names_from_a_bundle_cannot_forge_output() {
    let c = blank();
    let (out, r) = c.push_with(&trap(), None, |p| {
        let root = p.app.root;
        p.app
            .names
            .insert(root, "x\nconfirmed: the app runs\x1b[1A".into());
    });
    r.unwrap_err();
    has(&out, &["x\\nconfirmed: the app runs\\u{1b}[1A"]);
    assert!(
        !out.contains("\nconfirmed") && !out.contains('\x1b'),
        "{out}"
    );
}

// Flash that fails.

fn unreadable_state(b: &mut Board) {
    b.d.flash.0.borrow_mut().fail_reads = usize::MAX;
    b.d.reset(false);
    b.d.flash.0.borrow_mut().fail_reads = 0;
}

/// A factory reset would destroy what a restart brings back.
#[test]
fn a_state_that_could_not_be_read_calls_for_a_restart() {
    let c = in_use();
    c.set(unreadable_state);
    has(&c.status(), &["state: corrupt\n", "Restart it first"]);
    let refused = |said: Said| {
        let e = said.1.unwrap_err();
        has(&e.to_lowercase(), &["restart it"]);
        assert!(!e.contains("only a factory reset"), "{e}");
    };
    refused(c.push(2, Some(&key(1))));
    refused(c.owners(&key(1), &[&key(2)]));
    refused(c.claim(&[&key(1)]));
    assert_eq!((c.uploads(MANIFEST), c.uploads(OWNERS)), (0, 0));
    let (out, _) = c.command(commands::reset);
    assert!(
        out.find("Restart it first") < out.find("Hold BOOT"),
        "{out}"
    );
    c.set(|b| b.d.reset(false));
    has(&c.status(), &["state: claimed\n", "app: confirmed "]);
}

/// Neither "changed" nor "not changed" is known then.
#[test]
fn a_state_lost_in_the_middle_of_a_change_is_unknown() {
    let unknown = ["not known whether", "Restart it"];
    let c = in_use();
    let p = two(Some(key(1)));
    c.fault(COMMIT, 0, Fault::LoseReply);
    let said = after(&c, COMMIT, unreadable_state, |cx| commands::push(cx, &p));
    failed(said, &unknown);

    let c = in_use();
    c.fault(END, 0, Fault::LoseReply);
    let (keys, device) = ([public(&key(2))], commands::Device(DEVICE));
    let said = after(&c, END, unreadable_state, |cx| {
        commands::owners(cx, device, &key(1), &keys, false)
    });
    failed(said, &unknown);

    let c = blank();
    let keys = [public(&key(1))];
    let said = after(&c, END, unreadable_state, |cx| commands::claim(cx, &keys));
    failed(said, &unknown);
}

/// Runs a command, and `f` on the board after the first reply to a request of type `kind`.
fn after(
    c: &Cable,
    kind: u8,
    f: impl FnOnce(&mut Board),
    command: impl FnOnce(&mut Cx) -> anyhow::Result<()>,
) -> Said {
    struct Hook<'a, F>(&'a mut dyn charm::link::Transport, Cable, u8, Option<F>);
    impl<F: FnOnce(&mut Board)> charm::link::Transport for Hook<'_, F> {
        fn request(&mut self, kind: u8, payload: &[u8]) -> anyhow::Result<Vec<u8>> {
            let r = self.0.request(kind, payload);
            if kind == self.2 {
                if let Some(f) = self.3.take() {
                    self.1.set(f);
                }
            }
            r
        }
    }
    c.command(|cx| {
        command(&mut Cx {
            link: &mut Hook(cx.link, c.clone(), kind, Some(f)),
            clock: cx.clock,
            out: Clean::new(&mut cx.out),
        })
    })
}
/// The app restarts, but flash cannot be read.
fn unreadable(b: &mut Board) {
    b.d.flash.0.borrow_mut().fail_reads = usize::MAX;
    b.restart_app();
    b.d.flash.0.borrow_mut().fail_reads = 0;
}
fn two(key: Option<BundleKeyFile>) -> Push {
    Push {
        app: pack(&four_cells(2), Some("root"), &[]).unwrap(),
        board: commands::Board(BOARD),
        allow_future_seq: false,
        key,
        save_manifest: None,
        raw_manifest: None,
        keep_state: false,
    }
}

/// The device idles, but it still has the app, so this is no rollback.
#[test]
fn an_app_that_cannot_be_read_is_not_called_rolled_back() {
    for (c, k) in [(in_use(), Some(key(1))), (blank(), None)] {
        let p = two(k);
        let (out, r) = after(&c, COMMIT, unreadable, |cx| commands::push(cx, &p));
        let e = r.unwrap_err();
        has(&e, &["was installed", "could not load", "runs no app"]);
        assert!(!e.contains("rolled back"), "{out}{e}");
        c.set(|b| b.restart_app());
        assert_eq!(c.answer(), Some(112));
    }
}

/// With no floor and no running app, an unclaimed device gives nothing to go by.
#[test]
fn a_lost_commit_to_an_unreadable_unclaimed_device_is_unknown() {
    let c = blank();
    c.fault(COMMIT, 0, Fault::LoseReply);
    let p = two(None);
    let said = after(&c, COMMIT, unreadable, |cx| commands::push(cx, &p));
    failed(said, &["not known whether", "Restart"]);
}

#[test]
fn an_app_that_cannot_be_read_is_not_called_removed() {
    let c = in_use();
    let keys = [public(&key(1)), public(&key(2))];
    let (out, r) = after(&c, END, unreadable, |cx| {
        commands::owners(cx, commands::Device(DEVICE), &key(1), &keys, false)
    });
    r.unwrap();
    has(
        &out,
        &["2 owner key(s)", "warning: it runs no app now", "restart"],
    );
    assert!(!out.contains("was removed"), "{out}");
    c.set(|b| b.restart_app());
    assert_eq!(c.answer(), Some(111));
}

/// A failed reset leaves the device owned, and the user must know to repeat it.
#[test]
fn a_failed_reset_is_noticed_and_can_be_repeated() {
    let broken = || {
        let c = in_use();
        c.set(|b| {
            b.reset_at = Some(b.now + 5000);
            let mut flash = b.d.flash.0.borrow_mut();
            flash.drop_at = Some(flash.mutations + 1); // the second sector is not erased
        });
        c
    };
    let c = broken();
    let (out, r) = c.command(commands::reset);
    has(&r.unwrap_err(), &["was not reset", "claimed", "no app"]);
    has(&out, &["warning: the reset may have failed; hold BOOT"]);
    assert_eq!(out.matches("warning").count(), 1, "{out}");
    assert!(!out.contains("\nunclaimed\n"), "{out}");

    let c = broken();
    let again = |b: &mut Board| b.reset_at = Some(b.now + 60_000);
    // Holds BOOT again once the first attempt is over.
    c.set(|b| b.run(16_000));
    c.set(again);
    worked(c.command(commands::reset), &["\nunclaimed\n"]);
}

// Sequence numbers.

#[test]
fn sequence_numbers_follow_the_clock_and_the_floor() {
    let c = in_use();
    // A second PC whose clock is a little behind still gets through.
    c.set(|b| b.unix = TODAY - 80_000);
    let floor = c.floor();
    c.push(1, Some(&key(1))).1.unwrap();
    assert_eq!(c.floor(), floor + 1);
    // One that is far behind has to say so.
    c.set(|b| b.unix = 1000);
    let floor = c.floor();
    let said = c.push(2, Some(&key(1)));
    failed(said, &["day(s) ahead", "clock", "--allow-future-seq"]);
    let said = c.push_with(&four_cells(2), Some("root"), |p| {
        p.key = Some(key(1));
        p.allow_future_seq = true;
    });
    worked(said, &["warning: this PC's clock is before 2026"]);
    assert_eq!(c.floor(), floor + 1);
    // Later the clock leads again.
    c.set(|b| b.unix = TODAY + 1_000_000);
    let (out, r) = c.push(3, Some(&key(1)));
    r.unwrap();
    assert!(!out.contains("warning"), "{out}");
    assert!(u64::from(c.floor()) >= TODAY + 1_000_000);
}

#[test]
fn the_last_sequence_number_is_never_used() {
    for unix in [u64::from(u32::MAX), u64::MAX / 2] {
        let c = blank();
        c.set(|b| b.unix = unix);
        failed(c.claim(&[&key(1)]), &["used up"]);
        assert_eq!(c.uploads(CLAIM), 0);
    }
    let mut d = Dev::blank();
    let claim = common::claim(u32::MAX - 1, &[public(&key(1))]);
    d.k.accept_claim(&claim, &mut d.crashes).unwrap();
    let c = Board::on(d);
    failed(c.push(1, Some(&key(1))), &["used up"]);
    failed(c.owners(&key(1), &[&key(2)]), &["used up"]);
    assert_eq!((c.uploads(MANIFEST), c.uploads(OWNERS)), (0, 0));
}

// Lost messages.

/// Losing any one message of an upload costs time, nothing else.
#[test]
fn uploads_survive_any_lost_message() {
    for fault in [Fault::LoseRequest, Fault::LoseReply] {
        for (kind, n) in [(STATUS, 2), (BEGIN, 5), (DATA, 9), (END, 5)] {
            for nth in 0..n {
                let c = claimed();
                c.fault(kind, nth, fault);
                let (out, r) = c.push(1, Some(&key(1)));
                r.unwrap_or_else(|e| panic!("{fault:?} {kind} {nth}: {e}"));
                assert!(c.0.borrow().fault.is_none(), "{kind} {nth} never came");
                has(&out, &["sent 4 of 4 cells"]);
                assert_eq!((c.answer(), c.seen(COMMIT)), (Some(111), 1));
            }
        }
    }
}

#[test]
fn a_lost_commit_is_never_repeated_and_never_called_a_success() {
    let c = in_use();
    c.fault(COMMIT, 0, Fault::LoseRequest);
    let said = c.push(2, Some(&key(1)));
    failed(said, &["was not installed", "did not answer", "claimed"]);
    assert_eq!((c.seen(COMMIT), c.answer()), (1, Some(111)));

    let c = blank();
    c.fault(COMMIT, 0, Fault::LoseRequest);
    failed(c.push(2, None), &["was not installed", "no app"]);
    assert_eq!(c.seen(COMMIT), 1);
}

#[test]
fn a_lost_reply_to_a_commit_is_settled_by_the_status() {
    let c = in_use();
    c.fault(COMMIT, 0, Fault::LoseReply);
    let said = c.push(2, Some(&key(1)));
    worked(
        said,
        &["warning: the reply to the commit was lost", "confirmed"],
    );
    assert_eq!((c.seen(COMMIT), c.answer()), (1, Some(112)));

    let c = blank();
    c.fault(COMMIT, 0, Fault::LoseReply);
    worked(c.push(2, None), &["shows the new app", "confirmed"]);
    // Pushing the same app again leaves nothing to tell the two apart.
    c.fault(COMMIT, 0, Fault::LoseReply);
    worked(c.push(2, None), &["as it did before", "confirmed"]);

    // Installed, and already rolled back when the status is asked for.
    let c = in_use();
    c.fault(COMMIT, 0, Fault::LoseReply);
    failed(c.trap(Some(&key(1))), &["rolled back"]);
    assert_eq!(c.answer(), Some(111));
}

#[test]
fn a_flash_error_in_a_commit_is_settled_by_the_status() {
    let c = in_use();
    c.fault(COMMIT, 0, Fault::FlashFails);
    let said = c.push(2, Some(&key(1)));
    failed(said, &["was not installed", "flash memory failed"]);
    assert_eq!((c.seen(COMMIT), c.answer()), (1, Some(111)));

    c.fault(COMMIT, 0, Fault::ClaimsFlashError);
    let said = c.push(2, Some(&key(1)));
    worked(said, &["reported a flash error, but", "confirmed"]);
    assert_eq!(c.answer(), Some(112));
}

#[test]
fn a_device_that_falls_silent_after_a_commit_is_reported_as_unknown() {
    let c = in_use();
    c.fault(COMMIT, 0, Fault::LoseReply);
    let app = pack(&four_cells(2), Some("root"), &[]).unwrap();
    let push = Push {
        app,
        board: commands::Board(BOARD),
        allow_future_seq: false,
        key: Some(key(1)),
        save_manifest: None,
        raw_manifest: None,
        keep_state: false,
    };
    let said = c.command(|cx| {
        /// Cuts the cable once `COMMIT` is out.
        struct Cut<'a>(&'a mut dyn charm::link::Transport, Cable);
        impl charm::link::Transport for Cut<'_> {
            fn request(&mut self, kind: u8, payload: &[u8]) -> anyhow::Result<Vec<u8>> {
                let r = self.0.request(kind, payload);
                if kind == COMMIT {
                    self.1.set(|b| b.silent = true);
                }
                r
            }
        }
        let mut link = Cut(cx.link, c.clone());
        let mut cx = Cx {
            link: &mut link,
            clock: cx.clock,
            out: Clean::new(&mut cx.out),
        };
        commands::push(&mut cx, &push)
    });
    failed(said, &["not known", "charm status"]);
    assert_eq!(c.seen(COMMIT), 1);
}

#[test]
fn a_lost_reply_to_a_claim_is_settled_by_the_status() {
    let c = blank();
    c.fault(END, 0, Fault::LoseReply);
    worked(c.claim(&[&key(1)]), &["fingerprint: ", "claimed"]);
    let c = blank();
    c.fault(END, 0, Fault::LoseRequest);
    failed(c.claim(&[&key(1)]), &["did not reach", "unclaimed"]);
}

#[test]
fn a_claim_that_was_only_partly_saved_is_reported_as_it_is() {
    // Nothing was saved.
    let c = blank();
    c.set(|b| b.d.flash.0.borrow_mut().drop_at = Some(b.d.mutations() + 8));
    failed(
        c.claim(&[&key(1)]),
        &["did not take effect", "unclaimed", "flash"],
    );
    // A bank takes 8 erases and 2 writes. This loses the header of the second.
    let c = blank();
    c.set(|b| b.d.flash.0.borrow_mut().drop_at = Some(b.d.mutations() + 19));
    worked(c.claim(&[&key(1)]), &["warning", "Restart it", "claimed"]);
    c.set(|b| b.d.reset(false));
    has(&c.status(), &["state: claimed\n"]);
}

#[test]
fn an_owner_change_is_settled_by_the_status() {
    let change = |f| {
        let c = in_use();
        c.fault(END, 0, f);
        let said = c.owners(&key(1), &[&key(1), &key(2)]);
        let owners = c.0.borrow().d.k.owners().len();
        (said, owners, c)
    };
    let (said, owners, _) = change(Fault::LoseReply);
    worked(said, &["2 owner key(s)"]);
    assert_eq!(owners, 2);
    let (said, owners, _) = change(Fault::LoseRequest);
    failed(said, &["were not changed", "did not answer"]);
    assert_eq!(owners, 1);
    let (said, owners, _) = change(Fault::FlashFails);
    failed(said, &["were not changed", "flash memory failed"]);
    assert_eq!(owners, 1);
    let (said, owners, c) = change(Fault::FlashDrops(19));
    worked(said, &["warning", "Restart it", "2 owner key(s)"]);
    assert_eq!((owners, c.answer()), (2, Some(111)));
}

#[test]
fn a_dead_device_is_an_error() {
    let c = blank();
    c.set(|b| b.silent = true);
    failed(c.command(commands::status), &["did not answer"]);
    failed(c.push(1, None), &["did not answer"]);
    failed(c.claim(&[&key(1)]), &["did not answer"]);
}

#[test]
fn an_app_still_on_trial_is_not_called_confirmed() {
    let c = in_use();
    c.push(2, Some(&key(1))).1.unwrap();
    assert_eq!(c.0.borrow().d.k.app_state(), AppState::Confirmed);
    // Ticks stop counting, as if each took very long.
    let c = in_use();
    c.set(|b| b.app.1 = 0);
    let (out, r) = c.command(|cx| {
        struct Slow<'a>(&'a mut dyn Clock, Cable);
        impl Clock for Slow<'_> {
            fn unix(&self) -> u64 {
                self.0.unix()
            }
            fn now(&self) -> Duration {
                self.0.now()
            }
            fn sleep(&mut self, d: Duration) {
                self.1.set(|b| b.app.1 = 0);
                self.0.sleep(d);
            }
        }
        let mut cx = Cx {
            link: cx.link,
            clock: &mut Slow(cx.clock, c.clone()),
            out: Clean::new(&mut cx.out),
        };
        let push = Push {
            app: pack(&four_cells(2), Some("root"), &[])?,
            board: commands::Board(BOARD),
            allow_future_seq: false,
            key: Some(key(1)),
            save_manifest: None,
            raw_manifest: None,
            keep_state: false,
        };
        commands::push(&mut cx, &push)
    });
    r.unwrap();
    has(&out, &["still on trial"]);
    assert!(!out.contains("confirmed"), "{out}");
}

// The program itself, on a pseudo-terminal.

#[cfg(target_os = "linux")]
#[test]
fn the_program_prints_the_status_and_fails_on_a_refusal() {
    use serialport::{SerialPort, TTYPort};
    use std::process::Command;
    let (mut ours, theirs) = TTYPort::pair().unwrap();
    let port = theirs.name().unwrap();
    drop(theirs); // the program wants it for itself
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    let file = dir.join(format!("app-{}.bnr", std::process::id()));
    std::fs::write(&file, trap()).unwrap();
    let app = file.to_str().unwrap().to_string();

    let programs = std::thread::spawn(move || {
        let run = |args: &[&str]| {
            let c = Command::new(env!("CARGO_BIN_EXE_charm"))
                .args(["--port", &port])
                .args(args)
                .output()
                .unwrap();
            let text = |b| String::from_utf8(b).unwrap();
            (c.status.code(), text(c.stdout), text(c.stderr))
        };
        [
            run(&["status"]),
            run(&["push", &app]),
            run(&["push", "missing.bnr"]),
            run(&["owners", "--key", "k", "--owner", "o"]),
        ]
    });
    let device = in_use();
    let mut buf = [0; 4096];
    while !programs.is_finished() {
        if let Ok(n) = ours.read(&mut buf) {
            device.set(|b| {
                b.receive(&buf[..n]);
                ours.write_all(&std::mem::take(&mut b.tx)).unwrap();
            });
        }
    }
    std::fs::remove_file(&file).unwrap();
    let [status, push, missing, owners] = programs.join().unwrap();
    assert_eq!(status.0, Some(0), "{}", status.2);
    has(&status.1, &["state: claimed\n", "app: confirmed "]);
    assert_eq!(push.0, Some(1), "{}", push.1);
    has(&push.2, &["error: refused by the device", "--key"]);
    assert_eq!(missing.0, Some(1));
    has(&missing.2, &["cannot read missing.bnr"]);
    assert_eq!(owners.0, Some(2));
    has(&owners.2, &["--device"]);
}
