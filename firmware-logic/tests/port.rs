use firmware_logic::port::*;
use kernel_core::proto::{encode_frame, find_frame, DATA, MAX_FRAME, MAX_PAYLOAD, STATUS};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

fn frame(kind: u8, id: u8, payload: &[u8]) -> Vec<u8> {
    let mut b = vec![0; MAX_FRAME];
    let n = encode_frame(&mut b, kind, id, payload).unwrap();
    b.truncate(n);
    b
}

/// Bytes and when they arrive, on a clock that advances a millisecond at every look.
struct Pc {
    bytes: RefCell<VecDeque<(u64, u8)>>,
    now: Cell<u64>,
    reads: Cell<usize>,
}
impl Pc {
    fn new() -> Self {
        Self {
            bytes: RefCell::default(),
            now: Cell::new(10_000),
            reads: Cell::new(0),
        }
    }
    fn send(&self, after: u64, bytes: &[u8]) {
        let at = self.now.get() + after;
        self.bytes
            .borrow_mut()
            .extend(bytes.iter().map(|b| (at, *b)));
    }
    /// `step`: how long each byte or look takes.
    fn pass(&self, i: &mut Intake, step: u64) -> Taken {
        i.pass(
            || {
                let mut b = self.bytes.borrow_mut();
                let due = b.front().is_some_and(|(t, _)| *t <= self.now.get());
                self.reads.set(self.reads.get() + usize::from(due));
                due.then(|| b.pop_front().unwrap().1)
            },
            || {
                self.now.set(self.now.get() + step);
                self.now.get()
            },
        )
    }
}

#[test]
fn one_frame_a_pass_and_the_rest_later() {
    let (pc, mut i) = (Pc::new(), Intake::new());
    pc.send(0, b"noise");
    pc.send(0, &frame(STATUS, 1, b"a"));
    pc.send(0, &frame(STATUS, 2, b"bc"));
    assert_eq!(pc.pass(&mut i, 0), Taken::Frame(STATUS, 1, 1));
    assert_eq!(i.payload(), b"a");
    assert_eq!(pc.pass(&mut i, 0), Taken::Frame(STATUS, 2, 2));
    assert_eq!(i.payload(), b"bc");
    assert_eq!(pc.pass(&mut i, 0), Taken::Quiet);
}

#[test]
fn a_pass_takes_at_most_its_budget() {
    let (pc, mut i) = (Pc::new(), Intake::new());
    let long = frame(DATA, 1, &[7; MAX_PAYLOAD]);
    assert!(long.len() > PER_PASS);
    pc.send(0, &long);
    assert_eq!(pc.pass(&mut i, 0), Taken::More);
    assert_eq!(pc.reads.get(), PER_PASS);
    assert_eq!(pc.pass(&mut i, 0), Taken::Frame(DATA, 1, MAX_PAYLOAD));
}

#[test]
fn it_waits_for_the_rest_of_a_frame_but_not_for_long() {
    let (pc, mut i) = (Pc::new(), Intake::new());
    let f = frame(STATUS, 1, b"abc");
    pc.send(0, &f[..4]);
    pc.send(50, &f[4..]);
    assert_eq!(pc.pass(&mut i, 1), Taken::Frame(STATUS, 1, 3));

    // Nothing has started, so nothing to wait for.
    let before = pc.now.get();
    assert_eq!(pc.pass(&mut i, 1), Taken::Quiet);
    assert!(pc.now.get() - before <= 2);

    // A byte now and then holds up a pass for no more than the limit.
    for n in 1..100 {
        pc.send(n * 100, b"\xB1");
    }
    let before = pc.now.get();
    while pc.pass(&mut i, 1) != Taken::Quiet {}
    pc.send(0, &f[..4]);
    while pc.pass(&mut i, 1) != Taken::Quiet {}
    assert!(pc.now.get() - before <= 3 * SILENCE_MS + 10);
}

