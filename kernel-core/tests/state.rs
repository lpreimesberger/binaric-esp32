mod common;
use common::SimFlash;
use kernel_core::manifest::MAX_MANIFEST;
use kernel_core::state::*;
use kernel_core::Error;

/// The documented bank layout: a 64-byte header with the checksum at 16..48.
const HEAD: usize = 64;

fn body_end(bank: &[u8]) -> usize {
    HEAD + u32::from_le_bytes(bank[12..16].try_into().unwrap()) as usize
}
fn checksum(bank: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&bank[..16]).update(&bank[HEAD..body_end(bank)]);
    *h.finalize().as_bytes()
}
/// Rewrites a bank's generation and repairs its checksum.
fn set_generation(bank: &mut [u8], g: u32) {
    bank[8..12].copy_from_slice(&g.to_le_bytes());
    let sum = checksum(bank);
    bank[16..48].copy_from_slice(&sum);
}
/// A device whose only written bank is bank 0.
fn one_bank() -> SimFlash {
    let mut f = SimFlash::new();
    let mut s = State::new();
    s.seq_floor = 5;
    s.save(&mut f, &mut vec![0; BANK]).unwrap();
    f.power_on();
    f
}

fn load(f: &mut SimFlash) -> (Loaded, Box<State>) {
    let (mut s, mut buf) = (Box::new(State::new()), vec![0; BANK]);
    let l = s.load(f, &mut buf).unwrap();
    (l, s)
}

#[test]
fn blank_flash_is_fresh() {
    assert_eq!(load(&mut SimFlash::new()).0, Loaded::Fresh);
}

#[test]
fn saves_and_reloads() {
    let mut f = SimFlash::new();
    let (_, mut s) = load(&mut f);
    let mut buf = vec![0; BANK];
    for floor in 1..=5 {
        s.seq_floor = floor;
        s.set_owners([[floor as u8; 2592]].iter()).unwrap();
        s.active.set(&[floor as u8; 100]).unwrap();
        s.save(&mut f, &mut buf).unwrap();
        let (l, r) = load(&mut f);
        assert_eq!(
            (l, r.seq_floor, r.active.get()),
            (Loaded::Valid, floor, &[floor as u8; 100][..])
        );
        assert_eq!(r.owners(), &[[floor as u8; 2592]]);
    }
}

#[test]
fn any_power_cut_leaves_old_or_new() {
    let mut base = SimFlash::new();
    let (_, mut s) = load(&mut base);
    let mut buf = vec![0; BANK];
    s.seq_floor = 1;
    s.save_both(&mut base, &mut buf).unwrap();
    let mut count = base.clone();
    count.power_on();
    let mut t = load(&mut count).1;
    t.seq_floor = 2;
    t.save_both(&mut count, &mut buf).unwrap();
    // Per bank: 8 erases, the body, then the header.
    assert_eq!(count.mutations, 20);
    assert!(!load(&mut count).1.unsynced);
    for cut in 0..count.mutations {
        let mut f = base.clone();
        f.power_on();
        let mut t = load(&mut f).1;
        f.cut_at = Some(cut);
        t.seq_floor = 2;
        assert!(t.save_both(&mut f, &mut buf).is_err());
        f.power_on();
        let (l, r) = load(&mut f);
        assert_eq!(l, Loaded::Valid, "cut {cut}");
        // Mutation 9 is the first header: until it lands the old state holds.
        let want = if cut <= 9 { (1, false) } else { (2, true) };
        assert_eq!((r.seq_floor, r.unsynced), want, "cut {cut}");
    }
}

#[test]
fn a_half_finished_ownership_write_asks_for_sync() {
    let mut f = SimFlash::new();
    let mut buf = vec![0; BANK];
    let mut s = State::new();
    s.save_both(&mut f, &mut buf).unwrap();
    assert!(!load(&mut f).1.unsynced);
    f.power_on();
    f.cut_at = Some(10); // 8 erases, body and header of the first bank, then the second bank
    s.set_owners([[7; 2592]].iter()).unwrap();
    assert!(s.save_both(&mut f, &mut buf).is_err());
    f.power_on();
    let (l, mut r) = load(&mut f);
    assert_eq!((l, r.owners().len(), r.unsynced), (Loaded::Valid, 1, true));
    r.save(&mut f, &mut buf).unwrap();
    assert!(!load(&mut f).1.unsynced);
}

#[test]
fn damage_during_an_update_is_corrupt_not_fresh() {
    let mut f = SimFlash::new();
    let mut buf = vec![0; BANK];
    let mut s = State::new();
    s.set_owners([[7; 2592]].iter()).unwrap();
    s.save_both(&mut f, &mut buf).unwrap(); // the second write went to bank 1
    f.mem[..BANK].fill(0xFF); // power lost after erasing the older bank
    assert_eq!(load(&mut f).0, Loaded::Valid);
    f.mem[BANK + 100] ^= 1;
    assert_eq!(load(&mut f).0, Loaded::Corrupt);
}

