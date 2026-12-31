mod common;
use common::*;
use kernel_core::app::*;
use kernel_core::manifest::{Manifest, MAX_CELLS, MAX_CELL_LEN};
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
    fn app<'s, 'a>(&'a self, room: &'s mut [Slot<'a>]) -> Result<App<'s, 'a>> {
        App::validate(
            &self.arena,
            &self.layout,
            &Manifest::parse(&self.manifest).unwrap(),
            room,
        )
    }
}

fn room<'a>() -> Vec<Slot<'a>> {
    vec![None; MAX_CELLS]
}

fn check_cells(c: &Cells) -> Result<()> {
    lay_out(c).app(&mut room()).map(|_| ())
}
fn check_source(src: &str) -> Result<()> {
    check_cells(&compile(&[("root", src)]))
}
/// Runs one tick with no state.
fn tick_once(c: &Cells, host: &mut Host) -> Result<(bool, i64, i64)> {
    let l = lay_out(c);
    let mut room = room();
    let app = l.app(&mut room).unwrap();
    let mut scratch = Box::new(Scratch::new());
    app.tick(host, &mut scratch, 0, 0)
}

#[test]
fn a_two_cell_app_carries_state_across_ticks() {
    let c = counter(3);
    assert_eq!(c.cells.len(), 2);
    let l = lay_out(&c);
    let mut room = room();
    let app = l.app(&mut room).unwrap();
    let mut scratch = Box::new(Scratch::new());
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
    let mut room = room();
    let app = l.app(&mut room).unwrap();
    let mut scratch = Box::new(Scratch::new());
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
        assert_eq!(check_cells(&c), Ok(()));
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
    assert_eq!(check_cells(&sample!("rogue_pin")), Err(Error::PolicyDenied));
    assert_eq!(
        check_cells(&sample!("breathe_tick")),
        Err(Error::PolicyDenied)
    );
    let second_led = "(program [] ((%l (cap led:1)) (%t i64)) -> ((cap led:1) bool i64)
        (%ok (const bool true)) (results %l %ok %t))";
    assert_eq!(check_source(second_led), Err(Error::PolicyDenied));
}

#[test]
fn only_the_first_i2c_bus_is_granted() {
    let app = |bus| {
        format!(
            "(program [hw] ((%b (cap i2c:{bus})) (%t i64)) -> ((cap i2c:{bus}) bool i64)
            ((%c %ok %data %err) (periph i2c_xfer {bus} %b 112 #x\"3517\" 0))
            (results %c %ok %err))"
        )
    };
    assert_eq!(check_source(&app(0)), Ok(()));
    assert_eq!(check_source(&app(1)), Err(Error::PolicyDenied));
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
    assert_eq!(check_cells(&c), Err(Error::PolicyDenied));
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
        assert_eq!(check_cells(&c), Err(Error::HashMismatch), "cell {i}");
        c.cells[i].1[6] ^= 1;
    }
    assert_eq!(check_cells(&c), Ok(()));
}

#[test]
fn damaged_images_are_refused_without_panicking() {
    let mut c = counter(1);
    for n in [0, 5, 40, c.cells[0].1.len() - 1] {
        let mut l = lay_out(&c);
        l.layout.spans[0].1 = n as u32;
        assert_eq!(
            l.app(&mut room()).err(),
            Some(Error::BadImage),
            "length {n}"
        );
    }
    c.cells[0].1[0] = b'X';
    assert_eq!(check_cells(&c), Err(Error::BadImage));
}

