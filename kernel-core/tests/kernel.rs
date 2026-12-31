mod common;
use common::*;
use kernel_core::flash::{CELLS_BASE, STATE_BASE};
use kernel_core::kernel::*;
use kernel_core::manifest::Manifest;
use kernel_core::owners::Claim;
use kernel_core::state::{State, BANK};
use kernel_core::Error;

/// Everything `d` holds, to show that a refusal changed nothing.
fn untouched(d: &mut Dev, what: &str, act: impl FnOnce(&mut Dev)) {
    let (view, mutations) = (d.view(), d.mutations());
    act(d);
    assert_eq!(d.mutations(), mutations, "{what} wrote to flash");
    d.load();
    assert_eq!(d.view(), view, "{what}");
}

/// A device holding up to two apps' cells, with whatever state `f` makes, even one the kernel
/// would never write.
fn crafted(cells: &[&Cells], f: impl FnOnce(&mut State)) -> Dev {
    let mut d = Dev::blank();
    for c in cells {
        d.push(&c.manifest(None, 1), c).unwrap();
        d.k.confirm().unwrap();
    }
    let mut s = Box::new(State::new());
    f(&mut s);
    let mut flash = d.snapshot();
    s.save_both(&mut flash, &mut vec![0; BANK]).unwrap();
    s.save_both(&mut flash, &mut vec![0; BANK]).unwrap(); // newer than what `d` wrote
    Dev::on(flash)
}

fn policy_breaker() -> Cells {
    compile(&[("root", include_str!("apps/breathe_tick.sexpr"))])
}

// Unclaimed and claimed.

#[test]
fn a_new_kernel_is_corrupt_until_it_boots() {
    let flash = Dev::blank().flash;
    let config = Config {
        target: BOARD,
        device_id: DEVICE,
    };
    let mut k = Box::new(Kernel::new(flash, config));
    assert_eq!(k.ownership(), Ownership::Corrupt);
    assert_eq!(
        k.accept_claim(&claim(1, &[alice().pk]), &mut 0),
        Err(Error::Corrupt)
    );
    assert_eq!(k.boot(false, &mut 0), Ok(Booted::Normal));
    assert_eq!(k.ownership(), Ownership::Unclaimed);
}

#[test]
fn an_unclaimed_device_runs_unsigned_apps() {
    let mut d = Dev::blank();
    assert_eq!(
        (d.booted, d.k.app_state()),
        (Ok(Booted::Normal), AppState::Idle)
    );
    // Sequence numbers do not matter, in either direction.
    for (n, seq) in [(1, 9), (2, 3)] {
        let c = counter(n);
        d.push(&c.manifest(None, seq), &c).unwrap();
        assert_eq!((d.answer(), d.k.app_state()), (Some(n), AppState::Trial));
    }
    assert_eq!(d.k.seq_floor(), 0);
    d.reset(false);
    assert_eq!(d.answer(), Some(2));
}

#[test]
fn the_device_knows_what_an_update_changed() {
    let mut d = Dev::blank();
    assert_eq!(d.k.changed(), None);
    let (a, b) = (counter(1), counter(2));
    let bytes = |c: &Cells| c.cells.iter().map(|(_, b)| b.len() as u32).sum::<u32>();
    d.push(&a.manifest(None, 1), &a).unwrap();
    assert_eq!(d.k.changed(), Some((2, bytes(&a))));
    d.k.confirm().unwrap();
    d.push(&b.manifest(None, 2), &b).unwrap();
    let new = b.cells.iter().filter(|c| !a.cells.contains(c));
    let new: Vec<_> = new.map(|(_, b)| b.len() as u32).collect();
    let want = Some((new.len(), new.iter().sum()));
    assert_eq!(d.k.changed(), want);
    d.k.confirm().unwrap();
    d.reset(false);
    assert_eq!(d.k.changed(), want, "after a restart");
}

#[test]
fn an_unclaimed_device_ignores_signatures() {
    let mut d = Dev::blank();
    let c = counter(1);
    let mut m = c.manifest(Some(alice()), 5);
    *m.last_mut().unwrap() ^= 1;
    d.push(&m, &c).unwrap();
    d.reset(false);
    assert_eq!((d.answer(), d.k.seq_floor()), (Some(1), 0));
}

#[test]
fn a_board_type_is_checked_even_when_unclaimed() {
    let c = counter(1);
    let m = manifest_for(c.root, None, 1, *b"other\0\0\0", &c.entries());
    assert_eq!(Dev::blank().k.offer(&m), Err(Error::WrongTarget));
}

#[test]
fn a_claimed_device_runs_what_its_owner_signed() {
    let mut d = Dev::running(1, 20);
    assert_eq!((d.answer(), d.k.seq_floor()), (Some(1), 20));
    d.reset(false);
    assert_eq!(d.answer(), Some(1));
    assert_eq!(d.k.app_state(), AppState::Confirmed);
}

#[test]
fn a_claimed_device_refuses_every_other_manifest() {
    let mut d = Dev::running(1, 20);
    let c = counter(2);
    let good = c.manifest(Some(alice()), 21);
    let mut tampered_cell = good.clone();
    tampered_cell[64 + 32] ^= 1; // the first blob_hash
    let mut tampered_seq = c.manifest(Some(alice()), 20);
    tampered_seq[24] = 99;
    let mut tampered_signature = good.clone();
    *tampered_signature.last_mut().unwrap() ^= 1;
    for (what, m, want) in [
        ("unsigned", c.manifest(None, 21), Error::Unsigned),
        (
            "stranger",
            c.manifest(Some(stranger()), 21),
            Error::UnknownKey,
        ),
        (
            "wrong board",
            manifest_for(c.root, Some(alice()), 21, *b"other\0\0\0", &c.entries()),
            Error::WrongTarget,
        ),
        ("same seq", c.manifest(Some(alice()), 20), Error::Replay),
        ("lower seq", c.manifest(Some(alice()), 19), Error::Replay),
        ("tampered cell", tampered_cell, Error::BadSignature),
        ("tampered seq", tampered_seq, Error::BadSignature),
        (
            "tampered signature",
            tampered_signature,
            Error::BadSignature,
        ),
        (
            "truncated",
            good[..good.len() - 1].to_vec(),
            Error::Malformed,
        ),
        ("empty", vec![], Error::Malformed),
    ] {
        untouched(&mut d, what, |d| {
            assert_eq!(d.k.offer(&m), Err(want), "{what}");
            assert_eq!(d.commit(), Err(Error::NothingPending), "{what}");
        });
    }
    d.push(&good, &c).unwrap();
    assert_eq!(d.answer(), Some(2));
}

