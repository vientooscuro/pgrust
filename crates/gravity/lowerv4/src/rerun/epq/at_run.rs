//! A write or row lock whose EvalPlanQual recheck no form here builds: the statement is served and the recheck refuses where
//! a concurrent update is met. The lowering runs again with the refusing pipelines in `REFUSED`: such a write or lock takes
//! no marks and never stops for the runner's recheck (rowop_epq.rs `in_ir` answers true, so the writers beside it are bound
//! as beside one rechecking in its own IR), and the host's WRITE_RECHECK raises (`raise`). Under REPEATABLE READ and
//! SERIALIZABLE the host raises 40001 first, as PostgreSQL. A refusal the second lowering meets too was not the recheck's:
//! the statement refuses by its first one.
use gravity_abi::status::raise::{bit, HOST};
use gravity_decompose::{Op, PipelineGraph};
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{HostFlags, Type};
use gravity_program::{Cmd, LockKind};
use std::cell::{Cell, RefCell};

use crate::frame::env::Env;
use crate::graph::Gx;

thread_local! {
    static REFUSED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) }; // alloc: Cold
    /// The pipeline whose recheck decision the last refusal unwound from.
    static NOTED: Cell<Option<usize>> = const { Cell::new(None) };
    /// The refusal's log line of a `retrying` lowering, printed once it is final.
    static LOG: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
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
            NOTED.set(NOTED.get().or(Some(self.0)));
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
    struct Reset(Vec<usize>, Option<Option<String>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            REFUSED.set(core::mem::take(&mut self.0));
            LOG.set(self.1.take());
        }
    }
    let _reset = Reset(REFUSED.take(), LOG.replace(Some(None)));
    NOTED.set(None);
    let first = lower();
    if !refuses(&first) {
        return first;
    }
    let all = if may_move { candidates(graph) } else { Vec::new() }; // alloc: Cold
    let mut one = true;
    loop {
        let set = REFUSED.with_borrow(|r| r.clone()); // alloc: Cold
        let noted = NOTED.take().filter(|k| one && all.contains(k) && !set.contains(k));
        one = noted.is_some();
        let more: Vec<usize> = match noted {
            Some(k) => all.iter().copied().filter(|&q| q == k || same_node(graph, q, k)).collect(), // alloc: Cold
            None => all.iter().copied().filter(|q| !set.contains(q)).collect(), // alloc: Cold
        };
        if more.is_empty() {
            break;
        }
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

/// The graph holds a write or lock whose recheck `retrying` may move to run time.
pub fn movable(graph: &PipelineGraph<'_>) -> bool {
    !candidates(graph).is_empty()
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
    refused(k) && w.on_conflict.is_none() && (w.checks.is_empty() || !gx.cte_write(k))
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
