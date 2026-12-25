// Two INSERTs that name different sequences are one program: the sequence is a word the program binds, whatever an ON
// CONFLICT DO NOTHING above the call does with its values. Their front keys differ by the plan's `relationOids`, which
// hold a regclass constant's relation.
use std::path::Path;

use gravity_decompose::{corpus, decompose_in};
use gravity_exec::inputs::front;
use gravity_program::{Arena, ContentKey};
use mcx::MemoryContext;

const PLAN: &str = "../decompose/tests/plans/oltp-029.plan";

/// (the front key's main hash, the content key) of the fixture calling nextval of sequence `16384 + low`.
fn keys(low: u8, nothing: bool) -> (u128, ContentKey) {
    let mut text = std::fs::read_to_string(manifest_dir().join(PLAN)).unwrap();
    let mut put = |from: &str, to: &str| {
        assert_eq!(text.matches(from).count(), 1, "{from}");
        text = text.replace(from, to);
    };
    put(":constvalue 4 [ 149 64 0 0 0 0 0 0 ]", &format!(":constvalue 4 [ {low} 64 0 0 0 0 0 0 ]"));
    put(":relationOids (o 16527 16533)", &format!(":relationOids (o 16527 {})", 16384 + u32::from(low)));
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
fn two_sequences_share_a_program_under_two_front_keys() {
    for nothing in [false, true] {
        let (a, b) = (keys(149, nothing), keys(150, nothing));
        assert_eq!(a.1, b.1, "one program, ON CONFLICT DO NOTHING {nothing}");
        assert_ne!(a.0, b.0, "relationOids");
    }
    assert_ne!(keys(149, false).1, keys(149, true).1, "the conflict action");
}

/// D793-b: the checkout under test, read at run time (cargo sets CARGO_MANIFEST_DIR for every test process).
fn manifest_dir() -> &'static Path {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("CARGO_MANIFEST_DIR").map(Into::into).expect("CARGO_MANIFEST_DIR unset: run under cargo test (D793-b)"))
}