/// §6 step 1: target, signer, sequence, signature.
#[test]
fn an_offer_is_checked_in_the_order_of_the_spec() {
    let mut d = Dev::running(1, 20);
    let c = counter(2);
    let mut m = manifest_for(c.root, Some(stranger()), 1, *b"other\0\0\0", &c.entries());
    assert_eq!(d.k.offer(&m), Err(Error::WrongTarget));
    m[16..24].copy_from_slice(&BOARD);
    assert_eq!(d.k.offer(&m), Err(Error::UnknownKey));
    m[8..16].copy_from_slice(&alice().pk[..8]);
    assert_eq!(d.k.offer(&m), Err(Error::Replay));
    m[24] = 21;
    assert_eq!(d.k.offer(&m), Err(Error::BadSignature));
}

#[test]
fn an_offer_never_writes() {
    let mut d = Dev::running(1, 20);
    let c = counter(2);
    untouched(&mut d, "offer", |d| {
        assert_ne!(d.k.offer(&c.manifest(Some(alice()), 21)), Ok(0));
    });
}

#[test]
fn a_refused_offer_keeps_the_pending_one() {
    let mut d = Dev::running(1, 20);
    let c = counter(2);
    d.fill(&c.manifest(Some(alice()), 21), &c).unwrap();
    assert_eq!(d.k.offer(&c.manifest(None, 22)), Err(Error::Unsigned));
    d.commit().unwrap();
    assert_eq!(d.answer(), Some(2));
}

// Filling and committing.

#[test]
fn only_the_missing_cells_are_accepted() {
    let mut d = Dev::running(1, 20);
    let c = counter(2);
    let step = c.cells.iter().find(|(h, _)| *h != c.root).unwrap();
    let kept = counter(1);
    let kept = kept.cells.iter().find(|(h, _)| *h != kept.root).unwrap();
    untouched(&mut d, "put_cell", |d| {
        assert_eq!(d.k.put_cell(&step.1), Err(Error::NothingPending));
        d.k.offer(&c.manifest(Some(alice()), 21)).unwrap();
        assert_eq!(d.k.put_cell(&kept.1), Err(Error::UnexpectedCell));
        let mut wrong = step.1.clone();
        wrong[50] ^= 1;
        assert_eq!(d.k.put_cell(&wrong), Err(Error::UnexpectedCell));
        assert_eq!(d.k.put_cell(&[]), Err(Error::UnexpectedCell));
        assert_eq!(d.k.put_cell(&[0; 40_000]), Err(Error::UnexpectedCell));
        d.k.drop_pending();
        assert_eq!(d.k.put_cell(&step.1), Err(Error::NothingPending));
    });
    d.k.offer(&c.manifest(Some(alice()), 21)).unwrap();
    d.k.put_cell(&step.1).unwrap();
    assert_eq!(d.k.put_cell(&step.1), Err(Error::UnexpectedCell)); // no longer missing
}

#[test]
fn a_commit_with_missing_cells_is_refused() {
    let mut d = Dev::running(1, 20);
    let c = counter(2);
    let m = c.manifest(Some(alice()), 21);
    untouched(&mut d, "commit", |d| {
        assert_eq!(d.commit(), Err(Error::NothingPending));
        d.k.offer(&m).unwrap();
        assert_eq!(d.commit(), Err(Error::MissingCells));
    });
    // It can still be completed.
    for (_, b) in &c.cells {
        let _ = d.k.put_cell(b);
    }
    d.commit().unwrap();
    assert_eq!(d.answer(), Some(2));
}

#[test]
fn an_app_that_breaks_the_policy_is_not_installed() {
    let bad = policy_breaker();
    let mut d = Dev::running(1, 20);
    d.fill(&bad.manifest(Some(alice()), 21), &bad).unwrap();
    untouched(&mut d, "commit", |d| {
        assert_eq!(d.commit(), Err(Error::PolicyDenied));
    });
    assert_eq!(d.answer(), Some(1));
    assert_eq!(d.commit(), Err(Error::NothingPending));
    // The policy also covers a device without owners.
    let mut d = Dev::blank();
    assert_eq!(
        d.push(&bad.manifest(None, 1), &bad),
        Err(Error::PolicyDenied)
    );
    assert_eq!(d.k.app_state(), AppState::Idle);
}

/// A cell that did not reach the flash stays missing, so it can be sent again.
#[test]
fn a_cell_lost_by_the_flash_is_still_missing() {
    let mut d = Dev::alices();
    let c = counter(1);
    d.k.offer(&c.manifest(Some(alice()), 20)).unwrap();
    d.k.put_cell(&c.cells[0].1).unwrap();
    let header = d.mutations() + 2; // after one erase and the words
    d.flash.0.borrow_mut().drop_at = Some(header);
    assert_eq!(d.k.put_cell(&c.cells[1].1), Err(Error::Flash));
    assert_eq!(d.commit(), Err(Error::MissingCells));
    d.k.put_cell(&c.cells[1].1).unwrap();
    d.commit().unwrap();
    assert_eq!(d.answer(), Some(1));
}

/// A cell can go bad between the upload and the commit.
#[test]
fn a_commit_reads_the_cells_again() {
    let mut d = Dev::running(1, 20);
    let c = counter(2);
    d.fill(&c.manifest(Some(alice()), 21), &c).unwrap();
    let step = c.cells.iter().find(|(h, _)| *h != c.root).unwrap();
    d.damage(&step.1);
    assert_eq!(d.commit(), Err(Error::MissingCells));
    assert_eq!((d.answer(), d.k.seq_floor()), (Some(1), 20));
    d.push_counter(2, 21).unwrap(); // a new offer asks for the damaged cell again
    assert_eq!(d.answer(), Some(2));
}

/// The state can only change under a pending manifest if a failed write makes the kernel load it
/// from flash again. The commit must notice.
#[test]
fn a_commit_checks_the_owners_and_floor_again() {
    let c = counter(2);
    let m = c.manifest(Some(alice()), 22);
    for (floor, owner, want) in [
        (21, alice(), Ok(())),
        (22, alice(), Err(Error::Replay)),
        (21, bob(), Err(Error::UnknownKey)),
    ] {
        let mut d = Dev::alices();
        d.push_counter(1, 20).unwrap();
        d.fill(&m, &c).unwrap();
        let other = crafted(&[], |s| {
            s.set_owners([owner.pk].iter()).unwrap();
            s.seq_floor = floor;
        });
        let state = 0..(CELLS_BASE - STATE_BASE) as usize;
        {
            let mut f = d.flash.0.borrow_mut();
            f.mem[state.clone()].copy_from_slice(&other.snapshot().mem[state]);
            f.fail_next = true;
        }
        assert_eq!(d.k.confirm(), Err(Error::Flash));
        assert_eq!(d.k.seq_floor(), floor);
        assert_eq!(d.commit(), want);
        assert_eq!(d.k.seq_floor(), if want.is_ok() { 22 } else { floor });
    }
}

