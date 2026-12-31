//! Which of a set's CTEs an EvalPlanQual recheck may read as the statement left them: those whose store PostgreSQL's
//! readers leave as far read as this program's do (the mark, lower.rs `CteRows::seen`). A reader embedded in the evaluation
//! takes rows as PostgreSQL's node does; one in a pipeline of its own runs to its end at every run of the set, which is
//! PostgreSQL's way only when what reads its product always asks for it. Everything else keeps the refusal: a join's other
//! side may be empty, a one-time filter above a product false.
use gravity_abi::breaker::BreakerKind;
use gravity_decompose::join::JoinDesc;
use gravity_decompose::ops::shared::subplan::SubLink;
use gravity_decompose::{Op, PipelineNode, Source};
use gravity_program::protos::{SUBCTE_INEXACT, SUBCTE_INNER, SUBCTE_RESCANNED, SUBCTE_SAME};
use mcx::{CollectIn, PgVec};
use types_nodes::jointype::JoinType;

use crate::graph::Gx;

/// What CTE `k`, a member of rerun set `set`, says of its readers (`SUBCTE_*`): exact when each reads its store as far as
/// PostgreSQL's.
pub(crate) fn of(gx: &Gx<'_, '_>, set: usize, k: usize) -> u64 {
    if inner(gx, set, k) {
        return SUBCTE_INEXACT | SUBCTE_INNER;
    }
    let owner = crate::rerun::sets::owner_op(gx, set);
    let mut again = false;
    match takers(gx, k).filter(|t| owner.is_some() && !t.is_empty() && t.iter().all(|&q| asked(gx, (set, k), q, owner, &mut again))) {
        Some(t) => {
            let by_place = matches!(t[..], [q] if same(gx, q));
            // several readers of a store PostgreSQL's recheck clears at each one's rescan: as one that reads it again
            u64::from(again || t.len() > 1) * SUBCTE_RESCANNED | u64::from(by_place) * SUBCTE_SAME
        }
        None => SUBCTE_INEXACT,
    }
}

/// Whether pipeline `k`'s product goes into other CTEs' stores of set `set` alone.
fn inner(gx: &Gx<'_, '_>, set: usize, k: usize) -> bool {
    crate::stack_check();
    let ps = gx.pipelines();
    let fills = |q: usize| gx.graph.reruns[set].pipelines.contains(&(q as u16)) && gx.graph.init_plans.iter().any(|i| i.pipeline as usize == q && matches!(i.link, SubLink::Cte));
    takers(gx, k).is_some_and(|t| {
        !t.is_empty() && t.iter().all(|&q| {
            let mut r = q;
            while let Some(i) = r.checked_sub(ps.len()) {
                let Some(outer) = ps.inners().get(i).map(|e| e.0 .0) else { return false };
                r = outer;
            }
            r != k && (fills(r) || inner(gx, set, r))
        })
    })
}

/// Whether reader `q` takes rows by its place in the store alone: a constant LIMIT's, an EXISTS' first, each unfiltered.
fn same(gx: &Gx<'_, '_>, q: usize) -> bool {
    let ps = gx.pipelines();
    let by_place = |o: &Op<'_>| matches!(o, Op::Project(_)) || crate::frame::iface::limit_settled(o);
    let link = |i: usize| match ps.inners().get(i).and_then(|e| ps.get(e.0 .0)?.ops.get(e.0 .1)) {
        Some(Op::SubPlan(d)) => matches!(d.link, SubLink::Expr | SubLink::MultiExpr | SubLink::Array | SubLink::Exists),
        _ => false,
    };
    ps.get(q).is_some_and(|p| p.ops.iter().all(by_place)) && q.checked_sub(ps.len()).is_none_or(link)
}

/// The pipelines (graph's and embedded inners) that scan or probe pipeline `k`'s product themselves; `None` when one takes it
/// some other way. A pipeline lists what the inners embedded in it consume as its own.
fn takers<'g>(gx: &Gx<'g, '_>, k: usize) -> Option<PgVec<'g, usize>> {
    let ps = gx.pipelines();
    let slot = ps.get(k)?.desc.produces()?;
    let of_k = |q: usize| gx.life_of(q, slot).is_some_and(|l| l.0 as usize == k);
    let lists: PgVec<'g, usize> = (0..ps.end()).filter(|&q| q != k && ps.get(q).is_some_and(|p| p.desc.consumes.contains(&slot)) && of_k(q)).collect_in(gx.mcx);
    let takes = |q: usize| {
        let probe = |o: &Op<'_>| matches!(o, Op::Join(JoinDesc::Probe { slot: s, .. }) if *s == slot);
        ps.get(q).is_some_and(|p| matches!(p.source, Source::Breaker { slot: s } if s == slot) || p.ops.iter().any(probe))
    };
    let taken: PgVec<'g, usize> = lists.iter().copied().filter(|&q| takes(q)).collect_in(gx.mcx);
    let holds = |c: usize| {
        taken.iter().any(|&q| core::iter::successors(Some(q), |&x| x.checked_sub(ps.len()).and_then(|i| ps.inners().get(i).map(|e| e.0 .0))).any(|x| x == c))
    };
    lists.iter().all(|&c| holds(c)).then_some(taken)
}

