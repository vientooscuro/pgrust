//! A write or row lock whose EvalPlanQual recheck no form here builds: the statement is served and the recheck refuses where
//! a concurrent update is met. The lowering runs again with the refusing pipelines in `REFUSED`: such a write or lock takes
//! no marks and never stops for the runner's recheck (rowop_epq.rs `in_ir` answers true, so the writers beside it are bound
//! as beside one rechecking in its own IR), and the host's WRITE_RECHECK raises (`raise`). Under REPEATABLE READ and
//! SERIALIZABLE the host raises 40001 first, as PostgreSQL. Only a refusal that guards the recheck alone is lifted (`LIFTED`,
//! `copy_kind`'s row kinds, `note`'s callers), and only the write's or lock's it came from; any other stays the statement's.
use gravity_abi::status::raise::{bit, HOST};
use gravity_decompose::{Op, PipelineGraph};
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{HostFlags, Type};
use gravity_program::{Cmd, LockKind};
use std::cell::{Cell, RefCell};

use crate::admit::refusal::{Reason, ShapeWhy};
use crate::frame::env::Env;
use crate::graph::Gx;

thread_local! {
    static REFUSED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) }; // alloc: Cold
    /// The pipeline whose recheck decision the last refusal unwound from.
    static NOTED: Cell<Option<usize>> = const { Cell::new(None) };
    /// The refusal raised last may be lifted (`raised`), or will be whatever its reason (`copied_kind`).
    static LIFT: Cell<bool> = const { Cell::new(false) };
    static KIND: Cell<bool> = const { Cell::new(false) };
    /// The refusal's log line of a `retrying` lowering, printed once it is final.
    static LOG: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
    /// The lowering's statement has no other plan to ask (`retrying`'s `may_move`).
    static LAST: Cell<bool> = const { Cell::new(false) };
}

/// No other plan of the statement may be asked for what this one lacks (rowop.rs: the order two writes' checks raise in).
pub(crate) fn last() -> bool {
    LAST.get()
}

/// The reasons that guard nothing but the recheck: what it reruns, the row it takes, the form of its redo. Left out, as
/// guarding more: the pairs of locks (lock_init.rs LOCK_INIT_*, lower.rs SET_UNPAIRED: which lock is which entry), a
/// parent's locks (FAMILY_*, ANALYZE_ARMS: the relation locked, the loops counted), ROWC_BEFORE_ROW (unknown trigger
/// facts), the order of two writes (ops/modifytable/write_order.rs) and every position (delete_built.rs).
fn lifted(why: ShapeWhy) -> bool {
    use crate::ops::lockrows::{epq as lock, lock_init, lower, marks as lock_marks, rerun};
    use crate::ops::modifytable::{merge, rowop_epq};
    use super::{copy_row, epq_ir, marks, sub_lock};
    let write = [rowop_epq::ROWC_MERGE, rowop_epq::ROWC_ROUTED, rowop_epq::ROWC_INITPLAN, merge::epq::HELD, crate::admit::refusal::READS_PRODUCT];
    let redo = [epq_ir::TID, epq_ir::ROWC_SYS, epq_ir::NEST_ROW, epq_ir::PROBE_ROW, epq_ir::CONFIRMS, copy_row::DEEP];
    let rows = [marks::COPY_MARK, marks::EMIT_ONLY, marks::SWAPPED, marks::REJOINED, marks::PARENT_REF, sub_lock::SUBLOCK_RUNNER, rerun::RERUN_FIRST, rerun::BUILD_FIRST, rerun::NULL_SIDE];
    let locks = [lock_init::INIT_BELOW, lock_init::INIT_READ, lower::LIMIT_ABOVE, lower::SUBPLAN_EPQ, lower::OP_ABOVE, lower::NOT_OWN, lock_marks::NEST_INNER];
    let sys = [lock::SYS_EPQ, lock::SYS_PRODUCT, lock::SYS_BREAKER, lock::SYS_REF, lock::SYS_BUILD, lock::SYS_DRAIN, lock::SYS_NEST, lock::SYS_LOCK_NEST, lock::SYS_LOCK_PAIR, lock::SYS_SORT_CHAIN, lock::SYS_SUBS, lock::SYS_COPY_PROBE];
    write.iter().chain(&redo).chain(&rows).chain(&locks).chain(&sys).any(|w| w.0 == why.0)
}

