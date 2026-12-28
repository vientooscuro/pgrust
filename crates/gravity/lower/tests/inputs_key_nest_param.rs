// The content key hashes a nest's parameter: its number and the outer column it passes. The key hashed the node's tag alone,
// so `.. JOIN b ON b.a = o.id` and `.. JOIN b ON b.a = o.x` over one target list ran the program compiled first.
use std::path::Path;

use gravity_decompose::{corpus, decompose_in};
use gravity_lower::inputs::key::key;
use gravity_program::{Arena, ContentKey};
use mcx::MemoryContext;

/// bench-131: a nest that passes its outer's third column.
const PLAN: &str = "../decompose/tests/plans/bench-131.plan";
const PARAM: &str = ":paramval {VAR :varno -2 :varattno 3 ";

fn key_with(to: &str) -> ContentKey {
    let text = std::fs::read_to_string(manifest_dir().join(PLAN)).unwrap();
    assert_eq!(text.matches(PARAM).count(), 1, "the fixture holds one nest parameter");
    let text = text.replacen(PARAM, to, 1);
    let ctx = MemoryContext::new("nest key");
    let fx = corpus::load(ctx.mcx(), &text).unwrap_or_else(|e| panic!("fixture: {e}"));
    let arena = Arena::new(1 << 20);
    let g = decompose_in(arena.handle(), fx.stmt, &fx.facts, fx.mcx).unwrap_or_else(|r| panic!("decompose: {r}"));
    key(&g)
}

#[test]
fn a_nest_keys_apart_by_the_column_it_passes() {
    let base = key_with(PARAM);
    assert_eq!(base, key_with(PARAM), "one plan, one key");
    assert_ne!(base, key_with(":paramval {VAR :varno -2 :varattno 2 "), "two nests that pass different columns share a key");
}

/// D793-b: the checkout under test, read at run time (cargo sets CARGO_MANIFEST_DIR for every test process).
fn manifest_dir() -> &'static Path {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("CARGO_MANIFEST_DIR").map(Into::into).expect("CARGO_MANIFEST_DIR unset: run under cargo test (D793-b)"))
}
