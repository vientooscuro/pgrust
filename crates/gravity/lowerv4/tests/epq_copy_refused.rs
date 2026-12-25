//! Every scan of a ROW_MARK_COPY row is lowered to read the stored copy on an EvalPlanQual recheck, or to refuse there when
//! the recheck reaches it (rerun/epq/marks.rs `guard_copy`). Only a scan lowered neither way has every recheck of its
//! statement refused (`epq.copy_refused`).
use gravity_lowerv4_it as common;

use gravity_program::protos::ProtoKind;

fn holds(l: &common::LoweredIn, kind: ProtoKind) -> bool {
    l.descs.v4.protos.iter().any(|p| p.kind == kind)
}

fn refuses_in_place(l: &common::LoweredIn) -> bool {
    l.ir.host_fns.iter().any(|h| h.name == "epq::copy_refused")
}

/// The corpus's writes and locks beside a copied row: no scan is left to the refusal of every recheck.
#[test]
fn the_corpus_rechecks_guard_their_copied_rows() {
    let (mut lowered, mut refused) = (0, Vec::new());
    for e in std::fs::read_dir(common::plans_dir().join("regress-full")).expect("the plan corpus") {
        let p = e.expect("a corpus entry").path();
        let Ok(text) = std::fs::read_to_string(&p) else { continue };
        if !text.contains(":markType 5") {
            continue;
        }
        let Some(Ok(l)) = common::lower_fixture(&text) else { continue };
        lowered += 1;
        if holds(&l, ProtoKind::CopyRefused) {
            refused.push(p.file_name().expect("a file").to_string_lossy().into_owned());
        }
    }
    assert!(lowered >= 20, "{lowered} programs beside a copied row");
    assert!(refused.is_empty(), "refused beside a copied row: {refused:?}");
}

/// `UPDATE .. FROM z, LATERAL (SELECT sum(v) .. WHERE b.k = z.k) y`: the nest runs the aggregate again per outer row, so its
/// inner cannot read y's stored row: it holds the refusal, where the recheck opens it, and not the whole statement's.
#[test]
fn a_lateral_aggregates_inner_refuses_where_it_opens() {
    let p = common::milestone_dir(8).parent().expect("tests/fixtures").join("epq/lateral-agg-write.plan");
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let l = common::lower_fixture(&text).expect("decomposes").unwrap_or_else(|r| panic!("refused: {r:?}"));
    assert!(refuses_in_place(&l), "the inner's refusal");
    assert!(holds(&l, ProtoKind::CopyRow), "the stored row's site named: {:?}", l.descs.v4.protos);
    assert!(!holds(&l, ProtoKind::CopyRefused), "a changed row its own quals drop is dropped");
    let plain = std::fs::read_to_string(common::plans_dir().join("cte-013.plan")).expect("fixture");
    let plain = common::lower_fixture(&plain).expect("decomposes").unwrap_or_else(|r| panic!("refused: {r:?}"));
    assert!(!refuses_in_place(&plain), "no copied row, no check");
}
