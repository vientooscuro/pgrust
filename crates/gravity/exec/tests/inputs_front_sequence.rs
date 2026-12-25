// D3752: ON CONFLICT DO NOTHING keeps a hash join drain's rows in any order over a unique column a sequence that never
// cycles fills, and in PostgreSQL's over one that cycles. Two statements that name such two sequences share no program;
// oltp-029's INSERT of nextval() with no ON CONFLICT keeps one program and one front key for every sequence.
use std::path::Path;

use gravity_decompose::{corpus, decompose_in};
use gravity_exec::inputs::front;
use gravity_program::{Arena, ContentKey};
use mcx::MemoryContext;

const PLAN: &str = "../decompose/tests/plans/oltp-029.plan";
const FACTS: &str = "-- seq 16533 cycles=f\n-- seq 16534 cycles=f\n-- seq 16535 cycles=t\n";

/// (the front key's main hash, the content key) of the fixture calling nextval of sequence `16384 + low`.
fn keys(low: u8, nothing: bool) -> (u128, ContentKey) {
    let mut text = std::fs::read_to_string(manifest_dir().join(PLAN)).unwrap();
    let mut put = |from: &str, to: &str| {
        assert_eq!(text.matches(from).count(), 1, "{from}");
        text = text.replace(from, to);
    };
    put("-- rel 16527 ", &format!("{FACTS}-- rel 16527 "));
    put(":constvalue 4 [ 149 64 0 0 0 0 0 0 ]", &format!(":constvalue 4 [ {low} 64 0 0 0 0 0 0 ]"));
    if nothing {
        put(":onConflictAction 0", ":onConflictAction 1");
    }
    let (ctx, arena) = (MemoryContext::new("sequence"), Arena::new(1 << 22));
    let fx = corpus::load(ctx.mcx(), &text).unwrap_or_else(|e| panic!("fixture: {e}"));
    let f = front::walk(arena.handle(), fx.stmt, None).expect("oltp-029 walks");
    let g = decompose_in(arena.handle(), fx.stmt, &fx.facts, fx.mcx).unwrap_or_else(|r| panic!("decompose: {r}"));
    (f.main, gravity_lower::inputs::key::key(&g))
}

#[test]
fn do_nothing_keys_whether_its_sequence_cycles() {
    let (a, b, cycles) = (keys(149, true), keys(150, true), keys(151, true));
    assert_ne!(a.0, cycles.0, "the front key");
    assert_ne!(a.1, cycles.1, "the content key");
    assert_eq!(a.1, b.1, "two sequences that never cycle share a program");
}

#[test]
fn a_plain_insert_keys_no_sequence() {
    let a = keys(149, false);
    assert_eq!(a, keys(150, false));
    assert_eq!(a, keys(151, false));
}

/// D793-b: the checkout under test, read at run time (cargo sets CARGO_MANIFEST_DIR for every test process).
fn manifest_dir() -> &'static Path {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("CARGO_MANIFEST_DIR").map(Into::into).expect("CARGO_MANIFEST_DIR unset: run under cargo test (D793-b)"))
}
