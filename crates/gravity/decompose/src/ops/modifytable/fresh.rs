//! D3752: the target columns of an ON CONFLICT DO NOTHING whose values never repeat (`OnConflict::fresh`), so the order
//! its rows come in picks no stored row there. Read here, not in the lowering: which sequence a nextval names is no part
//! of the content key, whether it cycles is.
use crate::catalog::casts::sequence_of;
use crate::graph::PipelineGraph;
use crate::ops::shared::modifytable::OnConflict;
use crate::{Facts, Op};

/// Whether target column `attno` is filled by a sequence that never cycles.
pub fn is_fresh(c: &OnConflict<'_>, attno: i16) -> bool {
    bit(attno) & c.fresh != 0
}

fn bit(attno: i16) -> u64 {
    if (1..=64).contains(&attno) { 1 << (attno - 1) } else { 0 }
}

/// Notes them for each such write of the finished graph, from the projection its rows come from (an Append's arm has its
/// own).
pub(crate) fn note(g: &mut PipelineGraph<'_>, facts: &dyn Facts) {
    for p in g.pipelines.iter_mut() {
        let mut rows = None;
        for o in p.ops.iter_mut() {
            match o {
                Op::Project(l) => rows = Some(*l),
                Op::Write(w) => {
                    let Some(c) = w.on_conflict.as_mut().filter(|c| !c.update) else { continue };
                    for e in rows.iter().flat_map(|l| l.iter()).filter_map(|n| n.as_target_entry()).filter(|e| !e.resjunk) {
                        if bit(e.resno) != 0 && sequence_of(e.expr).is_some_and(|s| facts.seq_cycles(s) == Some(false)) {
                            c.fresh |= bit(e.resno);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}