#[test]
fn changing_a_leaf_uploads_only_the_path_to_it() {
    let app = |leaf: i64| {
        let add = |n: i64| {
            format!("(program [] ((%x i64)) -> (i64) (%n (const i64 {n})) (%r (prim add %x %n)) (results %r))")
        };
        compile(&[
            ("leaf", &add(leaf)),
            ("side", &add(1000)),
            (
                "path",
                "(program [] ((%x i64)) -> (i64) (%r (call @leaf %x)) (results %r))",
            ),
            (
                "root",
                "(program [] ((%t i64) (%s i64)) -> (bool i64 i64) (%ok (const bool true))
                  (%a (call @path %s)) (%b (call @side %a)) (results %ok %t %b))",
            ),
        ])
    };
    let (old, new) = (app(1), app(2));
    assert_eq!(new.cells.len(), 4);
    let mut d = Dev::alices();
    assert_eq!(d.k.offer(&old.manifest(Some(alice()), 20)), Ok(0b1111));
    d.push(&old.manifest(Some(alice()), 20), &old).unwrap();
    assert_eq!(d.answer(), Some(1001));

    let missing = d.k.offer(&new.manifest(Some(alice()), 21)).unwrap();
    let changed = |i: usize| !old.cells.contains(&new.cells[i]);
    let want = (0..4).filter(|i| changed(*i)).fold(0, |m, i| m | 1 << i);
    assert_eq!((missing, missing.count_ones()), (want, 3));
    d.push(&new.manifest(Some(alice()), 21), &new).unwrap();
    assert_eq!(d.answer(), Some(1002));
    assert_eq!(d.k.offer(&new.manifest(Some(alice()), 22)), Ok(0));
}

#[test]
fn two_hundred_updates_reuse_slots() {
    let apps = [counter(1), counter(2), counter(3)];
    let mut d = Dev::alices();
    for i in 0..200 {
        let c = &apps[i % 3];
        d.push(&c.manifest(Some(alice()), 20 + i as u32), c)
            .unwrap();
        if i % 5 != 0 {
            d.k.confirm().unwrap();
        }
        assert_eq!(d.answer(), Some(1 + i as i64 % 3), "update {i}");
    }
    d.reset(false);
    assert_eq!((d.answer(), d.k.seq_floor()), (Some(2), 219));
}

/// Far more distinct cells than slots, while the last confirmed app stays reachable.
#[test]
fn old_cells_make_room_but_the_previous_app_stays() {
    let mut d = Dev::running(1, 20);
    for i in 0..100 {
        d.push_counter(100 + i, 21 + i as u32).unwrap();
    }
    assert_eq!(d.k.app_failed(&mut 0), Ok(true));
    assert_eq!(d.reloaded(), Some(1));
}

#[test]
fn cells_filled_for_a_pending_app_are_not_overwritten() {
    // 16 cells each for active, previous and pending, and 9 apps x 16 cells for 64 slots.
    let many = |n: i64| {
        let mut c = counter(n);
        for i in 0..7 {
            c.cells.extend(counter(1000 * n + i).cells);
        }
        c.cells.sort();
        assert_eq!(c.cells.len(), 16);
        c
    };
    let mut d = Dev::blank();
    for n in 1..=8 {
        let c = many(n);
        d.push(&c.manifest(None, 1), &c).unwrap();
        d.k.confirm().unwrap();
        assert_eq!(d.answer(), Some(n));
    }
    let c = many(9);
    d.fill(&c.manifest(None, 1), &c).unwrap();
    assert_eq!(d.k.offer(&c.manifest(None, 1)), Ok(0));
    assert_eq!(d.reloaded(), Some(8));
}

// Trial.

#[test]
fn a_trial_ends_when_confirmed() {
    let mut d = Dev::alices();
    d.push_counter(1, 20).unwrap();
    assert_eq!(d.k.app_state(), AppState::Trial);
    d.k.confirm().unwrap();
    assert_eq!(d.k.app_state(), AppState::Confirmed);
    for _ in 0..5 {
        d.reset(false);
        assert_eq!(
            (d.answer(), d.k.app_state()),
            (Some(1), AppState::Confirmed)
        );
    }
    assert_eq!(d.k.app_failed(&mut 0), Ok(false));
    assert_eq!(d.reloaded(), Some(1));
}

#[test]
fn confirming_twice_writes_nothing() {
    let mut d = Dev::running(1, 20);
    untouched(&mut d, "confirm", |d| d.k.confirm().unwrap());
}

#[test]
fn an_app_that_did_not_run_cannot_be_confirmed() {
    let mut d = Dev::alices();
    d.push_counter(1, 20).unwrap();
    let mut k = Dev::on(d.snapshot()).k;
    k.boot(false, &mut 0).unwrap();
    assert_eq!(k.confirm(), Err(Error::BadRequest));
}

#[test]
fn a_failed_trial_rolls_back_for_good() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    assert_eq!(d.k.app_failed(&mut 0), Ok(true));
    for _ in 0..2 {
        assert_eq!(d.reloaded(), Some(1));
        assert_eq!(d.k.app_state(), AppState::Confirmed);
        assert_eq!(d.k.seq_floor(), 21, "the floor never drops");
        d.reset(false);
    }
    assert_eq!(d.push_counter(2, 21), Err(Error::Replay));
    // Nothing is left to roll back to.
    d.push_counter(3, 22).unwrap();
    d.k.app_failed(&mut 0).unwrap();
    assert_eq!(d.reloaded(), Some(1));
}

#[test]
fn the_third_boot_on_trial_rolls_back() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    for _ in 0..2 {
        d.reset(false);
        assert_eq!(d.booted, Ok(Booted::Normal));
        assert_eq!((d.answer(), d.k.app_state()), (Some(2), AppState::Trial));
    }
    d.reset(false);
    assert_eq!(d.booted, Ok(Booted::RolledBack));
    assert_eq!(
        (d.answer(), d.k.app_state()),
        (Some(1), AppState::Confirmed)
    );
    assert_eq!(d.k.seq_floor(), 21);
    assert_eq!(d.k.last_error(), Some(Error::AppFailed));
}

#[test]
fn a_failed_first_app_leaves_the_device_idle() {
    let mut d = Dev::alices();
    d.push_counter(1, 20).unwrap();
    assert_eq!(d.k.app_failed(&mut 0), Ok(true));
    assert_eq!((d.reloaded(), d.k.app_state()), (None, AppState::Idle));
    d.reset(false);
    assert_eq!((d.answer(), d.k.app_state()), (None, AppState::Idle));
    d.push_counter(2, 21).unwrap();
    assert_eq!(d.answer(), Some(2));
}

