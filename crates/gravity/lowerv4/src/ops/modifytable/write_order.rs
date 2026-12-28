//! The AFTER ROW events of two writes where one, `y`, reads the RETURNING rows of the other, a data-modifying CTE `x` (a
//! foreign key's checks on both tables: `WITH o AS (INSERT INTO orders .. RETURNING id) INSERT INTO items SELECT o.id, ..
//! FROM o, ..`), or of two that read nothing of each other. PostgreSQL queues every event of a statement in one list as its rows go (AfterTriggerSaveEvent), so the
//! order is the plan's pull order. Here `x`'s events all come first, and `ordered` holds where PostgreSQL's do too, by `y`'s
//! plan: each row of `y` is made after its CTE Scan of `x` gave a row or its end, and either `x` writes at most one row, or a
//! Hash, Sort or Agg above that scan has read `x` to its end by then. Neither target fires statement or
//! transition-table triggers on its command: those events queue at the ModifyTable's end.
use gravity_abi::breaker::BreakerKind;
use gravity_decompose::ops::shared::modifytable::WriteDesc;
use gravity_decompose::ops::shared::subplan::SubLink;
use gravity_decompose::{Op, Source};
use gravity_program::Cmd;
use types_nodes::jointype::JoinType;
use types_nodes::{Node, NodeTag};

use crate::graph::Gx;

/// Every two of `writes`, the statement's writes that fire row triggers (pipeline, desc), queue their events in
/// PostgreSQL's order. `one_row`: a write of at most one row (rowop.rs).
pub(super) fn ordered(gx: &Gx<'_, '_>, writes: &[(usize, &WriteDesc<'_>)], one_row: &dyn Fn(usize, &WriteDesc<'_>) -> bool) -> bool {
    // statement triggers of one relation and command fire once for all its ModifyTables (trigger.c), before the first row and
    // after the last
    let plain = |w: &WriteDesc<'_>| w.merge.is_none() && w.on_conflict.is_none();
    let once = writes.iter().all(|w| plain(w.1) && w.1.cmd == writes[0].1.cmd && w.1.plan.target_rel == writes[0].1.plan.target_rel);
    let quiet = |w: &WriteDesc<'_>| {
        use gravity_decompose::ops::modifytable::trig_facts::TrigExt;
        let still = |t: TrigExt| t.known && (t.transition | if once { 0 } else { t.statement }) & super::rowop::write_bits(w) == 0;
        w.route.is_none() && w.targets.len() <= 1 && core::iter::once(w.plan.target_rel).chain(w.targets.iter().map(|t| t.relid)).all(|r| still(gx.facts.trig_ext(r)))
    };
    let after = |x: (usize, &WriteDesc<'_>), y: (usize, &WriteDesc<'_>)| {
        let Some(id) = gx.graph.init_plans.iter().find(|i| i.pipeline as usize == x.0 && matches!(i.link, SubLink::Cte)).map(|i| i.plan_id) else { return false };
        let Some(top) = plan_of(gx, y.0) else { return false };
        x.1.returning.is_some() && match one_row(x.0, x.1) || values_row(gx, x.0) {
            true => reaches(top, id, false),
            false => reaches(top, id, true) && read_whole(gx, x.0, y.0),
        }
    };
    // two CTEs nothing reads: each runs to its end once the statement's rows are made, the later plan first (post.rs `tails`,
    // or the drain of their stores: rerun/epq/marks.rs `drained`)
    let tails = super::post::tails(gx);
    let drained = crate::rerun::epq::marks::drained(gx);
    let apart = |a: usize, b: usize| tails.as_ref().is_some_and(|t| [a, b].iter().all(|k| t.iter().any(|g| g[0] == *k))) || drained.contains(&a) && drained.contains(&b);
    writes.iter().all(|w| quiet(w.1)) && writes.iter().enumerate().all(|(i, &a)| writes[i + 1..].iter().all(|&b| after(a, b) || after(b, a) || apart(a.0, b.0)))
}

/// The child plan of the ModifyTable of pipeline `k`'s write.
fn plan_of<'p>(gx: &Gx<'_, 'p>, k: usize) -> Option<Node<'p>> {
    let p = &gx.pipelines()[k];
    let j = p.ops.iter().position(|o| matches!(o, Op::Write(_)))?;
    let id = p.node_ops.iter().rev().find(|n| n.first_op as usize <= j)?.node_id;
    let (n, _) = gravity_decompose::lifetime::node_of(gx.graph.stmt?, id)?;
    n.as_modify_table()?.plan.lefttree
}

