mod common;
use binaric_embed::VmScratch;
use common::*;
use kernel_core::app::*;
use kernel_core::manifest::{Manifest, MAX_CELLS};
use kernel_core::{Error, Result};

/// An app laid out in memory the way the kernel does it.
struct Loaded {
    arena: Vec<u8>,
    layout: Layout,
    manifest: Vec<u8>,
}

fn lay_out(c: &Cells) -> Loaded {
    let mut arena = vec![];
    let mut layout = Layout {
        spans: [(0, 0); MAX_CELLS],
        count: c.cells.len(),
        root: c.cells.iter().position(|(h, _)| *h == c.root).unwrap(),
    };
    for (span, (_, b)) in layout.spans.iter_mut().zip(&c.cells) {
        *span = (arena.len() as u32, b.len() as u32);
        arena.extend(b);
    }
    Loaded {
        arena,
        layout,
        manifest: c.manifest(None, 1),
    }
}

impl Loaded {
    fn app(&self) -> Result<App<'_>> {
        App::validate(
            &self.arena,
            &self.layout,
            &Manifest::parse(&self.manifest).unwrap(),
        )
    }
}

fn check(c: &Cells) -> Result<()> {
    lay_out(c).app().map(|_| ())
}
fn check_source(src: &str) -> Result<()> {
    check(&compile(&[("root", src)]))
}
/// Runs one tick with no state.
fn tick_once(c: &Cells, host: &mut Host) -> Result<(bool, i64, i64)> {
    let l = lay_out(c);
    let app = l.app().unwrap();
    let mut scratch = Box::new(VmScratch::<160, 1024>::new());
    app.tick(host, &mut scratch, 0, 0)
}

#[test]
fn a_two_cell_app_carries_state_across_ticks() {
    let c = counter(3);
    assert_eq!(c.cells.len(), 2);
    let l = lay_out(&c);
    let app = l.app().unwrap();
    let mut scratch = Box::new(VmScratch::<160, 1024>::new());
    let mut state = 0;
    for tick in 0..10 {
        let r = app.tick(&mut Host::default(), &mut scratch, tick, state);
        assert_eq!(r, Ok((true, 0, 3 * (tick + 1))));
        state = r.unwrap().2;
    }
}

#[test]
fn an_app_gets_the_tick_and_reports_failure() {
    let c = compile(&[(
        "root",
        "(program [] ((%t i64)) -> (bool i64) (%no (const bool false)) (results %no %t))",
    )]);
    let l = lay_out(&c);
    let app = l.app().unwrap();
    let mut scratch = Box::new(VmScratch::<160, 1024>::new());
    let r = app.tick(&mut Host::default(), &mut scratch, 42, 7);
    assert_eq!(r, Ok((false, 42, 0)));
}

macro_rules! sample {
    ($name:literal) => {
        compile(&[("root", include_str!(concat!("apps/", $name, ".sexpr")))])
    };
}

#[test]
fn the_sample_apps_fit() {
    for c in [
        sample!("sketch_tick"),
        sample!("ode_tick"),
        sample!("disco_tick"),
        sample!("piano_tick"),
        sample!("keys_tick"),
    ] {
        assert_eq!(check(&c), Ok(()));
    }
}

#[test]
fn a_sample_app_drives_the_hardware() {
    let mut host = Host::default();
    let (ok, err, _) = tick_once(&sample!("piano_tick"), &mut host).unwrap();
    assert_eq!((ok, err), (true, 0));
    assert_eq!(host.calls, ["touch", "led", "tone"]);
}

#[test]
fn hardware_outside_the_policy_is_denied() {
    assert_eq!(check(&sample!("rogue_pin")), Err(Error::PolicyDenied));
    assert_eq!(check(&sample!("breathe_tick")), Err(Error::PolicyDenied));
    let second_led = "(program [] ((%l (cap led:1)) (%t i64)) -> ((cap led:1) bool i64)
        (%ok (const bool true)) (results %l %ok %t))";
    assert_eq!(check_source(second_led), Err(Error::PolicyDenied));
}

