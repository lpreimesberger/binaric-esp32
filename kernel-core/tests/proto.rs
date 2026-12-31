mod common;
use common::*;
use kernel_core::kernel::{AppState, Ownership};
use kernel_core::manifest::{MAX_CELL_LEN, MAX_MANIFEST};
use kernel_core::owners::{Claim, MAX_CHANGE, MAX_CLAIM};
use kernel_core::proto::*;
use kernel_core::sig::key_id;
use kernel_core::{hash, Error};
use std::sync::Mutex;

// Frames.

fn frame(kind: u8, id: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0; MAX_FRAME];
    let n = encode_frame(&mut out, kind, id, payload).unwrap();
    out.truncate(n);
    out
}

type Frame = (u8, u8, Vec<u8>);

fn feed(d: &mut Decoder, bytes: &[u8]) -> Vec<Frame> {
    let mut got = vec![];
    for b in bytes {
        if let Some((kind, id, len)) = d.push(*b) {
            assert_eq!(d.payload().len(), len);
            got.push((kind, id, d.payload().to_vec()));
        }
    }
    got
}

fn random(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

#[test]
fn a_frame_has_the_layout_of_the_spec() {
    let f = frame(3, 7, b"abc");
    assert_eq!(f[..9], [0xB1, 0x4E, 3, 7, 3, 0, b'a', b'b', b'c']);
    assert_eq!(f[9..], hash(&f[2..9])[..4]);
}

#[test]
fn frames_of_every_length_round_trip() {
    let mut d = Decoder::new();
    let payload: Vec<u8> = (0..MAX_PAYLOAD).map(|i| (i * 7) as u8).collect();
    for n in 0..=MAX_PAYLOAD {
        let id = n as u8;
        assert_eq!(
            feed(&mut d, &frame(3, id, &payload[..n])),
            [(3, id, payload[..n].to_vec())]
        );
    }
}

#[test]
fn a_frame_must_fit() {
    let mut out = [0; MAX_FRAME];
    let long = [0; MAX_PAYLOAD + 1];
    assert_eq!(encode_frame(&mut out, 1, 1, &long), Err(Error::BadRequest));
    assert_eq!(
        encode_frame(&mut out[..12], 1, 1, b"abc"),
        Err(Error::BadRequest)
    );
    assert_eq!(encode_frame(&mut out[..13], 1, 1, b"abc"), Ok(13));
}

#[test]
fn noise_between_frames_is_skipped() {
    let mut d = Decoder::new();
    let mut s = b"boot: 25 \xC2\xB1N ok\r\n\xB1\xB1".to_vec(); // even a real "±N"
    s.extend(frame(1, 1, b""));
    s.extend(b"tick\xB1");
    s.extend(frame(2, 2, b"two"));
    let mut bad = frame(3, 3, b"three");
    bad[8] ^= 1;
    s.extend(bad);
    s.extend(frame(4, 4, b"four"));
    let want = [
        (1, 1, vec![]),
        (2, 2, b"two".to_vec()),
        (4, 4, b"four".to_vec()),
    ];
    assert_eq!(feed(&mut d, &s), want);
}

#[test]
fn every_single_bit_error_is_caught_and_the_next_frame_survives() {
    let good = frame(3, 9, b"payload");
    for bit in 0..good.len() * 8 {
        let mut d = Decoder::new();
        let mut s = good.clone();
        s[bit / 8] ^= 1 << (bit % 8);
        // Enough traffic to finish whatever length the damaged header claims.
        for _ in 0..200 {
            s.extend(frame(1, 1, b""));
        }
        let got = feed(&mut d, &s);
        assert!(got.iter().all(|f| *f == (1, 1, vec![])), "bit {bit}");
        assert!(got.len() >= 90, "bit {bit}: {}", got.len());
    }
}

/// A sender that dies in the middle of a frame must not cost the next one its request.
#[test]
fn a_frame_inside_an_abandoned_one_is_found_by_giving_up() {
    let mut d = Decoder::new();
    assert_eq!(d.give_up(), None);
    assert_eq!(feed(&mut d, &frame(3, 1, &[5; 900])[..300]), []);
    assert_eq!(feed(&mut d, &frame(1, 2, b"")), []);
    assert_eq!(feed(&mut d, &frame(5, 3, b"")), []);
    assert_eq!(d.give_up(), Some((1, 2, 0)));
    assert_eq!(d.give_up(), Some((5, 3, 0)));
    assert_eq!(d.give_up(), None);
    assert_eq!(feed(&mut d, &frame(1, 4, b"x")), [(1, 4, b"x".to_vec())]);
}

#[test]
fn find_frame_reports_what_is_log_text() {
    let mut s = b"log\n".to_vec();
    s.extend(frame(1, 1, b"ab"));
    s.extend(b"more");
    assert_eq!(find_frame(&s), (4, Some(12)));
    assert_eq!(find_frame(&s[..10]), (4, None));
    assert_eq!(find_frame(b"log\n"), (4, None));
    assert_eq!(find_frame(b"log\xB1"), (3, None));
    assert_eq!(find_frame(b""), (0, None));
}

// The session.

/// A device and its session, spoken to in payloads.
struct Rig {
    d: Dev,
    s: Box<Session>,
    now: u64,
    action: Action,
}

impl Rig {
    fn on(d: Dev) -> Self {
        let mut s = Box::new(Session::new());
        s.identify(BOARD, DEVICE);
        Self {
            d,
            s,
            now: 1_000_000,
            action: Action::None,
        }
    }
    fn blank() -> Self {
        Self::on(Dev::blank())
    }
    fn ask(&mut self, kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut reply = [0xEE; MAX_PAYLOAD];
        let (n, action) = self.s.handle(
            &mut self.d.k,
            &mut self.d.crashes,
            kind,
            payload,
            self.now,
            &mut reply,
        );
        self.action = action;
        reply[..n].to_vec()
    }
    fn begin(&mut self, kind: u8, total: u32, hash: [u8; 32]) -> Vec<u8> {
        self.ask(BEGIN, &begin(kind, total, &hash))
    }
    fn data(&mut self, at: u32, bytes: &[u8]) -> Vec<u8> {
        self.ask(DATA, &data(at, bytes))
    }
    /// Everything but `END`.
    fn send(&mut self, kind: u8, bytes: &[u8]) {
        assert_eq!(self.begin(kind, bytes.len() as u32, hash(bytes)), OK);
        for (i, part) in bytes.chunks(MAX_DATA).enumerate() {
            assert_eq!(self.data((i * MAX_DATA) as u32, part), OK);
        }
    }
    fn upload(&mut self, kind: u8, bytes: &[u8]) -> Vec<u8> {
        self.send(kind, bytes);
        self.ask(END, b"")
    }
    fn status(&mut self) -> Status {
        let r = self.ask(STATUS, b"");
        assert_eq!((r[0], &self.action), (0, &Action::None));
        Status::decode(&r[1..]).unwrap()
    }
    fn waiting() -> Self {
        let mut r = Self::blank();
        assert_eq!(
            r.upload(CLAIM, &claim(10, &[alice().pk])),
            [Error::AwaitingPresence as u8]
        );
        r
    }
    /// What the run loop does when the button is pressed.
    fn press(&mut self) -> bool {
        let Some(bytes) = self.s.claim_bytes(self.now) else {
            return false;
        };
        let r = self.d.k.accept_claim(bytes, &mut self.d.crashes);
        self.s.finish_claim(r.is_ok(), self.now);
        r.is_ok()
    }
}

const OK: [u8; 1] = [0];
const SILENT: [u8; 0] = [];

fn begin(kind: u8, total: u32, hash: &[u8; 32]) -> Vec<u8> {
    begin_payload(kind, total, hash).to_vec()
}
fn data(at: u32, bytes: &[u8]) -> Vec<u8> {
    [&at.to_le_bytes(), bytes].concat()
}

fn no(e: Error) -> [u8; 1] {
    [e as u8]
}

/// The device keeps both of these in statics.
#[test]
fn sessions_and_decoders_can_be_statics() {
    static S: Mutex<Session> = Mutex::new(Session::new());
    static D: Mutex<Decoder> = Mutex::new(Decoder::new());
    assert!(S.lock().unwrap().claim_bytes(0).is_none());
    assert_eq!(D.lock().unwrap().push(1), None);
}

#[test]
fn an_app_goes_through_the_protocol() {
    let mut r = Rig::blank();
    let c = counter(7);
    assert_eq!(
        r.upload(MANIFEST, &c.manifest(None, 1)),
        [0, 0b11, 0, 0, 0, 0, 0, 0, 0]
    );
    for (_, b) in &c.cells {
        assert_eq!(r.ask(COMMIT, b""), no(Error::MissingCells));
        assert_eq!(r.action, Action::None);
        assert_eq!(r.upload(CELL, b), OK);
    }
    assert_eq!(r.ask(COMMIT, b""), SILENT);
    assert_eq!(r.action, Action::Commit);
    r.d.commit().unwrap();
    assert_eq!(r.d.answer(), Some(7));
    // Nothing is missing the second time.
    assert_eq!(r.upload(MANIFEST, &c.manifest(None, 2)), [0; 9]);
}

/// Acting on a commit stops the running app, so one that must fail may not get that far.
#[test]
fn a_hopeless_commit_never_reaches_the_run_loop() {
    let mut r = Rig::on(Dev::running(1, 20));
    let c = counter(2);
    for _ in 0..2 {
        assert_eq!(r.ask(COMMIT, b""), no(Error::NothingPending));
        assert_eq!(r.action, Action::None);
        let refused = r.upload(MANIFEST, &c.manifest(None, 21));
        assert_eq!(refused, no(Error::Unsigned));
    }
    // A commit uses the manifest up, whatever comes of it.
    r.upload(MANIFEST, &counter(1).manifest(Some(alice()), 21));
    assert_eq!(r.ask(COMMIT, b""), SILENT);
    assert_eq!(r.ask(COMMIT, b""), no(Error::NothingPending));
}

#[test]
fn a_commit_may_ask_to_keep_the_state() {
    let mut r = Rig::on(Dev::running(1, 20));
    r.upload(MANIFEST, &counter(1).manifest(Some(alice()), 21));
    for wrong in [&[0][..], &[2], &[1, 1]] {
        assert_eq!(r.ask(COMMIT, wrong), no(Error::BadRequest));
    }
    assert_eq!(r.ask(COMMIT, KEEP_STATE), SILENT);
    assert_eq!(r.action, Action::Commit);
}

#[test]
fn a_refused_manifest_keeps_the_pending_one() {
    let mut r = Rig::on(Dev::running(1, 20));
    r.upload(MANIFEST, &counter(1).manifest(Some(alice()), 21));
    r.upload(MANIFEST, &counter(2).manifest(None, 22));
    assert_eq!(r.ask(COMMIT, b""), SILENT);
    assert_eq!(r.action, Action::Commit);
}

#[test]
fn kernel_refusals_reach_the_sender() {
    let mut r = Rig::on(Dev::running(1, 20));
    let c = counter(2);
    for (m, e) in [
        (c.manifest(None, 21), Error::Unsigned),
        (c.manifest(Some(stranger()), 21), Error::UnknownKey),
        (c.manifest(Some(alice()), 20), Error::Replay),
    ] {
        assert_eq!(r.upload(MANIFEST, &m), no(e));
    }
    assert_eq!(r.upload(CELL, &c.cells[0].1), no(Error::NothingPending));
    let k = claim(1, &[bob().pk]);
    assert_eq!(r.upload(CLAIM, &k), no(Error::AlreadyClaimed));
    assert_eq!(r.action, Action::None);
    assert!(r.s.claim_bytes(r.now).is_none());
    assert_eq!(r.status().claim, ClaimProgress::None);
}

#[test]
fn begin_checks_the_limit_of_each_kind() {
    let mut r = Rig::blank();
    for (kind, limit) in [
        (MANIFEST, MAX_MANIFEST as u32),
        (CELL, MAX_CELL_LEN),
        (CLAIM, MAX_CLAIM as u32),
        (OWNERS, MAX_CHANGE as u32),
    ] {
        assert_eq!(r.begin(kind, limit, [0; 32]), OK, "{kind}");
        for total in [0, limit + 1, 0x8000_0000, u32::MAX] {
            assert_eq!(r.begin(kind, total, [0; 32]), no(Error::BadRequest));
            assert_eq!(r.data(0, b"x"), no(Error::BadRequest), "{kind} {total}");
        }
    }
    for kind in [0, 5, 255] {
        assert_eq!(r.begin(kind, 1, [0; 32]), no(Error::BadRequest));
    }
}

#[test]
fn the_largest_upload_arrives_whole() {
    let mut r = Rig::blank();
    let b = vec![7; MAX_CELL_LEN as usize];
    r.upload(MANIFEST, &manifest(None, 1, BOARD, &[entry(1, &b)]));
    assert_eq!(r.upload(CELL, &b), OK);
}

#[test]
fn data_must_come_in_order_and_fit() {
    let whole = vec![3; 3000];
    let sum = hash(&whole);
    let bad: [(&str, u32, usize); 8] = [
        ("gap", 1025, 100),
        ("overlap", 1023, 100),
        ("repeat", 0, 1024),
        ("huge offset", u32::MAX, 100),
        ("wrapping offset", u32::MAX - 99, 100),
        ("empty", 1024, 0),
        ("too long", 1024, 1025),
        ("longest payload", 1024, MAX_PAYLOAD - 4),
    ];
    for (what, at, len) in bad {
        let mut r = Rig::blank();
        r.begin(CELL, 3000, sum);
        assert_eq!(r.data(0, &whole[..1024]), OK);
        assert_eq!(r.data(at, &whole[..len]), no(Error::BadRequest), "{what}");
        // The upload is gone, so nothing can follow it.
        assert_eq!(r.data(1024, &whole[..100]), no(Error::BadRequest), "{what}");
        assert_eq!(r.ask(END, b""), no(Error::BadRequest), "{what}");
    }
    let mut r = Rig::blank();
    r.begin(CELL, 1500, sum);
    assert_eq!(r.data(0, &whole[..1024]), OK);
    assert_eq!(
        r.data(1024, &whole[..477]),
        no(Error::BadRequest),
        "overrun"
    );
}

#[test]
fn an_upload_must_be_complete_and_match_its_hash() {
    let mut r = Rig::blank();
    let m = counter(1).manifest(None, 1);
    r.begin(MANIFEST, m.len() as u32, hash(&m));
    r.data(0, &m[..100]);
    assert_eq!(r.ask(END, b""), no(Error::BadRequest));

    r.begin(MANIFEST, m.len() as u32, hash(b"other"));
    r.data(0, &m);
    assert_eq!(r.ask(END, b""), no(Error::HashMismatch));
    assert_eq!(r.ask(COMMIT, b""), no(Error::NothingPending));

    assert_eq!(r.ask(END, b""), no(Error::BadRequest));
}

#[test]
fn malformed_requests_are_refused() {
    let mut r = Rig::blank();
    let long = [0; MAX_PAYLOAD];
    for kind in 0..=255 {
        for n in [1, 3, 4, 36, 38, MAX_PAYLOAD] {
            let got = r.ask(kind, &long[..n]);
            assert_eq!(got, no(Error::BadRequest), "{kind} {n}");
        }
        if !(STATUS..=COMMIT).contains(&kind) {
            assert_eq!(r.ask(kind, b""), no(Error::BadRequest), "{kind}");
        }
    }
}

#[test]
fn an_idle_upload_is_dropped_after_five_seconds() {
    let b = [1; 100];
    for (gap, want) in [(4999, 0), (5000, Error::BadRequest as u8)] {
        let mut r = Rig::blank();
        r.begin(CELL, 100, hash(&b));
        r.now += gap;
        assert_eq!(r.data(0, &b[..50]), [want], "after begin");

        r.begin(CELL, 100, hash(&b));
        r.now += 4000;
        r.data(0, &b[..50]);
        r.now += gap;
        assert_eq!(r.data(50, &b[50..]), [want], "after data");
    }
    // Asking for the status does not keep it alive.
    let mut r = Rig::blank();
    r.begin(CELL, 100, hash(&b));
    r.now += 3000;
    r.status();
    r.now += 3000;
    assert_eq!(r.data(0, &b), no(Error::BadRequest));
}

// Claims.

#[test]
fn a_claim_waits_for_the_button() {
    let mut r = Rig::blank();
    let c = claim(10, &[alice().pk, bob().pk]);
    assert_eq!(r.upload(CLAIM, &c), no(Error::AwaitingPresence));
    let fp = Claim::parse(&c).unwrap().fingerprint();
    assert_eq!(r.action, Action::ClaimRequested(fp));
    assert_eq!(r.s.claim_bytes(r.now), Some(&c[..]));
    let s = r.status();
    assert_eq!(
        (s.ownership, s.claim),
        (Ownership::Unclaimed, ClaimProgress::Waiting)
    );
    r.now += 29_999;
    assert!(r.press());
    let s = r.status();
    assert_eq!(
        (s.ownership, s.claim, s.seq_floor),
        (Ownership::Claimed, ClaimProgress::Accepted, 10)
    );
    assert_eq!(s.owners(), [alice(), bob()].map(|k| key_id(&k.pk)));
    assert!(r.s.claim_bytes(r.now).is_none());
}

#[test]
fn a_claim_times_out_after_thirty_seconds() {
    let mut r = Rig::waiting();
    r.now += 30_000;
    assert!(!r.press()); // even if nobody asked in the meantime
    assert_eq!(r.status().claim, ClaimProgress::TimedOut);
    assert_eq!(r.d.k.ownership(), Ownership::Unclaimed);
    // It can be tried again.
    r.now += 3000;
    let again = r.upload(CLAIM, &claim(10, &[bob().pk]));
    assert_eq!(again, no(Error::AwaitingPresence));
    assert!(r.press());
}

/// Or an attacker's claim could appear just as the user presses the button.
#[test]
fn no_claim_follows_right_after_one_that_ended() {
    type End = fn(&mut Rig);
    let ends: [(&str, End); 3] = [
        ("timeout", |r| r.now += 30_000),
        ("failure", |r| {
            r.d.flash.0.borrow_mut().fail_next = true;
            assert!(!r.press());
        }),
        ("reset", |r| {
            r.d.k.factory_reset(&mut r.d.crashes).unwrap();
            r.s.reset(r.now);
        }),
    ];
    let next = claim(10, &[stranger().pk]);
    for (what, end) in ends {
        let mut r = Rig::waiting();
        end(&mut r);
        r.s.claim_bytes(r.now); // the run loop notices
        assert_eq!(r.upload(CLAIM, &next), no(Error::TooSoon), "{what}");
        assert_eq!(r.action, Action::None);
        r.now += 2999;
        assert_eq!(r.upload(CLAIM, &next), no(Error::TooSoon), "{what}");
        assert!(r.s.claim_bytes(r.now).is_none());
        r.now += 1;
        assert_eq!(r.upload(CLAIM, &next), no(Error::AwaitingPresence));
    }
    // Counted from when the prompt can have left the screen.
    let mut r = Rig::waiting();
    r.now += 60_000;
    assert_eq!(r.upload(CLAIM, &next), no(Error::TooSoon));
}

#[test]
fn a_press_counts_only_for_a_prompt_that_was_shown() {
    let mut r = Rig::blank();
    r.s.prompt_shown(r.now);
    let c = claim(10, &[alice().pk]);
    r.upload(CLAIM, &c);
    assert_eq!(r.s.prompt_since(r.now), None);
    r.now += 500;
    r.s.prompt_shown(r.now);
    let shown = r.now;
    r.now += 500;
    r.s.prompt_shown(r.now); // drawing it again changes nothing
    assert_eq!(r.s.prompt_since(r.now), Some(shown));
    r.now += 29_000;
    assert_eq!(r.s.prompt_since(r.now), None);
    // The next claim has a prompt of its own.
    r.now += 3000;
    r.upload(CLAIM, &c);
    assert!(r.s.claim_bytes(r.now).is_some());
    assert_eq!(r.s.prompt_since(r.now), None);
}

/// What is accepted must be what the screen shows.
#[test]
fn nothing_but_status_works_while_a_claim_waits() {
    let mut r = Rig::waiting();
    let shown = r.s.claim_bytes(r.now).unwrap().to_vec();
    let other = claim(10, &[stranger().pk]);
    for _ in 0..3 {
        r.now += 4000;
        for (kind, payload) in [
            (BEGIN, begin(CLAIM, other.len() as u32, &hash(&other))),
            (BEGIN, begin(CELL, 9, &[0; 32])),
            (DATA, data(0, &other[..1024])),
            (END, vec![]),
            (COMMIT, vec![]),
            (77, vec![]),
        ] {
            assert_eq!(r.ask(kind, &payload), no(Error::AwaitingPresence));
            assert_eq!(r.action, Action::None);
        }
        assert_eq!(r.status().claim, ClaimProgress::Waiting);
        assert_eq!(r.s.claim_bytes(r.now), Some(&shown[..]));
    }
    // None of that bought it more time.
    r.now += 18_000;
    assert!(!r.press());
}

#[test]
fn a_claim_that_could_not_be_saved_is_not_accepted() {
    let mut r = Rig::waiting();
    r.d.flash.0.borrow_mut().fail_next = true;
    assert!(!r.press());
    let s = r.status();
    assert_eq!(
        (s.claim, s.ownership, s.last_error),
        (
            ClaimProgress::None,
            Ownership::Unclaimed,
            Some(Error::Flash)
        )
    );
}

#[test]
fn an_accepted_claim_drops_what_was_pending() {
    let mut r = Rig::blank();
    r.upload(MANIFEST, &counter(1).manifest(None, 1));
    r.upload(CLAIM, &claim(10, &[alice().pk]));
    assert!(r.press());
    assert_eq!(r.ask(COMMIT, b""), no(Error::NothingPending));
    assert_eq!(r.ask(END, b""), no(Error::BadRequest));
    assert_eq!(r.data(0, b"x"), no(Error::BadRequest));
}

// Owner changes and resets.

#[test]
fn an_owner_change_drops_what_was_pending() {
    let mut r = Rig::on(Dev::running(1, 20));
    r.upload(MANIFEST, &counter(1).manifest(Some(alice()), 21));
    let refused = change(stranger(), DEVICE, 22, &[bob().pk]);
    assert_eq!(r.upload(OWNERS, &refused), no(Error::UnknownKey));
    assert_eq!(r.action, Action::None);
    let c = change(alice(), DEVICE, 22, &[bob().pk]);
    assert_eq!(r.upload(OWNERS, &c), OK);
    assert_eq!(r.action, Action::OwnersChanged);
    assert_eq!(r.ask(COMMIT, b""), no(Error::NothingPending));
    assert_eq!(r.data(0, b"x"), no(Error::BadRequest));
}

/// An app that crashed too often leaves the device idle. When its owner goes, so does the count,
/// or the next boot would hold it against whatever runs then.
#[test]
fn an_owner_change_reaches_the_crash_counter() {
    let mut r = Rig::on(Dev::running(1, 20));
    r.d.crashes = 2;
    let keep = change(alice(), DEVICE, 21, &[alice().pk, bob().pk]);
    assert_eq!(r.upload(OWNERS, &keep), OK);
    assert_eq!(r.d.crashes, 2);
    let drop = change(alice(), DEVICE, 22, &[bob().pk]);
    assert_eq!(r.upload(OWNERS, &drop), OK);
    assert_eq!(r.d.crashes, 0);
}

/// The kernel may hold the new owners or have dropped the app, so the run loop must look again.
#[test]
fn a_flash_error_in_an_owner_change_still_restarts_the_app() {
    let mut r = Rig::on(Dev::running(1, 20));
    r.send(OWNERS, &change(alice(), DEVICE, 22, &[bob().pk]));
    r.d.flash.0.borrow_mut().fail_next = true;
    assert_eq!(r.ask(END, b""), no(Error::Flash));
    assert_eq!(r.action, Action::OwnersChanged);
}

#[test]
fn a_factory_reset_drops_uploads_and_claims() {
    let mut r = Rig::blank();
    r.upload(MANIFEST, &counter(1).manifest(None, 1));
    r.begin(CELL, 4, hash(b"abcd"));
    r.d.k.factory_reset(&mut r.d.crashes).unwrap();
    r.s.reset(r.now);
    assert_eq!(r.data(0, b"abcd"), no(Error::BadRequest));
    assert_eq!(r.ask(COMMIT, b""), no(Error::NothingPending));

    let mut r = Rig::waiting();
    r.d.k.factory_reset(&mut r.d.crashes).unwrap();
    r.s.reset(r.now);
    assert!(!r.press());
    let s = r.status();
    assert_eq!(
        (s.claim, s.ownership),
        (ClaimProgress::None, Ownership::Unclaimed)
    );
    assert_eq!((s.board, s.device_id), (BOARD, DEVICE));
}

#[test]
fn a_corrupt_device_only_tells_its_status() {
    let mut d = Dev::running(1, 20);
    d.corrupt();
    d.reset(false);
    let mut r = Rig::on(d);
    for (kind, payload) in [
        (BEGIN, begin(CLAIM, 100, &[0; 32])),
        (DATA, data(0, b"x")),
        (END, vec![]),
        (COMMIT, vec![]),
    ] {
        assert_eq!(r.ask(kind, &payload), no(Error::Corrupt));
        assert_eq!(r.action, Action::None);
    }
    let s = r.status();
    assert_eq!(
        (s.ownership, s.app, s.root),
        (Ownership::Corrupt, AppState::Idle, [0; 32])
    );
}

/// The sender must learn that a restart may help, before it thinks of a reset.
#[test]
fn a_device_that_could_not_read_its_state_says_why() {
    let mut r = Rig::on(Dev::running(1, 20));
    r.d.flash.0.borrow_mut().fail_reads = usize::MAX;
    r.d.reset(false);
    r.d.flash.0.borrow_mut().fail_reads = 0;
    for kind in [BEGIN, DATA, END, COMMIT] {
        assert_eq!(r.ask(kind, b""), no(Error::Flash));
        assert_eq!(r.action, Action::None);
    }
    let s = r.status();
    assert_eq!(
        (s.ownership, s.last_error),
        (Ownership::Corrupt, Some(Error::Flash))
    );
}

// Status.

#[test]
fn the_status_describes_the_device() {
    let mut r = Rig::on(Dev::alices());
    r.d.push_counter(1, 20).unwrap();
    let s = r.status();
    assert_eq!((s.board, s.device_id), (BOARD, DEVICE));
    assert_eq!((s.seq_floor, s.root), (20, counter(1).root));
    assert_eq!((s.app, s.last_error), (AppState::Trial, None));
    r.d.k.confirm().unwrap();
    assert_eq!(r.status().app, AppState::Confirmed);
}

#[test]
fn a_status_round_trips_and_rejects_nonsense() {
    let mut s = Rig::on(Dev::running(1, 20)).status();
    for ownership in [Ownership::Unclaimed, Ownership::Claimed, Ownership::Corrupt] {
        for claim in [
            ClaimProgress::None,
            ClaimProgress::Waiting,
            ClaimProgress::Accepted,
            ClaimProgress::TimedOut,
        ] {
            for app in [AppState::Idle, AppState::Trial, AppState::Confirmed] {
                for code in 0..=22 {
                    s.last_error = error_from_code(code);
                    (s.ownership, s.claim, s.app) = (ownership, claim, app);
                    assert_eq!(Status::decode(&s.encode()), Ok(s));
                }
            }
        }
    }
    let good = s.encode();
    for n in 0..good.len() {
        assert_eq!(Status::decode(&good[..n]), Err(Error::Malformed));
    }
    let mut long = good.to_vec();
    long.push(0);
    assert_eq!(Status::decode(&long), Err(Error::Malformed));
    // Version, ownership, claim, owner count, app state, last error.
    for at in [0, 17, 18, 19, STATUS_LEN - 2, STATUS_LEN - 1] {
        let mut b = good;
        b[at] = 99;
        assert_eq!(Status::decode(&b), Err(Error::Malformed), "{at}");
    }
}

#[test]
fn error_codes_convert_both_ways() {
    assert_eq!(result_code(Ok(())), 0);
    assert_eq!(error_from_code(0), None);
    for code in 1..=22 {
        assert_eq!(result_code(Err(error_from_code(code).unwrap())), code);
    }
    assert!((23..=255).all(|c| error_from_code(c).is_none()));
}

// Garbage.

#[test]
fn random_bytes_never_panic() {
    let mut seed = 0x1234_5678_9ABC_DEF1;
    let mut d = Decoder::new();
    let mut r = Rig::blank();
    for i in 0..100_000 {
        let x = random(&mut seed);
        // Plenty of magic, and lengths that are often in range.
        let b = match x >> 60 {
            0..=2 => 0xB1,
            3..=5 => 0x4E,
            6..=8 => (x & 4) as u8,
            _ => x as u8,
        };
        let f = if i % 5000 == 0 {
            d.give_up()
        } else {
            d.push(b)
        };
        if let Some((kind, _, len)) = f {
            assert_eq!(d.payload().len(), len);
            r.ask(kind, d.payload());
        }
    }
}

#[test]
fn random_requests_never_panic_or_claim() {
    let mut seed = 0x0DDB_A115_EED5_1234;
    let mut r = Rig::on(Dev::running(1, 20));
    let before = r.d.view();
    for _ in 0..20_000 {
        let x = random(&mut seed);
        let kind = (x % 7) as u8;
        let n = (random(&mut seed) as usize) % (MAX_PAYLOAD + 1);
        let mut p: Vec<u8> = (0..n).map(|_| random(&mut seed) as u8).collect();
        match kind {
            BEGIN if x & 256 == 0 => p = begin((x >> 9) as u8 % 6, n as u32, &[0; 32]),
            DATA if x & 256 == 0 => p = data(0, &p[..n.min(MAX_DATA)]),
            END | COMMIT | STATUS => p.clear(),
            _ => {}
        }
        r.now += x % 700;
        r.ask(kind, &p);
        assert_eq!(r.action, Action::None);
    }
    assert_eq!(r.d.view(), before);
}