#[test]
fn bad_pushes_in_a_row_return_to_the_last_confirmed_app() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    d.push_counter(3, 22).unwrap();
    d.reset(false);
    d.push_counter(4, 23).unwrap();
    assert_eq!(d.k.app_failed(&mut 0), Ok(true));
    assert_eq!(
        (d.reloaded(), d.k.app_state()),
        (Some(1), AppState::Confirmed)
    );
    assert_eq!(d.k.seq_floor(), 23);
}

/// Or an app that hangs would be tried forever.
#[test]
fn a_trial_that_cannot_be_counted_does_not_run() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    d.flash.0.borrow_mut().fail_next = true;
    d.reset(true);
    assert_eq!(d.booted, Err(Error::Flash));
    assert_eq!((d.answer(), d.k.ownership()), (None, Ownership::Claimed));
    d.reset(true);
    assert_eq!(d.answer(), Some(2));
}

// Crashes.

#[test]
fn a_trial_app_that_hangs_gives_way_to_the_previous_one() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    for want in [Some(2), Some(2), Some(1)] {
        d.reset(true);
        assert_eq!((d.answer(), d.crashes), (want, 0));
    }
    assert_eq!(d.k.app_state(), AppState::Confirmed);
}

#[test]
fn a_confirmed_app_that_keeps_crashing_idles_until_a_commit() {
    let mut d = Dev::running(1, 20);
    for want in [Some(1), Some(1), None, None] {
        d.reset(true);
        assert_eq!(d.answer(), want);
    }
    assert_eq!((d.k.app_state(), d.crashes), (AppState::Idle, 4));
    assert_eq!(d.k.last_error(), Some(Error::AppFailed));
    let bad = policy_breaker();
    let m = bad.manifest(Some(alice()), 21);
    assert_eq!(d.push(&m, &bad), Err(Error::PolicyDenied));
    assert_eq!((d.answer(), d.crashes), (None, 4)); // a failed commit is no recovery
    d.push_counter(2, 21).unwrap();
    assert_eq!((d.answer(), d.crashes), (Some(2), 0));
    assert_eq!(d.k.last_error(), None);
    assert_eq!(d.reloaded(), Some(2));
}

/// An app that behaves for 100 ticks and then hangs, again and again, must not keep the user from
/// ever holding BOOT for 10 seconds.
#[test]
fn an_app_that_hangs_after_every_confirmation_is_stopped() {
    let mut d = Dev::blank();
    let c = counter(1);
    d.push(&c.manifest(None, 1), &c).unwrap();
    for boot in 0..3 {
        assert_eq!(d.answer(), Some(1), "boot {boot}");
        // 100 good ticks, then nothing until the watchdog fires.
        for tick in 0..100 {
            d.k.healthy(1_000 + 10 * tick, &mut d.crashes);
        }
        d.k.confirm().unwrap();
        d.reset(true);
        assert_eq!(d.crashes, boot + 1);
    }
    // Neither another restart nor time spent idle brings it back.
    for abnormal in [false, true, false] {
        d.reset(abnormal);
        assert_eq!((d.answer(), d.k.app_state()), (None, AppState::Idle));
        d.k.healthy(0, &mut d.crashes);
        d.k.healthy(10 * HEALTHY_MS, &mut d.crashes);
        assert!(d.crashes >= 3);
    }
    d.k.factory_reset(&mut d.crashes).unwrap();
    assert_eq!(d.k.ownership(), Ownership::Unclaimed);
}

#[test]
fn a_restart_does_not_forgive_crashes() {
    let mut d = Dev::running(1, 20);
    for (abnormal, crashes) in [(true, 1), (false, 1), (true, 2), (false, 2), (true, 3)] {
        d.reset(abnormal);
        assert_eq!(d.crashes, crashes);
    }
    assert_eq!(d.answer(), None);
    // A power cycle does.
    d = Dev::on(d.snapshot());
    assert_eq!((d.answer(), d.crashes), (Some(1), 0));
}

#[test]
fn ten_healthy_minutes_forgive_crashes() {
    let mut d = Dev::running(1, 20);
    d.reset(true);
    d.reset(true);
    // Counted from the first call after a load, whatever the clock says.
    d.k.healthy(5_000, &mut d.crashes);
    d.k.healthy(5_000 + HEALTHY_MS - 1, &mut d.crashes);
    assert_eq!(d.crashes, 2);
    // An app that failed and was loaded again starts over.
    assert_eq!(d.k.app_failed(&mut d.crashes), Ok(false));
    d.load();
    d.k.healthy(5_000 + HEALTHY_MS, &mut d.crashes);
    d.k.healthy(5_000 + 2 * HEALTHY_MS - 1, &mut d.crashes);
    assert_eq!(d.crashes, 2);
    d.k.healthy(5_000 + 2 * HEALTHY_MS, &mut d.crashes);
    assert_eq!(d.crashes, 0);
    d.reset(true);
    assert_eq!((d.answer(), d.crashes), (Some(1), 1));
    // A clock that runs backwards forgives nothing.
    d.k.healthy(u64::MAX, &mut d.crashes);
    d.k.healthy(0, &mut d.crashes);
    assert_eq!(d.crashes, 1);
}

#[test]
fn a_rollback_forgives_crashes() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    d.crashes = 2;
    assert_eq!(d.k.app_failed(&mut d.crashes), Ok(true));
    assert_eq!(d.crashes, 0);
    d.reset(true);
    assert_eq!((d.answer(), d.crashes), (Some(1), 1));
    d.crashes = u8::MAX; // RTC memory can hold anything
    d.reset(true);
    assert_eq!((d.answer(), d.crashes), (None, u8::MAX));
}

#[test]
fn crashes_without_an_app_do_not_count() {
    let mut d = Dev::alices();
    for _ in 0..5 {
        d.reset(true);
    }
    assert_eq!(d.crashes, 0);
}

/// The count belongs to the app that crashed, not to the one that takes over.
#[test]
fn an_app_that_takes_over_starts_with_no_crashes() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    d.k.confirm().unwrap();
    d.reset(true);
    d.reset(true);
    let c = counter(2);
    d.damage(&c.cells.iter().find(|(h, _)| *h != c.root).unwrap().1);
    // A takeover that cannot be saved is none.
    d.flash.0.borrow_mut().fail_next = true;
    assert_eq!((d.reloaded(), d.crashes), (None, 2));
    assert_eq!((d.reloaded(), d.crashes), (Some(1), 0));
    d.reset(true);
    assert_eq!((d.answer(), d.crashes), (Some(1), 1));
}