#[test]
fn a_layout_that_does_not_fit_is_refused() {
    let good = lay_out(&counter(1));
    let edit = |f: &dyn Fn(&mut Layout)| {
        let mut layout = good.layout;
        f(&mut layout);
        let m = Manifest::parse(&good.manifest).unwrap();
        assert!(check(&good.arena, &layout, &m).is_err());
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

/// Copper's cells pass a buffer, a clip rect, a box and colours, and call each other 8 deep.
#[test]
fn an_app_of_64_cells_with_15_arguments_runs() {
    let args: Vec<_> = (0..15).map(|i| format!("(%a{i} i64)")).collect();
    let pass: String = (1..15).map(|i| format!(" %a{i}")).collect();
    let cell = |body: String| format!("(program [] ({}) -> (i64) {body})", args.join(" "));
    // Four chains of 15 calls below the root, and three cells that the root calls itself.
    let mut sources = vec![];
    for c in 0..4 {
        sources.push((
            format!("c{c}_0"),
            cell(format!(
                "(%r (prim add %a0 (prim add %a14 {c}))) (results %r)"
            )),
        ));
        for d in 1..15 {
            let below = format!(
                "(%n (prim add %a0 1)) (%r (call @c{c}_{} %n{pass})) (results %r)",
                d - 1
            );
            sources.push((format!("c{c}_{d}"), cell(below)));
        }
    }
    for i in 0..3 {
        sources.push((
            format!("x{i}"),
            format!(
                "(program [] ((%x i64)) -> (i64) (%r (prim add %x {})) (results %r))",
                1000 << i
            ),
        ));
    }
    let zeros = " 0".repeat(13);
    let mut root = String::from("(program [] ((%t i64)) -> (bool i64) (%s0 (prim add %t 0))");
    for c in 0..4 {
        root += &format!(" (%s{} (call @c{c}_14 %s{c}{zeros} 7))", c + 1);
    }
    root += " (%y0 (call @x0 %s4)) (%y1 (call @x1 %y0)) (%y2 (call @x2 %y1)) (results true %y2))";
    sources.push(("root".into(), root));
    let sources: Vec<_> = sources.iter().map(|(n, s)| (&**n, &**s)).collect();
    let c = compile(&sources);
    assert_eq!(c.cells.len(), MAX_CELLS);
    // Each chain adds 14, 7 and its number.
    let want = 4 * 21 + 6 + 7000;
    assert_eq!(tick_once(&c, &mut Host::default()), Ok((true, want, 0)));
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
        .spawn(move || check_cells(&c))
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
        for depth in [33, 1_000, 4_000] {
            assert_eq!(check_on_a_small_stack(at(depth)), Err(Error::BadImage));
        }
        // Unfinished, and with a channel family that upstream only refuses on the way out.
        let endless = [prefix.clone(), [8, 99].repeat(4_000)].concat();
        assert_eq!(
            check_on_a_small_stack(image_with_args(count, &endless)),
            Err(Error::BadImage)
        );
    }
}

/// One encoded type.
type Ty = Vec<u8>;
/// The field types of each variant.
type SumDef = Vec<Vec<Ty>>;

const I64: u8 = 0;
const BOOL: u8 = 1;
fn sum_ref(i: usize) -> Ty {
    vec![5, i as u8, 0]
}
fn types(list: &[Ty]) -> Vec<u8> {
    [&(list.len() as u16).to_le_bytes()[..], &list.concat()].concat()
}
/// An image assembled by hand, because the compiler would not make these.
fn image_with_sums(
    core_hash: u8,
    sums: &[SumDef],
    (args, results): (&[Ty], &[Ty]),
    calls: &[Vec<u8>],
    code: &[Vec<u8>],
) -> Vec<u8> {
    let mut b = b"BIRC\x01\x0c".to_vec(); // version 1, FLAG_SUM_TYPES | FLAG_PARAM_CAPS
    b.extend([core_hash; 32]);
    b.extend([0; 8]); // effects
    b.extend([8, 0]); // registers
    b.extend((sums.len() as u16).to_le_bytes());
    for s in sums {
        b.extend((s.len() as u16).to_le_bytes());
        for fields in s {
            b.extend(types(fields));
        }
    }
    b.extend(types(args));
    b.extend(types(results));
    b.extend([0; 2]); // strings
    b.extend((calls.len() as u16).to_le_bytes());
    b.extend(calls.concat());
    b.extend((code.len() as u32).to_le_bytes());
    b.extend(code.concat());
    b
}
/// `chan_recv_t` of a message that holds no caps. The VM checks that by walking its type.
fn receive(message: &Ty) -> Vec<u8> {
    [&[35, 4], &message[..], &[1, 0, 0, 0, 4, 0], &[0; 8]].concat()
}
/// An app of one cell that does nothing but name types. It is no valid entry.
fn check_types(sums: &[SumDef], code: &[Vec<u8>]) -> Result<()> {
    check_cells(&Cells {
        root: [7; 32],
        cells: vec![([7; 32], image_with_sums(7, sums, (&[], &[]), &[], code))],
    })
}
/// `n` sums, each naming the one before in all 16 fields.
fn exploding(n: usize) -> Vec<SumDef> {
    let level = |i: usize| match i {
        0 => vec![vec![vec![I64]; 4]; 4],
        _ => vec![vec![sum_ref(i - 1); 4]; 4],
    };
    (0..n).map(level).collect()
}
fn quickly<T>(what: &str, f: impl FnOnce() -> T) -> T {
    let start = std::time::Instant::now();
    let r = f();
    let took = start.elapsed();
    assert!(took.as_millis() < 1_000, "{what} took {took:?}");
    r
}

/// Seven levels take the VM seconds, and sixteen take it forever.
#[test]
fn exploding_sum_types_are_refused_quickly() {
    for n in [7, 16] {
        let sums = exploding(n);
        let code = [receive(&sum_ref(n - 1))];
        let r = quickly("exploding sums", || check_types(&sums, &code));
        assert_eq!(r, Err(Error::BadImage), "{n} levels");
    }
    // The same growth through the message types of channels.
    let hidden = |i: usize| match i {
        0 => vec![vec![vec![I64]]],
        _ => vec![vec![[vec![8, 13], sum_ref(i - 1)].concat(); 4]; 4],
    };
    let sums: Vec<_> = (0..16).map(hidden).collect();
    let r = quickly("hidden sums", || check_types(&sums, &[]));
    assert_eq!(r, Err(Error::BadImage));
}

#[test]
fn the_sum_limit_is_256_expanded_types() {
    // A sum weighs 1 plus its fields; the chain adds up to 1 + 2 + ... + 21 = 231, and 1.
    let chain = |last: usize| vec![vec![vec![nested(21)]], vec![vec![vec![I64]; last]]];
    let two = |last| [chain(last), vec![vec![vec![vec![I64]; 4]; 4]]].concat();
    assert_eq!(check_types(&two(4), &[]), Err(Error::BadEntry)); // 233 + 5 + 17 = 255
    assert_eq!(
        check_types(&[two(3), vec![vec![vec![vec![BOOL]]]]].concat(), &[]),
        Err(Error::BadEntry) // 233 + 4 + 17 + 2 = 256
    );
    assert_eq!(
        check_types(&[two(4), vec![vec![vec![vec![BOOL]]]]].concat(), &[]),
        Err(Error::BadImage) // 257
    );
}

/// The slowest images found that stay under the limit, with as many instructions as fit.
#[test]
fn the_worst_sums_under_the_limit_are_checked_quickly() {
    let doubling: Vec<SumDef> = (0..7)
        .map(|i| match i {
            0 => vec![vec![]],
            _ => vec![vec![sum_ref(i - 1); 2]],
        })
        .collect(); // 1 + 3 + 7 + ... + 127 = 247
    let deep = vec![vec![vec![nested(21)]]];
    let link = [&[35, 4, 5, 0, 0, 1, 0, 0, 0, 2, 0][..], &[0; 4]].concat(); // of a cap: linear
    for (sums, code) in [(doubling, receive(&sum_ref(6))), (deep, link)] {
        let fit = ((MAX_CELL_LEN as usize - 300) / code.len()).min(512);
        let r = quickly("the worst case", || check_types(&sums, &vec![code; fit]));
        assert_eq!(r, Err(Error::BadEntry));
    }
}

/// A call compares the types on both sides, so the same growth would stall a tick.
#[test]
fn sums_in_a_call_are_bounded_too() {
    let app = |sums: &[SumDef]| {
        let top = sum_ref(sums.len() - 1);
        let make = [&[28, 0, 0][..], &top[1..], &[0; 4]].concat(); // variant 0, no fields
        let callee = image_with_sums(
            1,
            sums,
            (&[], std::slice::from_ref(&top)),
            &[],
            &[make, vec![12, 1, 0, 0, 0]],
        );
        let target = [vec![1; 32], types(&[]), types(&[top]), vec![0; 8]].concat();
        let root = image_with_sums(
            2,
            sums,
            (&[vec![I64]], &[vec![BOOL], vec![I64]]),
            &[target],
            &[
                vec![8, 0, 0, 0, 0, 1, 0, 1, 0], // register 1 = call 0 ()
                vec![1, 2, 0, 1],                // register 2 = true
                vec![12, 2, 0, 2, 0, 0, 0],
            ],
        );
        Cells {
            root: [2; 32],
            cells: vec![([1; 32], callee), ([2; 32], root)],
        }
    };
    // An empty first variant lets the values stay trivial while the types grow.
    let growing = |n: usize, width: usize| -> Vec<SumDef> {
        let level = |i: usize| match i {
            0 => vec![vec![]],
            _ => vec![vec![], vec![sum_ref(i - 1); width]],
        };
        (0..n).map(level).collect()
    };
    let r = quickly("the call", || check_cells(&app(&growing(16, 4))));
    assert_eq!(r, Err(Error::BadImage));
    let r = quickly("the call", || {
        tick_once(&app(&growing(7, 2)), &mut Host::default())
    });
    assert_eq!(r, Ok((true, 0, 0)));
}

#[test]
fn an_app_using_sums_across_cells_runs() {
    let c = compile(&[
        (
            "half",
            "(program [] ((%x i64)) -> ((sum () (i64 bool)))
              (%yes (const bool true)) (%r (inject (sum () (i64 bool)) 1 %x %yes)) (results %r))",
        ),
        (
            "root",
            "(program [] ((%t i64)) -> (bool i64)
              (%s (call @half %t))
              ((%n %b) (match %s
                (arm 0 () (%z (const i64 0)) (%no (const bool false)) (results %z %no))
                (arm 1 (%i %j) (results %i %j))))
              (results %b %n))",
        ),
    ]);
    let l = lay_out(&c);
    let mut scratch = Box::new(Scratch::new());
    let mut room = room();
    let r = l.app(&mut room).unwrap();
    let r = r.tick(&mut Host::default(), &mut scratch, 42, 0);
    assert_eq!(r, Ok((true, 42, 0)));
}

#[test]
fn unfinished_sum_definitions_are_refused() {
    let whole = image_with_sums(7, &exploding(2), (&[], &[]), &[], &[]);
    for n in 0..whole.len() {
        let c = Cells {
            root: [7; 32],
            cells: vec![([7; 32], [&whole[..n], &[0xFF]].concat())],
        };
        assert_eq!(check_cells(&c), Err(Error::BadImage), "cut at {n}");
    }
}
