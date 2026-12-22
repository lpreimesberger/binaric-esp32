//! A chip that stops answering: reads give 0xFF, writes and erases do nothing, and nothing
//! reports an error. It must never make an owned device look unclaimed.
mod common;
use common::*;
use kernel_core::cells;
use kernel_core::flash::{CELLS_BASE, SECTOR, STATE_BASE};
use kernel_core::kernel::*;
use kernel_core::state::{Loaded, State, BANK};
use kernel_core::{Error, Result};
use std::sync::OnceLock;

/// How many operations the silence lasts. The last one never ends.
const LENGTHS: [usize; 7] = [1, 2, 3, 7, 40, 200, usize::MAX];

/// Alice's device with app 2 confirmed and app 1 to fall back to, so a wrong rollback shows.
fn owned() -> &'static SimFlash {
    static BASE: OnceLock<SimFlash> = OnceLock::new();
    BASE.get_or_init(|| {
        let mut d = Dev::running(1, 20);
        d.push_counter(2, 21).unwrap();
        d.k.confirm().unwrap();
        d.snapshot()
    })
}
fn on_trial() -> &'static SimFlash {
    static BASE: OnceLock<SimFlash> = OnceLock::new();
    BASE.get_or_init(|| {
        let mut d = Dev::on(owned().clone());
        d.push_counter(3, 30).unwrap();
        d.snapshot()
    })
}
fn unsigned() -> &'static (Cells, Vec<u8>) {
    static APP: OnceLock<(Cells, Vec<u8>)> = OnceLock::new();
    APP.get_or_init(|| {
        let c = counter(99);
        let m = c.manifest(None, 1000);
        (c, m)
    })
}
fn silence(d: &Dev, start: usize, len: usize) {
    let mut f = d.flash.0.borrow_mut();
    f.ops = 0;
    f.silent = Some(start..start.saturating_add(len));
}
fn blank_cells(f: &SimFlash) -> bool {
    let cells = (CELLS_BASE - STATE_BASE) as usize;
    f.mem[cells..].iter().all(|b| *b == 0xFF)
}

/// Runs `op` with silence starting at every operation, for every length. Afterwards an owned
/// device must be owned or locked, and after a clean restart exactly as before or after `op`.
/// If `op` reported success, it must be as after.
fn silent_everywhere(base: &SimFlash, op: impl Fn(&mut Dev) -> Result<()>) {
    let mut clean = Dev::on(base.clone());
    let before = clean.view();
    clean.flash.0.borrow_mut().ops = 0;
    op(&mut clean).unwrap();
    let ops = clean.flash.0.borrow().ops;
    let after = Dev::on(clean.snapshot()).view();
    assert!(ops > 0);
    for len in LENGTHS {
        for start in 0..ops {
            let what = format!("silent for {len} from {start} of {ops}");
            let mut d = Dev::on(base.clone());
            silence(&d, start, len);
            let r = op(&mut d);
            let (now, owners) = (d.k.ownership(), d.view().owners);
            if before.ownership == Ownership::Claimed {
                assert_ne!(now, Ownership::Unclaimed, "{what}");
                let (c, m) = unsigned();
                assert!(d.push(m, c).is_err(), "{what}: ran an unsigned app");
                assert_ne!(d.k.ownership(), Ownership::Unclaimed, "{what}");
                assert_ne!(d.answer(), Some(99), "{what}");
            }
            let view = Dev::on(d.snapshot()).view();
            assert!(view == before || view == after, "{what}: {view:?}");
            assert!(r.is_err() || view == after, "{what}: not done: {view:?}");
            if now != Ownership::Corrupt {
                assert_eq!((now, owners), (view.ownership, view.owners), "{what}");
            }
        }
    }
}

#[test]
fn boot() {
    for base in [owned(), on_trial()] {
        silent_everywhere(base, |d| {
            d.reset(false);
            assert_ne!(d.booted, Err(Error::Corrupt), "a reset would destroy it");
            d.booted.map(|_| ())
        });
    }
}

#[test]
fn load() {
    silent_everywhere(owned(), |d| {
        d.load();
        Ok(())
    });
}

#[test]
fn offer() {
    let m = counter(3).manifest(Some(alice()), 30);
    silent_everywhere(owned(), |d| d.k.offer(&m).map(|_| ()));
}

#[test]
fn push() {
    let c = counter(3);
    let m = c.manifest(Some(alice()), 30);
    silent_everywhere(owned(), |d| d.push(&m, &c));
}

#[test]
fn confirm() {
    silent_everywhere(on_trial(), |d| d.k.confirm());
}

