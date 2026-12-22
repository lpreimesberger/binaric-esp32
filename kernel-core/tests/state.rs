mod common;
use common::SimFlash;
use kernel_core::state::*;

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
        s.set_owners([[floor as u8; 2592]].iter());
        s.active.set(&[floor as u8; 100]);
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
        assert!(r.seq_floor == 1 || r.seq_floor == 2, "cut {cut}");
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
    s.set_owners([[7; 2592]].iter());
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
    s.set_owners([[7; 2592]].iter());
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
    s.set_owners([[7; 2592]].iter());
    s.save_both(&mut f, &mut buf).unwrap();
    f.mem[100] ^= 1;
    let (l, r) = load(&mut f); // one good bank is enough
    assert_eq!((l, r.owners().len()), (Loaded::Valid, 1));
    f.mem[BANK + 100] ^= 1;
    assert_eq!(load(&mut f).0, Loaded::Corrupt);
}
