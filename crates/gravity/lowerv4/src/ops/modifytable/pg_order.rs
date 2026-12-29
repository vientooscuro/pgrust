//! When a statement's writes run (PostgreSQL's order, by construction). PostgreSQL runs the main plan first and a CTE only
//! when and as far as its reader pulls it; then ExecPostprocessPlan runs every unfinished ModifyTable to its end, the later
//! CTE plan first (`es_auxmodifytables`, built with `lcons`). A ModifyTable fires its BEFORE STATEMENT triggers at its first
//! call and its AFTER STATEMENT ones at its end.
//!
//! `noticed`: something in the statement may see that order: code that may read or write a table (a trigger function, a
//! function in any expression or CHECK, unless its body proves it blind: `Facts::order_sight`), a setting or a row's xmax
//! another part may change, a sequence two parts take numbers of. Such a statement serves only in a form that is that order:
//! - post.rs `groups`: the statement's own plan, then each CTE nothing reads, each writer bound at its turn. A statement all of
//!   whose writing CTEs are such always runs so, whether anything sees it or not;
//! - post.rs `tails`: those CTEs one after the other under a SELECT that notices nothing;
//! - `pulled`: every writing CTE pulled by its readers a row per miss, bound at its first pull, the rest drained at the end,
//!   where those readers keep PostgreSQL's step (`in_step`);
//! - any, where one write's every row needs a row of the other, read first (write_order.rs `after`), and only triggers and
//!   CHECKs run with the rows notice;
//! else it is refused (`ORDER`). Where nothing notices, the other order rules (write_order.rs, rowop.rs) license any order that
//! leaves the same rows and the same queue of AFTER ROW events.
use gravity_abi::breaker::BreakerKind;
use gravity_decompose::effects::sight::Sight;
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

/// What the statement's parts (decompose rerun.rs `each_part`) may see or change of what another part writes.
struct Code<'g> {
    /// The plan ids (0: the statement's own tree) whose code may do anything (`Sight::Open`).
    parts: PgVec<'g, i32>,
    /// The plan ids that read a setting by name, and those that read the session's state by a builtin.
    asks: PgVec<'g, i32>,
    formats: PgVec<'g, i32>,
    /// A part calls set_config.
    sets: bool,
    /// The rows' cmin, xmax or cmax a part reads: the relation (0: unnamed) and the plan id.
    cells: PgVec<'g, (u32, i32)>,
    /// Two parts take numbers of one sequence, or one names none.
    shared: bool,
    /// The plan ids that take numbers: code elsewhere (a trigger's too) may take one of the same sequence.
    counts: PgVec<'g, i32>,
    /// The plan ids that may raise.
    raises: PgVec<'g, i32>,
}