/// A refusal is raised (admit/refusal.rs `raise`): whether its reason may be lifted.
pub(crate) fn raised(reason: &Reason) {
    let kind = KIND.take();
    LIFT.set(kind || matches!(reason, Reason::Shape { why } if lifted(*why)));
}

/// The next refusal is of a COPY row's scan kind no recheck enters (marks.rs `copy_kind`).
pub(crate) fn copied_kind() {
    KIND.set(true);
}

/// The refusal raised next is pipeline `k`'s recheck's: other writers are bound beside one that stops for the runner's.
pub(crate) fn note(k: usize) {
    NOTED.set(Some(k));
}

/// Whether pipeline `k`'s write or lock refuses its recheck at run time in this lowering.
pub(crate) fn refused(k: usize) -> bool {
    REFUSED.with_borrow(|r| r.contains(&k))
}

/// `f`, a decision about the recheck of pipeline `k`: a refusal out of it names `k` to `retrying`.
pub(crate) fn asking<T>(k: usize, f: impl FnOnce() -> T) -> T {
    struct Unwound(usize);
    impl Drop for Unwound {
        fn drop(&mut self) {
            if LIFT.take() {
                NOTED.set(NOTED.get().or(Some(self.0)));
            }
        }
    }
    let g = Unwound(k);
    let r = f();
    core::mem::forget(g);
    r
}

/// The refusal's log line: printed now, or held for `retrying`'s end.
pub(crate) fn log(line: String) {
    LOG.with_borrow_mut(|l| match l {
        Some(held) => {
            held.get_or_insert(line);
        }
        None => eprintln!("{line}"),
    });
}

/// `lower` (a whole lowering, its word plan with it), run again while it refuses and one more recheck may move to run time;
/// `refuses`: the lowering's result is such a refusal. The first refusal when every try ends in one, or none is allowed
/// (`may_move`).
pub fn retrying<T>(graph: &PipelineGraph<'_>, may_move: bool, mut lower: impl FnMut() -> T, refuses: impl Fn(&T) -> bool) -> T {
    struct Reset(Vec<usize>, Option<Option<String>>, bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            REFUSED.set(core::mem::take(&mut self.0));
            LOG.set(self.1.take());
            LAST.set(self.2);
        }
    }
    let _reset = Reset(REFUSED.take(), LOG.replace(Some(None)), LAST.replace(may_move));
    NOTED.set(None);
    let first = lower();
    if !refuses(&first) {
        return first;
    }
    let all = if may_move { candidates(graph) } else { Vec::new() }; // alloc: Cold
    loop {
        let set = REFUSED.with_borrow(|r| r.clone()); // alloc: Cold
        let Some(k) = NOTED.take().filter(|k| all.contains(k) && !set.contains(k)) else { break };
        let more: Vec<usize> = all.iter().copied().filter(|&q| q == k || same_node(graph, q, k)).collect(); // alloc: Cold
        REFUSED.with_borrow_mut(|r| r.extend(more)); // alloc: Cold
        let next = lower();
        if !refuses(&next) {
            if let Some(line) = LOG.take().flatten() {
                eprintln!("{line}; served, its recheck refused at run time");
            }
            return next;
        }
    }
    if let Some(line) = LOG.take().flatten() {
        eprintln!("{line}");
    }
    first
}

/// The graph holds a write or lock whose recheck `retrying` may move to run time, or two writes (`last`).
pub fn movable(graph: &PipelineGraph<'_>) -> bool {
    let writes = |p: &gravity_decompose::graph::PipelineNode<'_>| p.ops.iter().filter(|o| matches!(o, Op::Write(w) if w.cmd != Cmd::Select)).count();
    !candidates(graph).is_empty() || graph.pipelines.iter().map(writes).sum::<usize>() > 1
}

