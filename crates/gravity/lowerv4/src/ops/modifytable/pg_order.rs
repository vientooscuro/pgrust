//! When a statement's writes run (PostgreSQL's order, by construction). PostgreSQL runs the main plan first and a CTE only
//! when and as far as its reader pulls it; then ExecPostprocessPlan runs every unfinished ModifyTable to its end, the later
//! CTE plan first (`es_auxmodifytables`, built with `lcons`). A ModifyTable fires its BEFORE STATEMENT triggers at its first
//! call and its AFTER STATEMENT ones at its end.
//!
//! `noticed`: something in the statement may see that order: a trigger function, user code or a builtin that runs a query in
//! any expression or CHECK, a sequence two parts take numbers of. Such a statement serves only in a form that is that order:
//! - post.rs `groups`: the statement's own plan, then each CTE nothing reads, each writer bound at its turn;
//! - post.rs `tails`: those CTEs one after the other under a SELECT that notices nothing;
//! - `pulled`: every writing CTE pulled by its readers a row per miss, bound at its first pull, the rest drained at the end,
//!   where those readers keep PostgreSQL's step (`in_step`);
//! - any, where one write's every row needs a row of the other, read first (write_order.rs `after`), and only triggers and
//!   CHECKs run with the rows notice;
//! else it is refused (`ORDER`). Where nothing notices, the other order rules (write_order.rs, rowop.rs) license any order that
//! leaves the same rows and the same queue of AFTER ROW events.
use gravity_abi::breaker::BreakerKind;
use gravity_decompose::join::JoinDesc;
use gravity_decompose::ops::shared::modifytable::WriteDesc;
use gravity_decompose::ops::shared::subplan::{SubForm, SubLink};
use gravity_decompose::{Op, Source};
use gravity_program::Cmd;
use mcx::{CollectIn, GrowIn, PgVec};
use types_nodes::jointype::JoinType;
use types_nodes::plannodes::PlannedStmt;
use types_nodes::{Node, NodeTag};

use crate::admit::refusal::ShapeWhy;
use crate::graph::Gx;

pub(super) const ORDER: ShapeWhy = ShapeWhy("a data-modifying CTE whose place in PostgreSQL's order a trigger, a function or a sequence may show, in a form that does not run in that order");

/// The code of the statement's parts (decompose rerun.rs `each_part`) that may see or change what another part writes.
struct Code<'g> {
    /// The plan ids (0: the statement's own tree) with such code.
    parts: PgVec<'g, i32>,
    /// Two parts take numbers of one sequence, or one names none.
    shared: bool,
    /// The plan ids that take numbers: code elsewhere (a trigger's too) may take one of the same sequence.
    counts: PgVec<'g, i32>,
}

fn code<'g>(gx: &Gx<'g, '_>) -> Option<Code<'g>> {
    let s = gx.graph.stmt?;
    let (mut c, mut seqs) = (Code { parts: PgVec::new_in(gx.mcx), shared: false, counts: PgVec::new_in(gx.mcx) }, PgVec::<(u32, i32)>::new_in(gx.mcx));
    gravity_decompose::rerun::each_part(s, gx.facts, *gx.graph.pipelines.allocator(), &mut |id, acts, numbers| {
        if acts {
            c.parts.push_in(id);
        }
        if !numbers.is_empty() {
            c.counts.push_in(id);
        }
        for &q in numbers {
            c.shared |= seqs.iter().any(|&(o, p)| p != id && (o == q || o == 0 || q == 0));
            seqs.push_in((q, id));
        }
    });
    Some(c)
}

/// The plan id of the CTE pipeline `k` fills.
fn plan_id(gx: &Gx<'_, '_>, k: usize) -> i32 {
    gx.graph.init_plans.iter().find(|i| i.pipeline as usize == k && matches!(i.link, SubLink::Cte)).map_or(0, |i| i.plan_id)
}

/// The statement's writes (write_order.rs `writes`), and the plan ids of those in CTEs.
fn writers<'g, 'a, 'p>(gx: &'a Gx<'g, 'p>) -> (PgVec<'g, (usize, &'a WriteDesc<'p>)>, PgVec<'g, i32>) {
    let ws = super::write_order::writes(gx);
    let mut ids: PgVec<'g, i32> = PgVec::new_in(gx.mcx);
    for w in ws.iter().filter(|w| gx.cte_write(w.0)) {
        let id = plan_id(gx, w.0);
        if !ids.contains(&id) {
            ids.push_in(id);
        }
    }
    (ws, ids)
}