/// Whether pipeline `q`'s rows are asked for at every evaluation of the set's owner op `owner`, to `q`'s end or to where
/// PostgreSQL's plan stops too; `again` when a nested loop may ask for them several times in one.
fn asked(gx: &Gx<'_, '_>, (set, k): (usize, usize), mut q: usize, owner: Option<(usize, usize)>, again: &mut bool) -> bool {
    let ps = gx.pipelines();
    let mut own = true; // `q` runs inside the evaluation as far as asked, not yet through a product made whole
    loop {
        let Some(p) = ps.get(q) else { return false };
        // a one-time filter stops the pipeline before its first read
        if !p.ops.iter().all(|o| follows(gx, k, q, o) || own && matches!(o, Op::Gate(_))) {
            return false;
        }
        if let Some(i) = q.checked_sub(ps.len()) {
            let Some(at) = ps.inners().get(i).map(|x| x.0) else { return false };
            if Some(at) == owner {
                return true;
            }
            match ps.get(at.0).and_then(|o| o.ops.get(at.1)) {
                Some(Op::SubPlan(d)) if own && !d.conditional => *again = true,
                Some(Op::Join(JoinDesc::Nest { .. })) if own => *again = true,
                _ => return false,
            }
            q = at.0;
            continue;
        }
        if init_asked(gx, set, q, owner) {
            return true;
        }
        let (Some(end), Some(slot)) = (crate::frame::iface::end_breaker(gx, q), p.desc.produces()) else { return false };
        match end {
            // another CTE's plan: its own readers' marks say whether PostgreSQL ran it
            BreakerKind::Materialize => return gx.graph.init_plans.iter().any(|i| i.pipeline as usize == q && matches!(i.link, SubLink::Cte)),
            BreakerKind::PlainAgg | BreakerKind::HashAgg | BreakerKind::Sort | BreakerKind::Distinct | BreakerKind::TopK | BreakerKind::HashBuild => {}
        }
        let Some(&[c]) = takers(gx, q).as_deref() else { return false };
        let Some(next) = ps.get(c) else { return false };
        let read = match end {
            BreakerKind::HashBuild => next.ops.iter().any(|o| matches!(o, Op::Join(JoinDesc::Probe { slot: s, .. }) if *s == slot)),
            _ => matches!(next.source, Source::Breaker { slot: s } if s == slot),
        };
        if !read {
            return false;
        }
        (q, own) = (c, false);
    }
}

/// Whether pipeline `q` ends an InitPlan whose value the evaluation itself alone reads (a one-time qual, a filter of the
/// owner's inner): it runs at the first read, as PostgreSQL's does, and reads its input as far. An aggregate reads a CTE to
/// its end, so the store is whole; an EXISTS stops at its first row, and its mark says begun: the recheck is then refused
/// (`SUBCTE_SAME` aside), where PostgreSQL would go on filling that store for the newest version.
fn init_asked(gx: &Gx<'_, '_>, set: usize, q: usize, owner: Option<(usize, usize)>) -> bool {
    let Some(i) = gx.graph.init_plans.iter().find(|i| i.pipeline as usize == q && !matches!(i.link, SubLink::Cte)) else { return false };
    let reads = |n: types_nodes::Node<'_>| {
        let mut hit = false;
        let known = gravity_decompose::expr::walk(n, &mut |x| {
            hit |= x.as_param().is_some_and(|p| p.paramid == i.param || i.params.iter().any(|id| id == p.paramid));
            true
        });
        hit || !known
    };
    let ps = gx.pipelines();
    let gated = |p: &PipelineNode<'_>| p.ops.iter().any(|o| matches!(o, Op::Gate(n) if reads(*n)));
    // its parameters live in the subquery's plan: of the graph's pipelines only the set's members can read them
    let inside = |r: usize| r >= ps.len() || gx.graph.reruns[set].pipelines.contains(&(r as u16));
    (0..ps.end()).filter(|&r| r != q && inside(r)).all(|r| {
        let own = r.checked_sub(ps.len()).and_then(|x| ps.inners().get(x).map(|e| Some(e.0) == owner)).unwrap_or(false);
        own || ps.get(r).is_some_and(|p| !gated(p) && !crate::rerun::spool::form::reads_param_as(p, &reads))
    })
}

/// Whether op `o` of pipeline `q`, on a reader of CTE `k`'s way to the evaluation, asks its rows as PostgreSQL's node does.
fn follows(gx: &Gx<'_, '_>, k: usize, q: usize, o: &Op<'_>) -> bool {
    match o {
        Op::Filter(_) | Op::Project(_) | Op::Sort(_) | Op::SubPlan(_) => true,
        Op::Join(JoinDesc::Nest { jointype: JoinType::JOIN_INNER | JoinType::JOIN_LEFT, unique: false, .. }) => true,
        // a CTE joined to itself: whichever side PostgreSQL reads first, one of them reads the store to its end
        Op::Join(JoinDesc::Build { .. }) => gx.pipelines().get(q).is_some_and(|p| plain(gx, k, q, p)),
        Op::Join(JoinDesc::Probe { slot, .. }) => {
            let build = gx.life_of(q, *slot).map(|l| l.0 as usize);
            let reads = |q: usize| gx.pipelines().get(q).is_some_and(|p| plain(gx, k, q, p));
            reads(q) && build.is_some_and(reads)
        }
        // a LIMIT by a constant above zero stops at the same row
        _ => crate::frame::iface::limit_settled(o) && crate::frame::iface::limit_stopping(o).is_none(),
    }
}

/// Pipeline `q` scans CTE `k`'s store and does nothing to its rows before a hash join's table but filter and project them.
fn plain(gx: &Gx<'_, '_>, k: usize, q: usize, p: &PipelineNode<'_>) -> bool {
    let source = matches!(p.source, Source::Breaker { slot } if gx.life_of(q, slot).is_some_and(|l| l.0 as usize == k));
    source && p.ops.iter().take_while(|o| !matches!(o, Op::Join(JoinDesc::Build { .. } | JoinDesc::Probe { .. }))).all(|o| matches!(o, Op::Filter(_) | Op::Project(_)))
}
