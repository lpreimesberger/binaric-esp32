use kernel_core::self_test::self_test;

#[test]
fn the_known_answers_are_right() {
    assert_eq!(self_test(), Ok(()));
}
