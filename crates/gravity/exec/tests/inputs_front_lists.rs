//! D4786: a program filed under its class-keyed lists' bytes is filed under the front key with those lists baked
//! (`front::list_positions`): every list the content key keys by its class is a by-reference word of the front walk,
//! found by its image, and an image the walk never met is no position (the admission then files no variant).
use gravity_decompose::{corpus, decompose_in};
use gravity_exec::inputs::front;
use gravity_program::Arena;
use mcx::MemoryContext;

#[test]
fn class_keyed_lists_are_by_reference_words_of_the_front_walk() {
    let dir = manifest_dir().join("../decompose/tests/plans");
    let mut listed = 0;
    for name in ["bench-097.plan", "bench-098.plan", "oltp-028.plan", "oltp-065.plan", "oltp-066.plan", "oltp-079.plan", "oltp-088.plan", "oltpc-046.plan", "oltpc-060.plan"] {
        let text = std::fs::read_to_string(dir.join(name)).unwrap();
        let (ctx, arena) = (MemoryContext::new("front lists"), Arena::new(1 << 22));
        let Ok(fx) = corpus::load(ctx.mcx(), &text) else { continue };
        let (Some(f), Ok(g)) = (front::walk(arena.handle(), fx.stmt, None), decompose_in(arena.handle(), fx.stmt, &fx.facts, fx.mcx)) else { continue };
        let lists = gravity_lower::inputs::key::class_keyed_lists(&g);
        if lists.is_empty() {
            continue;
        }
        let at = front::list_positions(&f, &lists).unwrap_or_else(|| panic!("{name}: a class-keyed list outside the walk's words"));
        assert!(at.len() >= lists.len() && at.iter().all(|p| f.byref.contains(p)), "{name}");
        let foreign = [lists[0], gravity_lower::inputs::key::Listed { image: 1, len: -1 }];
        assert_eq!(front::list_positions(&f, &foreign), None, "{name}: an image the walk never met");
        listed += 1;
    }
    assert!(listed > 0, "a fixture with a class-keyed list");
}

/// D793-b: the checkout under test, read at run time (cargo sets CARGO_MANIFEST_DIR for every test process).
fn manifest_dir() -> &'static std::path::Path {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("CARGO_MANIFEST_DIR").map(Into::into).expect("CARGO_MANIFEST_DIR unset: run under cargo test (D793-b)"))
}
