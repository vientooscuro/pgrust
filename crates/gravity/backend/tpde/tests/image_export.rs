//! An exporting compile's image (`compile_exporting`, `Compiled::blob`) mapped again by `load_owned` runs as the
//! compiled code does: one function, several calling each other, host calls through the resolver; a corrupted blob or
//! a program of another shape is refused.
use gravity_ir::text::parse_program;
use gravity_ir::*;
use mcx::MemoryContext;

extern "C" fn host_mul3(a: i64, b: i64, c: i64) -> i64 {
    a.wrapping_mul(b).wrapping_mul(c)
}
extern "C" fn host_add3(a: i64, b: i64, c: i64) -> i64 {
    a.wrapping_add(b).wrapping_add(c)
}

const GCD: &str = r#"
(program
  (fn gcd ((a i64) (b i64)) (i64)
    (block entry ((a i64) (b i64))
      (br loop a b))
    (block loop ((x i64) (y i64))
      (z (const i64 0))
      (done (icmp eq y z))
      (condbr done (exit x) (step x y)))
    (block step ((x2 i64) (y2 i64))
      (r (srem x2 y2))
      (br loop y2 r))
    (block exit ((g i64))
      (return g))))
"#;

const EVEN_ODD: &str = r#"
(program
  (fn is_even ((n i64)) (i64)
    (block entry ((n i64))
      (z (const i64 0))
      (base (icmp eq n z))
      (condbr base (yes) (rec n)))
    (block rec ((m i64))
      (one (const i64 1))
      (m1 (isub m one))
      (r (call is_odd m1))
      (return r))
    (block yes ()
      (t (const i64 1))
      (return t)))
  (fn is_odd ((n i64)) (i64)
    (block entry ((n i64))
      (z (const i64 0))
      (base (icmp eq n z))
      (condbr base (no) (rec n)))
    (block rec ((m i64))
      (one (const i64 1))
      (m1 (isub m one))
      (r (call is_even m1))
      (return r))
    (block no ()
      (f (const i64 0))
      (return f))))
"#;

const HOST: &str = r#"
(program
  (host mul3 (i64 i64 i64) i64 pure)
  (fn f ((a i64) (b i64) (c i64)) (i64)
    (block entry ((a i64) (b i64) (c i64))
      (m (call_host mul3 a b c))
      (one (const i64 1))
      (r (iadd m one))
      (return r)))
  (fn g ((a i64)) (i64)
    (block entry ((a i64))
      (r (call f a a a))
      (s (call_host mul3 r a a))
      (return s))))
"#;

fn program(src: &str, mul3: usize) -> Program {
    parse_program(src, &|name| (name == "mul3").then_some(mul3)).unwrap_or_else(|e| panic!("{e}"))
}
fn func(p: &Program, name: &str) -> Func {
    Func(p.funcs.iter().position(|f| f.name == name).unwrap() as u32)
}
fn call1(entry: usize, a: u64) -> u64 {
    // SAFETY: the entry is a mapped `extern "C" fn(i64) -> i64` of the program under test.
    unsafe { core::mem::transmute::<usize, extern "C" fn(u64) -> u64>(entry)(a) }
}
fn call2(entry: usize, a: u64, b: u64) -> u64 {
    // SAFETY: as `call1`, two arguments.
    unsafe { core::mem::transmute::<usize, extern "C" fn(u64, u64) -> u64>(entry)(a, b) }
}
fn call3(entry: usize, a: u64, b: u64, c: u64) -> u64 {
    // SAFETY: as `call1`, three arguments.
    unsafe { core::mem::transmute::<usize, extern "C" fn(u64, u64, u64) -> u64>(entry)(a, b, c) }
}

/// `p` compiled exporting, and its blob loaded into a fresh context.
fn both<'c>(code: &'c MemoryContext, loaded: &'c MemoryContext, p: &Program) -> (gravity_tpde::Compiled<'c>, gravity_tpde::Compiled<'c>, Vec<u8>) {
    let mut compiled = gravity_tpde::compile_exporting(code.mcx(), p, |_| {}, None).unwrap_or_else(|e| panic!("compile: {e:?}"));
    let blob = compiled.take_blob().expect("an exporting compile has a blob");
    assert!(compiled.blob().is_none());
    let copy = gravity_tpde::load_owned(loaded.mcx(), p, &blob, |_| {}).unwrap().expect("the blob loads");
    assert!(copy.blob().is_none());
    assert_eq!(copy.code_bytes(), compiled.code_bytes());
    for f in 0..p.funcs.len() {
        let f = Func(f as u32);
        assert_eq!(copy.size(f), compiled.size(f));
        assert_ne!(copy.entry(f), compiled.entry(f));
        assert_eq!(copy.ranges(f).count(), 0);
    }
    (compiled, copy, blob)
}