fn code<'g>(gx: &Gx<'g, '_>) -> Option<Code<'g>> {
    let s = gx.graph.stmt?;
    let v = || PgVec::<i32>::new_in(gx.mcx);
    let (mut c, mut seqs) = (Code { parts: v(), asks: v(), formats: v(), sets: false, cells: PgVec::new_in(gx.mcx), shared: false, counts: v(), raises: v() }, PgVec::<(u32, i32)>::new_in(gx.mcx));
    gravity_decompose::rerun::each_part(s, gx.facts, *gx.graph.pipelines.allocator(), &mut |p| {
        match p.sight {
            Sight::Open => c.parts.push_in(p.id),
            Sight::Setting => c.asks.push_in(p.id),
            Sight::Stable => c.formats.push_in(p.id),
            Sight::Blind => {}
        }
        c.sets |= p.sets;
        c.cells.extend_in(p.cells.iter().map(|&r| (r, p.id)));
        if p.raises {
            c.raises.push_in(p.id);
        }
        if !p.numbers.is_empty() {
            c.counts.push_in(p.id);
        }
        for &q in p.numbers {
            c.shared |= seqs.iter().any(|&(o, i)| i != p.id && (o == q || o == 0 || q == 0));
            seqs.push_in((q, p.id));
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

/// Whether something in the statement sees the order its writing CTEs run in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Notice {
    None,
    /// Only in what an error leaves behind (the numbers a CTE took before the main plan raised), or in how a value prints
    /// under a setting some code changes: PostgreSQL's order where a form has it, else any.
    Wish,
    /// In its rows, its values or its triggers: PostgreSQL's order or a refusal.
    Must,
}

/// The statement serves in PostgreSQL's order alone (module doc), and post.rs `groups` does not give it.
pub(crate) fn noticed(gx: &Gx<'_, '_>) -> bool {
    super::post::set(gx).is_none() && notice(gx) == Notice::Must
}

/// Something of the statement sees the order, if only in what an error leaves behind.
pub(crate) fn wanted(gx: &Gx<'_, '_>) -> bool {
    notice(gx) != Notice::None
}

fn notice(gx: &Gx<'_, '_>) -> Notice {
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

fn seen(gx: &Gx<'_, '_>) -> Notice {
    let (ws, ids) = writers(gx);
    if ids.is_empty() {
        return Notice::None;
    }
    let Some(c) = code(gx) else { return Notice::Must };
    if c.shared || c.sets || c.parts.iter().any(|p| !ids.contains(p)) {
        return Notice::Must;
    }
    let id = |k: usize| if gx.cte_write(k) { plan_id(gx, k) } else { 0 };
    // the writes whose rows run code that may do anything (a trigger at its start or with its rows, a CHECK, a WHEN)
    let runs = |w: &WriteDesc<'_>| super::write_order::fires(gx, w, &|t| t.before_row | t.instead_row | t.statement | t.transition) || super::write_order::checked(gx, w);
    let acts: PgVec<'_, i32> = c.parts.iter().copied().chain(ws.iter().filter(|w| runs(w.1)).map(|w| id(w.0))).collect_in(gx.mcx);
    let beside = |p: &i32| acts.iter().any(|a| a != p);
    // another part's write puts its command in the rows whose cmin, xmax or cmax this part reads
    let marked = |&(r, p): &(u32, i32)| beside(&p) || ws.iter().any(|w| id(w.0) != p && (r == 0 || super::write_order::may_write(gx, w.1, r)));
    if c.asks.iter().any(beside) || c.cells.iter().any(marked) {
        return Notice::Must;
    }
    // one write under a plan of builtins alone, which read the statement's snapshot (a sequence has none)
    let one = ids.len() == 1 && ws.iter().all(|w| gx.cte_write(w.0)) && c.counts.iter().all(|p| ids.contains(p));
    if !one && !acts.is_empty() {
        return Notice::Must;
    }
    let left = c.counts.iter().any(|q| c.raises.iter().any(|p| p != q && !ids.contains(p)));
    if left || c.formats.iter().any(beside) { Notice::Wish } else { Notice::None }
}

/// Nothing of the statement outside its writing CTEs sees when they ran, nor takes a number.
pub(super) fn plain(gx: &Gx<'_, '_>) -> bool {
    let key = crate::memo::key_of(&gx.graph.pipelines);
    if let Some(Some(p)) = crate::memo::read(key, |m| m.plain) {
        return p;
    }
    let ids = writers(gx).1;
    let p = code(gx).is_some_and(|c| !c.sets && c.parts.iter().chain(&c.asks).chain(&c.counts).all(|p| ids.contains(p)) && c.cells.iter().all(|x| ids.contains(&x.1)));
    crate::memo::write(key, |m| m.plain = Some(p));
    p
}

/// The statement runs its writes in PostgreSQL's order (module doc).
pub(super) fn exact(gx: &Gx<'_, '_>) -> bool {
    if super::post::set(gx).is_some() {
        return true;
    }
    let Some(c) = code(gx) else { return false };
    let (ws, ids) = writers(gx);
    let reads = !c.asks.is_empty() || !c.cells.is_empty() || c.sets;
    // every writing CTE unread, one after the other under a plan that notices nothing, their writers bound at the start
    let tails = || super::post::tails(gx).is_some_and(|t| t.len() == ids.len()) && !reads && c.parts.iter().chain(&c.counts).all(|p| ids.contains(p)) && !ws.iter().any(|w| super::write_order::fires(gx, w.1, &|t| t.statement | t.transition));
    // each two writes in order whoever pulls them, and only what runs with their rows notices (row triggers, CHECKs)
    let chained = || c.parts.is_empty() && c.counts.is_empty() && !reads && !ws.iter().any(|w| super::write_order::fires(gx, w.1, &|t| t.statement | t.transition)) && ws.iter().enumerate().all(|(i, &a)| ws[i + 1..].iter().all(|&b| super::write_order::after(gx, a, b) || super::write_order::after(gx, b, a)));
    if chained() {
        return true;
    }
    // (a scan takes a page's xmax and cmax before its first row goes on)
    if inits(gx, &c) {
        return true;
    }
    // an InitPlan, a SubPlan or a CTE that only reads runs here when its value or store is made, there at its first read
    let placed = |p: &i32| *p == 0 || ids.contains(p);
    c.parts.iter().chain(&c.asks).all(placed) && c.cells.iter().all(|x| placed(&x.1)) && (tails() || c.cells.is_empty() && pulled(gx) && in_step(gx, reads || !c.parts.is_empty() || !c.counts.is_empty()))
}

/// Every writing CTE is pulled by its readers and drained at the end (D2605 PULLED, rowop.rs `pulled_ends`).
pub(super) fn pulled(gx: &Gx<'_, '_>) -> bool {
    let (ws, ids) = writers(gx);
    let locks = gx.pipelines().iter().any(|p| p.ops.iter().any(|o| matches!(o, Op::Lock(_))));
    let plain = ws.iter().all(|(_, w)| matches!(w.cmd, Cmd::Insert | Cmd::Update | Cmd::Delete) && w.merge.is_none());
    let each = ws.iter().filter(|w| gx.cte_write(w.0)).all(|w| crate::frame::iface::cte_pulled_write(gx, w.0));
    !ids.is_empty() && !locks && plain && each && super::post::set(gx).is_none()
}

/// `SELECT (SELECT .. FROM a), (SELECT .. FROM b)`: a Result of no input whose target list reads InitPlans, each once and
/// whatever the others give. An InitPlan runs at the first read of its value here as there (nest.initplan), so the CTEs run in
/// the order of the list, each to its end by the one scalar subquery that reads it; those nothing reads are drained after.
fn inits(gx: &Gx<'_, '_>, c: &Code<'_>) -> bool {
    use types_nodes::primnodes::ParamKind;
    fn reads<'p>(n: Node<'p>, of: &mut dyn FnMut(i32)) -> bool {
        crate::stack_check();
        match n.node_tag() {
            NodeTag::T_Param => {
                n.as_param().filter(|p| p.paramkind == ParamKind::PARAM_EXEC).into_iter().for_each(|p| of(p.paramid));
                true
            }
            NodeTag::T_Const => true,
            NodeTag::T_TargetEntry => n.as_target_entry().is_some_and(|t| reads(t.expr, of)),
            NodeTag::T_FuncExpr | NodeTag::T_OpExpr | NodeTag::T_RelabelType | NodeTag::T_CoerceViaIO => {
                let mut ok = true;
                gravity_decompose::expr::kids(n, &mut |k| ok &= reads(k, of)) && ok
            }
            _ => false,
        }
    }
    let Some(s) = gx.graph.stmt else { return false };
    let bare = s.planTree.filter(|t| t.as_result().is_some_and(|r| r.resconstantqual.is_none())).and_then(|t| t.as_plan()).filter(|p| p.lefttree.is_none() && p.qual.is_nil());
    let Some(top) = bare else { return false };
    let own = |p: &i32| *p == 0;
    if c.parts.iter().chain(&c.asks).any(own) || c.cells.iter().any(|x| x.1 == 0) || !pulled(gx) {
        return false;
    }
    let mut seen: PgVec<'_, i32> = PgVec::new_in(gx.mcx);
    if !top.targetlist.iter().all(|t| reads(t, &mut |p| seen.push_in(p))) {
        return false;
    }
    let ps = gx.pipelines();
    let ctes: PgVec<'_, usize> = writers(gx).0.iter().map(|w| w.0).filter(|&k| gx.cte_write(k)).collect_in(gx.mcx);
    let inits: PgVec<'_, &gravity_decompose::graph::InitPlan<'_>> = gx.graph.init_plans.iter().filter(|i| !matches!(i.link, SubLink::Cte)).collect_in(gx.mcx);
    // each reads its one CTE to the end, and is read
    let whole = inits.iter().all(|i| {
        let from = gx.with_producers([i.pipeline as usize]);
        let root = gravity_decompose::rerun::subplan_root(s, i.plan_id);
        let of: PgVec<'_, usize> = ctes.iter().copied().filter(|x| from.contains(x)).collect_in(gx.mcx);
        matches!(i.link, SubLink::Expr) && seen.iter().filter(|&&p| p == i.param).count() == 1 && of.len() <= 1 && of.iter().all(|&x| root.is_some_and(|r| super::write_order::drains(r, plan_id(gx, x))))
    });
    // nothing else reads one: each other pipeline over a writing CTE feeds an InitPlan
    let fed = |q: usize| { let p = gx.with_producers([q]); ctes.iter().any(|&x| x != q && p.contains(&x)) };
    let only = (0..ps.len()).filter(|&q| fed(q)).all(|q| !ctes.contains(&q) && inits.iter().any(|i| gx.with_producers([i.pipeline as usize]).contains(&q)));
    whole && only && gx.graph.reruns.is_empty()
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