/// Something in the statement may see the order its writing CTEs run in (module doc).
pub(crate) fn noticed(gx: &Gx<'_, '_>) -> bool {
    let (key, facts) = (crate::memo::key_of(&gx.graph.pipelines), gx.facts as *const _ as *const () as usize);
    if let Some(Some((f, n))) = crate::memo::read(key, |m| m.noticed) {
        if f == facts {
            return n;
        }
    }
    let n = seen(gx);
    crate::memo::write(key, |m| m.noticed = Some((facts, n)));
    n
}

fn seen(gx: &Gx<'_, '_>) -> bool {
    let (ws, ids) = writers(gx);
    if ids.is_empty() {
        return false;
    }
    let Some(c) = code(gx) else { return true };
    if c.shared || c.parts.iter().any(|p| !ids.contains(p)) {
        return true;
    }
    // one write under a plan of builtins alone, which read the statement's snapshot (a sequence has none)
    if ids.len() == 1 && ws.iter().all(|w| gx.cte_write(w.0)) && c.counts.iter().all(|p| ids.contains(p)) {
        return false;
    }
    !c.parts.is_empty() || ws.iter().any(|w| super::write_order::fires(gx, w.1, &|t| t.before_row | t.instead_row | t.statement | t.transition) || super::write_order::checked(gx, w.1))
}

/// The statement runs its writes in PostgreSQL's order (module doc).
pub(super) fn exact(gx: &Gx<'_, '_>) -> bool {
    let Some(c) = code(gx) else { return false };
    let (ws, ids) = writers(gx);
    // every writing CTE unread, one after the other under a plan that notices nothing, their writers bound at the start
    let tails = || super::post::tails(gx).is_some_and(|t| t.len() == ids.len()) && c.parts.iter().chain(&c.counts).all(|p| ids.contains(p)) && !ws.iter().any(|w| super::write_order::fires(gx, w.1, &|t| t.statement | t.transition));
    // each two writes in order whoever pulls them, and only what runs with their rows notices (row triggers, CHECKs)
    let chained = || c.parts.is_empty() && c.counts.is_empty() && !ws.iter().any(|w| super::write_order::fires(gx, w.1, &|t| t.statement | t.transition)) && ws.iter().enumerate().all(|(i, &a)| ws[i + 1..].iter().all(|&b| super::write_order::after(gx, a, b) || super::write_order::after(gx, b, a)));
    if chained() {
        return true;
    }
    // an InitPlan, a SubPlan or a CTE that only reads runs here when its value or store is made, there at its first read
    c.parts.iter().all(|p| *p == 0 || ids.contains(p)) && (super::post::set(gx).is_some() || tails() || pulled(gx) && in_step(gx, !c.parts.is_empty() || !c.counts.is_empty()))
}

/// Every writing CTE is pulled by its readers and drained at the end (D2605 PULLED, rowop.rs `pulled_ends`).
pub(super) fn pulled(gx: &Gx<'_, '_>) -> bool {
    let (ws, ids) = writers(gx);
    let locks = gx.pipelines().iter().any(|p| p.ops.iter().any(|o| matches!(o, Op::Lock(_))));
    let plain = ws.iter().all(|(_, w)| matches!(w.cmd, Cmd::Insert | Cmd::Update | Cmd::Delete) && w.merge.is_none());
    let each = ws.iter().filter(|w| gx.cte_write(w.0)).all(|w| crate::frame::iface::cte_pulled_write(gx, w.0));
    !ids.is_empty() && !locks && plain && each && super::post::set(gx).is_none()
}