#[test]
fn owner_change() {
    let ch = change(alice(), DEVICE, 50, &[bob().pk]);
    silent_everywhere(owned(), |d| {
        let mut crashes = d.crashes;
        d.k.change_owners(&ch, &mut crashes)
    });
}

#[test]
fn claim_of_a_new_device() {
    let base = Dev::blank().snapshot();
    let cl = claim(10, &[alice().pk]);
    silent_everywhere(&base, |d| {
        let mut crashes = d.crashes;
        d.k.accept_claim(&cl, &mut crashes)
    });
}

/// The very first boot writes, so it needs proof that the flash is really blank.
#[test]
fn first_boot() {
    let count = {
        let d = Dev::blank();
        assert_eq!(d.booted, Ok(Booted::Normal));
        let ops = d.flash.0.borrow().ops;
        ops
    };
    for len in LENGTHS {
        for start in 0..count {
            let mut d = Dev::blank();
            d.flash.0.borrow_mut().mem.fill(0xFF);
            silence(&d, start, len);
            d.reset(false);
            let done = d.booted.is_ok();
            assert!(done || d.booted == Err(Error::Flash), "{len} from {start}");
            let clean = Dev::on(d.snapshot());
            assert!(!done || clean.k.ownership() == Ownership::Unclaimed);
        }
    }
}

#[test]
fn a_state_read_as_blank_once_is_never_fresh() {
    for start in 0..12 {
        for len in 1..12 {
            let mut f = owned().clone();
            f.power_on();
            f.silent = Some(start..start + len);
            let r = State::new().load(&mut f, &mut vec![0; BANK]);
            let ok = matches!(r, Ok(Loaded::Valid) | Err(Error::Flash));
            assert!(ok, "{len} from {start}: {r:?}");
        }
    }
}

/// Damage must not turn into "new" either, just because the last look was not heard.
#[test]
fn a_damaged_state_read_as_blank_is_never_fresh() {
    for damaged in 0..2 {
        let mut base = SimFlash::new();
        base.mem[damaged * BANK] = 0;
        for start in 0..15 {
            for len in 1..15 {
                let mut f = base.clone();
                f.silent = Some(start..start + len);
                let r = State::new().load(&mut f, &mut vec![0; BANK]);
                let ok = matches!(r, Ok(Loaded::Corrupt) | Err(Error::Flash));
                assert!(ok, "bank {damaged}, {len} from {start}: {r:?}");
            }
        }
    }
}

#[test]
fn blank_flash_is_fresh_only_if_the_chip_answers_to_the_end() {
    let mut f = SimFlash::new();
    let mut buf = vec![0; BANK];
    assert_eq!(State::new().load(&mut f, &mut buf), Ok(Loaded::Fresh));
    for start in 0..f.ops {
        let mut f = SimFlash::new();
        f.silent = Some(start..usize::MAX);
        assert_eq!(State::new().load(&mut f, &mut buf), Err(Error::Flash));
    }
}

/// An older bank may hold older owners, so it must not win because the newer one was not heard.
#[test]
fn an_older_bank_does_not_win_while_the_newer_one_is_not_heard() {
    let mut buf = vec![0; BANK];
    let mut base = SimFlash::new();
    let mut s = State::new();
    for floor in 1..=3 {
        s.seq_floor = floor;
        s.save(&mut base, &mut buf).unwrap();
        for start in 0..12 {
            for len in 1..12 {
                let mut f = base.clone();
                f.power_on();
                f.silent = Some(start..start + len);
                let mut r = State::new();
                let l = r.load(&mut f, &mut buf);
                let ok = l == Err(Error::Flash) || (l, r.seq_floor) == (Ok(Loaded::Valid), floor);
                assert!(
                    ok,
                    "floor {floor}, {len} from {start}: {l:?} {}",
                    r.seq_floor
                );
            }
        }
    }
}

/// Even a chip that answers again and is really blank: this device had an owner a moment ago.
#[test]
fn a_state_that_vanishes_while_running_locks_the_device() {
    let c = counter(3);
    let mut d = Dev::on(owned().clone());
    d.fill(&c.manifest(Some(alice()), 30), &c).unwrap();
    {
        let mut f = d.flash.0.borrow_mut();
        f.mem[..2 * BANK].fill(0xFF);
        f.fail_next = true;
    }
    assert_eq!(d.commit(), Err(Error::Flash));
    assert_eq!(d.k.ownership(), Ownership::Corrupt);
    assert_eq!(d.k.ready(), Err(Error::Flash));
    let (app, m) = unsigned();
    assert_eq!(d.push(m, app), Err(Error::Flash));
}