#[test]
fn an_owner_change_that_replaces_the_app_forgives_crashes() {
    let (a, b) = (alice(), bob());
    let (one, two) = (counter(1), counter(2));
    let mut d = Dev::blank();
    d.k.accept_claim(&claim(10, &[a.pk, b.pk]), &mut d.crashes)
        .unwrap();
    d.push(&one.manifest(Some(b), 20), &one).unwrap();
    d.k.confirm().unwrap();
    d.push(&two.manifest(Some(a), 21), &two).unwrap();
    d.k.confirm().unwrap();
    for _ in 0..3 {
        d.reset(true);
    }
    assert_eq!((d.answer(), d.crashes), (None, 3));
    // Alice's app stays, and so does its count.
    let keep = change(a, DEVICE, 22, &[b.pk, a.pk]);
    d.k.change_owners(&keep, &mut d.crashes).unwrap();
    assert_eq!((d.reloaded(), d.crashes), (None, 3));
    let drop = change(a, DEVICE, 23, &[b.pk]);
    d.flash.0.borrow_mut().fail_next = true;
    let r = d.k.change_owners(&drop, &mut d.crashes);
    assert_eq!((r, d.crashes), (Err(Error::Flash), 3));
    assert_eq!(d.reloaded(), None);
    d.k.change_owners(&drop, &mut d.crashes).unwrap();
    assert_eq!((d.reloaded(), d.crashes), (Some(1), 0));
}

/// A commit can land although it reports an error. The new app must not pay for the old one.
#[test]
fn an_app_from_a_commit_that_seemed_to_fail_starts_with_no_crashes() {
    let half_known = |crashes| {
        let mut d = Dev::running(1, 20);
        for _ in 0..crashes {
            d.reset(true);
        }
        // Found by trying: the read-back of the new bank fails once, and everything else works.
        let c = counter(2);
        d.fill(&c.manifest(Some(alice()), 21), &c).unwrap();
        let writes = {
            let mut twin = Dev::on(d.snapshot());
            twin.fill(&c.manifest(Some(alice()), 21), &c).unwrap();
            let before = twin.mutations();
            twin.commit().unwrap();
            twin.mutations() - before
        };
        let mut flash = d.flash.0.borrow_mut();
        flash.fail_reads_after = Some(flash.mutations + writes);
        drop(flash);
        let r = d.k.commit(&mut d.arena, &mut d.crashes);
        assert_eq!((r, d.k.seq_floor()), (Err(Error::Flash), 21));
        d
    };
    // Running on without a restart.
    let mut d = half_known(2);
    assert_eq!((d.reloaded(), d.crashes), (Some(2), 0));
    d.k.confirm().unwrap();
    d.reset(true);
    assert_eq!((d.answer(), d.crashes), (Some(2), 1));
    // `boot` alone does it, because the `load` after it may fail.
    let (d, mut crashes) = (half_known(3), 3);
    Dev::kernel(&d.flash).boot(false, &mut crashes).unwrap();
    assert_eq!(crashes, 0);
    // Restarting first, even when the old app was no longer allowed to run.
    for crashes in [2, 3] {
        let mut d = half_known(crashes);
        d.reset(false);
        assert_eq!((d.answer(), d.crashes), (Some(2), 0), "{crashes}");
    }
}

#[test]
fn a_new_owner_and_a_factory_reset_forgive_crashes() {
    let mut d = Dev::running(1, 20);
    d.crashes = 3;
    d.flash.0.borrow_mut().fail_next = true;
    assert_eq!(d.k.factory_reset(&mut d.crashes), Err(Error::Flash));
    assert_eq!(d.crashes, 3);
    d.k.factory_reset(&mut d.crashes).unwrap();
    assert_eq!(d.crashes, 0);
    d.crashes = 3;
    d.reset(false);
    assert_eq!(d.k.last_error(), Some(Error::AppFailed));
    d.k.accept_claim(&claim(10, &[alice().pk]), &mut d.crashes)
        .unwrap();
    assert_eq!(d.crashes, 0);
    d.reset(false);
    assert_eq!(d.k.last_error(), None);
}

// Loading.

#[test]
fn a_damaged_app_gives_way_to_the_previous_one_for_good() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    d.k.confirm().unwrap();
    let c = counter(2);
    let root = c.cells.iter().find(|(h, _)| *h != c.root).unwrap();
    let good = d.snapshot();
    d.damage(&root.1);
    d.reset(false);
    assert_eq!(
        (d.answer(), d.k.app_state()),
        (Some(1), AppState::Confirmed)
    );
    assert_eq!(d.k.last_error(), Some(Error::MissingCells));
    assert_eq!(d.k.seq_floor(), 21);
    // Persistent: healing the cell does not bring the failed app back.
    let cells = (CELLS_BASE - STATE_BASE) as usize;
    d.flash.0.borrow_mut().mem[cells..].copy_from_slice(&good.mem[cells..]);
    d.reset(false);
    assert_eq!(d.answer(), Some(1));
}

/// A read error says nothing about the app, so it must not cost the user the newer one.
#[test]
fn a_read_error_never_rolls_back() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    d.k.confirm().unwrap();
    for (errors, want) in [(1, Some(2)), (2, Some(2)), (usize::MAX, None)] {
        let mutations = d.mutations();
        d.flash.0.borrow_mut().fail_reads = errors;
        assert_eq!(d.reloaded(), want, "{errors} errors");
        assert_eq!(d.mutations(), mutations, "{errors} errors");
    }
    assert_eq!(d.k.last_error(), Some(Error::Flash));
    assert_eq!(
        (d.k.app_state(), d.k.ownership()),
        (AppState::Idle, Ownership::Claimed)
    );
    d.flash.0.borrow_mut().fail_reads = 0;
    assert_eq!(d.reloaded(), Some(2));
    d.reset(false);
    assert_eq!(
        (d.answer(), d.k.app_state()),
        (Some(2), AppState::Confirmed)
    );
}

