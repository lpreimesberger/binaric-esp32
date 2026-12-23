//! Power cuts at every flash mutation of every operation.
mod common;
use common::*;
use kernel_core::flash::{CELLS_BASE, STATE_BASE};
use kernel_core::kernel::*;
use kernel_core::{Error, Result};

/// How much of the cut mutation lands: half, nothing, or all of it.
const LANDS: [Option<usize>; 3] = [None, Some(0), Some(usize::MAX)];

/// Cuts `op` at every mutation. After each cut and reboot the device must be exactly as before
/// or after, or pass `also`; then repeating `op` must finish the job. Returns how many cuts
/// ended up before and after.
fn cut_everywhere(
    base: &SimFlash,
    op: impl Fn(&mut Dev) -> Result<()>,
    also: impl Fn(&View, &View) -> bool,
) -> (usize, usize) {
    let mut clean = Dev::on(base.clone());
    let before = clean.view();
    clean.flash.0.borrow_mut().mutations = 0;
    op(&mut clean).unwrap();
    let count = clean.mutations();
    clean.reset(false);
    let after = clean.view();
    assert!(count > 0);
    assert_ne!(before, after);

    let (mut old, mut new) = (0, 0);
    for cut in 0..count {
        for land in LANDS {
            let mut d = Dev::on(base.clone());
            {
                let mut f = d.flash.0.borrow_mut();
                f.mutations = 0;
                f.cut_at = Some(cut);
                f.land = land;
            }
            assert!(op(&mut d).is_err(), "cut {cut}");
            let mut d = Dev::on(d.snapshot());
            let view = d.view();
            old += usize::from(view == before);
            new += usize::from(view == after);
            let known = view == before || view == after || also(&view, &before);
            assert!(known, "cut {cut}, land {land:?}: {view:?}");
            if view.ownership == Ownership::Unclaimed && before.ownership != Ownership::Unclaimed {
                let cells = (CELLS_BASE - STATE_BASE) as usize;
                let blank = d.snapshot().mem[cells..].iter().all(|b| *b == 0xFF);
                assert!(blank, "cut {cut}: unclaimed with old cells");
            }
            if view != after {
                op(&mut d).unwrap_or_else(|e| panic!("repeat after cut {cut}: {e:?}"));
                d.reset(false);
                assert_eq!(d.view(), after, "repeat after cut {cut}");
            }
        }
    }
    (old, new)
}

fn strictly(_: &View, _: &View) -> bool {
    false
}
fn both_happen((old, new): (usize, usize)) {
    assert!(old > 0 && new > 0, "{old} before, {new} after");
}

/// Uploads and commits `counter(n)` with a manifest made once.
fn pusher(n: i64, seq: u32) -> impl Fn(&mut Dev) -> Result<()> {
    let c = counter(n);
    let m = c.manifest(Some(alice()), seq);
    move |d| d.push(&m, &c)
}

#[test]
fn claim_from_running() {
    let c = counter(1);
    let mut d = Dev::blank();
    d.push(&c.manifest(None, 1), &c).unwrap();
    d.k.confirm().unwrap();
    let request = claim(10, &[alice().pk]);
    both_happen(cut_everywhere(
        &d.snapshot(),
        |d| d.k.accept_claim(&request, &mut d.crashes),
        strictly,
    ));
}

#[test]
fn first_push() {
    both_happen(cut_everywhere(
        &Dev::alices().snapshot(),
        pusher(1, 20),
        strictly,
    ));
}

#[test]
fn update_push() {
    let base = Dev::running(1, 20).snapshot();
    both_happen(cut_everywhere(&base, pusher(2, 21), strictly));
}

/// The previous app is the last confirmed one, whichever side of the cut the device lands on.
#[test]
fn push_during_a_trial_keeps_the_confirmed_app() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    let (base, push) = (d.snapshot(), pusher(3, 22));
    both_happen(cut_everywhere(&base, &push, strictly));
    for cut in 0.. {
        let mut d = Dev::on(base.clone());
        d.flash.0.borrow_mut().mutations = 0;
        d.flash.0.borrow_mut().cut_at = Some(cut);
        let done = push(&mut d).is_ok();
        let mut d = Dev::on(d.snapshot());
        assert_eq!(d.k.app_failed(&mut 0), Ok(true));
        assert_eq!(d.reloaded(), Some(1), "cut {cut}");
        if done {
            break;
        }
    }
}

#[test]
fn confirm() {
    let mut d = Dev::alices();
    d.push_counter(1, 20).unwrap();
    both_happen(cut_everywhere(&d.snapshot(), |d| d.k.confirm(), strictly));
}