/// The pipelines that may stop for a recheck: an UPDATE's, a DELETE's or a MERGE's, or a row lock's of one relation.
fn candidates(graph: &PipelineGraph<'_>) -> Vec<usize> {
    let may = |o: &Op<'_>| match o {
        Op::Write(w) => matches!(w.cmd, Cmd::Update | Cmd::Delete | Cmd::Merge),
        Op::Lock(d) => one_mark(d).is_some(),
        _ => false,
    };
    graph.pipelines.iter().enumerate().filter(|(_, p)| p.ops.iter().any(may)).map(|(k, _)| k).collect() // alloc: Cold
}

/// Pipelines `a` and `b` are arms of one ModifyTable: a write of several result relations refuses or rechecks whole.
fn same_node(graph: &PipelineGraph<'_>, a: usize, b: usize) -> bool {
    let root = |k: usize| graph.pipelines[k].ops.iter().find_map(|o| if let Op::Write(w) = o { Some((w.rti, w.targets.first().map(|t| t.rti))) } else { None });
    graph.pipelines[a].ops.iter().any(crate::graph::is_arm) && graph.pipelines[b].ops.iter().any(crate::graph::is_arm) && root(a).is_some() && root(a).map(|r| r.1) == root(b).map(|r| r.1)
}

/// The one locking mark of `d`, of a plain relation: the lock's position is that mark's row.
pub(crate) fn one_mark<'d>(d: &'d gravity_decompose::ops::shared::modifytable::LockDesc<'_>) -> Option<&'d gravity_decompose::ops::shared::modifytable::RowMark> {
    let mut locking = d.marks.iter().filter(|m| m.lock != LockKind::None);
    match (locking.next(), locking.next()) {
        (Some(m), None) if !m.parent && m.prti == m.rti && m.ctid_col > 0 && m.relid == d.plan.target_rel && d.family().is_none() && d.family_top().is_none() => Some(m),
        _ => None,
    }
}

/// Write `w` of pipeline `k`, its recheck refused at run time, is bound beside other writers: a check option's SubPlans and
/// violations are read off the program's own write.
pub(crate) fn beside(gx: &Gx<'_, '_>, k: usize, w: &gravity_decompose::ops::shared::modifytable::WriteDesc<'_>) -> bool {
    refused(k) && besides(gx, k, w)
}

/// `beside`, were its recheck refused at run time.
pub(crate) fn besides(gx: &Gx<'_, '_>, k: usize, w: &gravity_decompose::ops::shared::modifytable::WriteDesc<'_>) -> bool {
    matches!(w.cmd, Cmd::Update | Cmd::Delete | Cmd::Merge) && w.on_conflict.is_none() && (w.checks.is_empty() || !gx.cte_write(k))
}

/// Write `w`'s recheck is refused at run time: its rows need a position alone, whatever made them.
pub(crate) fn refused_write(gx: &Gx<'_, '_>, w: &gravity_decompose::ops::shared::modifytable::WriteDesc<'_>) -> bool {
    let at = (w as *const gravity_decompose::ops::shared::modifytable::WriteDesc<'_>).cast::<()>();
    let own = |o: &Op<'_>| matches!(o, Op::Write(x) if core::ptr::eq(core::ptr::from_ref(x).cast::<()>(), at));
    REFUSED.with_borrow(|r| r.iter().any(|&k| gx.pipelines()[k].ops.iter().any(own)))
}

/// The recheck met: the statement's error.
pub(crate) fn raise(b: &mut FunctionBuilder<'_>, env: &mut Env) {
    let h = b.declare_host_once("epq::recheck_refused", &[], Some(Type::I64), super::copy_row::raw::recheck_refused as *const () as usize, HostFlags { may_error: true, ..HostFlags::default() });
    b.call_host(h, &[], Some(Type::I64));
    let e = b.iconst(Type::I64, bit(HOST) as i64);
    b.br(env.l_raise, &[e]);
}