#[test]
fn damage_after_a_claim_is_corrupt_not_fresh() {
    let mut f = SimFlash::new();
    let mut s = State::new();
    let mut buf = vec![0; BANK];
    s.set_owners([[7; 2592]].iter()).unwrap();
    s.save_both(&mut f, &mut buf).unwrap();
    f.mem[100] ^= 1;
    let (l, r) = load(&mut f); // one good bank is enough
    assert_eq!((l, r.owners().len()), (Loaded::Valid, 1));
    f.mem[BANK + 100] ^= 1;
    assert_eq!(load(&mut f).0, Loaded::Corrupt);
}

/// NOR header writes can stop after any byte, leaving the rest 0xFF.
/// This cannot detect 32-bit overflow, because the PC has a 64-bit usize.
#[test]
fn a_header_torn_at_any_byte_never_panics() {
    // Bank 0 holds floor 5; `newer` adds floor 6 in bank 1.
    let good = one_bank();
    let mut newer = good.clone();
    let mut s = load(&mut newer).1;
    s.seq_floor = 6;
    s.save(&mut newer, &mut vec![0; BANK]).unwrap();
    for n in 0..HEAD {
        let mut over_good = newer.clone();
        over_good.mem[BANK + n..BANK + HEAD].fill(0xFF);
        let (l, r) = load(&mut over_good);
        // Bytes 48..64 are zeros outside the checksum: only the checksum must have landed.
        let want = if n < 48 { 5 } else { 6 };
        assert_eq!((l, r.seq_floor), (Loaded::Valid, want), "byte {n}");

        let mut over_blank = good.clone();
        over_blank.mem[n..HEAD].fill(0xFF);
        let want = match n {
            0 => Loaded::Fresh,
            1..48 => Loaded::Corrupt,
            _ => Loaded::Valid,
        };
        assert_eq!(load(&mut over_blank).0, want, "byte {n}");
    }
}

#[test]
fn the_checksum_covers_the_header_and_body() {
    let good = one_bank();
    // Pins generation and length into the checksum, which flipping them cannot show for length.
    assert_eq!(good.mem[16..48], checksum(&good.mem[..BANK]));
    let end = body_end(&good.mem);
    for i in (0..48).chain((HEAD..end).step_by(7)).chain([end - 1]) {
        let mut f = good.clone();
        f.mem[i] ^= 1;
        assert_eq!(load(&mut f).0, Loaded::Corrupt, "byte {i}");
    }
}

/// A device whose only written bank holds generation `g`.
fn at_generation(g: u32) -> SimFlash {
    let mut f = one_bank();
    set_generation(&mut f.mem[..BANK], g);
    f
}

#[test]
fn the_generation_never_wraps() {
    let mut buf = vec![0; BANK];
    for g in u32::MAX - 2..=u32::MAX {
        assert_eq!(load(&mut at_generation(g)).0, Loaded::Corrupt, "{g}");
    }

    // The next generation would be a rejected one: refuse, and touch nothing.
    let mut f = at_generation(u32::MAX - 3);
    let (l, mut s) = load(&mut f);
    assert_eq!(l, Loaded::Valid);
    assert_eq!(s.save(&mut f, &mut buf), Err(Error::Corrupt));
    assert_eq!(f.mutations, 0);

    let mut f = at_generation(u32::MAX - 4);
    let mut s = load(&mut f).1;
    s.seq_floor = 6;
    s.save(&mut f, &mut buf).unwrap();
    assert_eq!(load(&mut f).1.seq_floor, 6);
}

/// A factory reset must work at every generation that loads, and stay power-safe there.
#[test]
fn save_both_works_at_any_generation() {
    let mut buf = vec![0; BANK];
    for g in u32::MAX - 6..=u32::MAX - 3 {
        // 8 erases, the body and the header per bank; the last round has no cut.
        for cut in 0..=20 {
            let mut f = at_generation(g);
            let (l, mut s) = load(&mut f);
            assert_eq!(l, Loaded::Valid);
            s.seq_floor = 6;
            f.cut_at = Some(cut);
            assert_eq!(s.save_both(&mut f, &mut buf).is_ok(), cut == 20);
            f.power_on();
            let (l, r) = load(&mut f);
            assert_eq!(l, Loaded::Valid, "generation {g}, cut {cut}");
            assert!([5, 6].contains(&r.seq_floor));
            assert!(cut < 20 || (r.seq_floor, r.unsynced) == (6, false));
        }
    }
}