#[test]
fn rollback_after_a_failure() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    let fail = |d: &mut Dev| d.k.app_failed(&mut 0).map(|_| ());
    both_happen(cut_everywhere(&d.snapshot(), fail, strictly));
}

/// Cuts a boot that rolls back: every cut must lead back to the same place.
fn cut_every_boot_step(base: SimFlash) {
    let after = Dev::on(base.clone());
    assert_eq!(after.answer(), Some(1));
    assert_eq!(after.k.app_state(), AppState::Confirmed);
    assert!(after.mutations() > 0);
    for cut in 0..after.mutations() {
        for land in LANDS {
            let mut d = Dev::blank();
            *d.flash.0.borrow_mut() = SimFlash {
                cut_at: Some(cut),
                land,
                mutations: 0,
                ..base.clone()
            };
            d.reset(true);
            assert_eq!(d.answer(), None);
            let view = Dev::on(d.snapshot()).view();
            assert_eq!(view, after.view(), "cut {cut}, land {land:?}");
        }
    }
}

#[test]
fn rollback_at_the_third_boot() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    d.reset(true);
    d.reset(true);
    let base = d.snapshot();
    assert_eq!(Dev::on(base.clone()).booted, Ok(Booted::RolledBack));
    cut_every_boot_step(base);
}

#[test]
fn rollback_from_a_damaged_app() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    d.k.confirm().unwrap();
    let c = counter(2);
    d.damage(&c.cells.iter().find(|(h, _)| *h != c.root).unwrap().1);
    cut_every_boot_step(d.snapshot());
}

#[test]
fn owner_change() {
    let base = Dev::running(1, 20).snapshot();
    let add = change(alice(), DEVICE, 21, &[alice().pk, bob().pk]);
    both_happen(cut_everywhere(
        &base,
        |d| d.k.change_owners(&add, &mut 0),
        strictly,
    ));
    let replace = change(alice(), DEVICE, 21, &[bob().pk]);
    both_happen(cut_everywhere(
        &base,
        |d| d.k.change_owners(&replace, &mut 0),
        strictly,
    ));
}

/// Cutting the power again while the boot finishes an ownership change.
#[test]
fn owner_change_cut_twice() {
    let base = Dev::running(1, 20).snapshot();
    let request = change(alice(), DEVICE, 21, &[bob().pk]);
    let mut resumed = 0;
    for first in 0..20 {
        let mut d = Dev::on(base.clone());
        d.flash.0.borrow_mut().mutations = 0;
        d.flash.0.borrow_mut().cut_at = Some(first);
        assert!(d.k.change_owners(&request, &mut 0).is_err());
        let torn = d.snapshot();
        let once = Dev::on(torn.clone());
        for second in 0..once.mutations() {
            resumed += 1;
            let mut d = Dev::on(torn.clone());
            *d.flash.0.borrow_mut() = torn.clone();
            d.flash.0.borrow_mut().power_on();
            d.flash.0.borrow_mut().cut_at = Some(second);
            d.reset(false);
            assert!(d.booted.is_err());
            let d = Dev::on(d.snapshot());
            assert_eq!(d.view(), once.view(), "cuts {first}, {second}");
        }
        // Once the device has booted, damage to one bank cannot bring Alice back.
        if once.k.owners() == [bob().pk] {
            for bank in 0..2 {
                let mut f = once.snapshot();
                f.mem[bank * kernel_core::state::BANK + 70] ^= 1;
                assert_eq!(
                    Dev::on(f).k.owners(),
                    &[bob().pk],
                    "cut {first}, bank {bank}"
                );
            }
        }
    }
    assert!(resumed > 0);
}

#[test]
fn reset_from_valid() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    d.k.confirm().unwrap();
    // An interrupted reset may leave the device owned, with no app.
    let (_, new) = cut_everywhere(
        &d.snapshot(),
        |d| d.k.factory_reset(&mut d.crashes),
        |v, before| {
            v.app == AppState::Idle
                && v.answer.is_none()
                && (v.ownership, &v.owners, v.floor)
                    == (before.ownership, &before.owners, before.floor)
        },
    );
    assert!(new > 0);
}

#[test]
fn reset_from_corrupt() {
    let d = Dev::running(1, 20);
    d.corrupt();
    both_happen(cut_everywhere(
        &d.snapshot(),
        |d| d.k.factory_reset(&mut d.crashes),
        strictly,
    ));
}