/// Nor may the previous app take over before it has been read in full.
#[test]
fn a_read_error_in_the_previous_app_saves_nothing() {
    // The active app fails its signature check, which reads no flash.
    let one = counter(1);
    let good = one.manifest(Some(alice()), 20);
    let mut bad = good.clone();
    *bad.last_mut().unwrap() ^= 1;
    let mut d = crafted(&[&one], |s| {
        s.set_owners([alice().pk].iter()).unwrap();
        s.active.set(&bad).unwrap();
        s.prev.set(&good).unwrap();
    });
    // Booting `d` promoted the previous app, so put the damaged state back and do it by hand.
    let mut flash = d.snapshot();
    let mut s = Box::new(State::new());
    s.load(&mut flash, &mut vec![0; BANK]).unwrap();
    s.active.set(&bad).unwrap();
    s.prev.set(&good).unwrap();
    s.save_both(&mut flash, &mut vec![0; BANK]).unwrap();
    d.flash.0.borrow_mut().mem = flash.mem;
    let config = Config {
        target: BOARD,
        device_id: DEVICE,
    };
    let mut k = Box::new(Kernel::new(d.flash.clone(), config));
    k.boot(false, &mut 0).unwrap();
    let mutations = d.mutations();
    d.flash.0.borrow_mut().fail_reads = usize::MAX;
    assert_eq!(k.load(&mut d.arena, &mut 0), None);
    assert_eq!(k.last_error(), Some(Error::Flash));
    assert_eq!(d.mutations(), mutations);
    d.flash.0.borrow_mut().fail_reads = 0;
    assert!(k.load(&mut d.arena, &mut 0).is_some());
    assert_eq!(k.app_state(), AppState::Confirmed);
}

#[test]
fn with_both_apps_damaged_the_device_idles_and_recovers() {
    let mut d = Dev::running(1, 20);
    d.push_counter(2, 21).unwrap();
    for n in [1, 2] {
        let c = counter(n);
        d.damage(&c.cells.iter().find(|(h, _)| *h != c.root).unwrap().1);
    }
    let mutations = d.mutations();
    assert_eq!(d.reloaded(), None);
    assert_eq!(d.mutations(), mutations);
    assert_eq!(
        (d.k.app_state(), d.k.ownership()),
        (AppState::Idle, Ownership::Claimed)
    );
    d.push_counter(3, 22).unwrap();
    assert_eq!(d.answer(), Some(3));
}

/// Flash contents are not proof: whatever is stored must still carry an owner's signature.
#[test]
fn the_signature_is_checked_at_every_boot() {
    let (one, two) = (counter(1), counter(2));
    let good = one.manifest(Some(alice()), 20);
    for (m, want) in [
        (two.manifest(None, 21), Error::Unsigned),
        (two.manifest(Some(stranger()), 21), Error::UnknownKey),
        (
            {
                let mut m = two.manifest(Some(alice()), 21);
                m[24] ^= 1;
                m
            },
            Error::BadSignature,
        ),
    ] {
        let state = |prev: &[u8], s: &mut State| {
            s.set_owners([alice().pk].iter()).unwrap();
            s.active.set(&m).unwrap();
            s.prev.set(prev).unwrap();
        };
        let d = crafted(&[&one, &two], |s| state(&good, s));
        assert_eq!((d.answer(), d.k.last_error()), (Some(1), Some(want)));
        // The previous app gets no more trust than the active one.
        let d = crafted(&[&one, &two], |s| state(&m, s));
        assert_eq!((d.answer(), d.k.last_error()), (None, Some(want)));
    }
}

// Claims.

#[test]
fn a_claim_wipes_the_app_and_sets_the_floor() {
    let mut d = Dev::blank();
    let c = counter(1);
    // Even an app that the new owner signed.
    d.push(&c.manifest(Some(alice()), 1), &c).unwrap();
    let request = claim(10, &[alice().pk, bob().pk]);
    untouched(&mut d, "check_claim", |d| {
        let fp = Claim::parse(&request).unwrap().fingerprint();
        assert_eq!(d.k.check_claim(&request), Ok(fp));
        assert_eq!(d.k.check_claim(&request[1..]), Err(Error::Malformed));
        assert_eq!(
            d.k.accept_claim(&request[1..], &mut d.crashes),
            Err(Error::Malformed)
        );
    });
    d.k.accept_claim(&request, &mut d.crashes).unwrap();
    for _ in 0..2 {
        assert_eq!(d.k.ownership(), Ownership::Claimed);
        assert_eq!(d.k.owners(), &[alice().pk, bob().pk]);
        assert_eq!((d.k.seq_floor(), d.k.app_state()), (10, AppState::Idle));
        assert_eq!(d.reloaded(), None);
        d.reset(false);
    }
    assert_eq!(d.push(&c.manifest(None, 11), &c), Err(Error::Unsigned));
    d.push(&c.manifest(Some(bob()), 11), &c).unwrap();
    assert_eq!(d.answer(), Some(1));
}

#[test]
fn a_second_claim_is_refused() {
    let mut d = Dev::running(1, 20);
    let request = claim(30, &[stranger().pk]);
    untouched(&mut d, "claim", |d| {
        assert_eq!(d.k.check_claim(&request), Err(Error::AlreadyClaimed));
        assert_eq!(
            d.k.accept_claim(&request, &mut d.crashes),
            Err(Error::AlreadyClaimed)
        );
    });
}

/// Ownership is in both banks, so damage to either cannot undo a claim or an owner change.
#[test]
fn damage_to_one_bank_never_brings_back_older_ownership() {
    let mut d = Dev::alices();
    d.k.change_owners(&change(alice(), DEVICE, 11, &[bob().pk]), &mut 0)
        .unwrap();
    let mut reset = Dev::running(1, 20);
    reset.k.factory_reset(&mut reset.crashes).unwrap();
    for (d, want) in [
        (Dev::alices(), Some(alice())),
        (d, Some(bob())),
        (reset, None),
    ] {
        for bank in 0..2 {
            let mut flash = d.snapshot();
            flash.mem[bank * BANK + 70] ^= 1;
            let d = Dev::on(flash);
            let want: Vec<_> = want.iter().map(|k| k.pk).collect();
            assert_eq!(d.k.owners(), &want[..], "bank {bank}");
            assert_ne!(d.k.ownership(), Ownership::Corrupt);
        }
    }
}

#[test]
fn a_manifest_signed_before_a_reset_cannot_be_replayed_after_it() {
    let mut d = Dev::running(1, 20);
    let c = counter(1);
    let old = c.manifest(Some(alice()), 20);
    d.k.factory_reset(&mut d.crashes).unwrap();
    d.k.accept_claim(&claim(25, &[alice().pk]), &mut d.crashes)
        .unwrap();
    assert_eq!(d.k.offer(&old), Err(Error::Replay));
    assert_eq!(
        d.k.offer(&c.manifest(Some(alice()), 25)),
        Err(Error::Replay)
    );
    d.push(&c.manifest(Some(alice()), 26), &c).unwrap();
}

// Owner changes.