#[test]
fn effects_outside_the_policy_are_denied() {
    let print = "(program [io] ((%o (cap stdout)) (%t i64)) -> ((cap stdout) bool i64)
        (%s (const str \"x\")) (%o1 (bedrock stdout_write %o %s)) (%ok (const bool true))
        (results %o1 %ok %t))";
    assert_eq!(check_source(print), Err(Error::PolicyDenied));
}

/// The root is not the only cell the policy covers.
#[test]
fn every_cell_is_checked() {
    let mut c = counter(1);
    c.cells.extend(sample!("rogue_pin").cells);
    c.cells.sort();
    assert_eq!(check(&c), Err(Error::PolicyDenied));
}

#[test]
fn other_entry_signatures_are_refused() {
    let ok = "(%ok (const bool true))";
    for (what, src) in [
        (
            "duplicate cap",
            format!("(program [] ((%a (cap led:0)) (%b (cap led:0)) (%t i64)) -> ((cap led:0) (cap led:0) bool i64) {ok} (results %a %b %ok %t))"),
        ),
        (
            "no tick",
            format!("(program [] ((%a (cap led:0))) -> ((cap led:0) bool i64) {ok} (%z (const i64 0)) (results %a %ok %z))"),
        ),
        (
            "state dropped",
            format!("(program [] ((%t i64) (%s i64)) -> (bool i64) {ok} (results %ok %s))"),
        ),
        (
            "state from nowhere",
            format!("(program [] ((%t i64)) -> (bool i64 i64) {ok} (results %ok %t %t))"),
        ),
        (
            "swapped caps",
            format!("(program [] ((%a (cap led:0)) (%b (cap audio:0)) (%t i64)) -> ((cap audio:0) (cap led:0) bool i64) {ok} (results %b %a %ok %t))"),
        ),
        (
            "tick before cap",
            format!("(program [] ((%t i64) (%a (cap led:0))) -> ((cap led:0) bool i64) {ok} (results %a %ok %t))"),
        ),
        (
            "swapped ok and err",
            format!("(program [] ((%t i64)) -> (i64 bool) {ok} (results %t %ok))"),
        ),
        (
            "three numbers",
            format!("(program [] ((%t i64) (%s i64) (%u i64)) -> (bool i64 i64) {ok} (%x (prim add %t %u)) (results %ok %x %s))"),
        ),
        (
            "a cap with no instance number",
            format!("(program [] ((%o (cap stdout)) (%t i64)) -> ((cap stdout) bool i64) {ok} (results %o %ok %t))"),
        ),
        (
            "nothing at all",
            format!("(program [] () -> (bool) {ok} (results %ok))"),
        ),
    ] {
        assert_eq!(check_source(&src), Err(Error::BadEntry), "{what}");
    }
}

#[test]
fn a_cell_claiming_another_core_hash_is_refused() {
    let mut c = counter(1);
    for i in 0..2 {
        c.cells[i].1[6] ^= 1; // the first byte of the header's core_hash
        assert_eq!(check(&c), Err(Error::HashMismatch), "cell {i}");
        c.cells[i].1[6] ^= 1;
    }
    assert_eq!(check(&c), Ok(()));
}

#[test]
fn damaged_images_are_refused_without_panicking() {
    let mut c = counter(1);
    for n in [0, 5, 40, c.cells[0].1.len() - 1] {
        let mut l = lay_out(&c);
        l.layout.spans[0].1 = n as u32;
        assert_eq!(l.app().err(), Some(Error::BadImage), "length {n}");
    }
    c.cells[0].1[0] = b'X';
    assert_eq!(check(&c), Err(Error::BadImage));
}

#[test]
fn a_layout_that_does_not_fit_is_refused() {
    let good = lay_out(&counter(1));
    let edit = |f: &dyn Fn(&mut Layout)| {
        let mut layout = good.layout;
        f(&mut layout);
        let m = Manifest::parse(&good.manifest).unwrap();
        assert!(App::validate(&good.arena, &layout, &m).is_err());
    };
    edit(&|l| l.count = 1);
    edit(&|l| l.count = 0);
    edit(&|l| l.count = MAX_CELLS + 1);
    edit(&|l| l.root ^= 1);
    edit(&|l| l.root = MAX_CELLS);
    edit(&|l| l.spans[1] = (u32::MAX, 2));
    edit(&|l| l.spans[1] = (0, u32::MAX));
}

#[test]
fn an_image_needing_too_many_registers_is_refused() {
    // Every value stays live until the end, so none can share a register.
    let wide = |n: usize| {
        let mut src = "(program [] ((%t i64)) -> (bool i64) (%ok (const bool true))".to_string();
        for i in 0..n {
            src += &format!(" (%c{i} (const i64 {}))", i + 1000);
        }
        src += " (%s0 (prim add %t %c0))";
        for i in 1..n {
            src += &format!(" (%s{i} (prim add %s{} %c{i}))", i - 1);
        }
        check_source(&format!("{src} (results %ok %s{}))", n - 1))
    };
    assert_eq!(wide(10), Ok(()));
    assert_eq!(wide(170), Err(Error::BadImage));
}

#[test]
fn an_endless_loop_runs_out_of_fuel() {
    let c = compile(&[(
        "root",
        "(program [] ((%t i64)) -> (bool i64)
          (%r (theta ((%x i64 %t)) (%again (const bool true)) (results %again %x)))
          (%ok (const bool true)) (results %ok %r))",
    )]);
    assert_eq!(tick_once(&c, &mut Host::default()), Err(Error::AppFailed));
}