#[test]
fn every_field_round_trips() {
    for owners in [1, 4] {
        for trial in 0..=3 {
            let keys: Vec<[u8; 2592]> = (0..owners).map(|i| [10 * trial + i + 1; 2592]).collect();
            let active: Vec<u8> = (0..MAX_MANIFEST).map(|i| (i % 251) as u8 ^ trial).collect();
            let prev: Vec<u8> = (0..MAX_MANIFEST).map(|i| (i % 241) as u8 ^ trial).collect();
            let mut f = SimFlash::new();
            let mut s = Box::new(State::new());
            s.seq_floor = 0x0102_0304 + u32::from(trial);
            s.trial = trial;
            s.set_owners(keys.iter()).unwrap();
            s.active.set(&active).unwrap();
            s.prev.set(&prev).unwrap();
            s.save(&mut f, &mut vec![0; BANK]).unwrap();
            let (l, r) = load(&mut f);
            assert_eq!(l, Loaded::Valid);
            assert_eq!(
                (r.seq_floor, r.trial, r.unsynced),
                (s.seq_floor, trial, false)
            );
            assert_eq!(r.owners(), &keys[..]);
            assert_eq!(r.active.get(), &active[..]);
            assert_eq!(r.prev.get(), &prev[..]);
        }
    }
}

/// The generation and bank are restored too, or a reloaded device overwrites its newest bank.
#[test]
fn a_reloaded_state_writes_the_older_bank_with_a_newer_generation() {
    let mut buf = vec![0; BANK];
    for saves in 1..=4 {
        let mut f = SimFlash::new();
        let mut s = State::new();
        for floor in 1..=saves {
            s.seq_floor = floor;
            s.save(&mut f, &mut buf).unwrap();
        }
        let mut cut = f.clone();
        cut.power_on();
        let mut r = load(&mut cut).1;
        cut.cut_at = Some(8); // the body, after 8 erases
        assert!(r.save(&mut cut, &mut buf).is_err());
        cut.power_on();
        assert_eq!(load(&mut cut).1.seq_floor, saves, "{saves} saves");

        let mut r = load(&mut f).1;
        r.seq_floor = 100;
        r.save(&mut f, &mut buf).unwrap();
        assert_eq!(load(&mut f).1.seq_floor, 100, "{saves} saves");
    }
}

#[test]
fn a_failed_load_leaves_the_state_empty() {
    let mut f = one_bank();
    let mut s = load(&mut f).1;
    s.set_owners([[7; 2592]].iter()).unwrap();
    f.dead = true;
    assert_eq!(s.load(&mut f, &mut vec![0; BANK]), Err(Error::Flash));
    assert_eq!((s.seq_floor, s.owners().len()), (0, 0));
}

#[test]
fn oversized_values_are_refused_and_change_nothing() {
    let mut s = State::new();
    s.set_owners([[7; 2592]].iter()).unwrap();
    let five = [[8; 2592]; 5];
    assert_eq!(s.set_owners(five.iter()), Err(Error::Malformed));
    assert_eq!(s.owners(), &[[7; 2592]]);

    s.active.set(&[1; 3]).unwrap();
    assert_eq!(s.active.set(&[2; MAX_MANIFEST + 1]), Err(Error::Malformed));
    assert_eq!(s.active.get(), &[1; 3]);
}

/// `load` rejects such a bank, so writing it would lose the device's state.
#[test]
fn an_unloadable_trial_count_is_never_written() {
    let mut f = one_bank();
    let mut s = load(&mut f).1;
    let mut buf = vec![0; BANK];
    for trial in [4, u8::MAX] {
        s.trial = trial;
        assert_eq!(s.save(&mut f, &mut buf), Err(Error::Malformed));
        assert_eq!(s.save_both(&mut f, &mut buf), Err(Error::Malformed));
    }
    assert_eq!(f.mutations, 0);
    s.trial = 3;
    s.save(&mut f, &mut buf).unwrap();
    assert_eq!(load(&mut f).1.trial, 3);
}

/// A worn chip can report success for a write that did nothing.
#[test]
fn a_save_that_did_not_land_is_an_error() {
    let mut buf = vec![0; BANK];
    let mut base = one_bank();
    let mut s = load(&mut base).1;
    s.set_owners([[7; 2592]].iter()).unwrap();
    s.save_both(&mut base, &mut buf).unwrap(); // both banks now have something to erase
    let mut failures = 0;
    for n in 0..10 {
        let mut f = base.clone();
        f.power_on();
        let mut s = load(&mut f).1;
        s.set_owners([[8; 2592]].iter()).unwrap();
        s.seq_floor = 6;
        f.drop_at = Some(n);
        let r = s.save(&mut f, &mut buf);
        failures += usize::from(r == Err(Error::Flash));
        let (l, s) = load(&mut f);
        let want = if r.is_ok() { (6, 8) } else { (5, 7) };
        assert_eq!(l, Loaded::Valid);
        assert_eq!((s.seq_floor, s.owners()[0][0]), want, "mutation {n}");
    }
    // The erase of the sector in use, the body and the header. Lost erases of blank sectors
    // do no harm.
    assert_eq!(failures, 3);
}
