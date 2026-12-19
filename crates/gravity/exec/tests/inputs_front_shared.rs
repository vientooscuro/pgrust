//! The process-wide front tier's transport (admit front_tier.rs): a variant one backend filed is what another backend's
//! front hit needs, by position. The publisher's shape and reads cross to a second thread whose own memo is empty; filed
//! there (`front::adopt`), the next look at that thread's memo is a hit that binds the second thread's own plan nodes,
//! and it is gone once a read it recorded moves.
use std::path::Path;

use gravity_decompose::{corpus, decompose_in};
use gravity_exec::inputs::front;
use gravity_program::Arena;
use mcx::MemoryContext;

fn fixture() -> String {
    std::fs::read_to_string(manifest_dir().join("../decompose/tests/plans/oltp-001.plan")).unwrap()
}

#[test]
fn a_variant_filed_on_one_thread_is_a_front_hit_on_another() {
    const R: u32 = 0xFFFF_E5D1;
    let text = fixture();
    let published = {
        let text = text.clone();
        std::thread::spawn(move || {
            let (ctx, arena) = (MemoryContext::new("front tier publisher"), Arena::new(1 << 22));
            let fx = corpus::load(ctx.mcx(), &text).unwrap();
            let f = front::walk(arena.handle(), fx.stmt, None).unwrap();
            let g = decompose_in(arena.handle(), fx.stmt, &fx.facts, fx.mcx).unwrap();
            let mut nodes = Vec::new();
            let key = gravity_lower::inputs::key::key_and_nodes(&g, &mut |n| nodes.push(n));
            let needs = front::needs(&f, fx.stmt, &fx.facts);
            front::clear();
            assert!(front::filed_shape(&f).is_none(), "nothing filed, nothing to publish");
            let ((), read) = gravity_deps::recording(|| gravity_deps::note_rel(R));
            assert_eq!(front::fill_reading_est(&f, key, &nodes, needs, &[], None, None, &read, &[]), Ok(()));
            let (shape, deps) = front::filed_shape(&f).expect("the filed variant");
            assert_eq!(shape.key(), key);
            assert!(deps.contains(gravity_deps::Dep::Rel(R)) && deps.committed_stamp().is_some());
            front::clear();
            (shape, deps, key, nodes.len(), f.main)
        })
        .join()
        .unwrap()
    };
    // the publishing thread is gone: what it published holds nothing of it
    let (shape, deps, key, n, main) = published;
    std::thread::spawn(move || {
        let (ctx, arena) = (MemoryContext::new("front tier reader"), Arena::new(1 << 22));
        let fx = corpus::load(ctx.mcx(), &text).unwrap();
        let f = front::walk(arena.handle(), fx.stmt, None).unwrap();
        assert_eq!(f.main, main, "the front key means the same on every thread of the process");
        front::clear();
        assert!(front::hit(&f, arena.handle()).is_none(), "this thread filed nothing");
        assert_eq!(front::pick(core::iter::once(&shape), &f), Some(0), "the published variant is alike");
        assert!(deps.current(), "its reads are current here");
        front::adopt(&f, &shape, &deps);
        let (hit, replayed) = gravity_deps::recording(|| front::hit(&f, arena.handle()));
        let (k, nodes) = hit.expect("a front hit from the published variant");
        assert_eq!((k, nodes.len()), (key, n));
        assert!(replayed.contains(gravity_deps::Dep::Rel(R)), "the hit's recording holds the publisher's reads");
        // every position binds this thread's own plan nodes
        let g = decompose_in(arena.handle(), fx.stmt, &fx.facts, fx.mcx).unwrap();
        let mut fresh = Vec::new();
        assert_eq!(gravity_lower::inputs::key::key_and_nodes(&g, &mut |n| fresh.push(n)), key);
        assert!(nodes.iter().zip(&fresh).all(|(a, b)| a.ptr_eq(*b)), "the hit's nodes are this plan's");
        assert!(front::filed_shape(&f).is_some_and(|(s, _)| s.same(&shape)), "filed as this thread's own");
        // a read the publisher recorded moves: the adopted variant is gone, as one filed here would be
        l2cache::invalidate_key(l2cache::Domain::Rel(R), l2cache::rel_key(R, 0));
        assert!(!deps.current());
        assert!(front::hit(&f, arena.handle()).is_none(), "its read moved: no hit");
        assert_eq!(front::memo_len(), 0);
    })
    .join()
    .unwrap();
}

/// D793-b: the checkout under test, read at run time (cargo sets CARGO_MANIFEST_DIR for every test process).
fn manifest_dir() -> &'static Path {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("CARGO_MANIFEST_DIR").map(Into::into).expect("CARGO_MANIFEST_DIR unset: run under cargo test (D793-b)"))
}
