mod common;
use common::SimFlash;
use kernel_core::flash::*;

#[test]
fn a_cut_write_lands_half_and_kills_the_device() {
    let mut f = SimFlash::new();
    f.cut_at = Some(1);
    f.write(STATE_BASE, &[1; 8]).unwrap();
    assert!(f.write(STATE_BASE + 8, &[2; 8]).is_err());
    assert!(f.read(STATE_BASE, &mut [0; 4]).is_err());
    f.power_on();
    let mut b = [0; 16];
    f.read(STATE_BASE, &mut b).unwrap();
    assert_eq!(
        b,
        [1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 0xFF, 0xFF, 0xFF, 0xFF]
    );
}