#[test]
fn a_loaded_image_runs_as_the_compiled_one() {
    let (code, loaded) = (MemoryContext::new("export-code"), MemoryContext::new("export-loaded"));
    let p = program(GCD, 0);
    let (compiled, copy, _) = both(&code, &loaded, &p);
    let gcd = func(&p, "gcd");
    for (a, b, g) in [(48, 18, 6), (17, 5, 1), (0, 9, 9), (100, 100, 100), (1071, 462, 21)] {
        assert_eq!(call2(compiled.entry(gcd), a, b), g);
        assert_eq!(call2(copy.entry(gcd), a, b), g);
    }
    // An untagged plain compile carries no blob.
    let plain = gravity_tpde::compile(code.mcx(), &p).unwrap();
    assert!(plain.blob().is_none());
}

#[test]
fn functions_calling_each_other_run_from_the_loaded_image() {
    let (code, loaded) = (MemoryContext::new("export-code"), MemoryContext::new("export-loaded"));
    let p = program(EVEN_ODD, 0);
    let (compiled, copy, _) = both(&code, &loaded, &p);
    let (even, odd) = (func(&p, "is_even"), func(&p, "is_odd"));
    drop(compiled);
    // The loaded image is its own: it runs after the compiled one is gone.
    for n in 0..20u64 {
        assert_eq!(call1(copy.entry(even), n), (n % 2 == 0) as u64);
        assert_eq!(call1(copy.entry(odd), n), (n % 2 == 1) as u64);
    }
}

#[test]
fn host_calls_resolve_to_the_loading_programs_addresses() {
    let (code, loaded) = (MemoryContext::new("export-code"), MemoryContext::new("export-loaded"));
    let mul3 = host_mul3 as extern "C" fn(i64, i64, i64) -> i64 as usize;
    let p = program(HOST, mul3);
    let (compiled, copy, blob) = both(&code, &loaded, &p);
    let (f, g) = (func(&p, "f"), func(&p, "g"));
    for (a, b, c) in [(2u64, 3, 7), (0, 5, 9), (u64::MAX, 2, 3)] {
        let want = (a as i64).wrapping_mul(b as i64).wrapping_mul(c as i64).wrapping_add(1) as u64;
        assert_eq!(call3(compiled.entry(f), a, b, c), want);
        assert_eq!(call3(copy.entry(f), a, b, c), want);
    }
    for a in [1u64, 3, 10] {
        let r = (a * a * a + 1) * a * a;
        assert_eq!(call1(compiled.entry(g), a), r);
        assert_eq!(call1(copy.entry(g), a), r);
    }
    // The same blob loaded for a program whose host `mul3` is another function calls that one.
    let add3 = host_add3 as extern "C" fn(i64, i64, i64) -> i64 as usize;
    let q = program(HOST, add3);
    let other = gravity_tpde::load_owned(loaded.mcx(), &q, &blob, |_| {}).unwrap().expect("the blob loads");
    assert_eq!(call3(other.entry(f), 2, 3, 7), 13);
    assert_eq!(call1(other.entry(g), 4), (4 + 4 + 4 + 1) + 4 + 4);
    // An unresolved host function refuses the load.
    let mut unresolved = program(HOST, mul3);
    unresolved.host_fns[0].addr = 0;
    assert!(gravity_tpde::load_owned(loaded.mcx(), &unresolved, &blob, |_| {}).unwrap().is_none());
}

#[test]
fn corrupted_blobs_and_other_programs_are_refused() {
    let (code, loaded) = (MemoryContext::new("export-code"), MemoryContext::new("export-loaded"));
    let mul3 = host_mul3 as extern "C" fn(i64, i64, i64) -> i64 as usize;
    let p = program(HOST, mul3);
    let (_compiled, _copy, blob) = both(&code, &loaded, &p);
    let load = |p: &Program, blob: &[u8]| gravity_tpde::load_owned(loaded.mcx(), p, blob, |_| {}).unwrap().is_none();
    // Every single flipped byte: the mapper's checksum or the trailer's catches it.
    for at in (0..blob.len()).step_by(7).chain(blob.len() - 40..blob.len()) {
        let mut flipped = blob.clone();
        flipped[at] ^= 0x10;
        assert!(load(&p, &flipped), "flipped byte {at}");
    }
    for len in [0, 8, 27, 28, blob.len() / 2, blob.len() - 1] {
        assert!(load(&p, &blob[..len]), "truncated to {len}");
    }
    // Programs with another function count: one function, three.
    let gcd = program(GCD, 0);
    assert!(load(&gcd, &blob));
    let three = program(&HOST.replace("(fn g ", "(fn h ((a i64)) (i64) (block entry ((a i64)) (return a)))\n  (fn g "), mul3);
    assert_eq!(three.funcs.len(), 3);
    assert!(load(&three, &blob));
    // The untouched blob still loads.
    assert!(!load(&p, &blob));
}