#[test]
fn a_missing_callee_fails_without_panicking() {
    let mut c = counter(1);
    c.cells.retain(|(h, _)| *h == c.root);
    assert_eq!(tick_once(&c, &mut Host::default()), Err(Error::AppFailed));
}

/// The smallest valid image, whose arguments are `args`: encoded types, one after another.
fn image_with_args(count: u8, args: &[u8]) -> Cells {
    let mut b = b"BIRC\x01\x08".to_vec(); // version 1, FLAG_PARAM_CAPS
    b.extend([7; 32]); // core_hash
    b.extend([0; 8]); // effects
    b.extend([8, 0]); // registers
    b.extend([count, 0]);
    b.extend(args);
    b.extend([0; 6]); // no results, strings or calls
    b.extend([1, 0, 0, 0, 12, 0, 0]); // one instruction: return nothing
    Cells {
        root: [7; 32],
        cells: vec![([7; 32], b)],
    }
}
/// `Tx<Tx<...<i64>>>`, `depth` channels deep.
fn nested(depth: usize) -> Vec<u8> {
    [[8, 13].repeat(depth), vec![0]].concat()
}
/// Checks an app with less stack than the board has. An overflow aborts the whole test run.
fn check_on_a_small_stack(c: Cells) -> Result<()> {
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || check(&c))
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn deeply_nested_types_are_refused_before_the_vm_sees_them() {
    for (count, prefix) in [(1, vec![]), (2, vec![0])] {
        // `prefix` is an i64 argument, which moves the nesting to an odd offset.
        let at = |depth| image_with_args(count, &[prefix.clone(), nested(depth)].concat());
        // At the limit the VM accepts the image, and only the entry signature is wrong.
        assert_eq!(check_on_a_small_stack(at(32)), Err(Error::BadEntry));
        for depth in [33, 1_000, 16_000] {
            assert_eq!(check_on_a_small_stack(at(depth)), Err(Error::BadImage));
        }
        // Unfinished, and with a channel family that upstream only refuses on the way out.
        let endless = [prefix.clone(), [8, 99].repeat(16_000)].concat();
        assert_eq!(
            check_on_a_small_stack(image_with_args(count, &endless)),
            Err(Error::BadImage)
        );
    }
}
