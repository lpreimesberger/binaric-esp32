use firmware_logic::carry::Carry;

#[test]
fn a_state_is_kept_until_forgotten() {
    let mut c = Carry::new();
    assert_eq!(c.state(), 0);
    for s in [0, 1, -1, i64::MIN, i64::MAX, 0x1234_5678_9ABC_DEF0] {
        c.keep(s);
        assert_eq!(c.state(), s);
    }
    c.forget();
    assert_eq!(c.state(), 0);
}