/// The first boot writes the unclaimed state. Only here may a cut leave a corrupt device.
#[test]
fn first_boot() {
    let count = Dev::blank().mutations();
    assert_eq!(count, 20);
    for cut in 0..count {
        for land in LANDS {
            let mut d = Dev::blank();
            *d.flash.0.borrow_mut() = SimFlash {
                cut_at: Some(cut),
                land,
                ..SimFlash::new()
            };
            d.reset(false);
            assert_eq!(d.booted, Err(Error::Flash), "cut {cut}");
            let mut d = Dev::on(d.snapshot());
            if d.k.ownership() == Ownership::Corrupt {
                assert_eq!(cut, 9, "only the very first header can do this");
                d.k.factory_reset(&mut d.crashes).unwrap();
                d.reset(false);
            }
            assert_eq!(d.k.ownership(), Ownership::Unclaimed, "cut {cut}");
            assert_eq!(d.booted, Ok(Booted::Normal));
        }
    }
}

// Lost writes: the chip reports success for a mutation that did nothing.

/// Loses each mutation of `op` in turn. Success must mean that the change is in flash, and
/// after a failure the device must be as before or after.
fn lose_every_write(base: &SimFlash, op: impl Fn(&mut Dev) -> Result<()>) {
    let mut clean = Dev::on(base.clone());
    let before = clean.view();
    clean.flash.0.borrow_mut().mutations = 0;
    op(&mut clean).unwrap();
    let count = clean.mutations();
    let after = Dev::on(clean.snapshot()).view();
    assert_ne!(before, after);
    let mut failures = 0;
    for n in 0..count {
        let mut d = Dev::on(base.clone());
        d.flash.0.borrow_mut().mutations = 0;
        d.flash.0.borrow_mut().drop_at = Some(n);
        let r = op(&mut d);
        let live = d.k.ownership();
        let view = Dev::on(d.snapshot()).view();
        assert_eq!(live, view.ownership, "mutation {n}: RAM and flash disagree");
        match r {
            Ok(()) => assert_eq!(view, after, "mutation {n} was lost"),
            Err(e) => {
                assert_eq!(e, Error::Flash, "mutation {n}");
                assert!(view == before || view == after, "mutation {n}: {view:?}");
                failures += 1;
            }
        }
    }
    assert!(failures >= 2, "a lost body or header must be noticed");
}

#[test]
fn a_lost_write_is_never_a_successful_claim() {
    let request = claim(10, &[alice().pk]);
    lose_every_write(&Dev::blank().snapshot(), |d| {
        d.k.accept_claim(&request, &mut d.crashes)
    });
}

#[test]
fn a_lost_write_is_never_a_successful_owner_change() {
    let base = Dev::running(1, 20).snapshot();
    let request = change(alice(), DEVICE, 21, &[bob().pk]);
    lose_every_write(&base, |d| d.k.change_owners(&request, &mut 0));
}

#[test]
fn a_lost_write_is_never_a_successful_commit() {
    let base = Dev::running(1, 20).snapshot();
    lose_every_write(&base, pusher(2, 21));
    let mut d = Dev::on(base);
    d.push_counter(2, 21).unwrap();
    lose_every_write(&d.snapshot(), |d| d.k.confirm());
}

#[test]
fn a_lost_write_is_never_a_successful_reset() {
    // Without an app, so that `before` holds until the state is written.
    lose_every_write(&Dev::alices().snapshot(), |d| {
        d.k.factory_reset(&mut d.crashes)
    });
}

/// Nor may a reset leave cells behind, or give up the owner before they are gone.
#[test]
fn a_lost_erase_is_never_a_successful_reset() {
    let base = Dev::running(1, 20).snapshot();
    let mut clean = Dev::on(base.clone());
    clean.k.factory_reset(&mut clean.crashes).unwrap();
    let mut failures = 0;
    for n in 0..clean.mutations() {
        let mut d = Dev::on(base.clone());
        d.flash.0.borrow_mut().drop_at = Some(n);
        let cells = (CELLS_BASE - STATE_BASE) as usize;
        if d.k.factory_reset(&mut d.crashes).is_err() {
            failures += 1;
            let blank = d.snapshot().mem[cells..].iter().all(|b| *b == 0xFF);
            assert!(
                blank || d.k.ownership() == Ownership::Claimed,
                "mutation {n}"
            );
            d.k.factory_reset(&mut d.crashes).unwrap();
        }
        let flash = d.snapshot();
        assert!(
            flash.mem[cells..].iter().all(|b| *b == 0xFF),
            "mutation {n}"
        );
        assert_eq!(Dev::on(flash).k.ownership(), Ownership::Unclaimed);
    }
    assert!(failures >= 4, "two cells, a body and a header at least");
}