/// A reset looks at the state again. If it then fails, blank banks must not mean unclaimed.
#[test]
fn a_failed_reset_of_a_locked_device_leaves_it_locked() {
    let mut d = Dev::on(owned().clone());
    d.flash.0.borrow_mut().fail_reads = usize::MAX;
    d.reset(false);
    assert_eq!(d.k.ready(), Err(Error::Flash));
    {
        let mut f = d.flash.0.borrow_mut();
        f.fail_reads = 0;
        f.mem[..2 * BANK].fill(0xFF);
        f.fail_next = true; // the first erase of a cell
    }
    assert_eq!(d.k.factory_reset(&mut 0), Err(Error::Flash));
    assert_eq!(d.k.ownership(), Ownership::Corrupt);
    d.k.factory_reset(&mut 0).unwrap();
    assert_eq!(d.k.ownership(), Ownership::Unclaimed);
}

#[test]
fn erase_all_needs_a_chip_that_answers() {
    let mut f = owned().clone();
    f.power_on();
    f.silent = Some(0..usize::MAX);
    assert_eq!(cells::erase_all(&mut f), Err(Error::Flash));

    // Also when it falls silent in the last look.
    f.power_on();
    cells::erase_all(&mut f).unwrap();
    let ops = f.ops;
    f.power_on();
    f.silent = Some(ops - 2..usize::MAX);
    assert_eq!(cells::erase_all(&mut f), Err(Error::Flash));
}

/// Silence that covers a sector's check, or its erase, or any part of either.
#[test]
fn a_cell_is_never_left_behind_by_erase_all() {
    let mut base = SimFlash::new();
    base.mem[(CELLS_BASE - STATE_BASE) as usize + 2 * SECTOR as usize + 700] = 0;
    for len in [1, 5, 16, 17, 40] {
        for start in 0..60 {
            let mut f = base.clone();
            f.silent = Some(start..start + len);
            let r = cells::erase_all(&mut f);
            assert!(r.is_err() || blank_cells(&f), "{len} from {start}");
        }
    }
}

#[test]
fn a_reset_never_reports_success_falsely() {
    let ops = {
        let mut d = Dev::on(owned().clone());
        d.flash.0.borrow_mut().ops = 0;
        d.k.factory_reset(&mut 0).unwrap();
        let ops = d.flash.0.borrow().ops;
        ops
    };
    let middle = ops / 2;
    let starts = (0..60)
        .chain((60..ops).step_by(211))
        .chain(middle - 60..middle + 60)
        .chain(ops - 200..ops);
    for start in starts {
        for len in [1, 20, 9000, usize::MAX] {
            let what = format!("silent for {len} from {start} of {ops}");
            let mut d = Dev::on(owned().clone());
            silence(&d, start, len);
            let r = d.k.factory_reset(&mut 0);
            let now = d.k.ownership();
            let flash = d.snapshot();
            let clean = Dev::on(flash.clone());
            let gone = clean.k.ownership() == Ownership::Unclaimed;
            assert!(gone || clean.view().owners == [kernel_core::sig::key_id(&alice().pk)]);
            assert!(!gone || blank_cells(&flash), "{what}: old cells");
            assert!(gone || r.is_err(), "{what}: false success");
            assert!(
                gone || now != Ownership::Unclaimed,
                "{what}: looks unclaimed"
            );
        }
    }
}

/// A slot that was not heard looks free, but may hold a cell of the running app.
#[test]
fn a_slot_in_use_is_not_overwritten_when_it_is_not_heard() {
    let mut base = SimFlash::new();
    let (kept, new) = ([1; 100], [2; 100]);
    let e = entry(1, &kept);
    cells::write(&mut base, &e, &kept, |_| false).unwrap();
    // `write` looks at all 64 headers twice before it erases, so some silences must last from
    // the first look at slot 0 until just before the erase.
    let short = (0..200usize).flat_map(|s| LENGTHS.map(|len| s..s.saturating_add(len)));
    let long = (0..70).flat_map(|s| (126..136).map(move |end| s..end));
    for silent in short.chain(long) {
        let mut f = base.clone();
        f.power_on();
        f.silent = Some(silent.clone());
        let _ = cells::write(&mut f, &entry(2, &new), &new, |h| *h == e.blob_hash);
        f.power_on();
        assert!(cells::find(&mut f, &e).unwrap().is_some(), "{silent:?}");
    }
}