#[test]
fn owners_are_added_rotated_and_removed() {
    let mut d = Dev::running(1, 20);
    let (a, b) = (alice(), bob());
    d.k.change_owners(&change(a, DEVICE, 21, &[a.pk, b.pk]), &mut 0)
        .unwrap();
    assert_eq!((d.k.owners(), d.k.seq_floor()), (&[a.pk, b.pk][..], 21));
    assert_eq!(
        (d.answer(), d.k.app_state()),
        (Some(1), AppState::Confirmed)
    );
    assert_eq!(d.reloaded(), Some(1));

    let c = counter(2);
    d.push(&c.manifest(Some(b), 22), &c).unwrap();
    d.k.change_owners(&change(b, DEVICE, 23, &[b.pk]), &mut 0)
        .unwrap();
    d.reset(false);
    assert_eq!((d.k.owners(), d.answer()), (&[b.pk][..], Some(2)));
    assert_eq!(d.k.app_state(), AppState::Trial); // changing owners proves nothing about the app
    assert_eq!(d.k.offer(&c.manifest(Some(a), 24)), Err(Error::UnknownKey));
    let back = change(a, DEVICE, 24, &[a.pk]);
    assert_eq!(d.k.change_owners(&back, &mut 0), Err(Error::UnknownKey));
    // Alice's app was dropped, so a rollback cannot bring it back, even once she is an owner again.
    let again = change(b, DEVICE, 24, &[a.pk, b.pk]);
    d.k.change_owners(&again, &mut 0).unwrap();
    assert_eq!(d.k.app_failed(&mut 0), Ok(true));
    assert_eq!(d.reloaded(), None);
}

#[test]
fn a_removed_owners_app_is_dropped() {
    let mut d = Dev::running(1, 20);
    d.k.change_owners(&change(alice(), DEVICE, 21, &[bob().pk]), &mut 0)
        .unwrap();
    assert_eq!(d.k.app_state(), AppState::Idle);
    assert_eq!(d.reloaded(), None);
    d.reset(false);
    assert_eq!((d.answer(), d.k.owners()), (None, &[bob().pk][..]));
}

#[test]
fn the_previous_app_takes_over_when_only_it_survives_an_owner_change() {
    let (a, b) = (alice(), bob());
    let (one, two) = (counter(1), counter(2));
    let mut d = Dev::blank();
    d.k.accept_claim(&claim(10, &[a.pk, b.pk]), &mut d.crashes)
        .unwrap();
    d.push(&one.manifest(Some(b), 20), &one).unwrap();
    d.k.confirm().unwrap();
    d.push(&two.manifest(Some(a), 21), &two).unwrap(); // still on trial
    d.k.change_owners(&change(a, DEVICE, 22, &[b.pk]), &mut 0)
        .unwrap();
    assert_eq!(d.reloaded(), Some(1));
    assert_eq!(
        (d.k.app_state(), d.k.seq_floor()),
        (AppState::Confirmed, 22)
    );
}

#[test]
fn other_owner_changes_are_refused() {
    let mut d = Dev::running(1, 20);
    let (a, s) = (alice(), stranger());
    let mut other = DEVICE;
    other[5] ^= 1;
    let good = change(a, DEVICE, 21, &[a.pk, bob().pk]);
    let mut tampered = good.clone();
    tampered[32 + 2592 + 100] ^= 1; // the key being added
    for (what, c, want) in [
        (
            "other device",
            change(a, other, 21, &[a.pk]),
            Error::WrongDevice,
        ),
        ("same seq", change(a, DEVICE, 20, &[a.pk]), Error::Replay),
        ("lower seq", change(a, DEVICE, 1, &[a.pk]), Error::Replay),
        (
            "stranger",
            change(s, DEVICE, 21, &[a.pk, s.pk]),
            Error::UnknownKey,
        ),
        ("tampered", tampered, Error::BadSignature),
        ("truncated", good[1..].to_vec(), Error::Malformed),
    ] {
        untouched(&mut d, what, |d| {
            assert_eq!(d.k.change_owners(&c, &mut 0), Err(want), "{what}");
        });
    }
    let mut blank = Dev::blank();
    assert_eq!(blank.k.change_owners(&good, &mut 0), Err(Error::NotClaimed));
    d.k.change_owners(&good, &mut 0).unwrap();
    assert_eq!(d.k.change_owners(&good, &mut 0), Err(Error::Replay));
}

// Pending uploads across ownership changes.

#[test]
fn a_pending_app_does_not_survive_a_change_of_ownership() {
    let c = counter(2);
    type Act = fn(&mut Dev);
    let acts: [(&str, bool, Act); 3] = [
        ("claim", false, |d| {
            d.k.accept_claim(&claim(1, &[alice().pk]), &mut d.crashes)
                .unwrap()
        }),
        ("owner change", true, |d| {
            d.k.change_owners(&change(alice(), DEVICE, 11, &[alice().pk]), &mut 0)
                .unwrap()
        }),
        ("reset", true, |d| {
            d.k.factory_reset(&mut d.crashes).unwrap()
        }),
    ];
    for (what, owned, act) in acts {
        let mut d = if owned { Dev::alices() } else { Dev::blank() };
        d.fill(&c.manifest(Some(alice()), 50), &c).unwrap();
        act(&mut d);
        assert_eq!(d.commit(), Err(Error::NothingPending), "{what}");
        let cell = &c.cells[0].1;
        assert_eq!(d.k.put_cell(cell), Err(Error::NothingPending), "{what}");
        assert_eq!((d.answer(), d.k.app_state()), (None, AppState::Idle));
    }
}

// Corrupt state and factory reset.

#[test]
fn a_corrupt_device_refuses_everything_but_a_reset() {
    let mut d = Dev::running(1, 20);
    d.corrupt();
    let c = counter(2);
    let mut arena = d.arena.clone();
    for abnormal in [false, true] {
        d.reset(abnormal);
        assert_eq!(d.booted, Err(Error::Corrupt));
        assert_eq!(d.k.ownership(), Ownership::Corrupt);
        assert_eq!((d.k.app_state(), d.answer()), (AppState::Idle, None));
        assert_eq!(d.k.load(&mut arena, &mut 0), None);
        assert!(d.k.running().is_none());
        let request = claim(30, &[stranger().pk]);
        assert_eq!(d.k.check_claim(&request), Err(Error::Corrupt));
        assert_eq!(
            d.k.accept_claim(&request, &mut d.crashes),
            Err(Error::Corrupt)
        );
        for key in [None, Some(alice())] {
            assert_eq!(d.k.offer(&c.manifest(key, 30)), Err(Error::Corrupt));
        }
        assert_eq!(d.k.put_cell(&c.cells[0].1), Err(Error::Corrupt));
        assert_eq!(d.k.commit(&mut arena, &mut 0), Err(Error::Corrupt));
        assert_eq!(d.k.confirm(), Err(Error::Corrupt));
        assert_eq!(d.k.app_failed(&mut 0), Err(Error::Corrupt));
        let request = change(alice(), DEVICE, 30, &[alice().pk]);
        assert_eq!(d.k.change_owners(&request, &mut 0), Err(Error::Corrupt));
        assert_eq!(d.mutations(), Dev::running(1, 20).mutations());
    }
    d.k.factory_reset(&mut d.crashes).unwrap();
    assert_eq!(d.k.ownership(), Ownership::Unclaimed);
    d.reset(false);
    assert_eq!(d.k.ownership(), Ownership::Unclaimed);
    d.push(&c.manifest(None, 1), &c).unwrap();
    assert_eq!(d.answer(), Some(2));
}