/// Pipeline `k` writes the one row of a Result with no child (`INSERT .. VALUES (..)`).
fn values_row(gx: &Gx<'_, '_>, k: usize) -> bool {
    let p = &gx.pipelines()[k];
    let insert = |o: &Op<'_>| matches!(o, Op::Write(w) if w.cmd == Cmd::Insert);
    matches!(p.source, Source::Const) && p.union.is_none() && p.ops.iter().any(insert) && p.ops.iter().take_while(|o| !matches!(o, Op::Write(_))).all(|o| matches!(o, Op::Filter(_) | Op::Gate(_) | Op::Project(_)))
}

/// No row leaves plan `n` before a CTE Scan of plan `id` in it gave its first row or its end; `whole`: before that scan
/// gave its end.
fn reaches(n: Node<'_>, id: i32, whole: bool) -> bool {
    crate::stack_check();
    let Some(p) = n.as_plan() else { return false };
    let (outer, inner) = (|| p.lefttree.is_some_and(|c| reaches(c, id, whole)), || p.righttree.is_some_and(|c| reaches(c, id, whole)));
    match n.node_tag() {
        NodeTag::T_CteScan => !whole && n.as_cte_scan().is_some_and(|c| c.ctePlanId == id),
        NodeTag::T_Hash | NodeTag::T_Sort => p.lefttree.is_some_and(|c| if whole { drains(c, id) || reaches(c, id, true) } else { reaches(c, id, false) }),
        NodeTag::T_Agg => p.lefttree.is_some_and(|c| whole && blocks(n) && drains(c, id) || reaches(c, id, whole)),
        NodeTag::T_Material | NodeTag::T_Unique | NodeTag::T_Limit | NodeTag::T_Group | NodeTag::T_WindowAgg | NodeTag::T_IncrementalSort => outer(),
        NodeTag::T_Result => outer(),
        NodeTag::T_SubqueryScan => n.as_subquery_scan().and_then(|s| s.subplan).is_some_and(|c| reaches(c, id, whole)),
        NodeTag::T_NestLoop | NodeTag::T_HashJoin => outer() || inner(),
        // an outer join's merge gives an unmatched row of one side before the other's first
        NodeTag::T_MergeJoin => n.as_merge_join().is_some_and(|m| m.join.jointype == JoinType::JOIN_INNER) && (outer() || inner()),
        _ => false,
    }
}

/// An Agg that reads its input to the end before its first row.
fn blocks(n: Node<'_>) -> bool {
    use gravity_decompose::ops::shared::agg::{AGG_HASHED, AGG_PLAIN};
    n.as_agg().is_some_and(|a| a.groupingSets.is_nil() && matches!(a.aggstrategy, AGG_PLAIN | AGG_HASHED))
}

/// Read to its end, plan `n` has read a CTE Scan of plan `id` to its end.
fn drains(n: Node<'_>, id: i32) -> bool {
    crate::stack_check();
    let Some(p) = n.as_plan() else { return false };
    match n.node_tag() {
        NodeTag::T_CteScan => n.as_cte_scan().is_some_and(|c| c.ctePlanId == id),
        NodeTag::T_Hash | NodeTag::T_Sort | NodeTag::T_Agg | NodeTag::T_Unique => p.lefttree.is_some_and(|c| drains(c, id)),
        NodeTag::T_SubqueryScan => n.as_subquery_scan().and_then(|s| s.subplan).is_some_and(|c| drains(c, id)),
        _ => false,
    }
}

/// Every read of `x`'s rows that feeds write pipeline `y` is a hash build's, a sort's or an aggregate's, whole: `y` itself
/// (its nest inners among it) pulls none of them row by row.
fn read_whole(gx: &Gx<'_, '_>, x: usize, y: usize) -> bool {
    let ps = gx.pipelines();
    let Some(s) = ps[x].desc.produces() else { return false };
    let feeds = gx.with_producers([y]);
    let whole = |q: usize| {
        let sink = ps[q].desc.breaker().is_some_and(|b| matches!(b.kind, BreakerKind::HashBuild | BreakerKind::HashAgg | BreakerKind::PlainAgg | BreakerKind::Sort | BreakerKind::Distinct));
        let plain = ps[q].ops.iter().all(|o| matches!(o, Op::Filter(_) | Op::Project(_) | Op::Sort(_) | Op::Join(gravity_decompose::join::JoinDesc::Build { .. })));
        sink && plain && matches!(ps[q].source, Source::Breaker { slot } if slot == s)
    };
    !ps[y].desc.consumes.contains(&s) && feeds.iter().filter(|&&q| q != x && ps[q].desc.consumes.contains(&s)).all(|&q| whole(q))
}