/// The readers of the pulled CTEs pull them where PostgreSQL's plan does: no set operation, union or join over two of them,
/// no value or set made apart from its reader; past one join only where the join builds first or its rows alone can notice.
/// `code`: an expression may notice, which past a join may only stand above it (`above`).
fn in_step(gx: &Gx<'_, '_>, code: bool) -> bool {
    let ps = gx.pipelines();
    let (ws, ids) = writers(gx);
    let ctes: PgVec<'_, usize> = ws.iter().map(|w| w.0).filter(|&k| gx.cte_write(k)).collect_in(gx.mcx);
    let ends = ws.iter().any(|w| super::write_order::fires(gx, w.1, &|t| t.statement | t.transition));
    let fed = |q: usize| -> usize { let p = gx.with_producers([q]); ctes.iter().filter(|&&x| x != q && p.contains(&x)).count() };
    let joins = |o: &Op<'_>| matches!(o, Op::Join(j) if !matches!(j, JoinDesc::Build { .. } | JoinDesc::Spool));
    let apart = |q: usize| ps[q].ops.iter().any(|o| matches!(o, Op::SubPlan(d) if matches!(d.form, SubForm::Build)));
    let kept = gx.graph.init_plans.iter().all(|i| matches!(i.link, SubLink::Cte) || fed(i.pipeline as usize) == 0) && gx.graph.reruns.iter().all(|r| r.pipelines.iter().all(|&q| fed(q as usize) == 0));
    let merged = |q: usize| ps[q].union.is_some() || ps[q].ops.iter().any(|o| crate::graph::is_arm(o) || matches!(o, Op::SetOp(_)));
    let sunk = |q: usize| ps[q].desc.breaker().is_none_or(|b| !matches!(b.kind, BreakerKind::Materialize)) || ctes.contains(&q);
    // a join that may end before its streamed outer does (a hash of no row, a merge past its inner's last): the CTE's end,
    // which its statement triggers show, then comes after the statement's own
    let cuts = |q: usize| {
        let streamed = matches!(ps[q].source, Source::Breaker { slot } if gx.life_of(q, slot).is_some_and(|l| ctes.contains(&(l.0 as usize))));
        streamed && ps[q].ops.iter().any(|o| match o {
            Op::Join(JoinDesc::Probe { jointype, .. }) => !matches!(jointype, JoinType::JOIN_LEFT | JoinType::JOIN_ANTI | JoinType::JOIN_FULL),
            Op::Join(JoinDesc::Merge { .. }) => true,
            _ => false,
        })
    };
    let alone = code && ids.len() == 1 && !ends && top_above(gx);
    kept && (alone || !super::write_order::skips(gx)) && (0..ps.len()).all(|q| match fed(q) {
        0 => true,
        n => !apart(q) && sunk(q) && !(ps[q].ops.iter().any(joins) && (n > 1 || code && !alone || ends && cuts(q))) && !(merged(q) && n > 1),
    })
}

/// `above` for the statement's own plan, its ModifyTable's child.
fn top_above(gx: &Gx<'_, '_>) -> bool {
    let Some(s) = gx.graph.stmt else { return false };
    s.planTree.and_then(|t| t.as_modify_table().map_or(Some(t), |m| m.plan.lefttree)).is_some_and(|t| above(gx, s, t))
}

/// Every join of plan `n` lies in one join's subtree of builtins alone but for that join's target list and filter, and each node above it makes a row only of a row of its child:
/// the code above runs when that join hands on a row, by when both orders have pulled the same rows of the statement's one
/// writing CTE. Beside an empty side one of them may leave the CTE to the end, where no row is left to notice.
fn above<'p>(gx: &Gx<'_, 'p>, s: &'p PlannedStmt<'p>, n: Node<'p>) -> bool {
    crate::stack_check();
    let child = |c: Option<Node<'p>>| c.is_some_and(|c| above(gx, s, c));
    let Some(p) = n.as_plan() else { return false };
    match n.node_tag() {
        NodeTag::T_HashJoin | NodeTag::T_MergeJoin | NodeTag::T_NestLoop => gravity_decompose::rerun::quiet_join(s, gx.facts, *gx.graph.pipelines.allocator(), n),
        NodeTag::T_Agg => n.as_agg().is_some_and(|a| a.numCols > 0 && a.groupingSets.is_nil() && a.chain.is_nil()) && child(p.lefttree),
        NodeTag::T_Sort | NodeTag::T_IncrementalSort | NodeTag::T_Limit | NodeTag::T_Unique | NodeTag::T_Group | NodeTag::T_WindowAgg | NodeTag::T_ProjectSet => child(p.lefttree),
        NodeTag::T_Result => p.lefttree.is_some() && child(p.lefttree),
        NodeTag::T_SubqueryScan => child(n.as_subquery_scan().and_then(|q| q.subplan)),
        _ => false,
    }
}