#[test]
fn a_reset_forgets_owners_apps_and_cells() {
    let mut d = Dev::running(1, 20);
    d.k.factory_reset(&mut d.crashes).unwrap();
    for _ in 0..2 {
        assert_eq!(d.k.ownership(), Ownership::Unclaimed);
        assert_eq!((d.k.seq_floor(), d.k.app_state()), (0, AppState::Idle));
        assert_eq!(d.reloaded(), None);
        d.reset(false);
    }
    let cells = (CELLS_BASE - STATE_BASE) as usize;
    assert!(d.snapshot().mem[cells..].iter().all(|b| *b == 0xFF));
}

/// A device whose flash cannot be read must not look unclaimed.
#[test]
fn unreadable_flash_is_corrupt_not_unclaimed() {
    let mut d = Dev::running(1, 20);
    let c = counter(2);
    d.fill(&c.manifest(Some(alice()), 21), &c).unwrap();
    d.flash.0.borrow_mut().dead = true;
    assert_eq!(d.commit(), Err(Error::Flash));
    assert_eq!(
        d.k.change_owners(&change(alice(), DEVICE, 21, &[bob().pk]), &mut 0),
        Err(Error::Flash)
    );
    assert_eq!(d.k.ownership(), Ownership::Corrupt);
    assert_eq!(
        d.k.accept_claim(&claim(1, &[bob().pk]), &mut d.crashes),
        Err(Error::Flash)
    );
    d.reset(false);
    assert_eq!(
        (d.booted, d.k.ownership()),
        (Err(Error::Flash), Ownership::Corrupt)
    );
    d.flash.0.borrow_mut().power_on();
    d.reset(false);
    assert_eq!((d.answer(), d.k.owners()), (Some(1), &[alice().pk][..]));
}

/// Told apart from corruption, because the cure for that destroys everything.
#[test]
fn a_state_that_cannot_be_read_locks_the_device_until_it_can() {
    for errors in 1..=2 {
        let mut d = Dev::running(1, 20);
        let mut k = Dev::kernel(&d.flash);
        d.flash.0.borrow_mut().fail_reads = errors;
        assert_eq!(k.boot(false, &mut 0), Ok(Booted::Normal), "{errors}");
        assert_eq!(k.ownership(), Ownership::Claimed);
        d.reset(false);
        assert_eq!(d.answer(), Some(1));
    }
    let d = Dev::running(1, 20);
    let mut k = Dev::kernel(&d.flash);
    let mutations = d.mutations();
    d.flash.0.borrow_mut().fail_reads = usize::MAX;
    assert_eq!(k.boot(false, &mut 0), Err(Error::Flash));
    d.flash.0.borrow_mut().fail_reads = 0;
    assert_eq!(k.ownership(), Ownership::Corrupt);
    assert_eq!(
        (k.ready(), k.last_error()),
        (Err(Error::Flash), Some(Error::Flash))
    );
    let c = claim(30, &[stranger().pk]);
    assert_eq!(k.check_claim(&c), Err(Error::Flash));
    assert_eq!(k.accept_claim(&c, &mut 0), Err(Error::Flash));
    assert_eq!(k.offer(&counter(2).manifest(None, 30)), Err(Error::Flash));
    assert_eq!(d.mutations(), mutations);
    // A restart is all it takes.
    assert_eq!(k.boot(false, &mut 0), Ok(Booted::Normal));
    assert_eq!((k.ready(), k.ownership()), (Ok(()), Ownership::Claimed));

    let mut d = Dev::running(1, 20);
    d.corrupt();
    d.reset(false);
    assert_eq!(d.k.ready(), Err(Error::Corrupt));
}

/// Blank flash means unclaimed, so it is not believed from a chip that just failed.
#[test]
fn a_blank_state_right_after_a_read_error_is_not_believed() {
    let flash = Dev::on(SimFlash::new()).flash;
    flash.0.borrow_mut().mem.fill(0xFF);
    flash.0.borrow_mut().fail_reads = 1;
    let mut k = Dev::kernel(&flash);
    assert_eq!(k.boot(false, &mut 0), Err(Error::Flash));
    assert_eq!(k.ownership(), Ownership::Corrupt);
    assert_eq!(k.boot(false, &mut 0), Ok(Booted::Normal));
    assert_eq!(k.ownership(), Ownership::Unclaimed);
}

/// A write that fails while the flash keeps working leaves the old state in charge.
#[test]
fn a_failed_write_leaves_the_old_state() {
    let mut d = Dev::running(1, 20);
    let c = counter(2);
    d.fill(&c.manifest(Some(alice()), 21), &c).unwrap();
    d.flash.0.borrow_mut().fail_next = true;
    assert_eq!(d.commit(), Err(Error::Flash));
    assert_eq!(d.k.last_error(), Some(Error::Flash));
    assert_eq!(
        (d.answer(), d.k.app_state()),
        (Some(1), AppState::Confirmed)
    );
    assert_eq!(d.k.seq_floor(), 20);

    d.flash.0.borrow_mut().fail_next = true;
    let rotate = change(alice(), DEVICE, 21, &[bob().pk]);
    assert_eq!(d.k.change_owners(&rotate, &mut 0), Err(Error::Flash));
    assert_eq!(d.k.owners(), &[alice().pk]);
    assert_eq!(d.reloaded(), Some(1));

    let mut d = Dev::blank();
    d.flash.0.borrow_mut().fail_next = true;
    let request = claim(10, &[alice().pk]);
    assert_eq!(
        d.k.accept_claim(&request, &mut d.crashes),
        Err(Error::Flash)
    );
    assert_eq!(d.k.ownership(), Ownership::Unclaimed);
    d.k.accept_claim(&request, &mut d.crashes).unwrap();
}

#[test]
fn the_running_manifest_matches_the_arena() {
    let mut d = Dev::running(1, 20);
    let root = |d: &Dev| d.k.running().map(|m: Manifest| (m.root(), m.seq()));
    assert_eq!(root(&d), Some((counter(1).root, 20)));
    d.push_counter(2, 21).unwrap();
    assert_eq!(root(&d), Some((counter(2).root, 21)));
    d.k.app_failed(&mut 0).unwrap();
    assert_eq!(root(&d), None); // the failed app is still in the arena
    d.load();
    assert_eq!(root(&d), Some((counter(1).root, 20)));
}
