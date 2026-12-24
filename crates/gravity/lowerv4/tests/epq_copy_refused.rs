//! An EvalPlanQual recheck beside a ROW_MARK_COPY row is refused only where the row's scan was lowered without reading the
//! stored copy (rerun/epq/marks.rs `refuse_untaken`): none of the corpus's writes and locks, whose rechecks each serve it.
use gravity_lowerv4_it as common;

use gravity_program::protos::ProtoKind;

#[test]
fn the_corpus_rechecks_read_their_copied_rows() {
    let (mut served, mut refused) = (0, Vec::new());
    for e in std::fs::read_dir(common::plans_dir().join("regress-full")).expect("the plan corpus") {
        let p = e.expect("a corpus entry").path();
        let Ok(text) = std::fs::read_to_string(&p) else { continue };
        if !text.contains(":markType 5") {
            continue;
        }
        let Some(Ok(l)) = common::lower_fixture(&text) else { continue };
        served += 1;
        if l.descs.v4.protos.iter().any(|p| p.kind == ProtoKind::CopyRefused) {
            refused.push(p.file_name().expect("a file").to_string_lossy().into_owned());
        }
    }
    assert!(served >= 20, "{served} programs beside a copied row");
    assert!(refused.is_empty(), "refused beside a copied row: {refused:?}");
}