#[test]
fn whole_frames_behind_false_starts_come_out_after_silence() {
    let (pc, mut i) = (Pc::new(), Intake::new());
    // Three starts of 1000-byte frames that never come, then a real one.
    for _ in 0..3 {
        pc.send(0, b"\xB1\x4E\x01\x01\xE8\x03");
    }
    pc.send(0, &frame(STATUS, 9, b"yes"));
    let mut found = None;
    for _ in 0..1000 {
        if let Taken::Frame(kind, id, _) = pc.pass(&mut i, 1) {
            found = Some((kind, id));
            assert_eq!(i.payload(), b"yes");
            break;
        }
    }
    assert_eq!(found, Some((STATUS, 9)));
    assert!(pc.now.get() < 10_000 + 2 * SILENCE_MS);
}

/// A slow tick between two passes is not silence: the bytes waited in the port.
#[test]
fn time_away_does_not_lose_a_frame() {
    let (pc, mut i) = (Pc::new(), Intake::new());
    let f = frame(DATA, 3, &[1; 500]);
    pc.send(0, &f[..64]);
    pc.send(150, &f[64..]);
    assert_eq!(pc.pass(&mut i, 1), Taken::Frame(DATA, 3, 500));
    for part in f.chunks(64) {
        pc.send(0, part);
    }
    pc.now.set(pc.now.get() + 1_900);
    assert_eq!(pc.pass(&mut i, 1), Taken::Frame(DATA, 3, 500));
}

/// The port of a PC that takes `rate` bytes a millisecond, or nothing.
struct Host {
    room: usize,
    rate: usize,
    got: Vec<u8>,
    now: u64,
}
impl Wire for Host {
    fn write(&mut self, bytes: &[u8]) -> usize {
        let n = bytes.len().min(self.room);
        self.room -= n;
        self.got.extend(&bytes[..n]);
        n
    }
    fn flush(&mut self) -> bool {
        self.room == 64
    }
    fn now_ms(&mut self) -> u64 {
        self.now += 1;
        self.room = (self.room + self.rate).min(64);
        self.now
    }
}
fn host(rate: usize) -> Host {
    Host {
        room: 64,
        rate,
        got: vec![],
        now: 0,
    }
}

#[test]
fn a_message_arrives_whole() {
    let (mut h, mut s) = (host(10), Sender::new());
    let m: Vec<u8> = (0..1000).map(|i| i as u8).collect();
    assert!(s.send(&mut h, &m));
    assert_eq!(h.got, m);
}

#[test]
fn an_absent_pc_costs_one_short_wait() {
    let (mut h, mut s) = (host(0), Sender::new());
    assert!(!s.send(&mut h, &[0; 200]));
    assert!(h.now <= STALL_MS + 5, "{}", h.now);
    let before = h.now;
    for _ in 0..100 {
        assert!(!s.send(&mut h, &[0; 200]));
    }
    assert!(h.now - before <= 300);
    h.rate = 64; // it is back
    h.now_ms();
    assert!(s.send(&mut h, &[0; 200]));
}

#[test]
fn a_crawling_pc_cannot_hold_a_message_for_long() {
    let (mut h, mut s) = (host(1), Sender::new());
    assert!(!s.send(&mut h, &[0; 5000]));
    assert!(h.now <= SEND_MS + 5, "{}", h.now);
}

/// What a PC sees after a frame was cut short, or with log text all around.
#[test]
fn damage_and_log_text_never_hide_a_reply() {
    let log = Line::new(format_args!("app \u{b1}N \u{1f600}\x1b[2J\nnext"));
    assert!(log.as_bytes().iter().all(|b| *b < 0x7F));
    assert!(log.as_bytes().ends_with(b"\n"));
    assert_eq!(log.as_bytes().iter().filter(|b| **b == b'\n').count(), 1);

    let cut = &frame(0x81, 4, &[5; 90])[..64];
    let reply = frame(0x81, 5, b"ok");
    let stream = [log.as_bytes(), cut, log.as_bytes(), &reply, log.as_bytes()].concat();
    // As charm does: look again behind every start that leads nowhere.
    let mut at = 0;
    loop {
        let (noise, len) = find_frame(&stream[at..]);
        at += noise;
        assert!(at < stream.len(), "no reply");
        if let Some(len) = len {
            assert_eq!(stream[at..at + len], reply);
            break;
        }
        at += 1;
    }
}

#[test]
fn a_long_line_is_cut_and_still_ends() {
    let log = Line::new(format_args!("{}", "x".repeat(1000)));
    assert!(log.as_bytes().len() <= 200 && log.as_bytes().ends_with(b"x\n"));
}
