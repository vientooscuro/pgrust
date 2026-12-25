//! S0b: the extended protocol's UNNAMED portal over a FROM-less SELECT (S0a's childless Result, `nofrom::bound_result`),
//! with no Gravity admission; S1x: over S1's point SELECT (`select::shape`: the planner's IndexScan over a unique btree,
//! its keys constants or, in a generic plan, the portal's parameters), a bounded page over the same kind of index,
//! a bounded int4 equality on a small heap, or a one-row hash build over small heaps.
//! The plan is the plan cache's (custom or generic).
//! A named portal keeps Gravity's road (SQL FETCH / CLOSE, PL refcursors, the AWAY machinery reach it).
//! - Bind (hook C1, runner portal.rs `bind_owned`) is PortalStart + ExecutorStart: the snapshot registered on the
//!   portal's resource owner, ExecutorStart's checks, every entry's ExprState over the portal's parameters (an EXECUTE
//!   privilege error raises here), the portal's result descriptor and its PORTAL_ONE_SELECT state.
//! - Describe (hook C3) is tcop's own: RowDescription from that descriptor and the plan's target list.
//! - Execute (hook C2) is PortalRunSelect: the snapshot pushed, the entries evaluated in order, one DataRow in the portal's
//!   result formats. `max_rows` 1 suspends after the row (PortalSuspended); the next Execute completes with no row, as
//!   ExecResult's rs_done gives. An Execute after completion sends no row.
//! - S1x: Bind is ExecInitIndexScan too (the table and the index opened, their tests, the scan keys, the scan begun under
//!   the portal's snapshot, the keys given to the AM); Execute is IndexNext to `max_rows` (ExecutePlan's count: a count
//!   reached suspends with no further fetch, the next Execute resumes the scan); PortalDrop is ExecEndIndexScan and the
//!   relations' close. A shape, table or index S1 declines, or a parameter with no value of the plan's type, is Gravity's.
//! - PortalDrop (hook C4: PortalDrop, AtAbort_Portals, AtSubAbort_Portals through portalmem's `end_served`) frees the
//!   portal's state, unregisters its snapshot, then ends the portal as a memory owner.
//!
//! Memory: the portal is a memory owner from Bind to PortalDrop (memledger `portal_begin_new` / `portal_end`, as Gravity's
//! served portal, runner portal.rs `PortalPins`). Its state lives in 'GravityPointPortal', owned by the portal and freed at
//! PortalDrop; the entries' results are made there, as PostgreSQL's per-tuple context holds them to ExecutorEnd. The
//! DataRow and the output / send functions run in S0a's run context under the portal (`run::with_run`), reset when the
//! Execute ends.
use std::cell::{Cell, RefCell};

use gravity_program::{Cmd, OutCol};
use mcx::{Mcx, McxOwned, PgBox, PgVec};
use types_error::{PgError, PgResult};
use types_nodes::list::NodeList;
use types_nodes::plannodes::PlannedStmt;
use types_portal::params::ParamExternData;
use types_portal::{CachedPlanHandle, ParamListHandle, Portal, QueryCompletion};
use types_rel::{NoLock, Relation};
use types_resowner::ResourceOwner;
use types_scan::sdir::ScanDirection;
use types_snapshot::SnapshotData;

use super::nofrom::{bound_result, runs_sql, RUNS_SQL};
use super::out::out_col;
use super::run::with_run;
use super::select::{self, Shape, Verdict};
use super::{lookup, one_join, ordered, pkeep, probe, report, reporting, runtime_refusal, small, strict_error, POINT_BIT};
use crate::inputs::knobs::seam::{point_path, POINT_PATH_OFF, POINT_PATH_STRICT};

mcx::bind!(BoundTy => Bound<'mcx>);

/// What Bind built: the run, and the out columns.
struct Bound<'mcx> {
    body: Body<'mcx>,
    cols: Columns<'mcx>,
}

enum Columns<'m> {
    New(PgVec<'m, OutCol>),
    Page(std::rc::Rc<pkeep::PageLayout>),
}

impl Columns<'_> {
    fn slice(&self) -> &[OutCol] {
        match self {
            Self::New(cols) => cols,
            Self::Page(layout) => &layout.cols,
        }
    }
}

enum Body<'mcx> {
    Empty,
    /// S0b: each entry's ExprState over the portal's parameters (copied into the portal's context, where the states read
    /// them).
    NoFrom(PgVec<'mcx, PgBox<'mcx, execexpr::ExprState<'mcx>>>),
    /// S1x: the probe, from ExecInitIndexScan to ExecEndIndexScan.
    Probe(Probe<'mcx>),
    OneJoin(one_join::Scan<'mcx>),
    Lookup(lookup::Scan<'mcx>),
    /// S1x: a table or index S1 declines, or a key with no value (`select::relation_refusal`): nothing is served.
    Declined(&'static str),
}

/// The probe's target list, its scan (taken and ended at the drop) and its relations, closed after it (index, then table:
/// ExecEndIndexScan's index_close, then ExecCloseRangeTableRelations).
struct Probe<'mcx> {
    tlist: &'static [types_nodes::Node<'static>],
    source: Option<Source<'mcx>>,
    page: Option<u16>,
    projection: Projection,
    _heap: Relation<'mcx>,
}

const STACK_COLS: usize = 16;

#[derive(Clone, Copy, Default)]
pub(super) struct Projection {
    last_attr: i16,
    // Zero-based physical positions, with duplicates in output order.
    attrs: Option<[u16; STACK_COLS]>,
}

impl Projection {
    fn new(len: usize) -> Self {
        Self { last_attr: 0, attrs: (len <= STACK_COLS).then_some([0; STACK_COLS]) }
    }

    fn record(&mut self, i: usize, te: &types_nodes::primnodes::TargetEntry<'_>) {
        let Some(var) = te.expr.as_var() else {
            self.attrs = None;
            return;
        };
        self.last_attr = self.last_attr.max(var.varattno);
        if te.resjunk || var.varattno <= 0 {
            self.attrs = None;
        } else if let Some(map) = &mut self.attrs {
            map[i] = (var.varattno - 1) as u16;
        }
    }

    fn fill(slot: &types_slot::SlotData<'_>, attrs: &[u16], values: &mut [u64], nulls: &mut [u8]) {
        let base = slot.base();
        for (i, &att) in attrs.iter().enumerate() {
            let j = usize::from(att);
            debug_assert!(j < base.tts_nvalid as usize);
            values[i] = base.tts_values[j].as_u64();
            nulls[i] = u8::from(base.tts_isnull[j]);
        }
    }
}

enum Source<'m> {
    Index { scan: probe::Scan<'m>, direction: ScanDirection, _index: Relation<'m> },
    Heap(PgBox<'m, small::Scan<'m>>),
    Ordered(PgBox<'m, ordered::Scan<'m>>),
}

impl<'m> Source<'m> {
    fn next(&mut self, mcx: Mcx<'m>) -> PgResult<Option<&mut types_slot::SlotData<'m>>> {
        match self {
            Self::Index { scan, direction, .. } => Ok(scan.next_in(mcx, *direction)?.then_some(&mut scan.slot)),
            Self::Heap(scan) => scan.next(),
            Self::Ordered(scan) => scan.next(),
        }
    }
}

/// What C1 serves.
enum What {
    Empty(&'static NodeList<'static>),
    EmptyOuter(Shape<'static>, &'static NodeList<'static>),
    NoFrom(&'static NodeList<'static>),
    InitConst(&'static NodeList<'static>, types_nodes::Node<'static>),
    Probe(Shape<'static>),
    SerializableProbe(Shape<'static>, u16),
    Heap(small::Shape<'static>),
    Ordered(ordered::Shape<'static>),
    OneJoin(one_join::Shape<'static>),
    Lookup(lookup::Shape<'static>),
}

/// What a served portal runs: its own state (freed at the drop), or a kept probe (pkeep.rs, pgrust.point_portal_keep: given
/// back at the drop) and the plan's target list (the portal holds the plan).
enum State {
    Own(McxOwned<BoundTy>),
    Kept(pkeep::Lent, &'static NodeList<'static>),
}

/// One served portal, from its Bind to its PortalDrop.
struct Point {
    token: u64,
    /// Freed first at the drop: the states, then their context.
    state: State,
    /// Registered at Bind on the portal's resource owner (ExecutorStart's es_snapshot), unregistered at the drop.
    snap: std::rc::Rc<SnapshotData<'static>>,
    owner: ResourceOwner,
    /// The portal as a memory owner: the account it began on and its owner id.
    c8: (memledger::Acct, u64),
    /// The run has no further row (ExecResult's rs_done; the probe's AM at its end): a later Execute sends none.
    done: bool,
    /// The last Execute stopped at its count, so the portal is not at its end (PortalSuspended): a later Execute runs the
    /// executor again (ExecResult's CHECK_FOR_INTERRUPTS) before it finds no row. At its end PortalRunSelect runs no plan.
    suspended: bool,
}

leader_tls::leader_tls! {
    thread_local! {
        /// The live point portal: the unnamed portal is dropped before the next one is made, so there is at most one.
        static LIVE: RefCell<Option<Point>> = const { RefCell::new(None) };
        static SEQ: Cell<u64> = const { Cell::new(0) };
    }
}

/// C1: `None` leaves the Bind to Gravity, unchanged; `Some` is the Bind's answer (`Ok(true)`: the portal is served here).
pub(in crate::runner) fn bind_point(portal: &Portal<'static>, cplan: CachedPlanHandle, params: ParamListHandle) -> Option<PgResult<bool>> {
    let mode = point_path();
    if mode == POINT_PATH_OFF || !portal.borrow().name.is_empty() {
        return None;
    }
    let stmts = plancache::CachedPlanStmtList(cplan);
    let [pstmt] = stmts else { return None };
    let classify = |ps: &[ParamExternData]| closed_result(pstmt, ps).map(What::Empty).or_else(|| match bound_result(pstmt, ps) {
        Some(tlist) => Some(What::NoFrom(tlist)),
        None => match select::shape(pstmt, ps) {
            Verdict::Not => small::shape(pstmt, ps).map(What::Heap)
                .or_else(|| ordered::shape(pstmt, ps).map(What::Ordered))
                .or_else(|| one_join::shape(pstmt, ps).map(What::OneJoin))
                .or_else(|| lookup::shape(pstmt, ps).map(What::Lookup))
                .or_else(|| constant_init(pstmt, ps)),
            Verdict::Declined(why) => {
                declined(why);
                None
            }
            Verdict::Take(s) if xact::IsolationIsSerializable() => {
                if xact::IsInParallelMode() || xact::TransactionStartedDuringRecovery() || snapmgr::HistoricSnapshotActive() {
                    return None;
                }
                let root = pstmt.planTree?;
                let limit = &root.as_limit()?.plan;
                let scan = &s.scan.scan.plan;
                if !pstmt.partPruneInfos.is_nil() || pstmt.rtable.nth(0).as_range_tbl_entry()?.security_barrier
                    || scan.parallel_aware || scan.async_capable || limit.parallel_aware || limit.async_capable
                    || !matches!(s.scan.indexorderdir, 1 | -1) || !s.scan.indexorderbyorig.is_nil() || !s.scan.indexorderbyops.is_nil()
                {
                    return None;
                }
                let count = match s.page {
                    Some(n) => n,
                    None => {
                        let (_, n @ 1..=256) = select::fixed_limit(root, ps)? else { return None };
                        n as u16
                    }
                };
                Some(What::SerializableProbe(s, count))
            }
            Verdict::Take(s) => Some(What::Probe(s)),
        },
    }).or_else(|| outer_key(pstmt, ps, cplan));
    let what = if !params.is_null() && pstmt.planTree.is_some_and(|n| n.as_limit().is_some())
        && !types_portal::params::is_fetch_hooked(params)
    {
        types_portal::params::with(params, classify)
    } else {
        classify(&[])
    }?;
    // D4547: a FROM-less portal whose entries call a function that may run SQL is Gravity's in every mode (not strict's
    // error: S0a's hook A would not have built its plan either)
    if matches!(what, What::NoFrom(tl) if runs_sql(tl)) {
        return declined(RUNS_SQL);
    }
    let why = runtime_refusal(elog::config::where_to_send_output())
        .or_else(|| types_portal::params::defers_to_evaluation(params).then_some("params fetched at evaluation"))
        .or_else(|| LIVE.with(|l| l.borrow().is_some()).then_some("a point portal is live"))
        .or_else(|| (xact::IsolationIsSerializable() && !serializable(&what)).then_some("serializable"));
    if let Some(why) = why {
        // `strict` raises where S0a's hook A would have built the plan (a FROM-less SELECT); S1x serves the planner's
        // own plan, so its decline is a word in the log in every mode, as S1's
        if mode == POINT_PATH_STRICT && matches!(what, What::NoFrom(_)) {
            return Some(Err(strict_error(why)));
        }
        return declined(why);
    }
    // pgrust.point_portal_keep: a generic plan's probe is kept across its portals (pkeep.rs); a custom plan (no plan key)
    // builds per portal
    if let What::Probe(s) = &what {
        if s.page.is_none() && pkeep::on() {
            if let Some(key) = crate::glue::plan_key(cplan, 0) {
                return open_kept(portal, pstmt, s, key, params).transpose();
            }
        }
    }
    let page = match &what {
        What::Probe(s) if s.page.is_some() => pkeep::PageKey::new(cplan, pstmt),
        What::Heap(_) | What::Ordered(_) => pkeep::PageKey::new(cplan, pstmt),
        _ => None,
    };
    open(portal, pstmt, what, params, page).transpose()
}

/// Whether a serializable transaction may run `what` here. A form that reads no table has nothing to lock; a small heap is
/// read through heapam's own scan, whose begin locks the relation before it is sized and whose pages check for conflicts
/// out, as the executor's SeqScan does.
fn serializable(what: &What) -> bool {
    let plain = |tlist: &[types_nodes::Node<'_>]| {
        !xact::IsInParallelMode() && !xact::TransactionStartedDuringRecovery() && !snapmgr::HistoricSnapshotActive()
            && tlist.iter().all(|t| t.as_target_entry().is_some_and(|t| super::probe::ssi_output(gravity_expr::nodes::func::expr_type(t.expr))))
    };
    match what {
        What::NoFrom(_) | What::SerializableProbe(..) | What::Empty(_) | What::InitConst(..) => true,
        What::Lookup(s) => s.ssi,
        What::Heap(s) => plain(s.tlist.as_slice()),
        What::Ordered(s) => plain(s.tlist),
        What::EmptyOuter(..) | What::Probe(_) | What::OneJoin(_) => false,
    }
}

fn keeps_first_row(limit: &types_nodes::plannodes::Limit<'_>, ps: &[ParamExternData]) -> bool {
    use types_nodes::nodes_enums::LimitOption;
    let bound = |n: types_nodes::Node<'_>| {
        let Some(c) = n.as_const() else {
            return Some(select::bound_param(n, types_core::INT8OID, ps)?.as_i64());
        };
        (c.consttype == types_core::INT8OID && c.constbyval && c.constlen == 8 && !c.constisnull).then(|| c.constvalue.as_i64())
    };
    limit.limitOption == LimitOption::LIMIT_OPTION_COUNT
        && limit.limitCount.and_then(&bound).is_some_and(|n| n > 0)
        && limit.limitOffset.is_none_or(|n| bound(n) == Some(0))
}

/// Limit -> Result($exec0) with its sole InitPlan -> Result(Const). No
/// quals, relations or calls; both Results produce exactly one row. The
/// bound portal holds the plan (and its by-reference Const) through Execute.
fn constant_init(p: &'static PlannedStmt<'static>, ps: &[ParamExternData]) -> Option<What> {
    use types_nodes::nodes_enums::CmdType;
    use types_nodes::parsenodes::RTEKind;
    use types_nodes::primnodes::{ParamKind, SubLinkType, OUTER_VAR};
    if p.subplans.len() != 1 || p.paramExecTypes.len() != 1 || p.rtable.len() != 2
        || p.commandType != CmdType::CMD_SELECT || p.utilityStmt.is_some() || !p.canSetTag || p.hasReturning
        || p.hasModifyingCTE || p.dependsOnRole || p.transientPlan || p.parallelModeNeeded
        || !p.rowMarks.is_nil() || !p.resultRelations.is_nil() || !p.permInfos.is_nil() || !p.relationOids.is_nil()
        || !p.partPruneInfos.is_nil() || !p.appendRelations.is_nil() || !p.rewindPlanIDs.is_empty()
    {
        return None;
    }
    for n in p.rtable.iter() {
        let r = n.as_range_tbl_entry()?;
        if r.rtekind != RTEKind::RTE_RESULT || r.relid != 0 || r.perminfoindex != 0 || r.inh || r.lateral
            || r.security_barrier || !r.securityQuals.is_nil() || r.subquery.is_some() || r.tablesample.is_some()
        {
            return None;
        }
    }
    let limit = p.planTree?.as_limit()?;
    let top = &limit.plan;
    if !keeps_first_row(limit, ps) || top.initPlan.len() != 1 || !top.qual.is_nil() || top.righttree.is_some()
        || !top.extParam.is_empty() || top.allParam.iter().any(|id| id != 0)
    {
        return None;
    }
    let init = top.initPlan.nth(0).as_sub_plan()?;
    if init.plan_id != 1 || init.subLinkType != SubLinkType::EXPR_SUBLINK || init.setParam.as_slice() != [0]
        || init.testexpr.is_some() || !init.paramIds.is_nil() || !init.parParam.is_nil() || !init.args.is_nil()
        || init.useHashTable
    {
        return None;
    }
    let outer = top.lefttree?.as_result()?;
    let inner = p.subplans.nth(0)?.as_result()?;
    for r in [outer, inner] {
        let plan = &r.plan;
        if r.resconstantqual.is_some() || !plan.qual.is_nil() || !plan.initPlan.is_nil()
            || plan.lefttree.is_some() || plan.righttree.is_some()
        {
            return None;
        }
    }
    if !inner.plan.extParam.is_empty() || !inner.plan.allParam.is_empty()
        || outer.plan.extParam.iter().chain(outer.plan.allParam.iter()).any(|id| id != 0)
    {
        return None;
    }
    for plan in [top, &outer.plan, &inner.plan] {
        if plan.parallel_aware || plan.async_capable || plan.targetlist.len() != 1 {
            return None;
        }
        let te = plan.targetlist.nth(0).as_target_entry()?;
        if te.resjunk || te.resno != 1 || te.resorigtbl != 0 || te.resorigcol != 0 {
            return None;
        }
    }
    let first = top.targetlist.nth(0).as_target_entry()?;
    let var = first.expr.as_var()?;
    let prm = outer.plan.targetlist.nth(0).as_target_entry()?.expr.as_param()?;
    let value = inner.plan.targetlist.nth(0).as_target_entry()?.expr;
    let c = value.as_const()?;
    let ty = (c.consttype, c.consttypmod, c.constcollid);
    if first.resname.is_some_and(|n| n.len() >= gravity_program::program::NAME_LEN)
        || var.varno != OUTER_VAR || var.varattno != 1 || var.varlevelsup != 0 || !var.varnullingrels.is_empty()
        || prm.paramkind != ParamKind::PARAM_EXEC || prm.paramid != 0 || p.paramExecTypes.nth(0) != c.consttype
        || (var.vartype, var.vartypmod, var.varcollid) != ty || (prm.paramtype, prm.paramtypmod, prm.paramcollid) != ty
        || (init.firstColType, init.firstColTypmod, init.firstColCollation) != ty || !probe::ssi_output(c.consttype)
    {
        return None;
    }
    Some(What::InitConst(&top.targetlist, value))
}

/// A childless Result with a single, constant one-time gate. No scan is
/// opened and no target can run. A false conjunct after another expression
/// is insufficient: that earlier expression might raise or have effects.
fn closed_result<'p>(p: &PlannedStmt<'p>, ps: &[ParamExternData]) -> Option<&'p NodeList<'p>> {
    use types_nodes::nodes_enums::CmdType;
    let limit = p.planTree?.as_limit()?;
    let mut node = limit.plan.lefttree?;
    if node.as_result().is_none() && node.as_sort().is_none() {
        return None;
    }
    if p.commandType != CmdType::CMD_SELECT || p.utilityStmt.is_some() || !p.canSetTag || p.hasReturning || p.hasModifyingCTE
        || p.parallelModeNeeded || !p.rowMarks.is_nil() || !p.subplans.is_nil() || !p.paramExecTypes.is_nil()
        || !p.resultRelations.is_nil() || !p.partPruneInfos.is_nil()
    {
        return None;
    }
    // Limit runs before its child. Only use bounds already known for this
    // portal. A generic plan can hit a different path on the next Bind.
    if !keeps_first_row(limit, ps)
        || !limit.plan.qual.is_nil() || limit.plan.righttree.is_some() || !limit.plan.initPlan.is_nil()
    {
        return None;
    }
    loop {
        let plan = node.as_plan()?;
        if plan.righttree.is_some() || !plan.initPlan.is_nil() || !plan.qual.is_nil() {
            return None;
        }
        if let Some(r) = node.as_result() {
            if let Some(gate) = r.resconstantqual {
                let c = if let Some(l) = gate.as_list() {
                    if l.len() != 1 { return None; }
                    l.nth(0).as_const()?
                } else {
                    gate.as_const()?
                };
                if plan.lefttree.is_some() || c.consttype != types_core::BOOLOID || !c.constbyval || c.constlen != 1
                    || (!c.constisnull && c.constvalue.as_bool())
                {
                    return None;
                }
                break;
            }
        } else {
            // Only known, noncollatable ordering operators. A user-defined
            // sort support procedure may have work to do at initialization.
            plain_sort(node, false)?;
        }
        node = plan.lefttree?;
    }
    empty_columns(&limit.plan.targetlist)
}

fn plain_sort(node: types_nodes::Node<'_>, extended: bool) -> Option<()> {
    let plan = node.as_plan()?;
    let sort = if extended {
        node.as_sort().or_else(|| node.as_incremental_sort().map(|s| &s.sort))?
    } else {
        node.as_sort()?
    };
    let n = usize::try_from(sort.numCols).ok()?;
    if sort.gravity_rewrite.is_some() || n == 0 || sort.sortColIdx.len() != n || sort.sortOperators.len() != n
        || sort.collations.len() != n || sort.nullsFirst.len() != n
    {
        return None;
    }
    let src = &plan.lefttree?.as_plan()?.targetlist;
    for ((&idx, &op), &collation) in sort.sortColIdx.iter().zip(sort.sortOperators).zip(sort.collations) {
        if idx <= 0 || idx as usize > src.len() { return None; }
        let te = src.nth(idx as usize - 1).as_target_entry()?;
        let typ = gravity_expr::nodes::func::expr_type(te.expr);
        if extended && matches!((typ, op), (25 | 1043, 664 | 666)) && probe::plain_collation(collation) {
            continue;
        }
        if collation != 0 { return None; }
        if !matches!((typ, op), (23, 97 | 521) | (20, 412 | 413) | (1082, 1095 | 1097) | (1114, 2062 | 2064) | (1184, 1322 | 1324)) {
            return None;
        }
    }
    Some(())
}

fn empty_columns<'p>(cols: &'p NodeList<'p>) -> Option<&'p NodeList<'p>> {
    for t in cols.iter() {
        let te = t.as_target_entry()?;
        if !te.resjunk && (super::out::cstring(te) || te.resname.is_some_and(|n| n.len() >= gravity_program::program::NAME_LEN)) {
            return None;
        }
    }
    Some(cols)
}

// The outer side of a nested loop must yield a row before any
// inner reader or projection runs. An empty B-tree equality range
// proves the whole page empty, even with residual filters.
fn outer_key(p: &'static PlannedStmt<'static>, ps: &[ParamExternData], cplan: CachedPlanHandle) -> Option<What> {
    use types_nodes::jointype::JoinType;
    use types_nodes::parsenodes::RTEKind;
    use types_nodes::nodes_enums::CmdType;
    let root = p.planTree?;
    let limit = root.as_limit()?;
    if p.commandType != CmdType::CMD_SELECT || !p.canSetTag || p.hasReturning || p.utilityStmt.is_some()
        || p.hasModifyingCTE || p.dependsOnRole || p.transientPlan || p.parallelModeNeeded
        || !p.rowMarks.is_nil() || !p.resultRelations.is_nil() || !p.partPruneInfos.is_nil()
        || !p.appendRelations.is_nil() || p.rtable.len() < 2
        || xact::IsolationIsSerializable() || xact::IsInParallelMode() || xact::TransactionStartedDuringRecovery()
        || snapmgr::HistoricSnapshotActive()
    {
        return None;
    }
    // Leave an already compiled portal on its ordinary path without
    // changing the admission counters or touching its LRU stamp.
    if crate::glue::plan_key(cplan, 0).is_some_and(|k| crate::with_existing_backend(|b| b.memo.peek(k).is_some()) == Some(true)) {
        return None;
    }
    // No child slot is copied for a proven miss. The top target list
    // supplies the wire metadata even for computed columns.
    if !keeps_first_row(limit, ps) || !limit.plan.qual.is_nil()
        || limit.plan.righttree.is_some() || !limit.plan.initPlan.is_nil()
    {
        return None;
    }
    let mut n = limit.plan.lefttree?;
    let mut joined = false;
    let index = loop {
        let plan = n.as_plan()?;
        if plan.parallel_aware || plan.async_capable || !plan.initPlan.is_nil() { return None; }
        if let Some(i) = n.as_index_scan() { break i; }
        if let Some(j) = n.as_nest_loop() {
            if !matches!(j.join.jointype, JoinType::JOIN_INNER | JoinType::JOIN_LEFT | JoinType::JOIN_SEMI | JoinType::JOIN_ANTI)
                || plan.righttree.is_none()
            { return None; }
            joined = true;
        } else if plan.righttree.is_some() {
            return None;
        } else if let Some(r) = n.as_result() {
            if r.resconstantqual.is_some() { return None; }
        } else {
            plain_sort(n, true)?;
        }
        n = plan.lefttree?;
    };
    if !joined || !index.indexorderby.is_nil() || !index.indexorderbyorig.is_nil() || !index.indexorderbyops.is_nil()
        || index.scan.plan.lefttree.is_some() || index.scan.plan.righttree.is_some() || index.indexqual.len() != 1
        || !matches!(index.indexorderdir, 1 | -1) || !probe::params_fit(&index.indexqual, ps)
    { return None; }
    let key = probe::key_of(index.indexqual.nth(0))?;
    if key.attno != 1 || index.indexqual.nth(0).node_tag() != types_nodes::NodeTag::T_OpExpr
        || ((key.opno, key.opfuncid) != (96, types_core::fmgr::F_INT4EQ)
            && probe::time_strategy(key.opno, key.opfuncid).is_none())
    { return None; }
    for item in p.rtable.iter() {
        let r = item.as_range_tbl_entry()?;
        if !r.securityQuals.is_nil() || r.security_barrier || r.tablesample.is_some()
            || !matches!(r.rtekind, RTEKind::RTE_RELATION | RTEKind::RTE_JOIN | RTEKind::RTE_SUBQUERY | RTEKind::RTE_RESULT | RTEKind::RTE_GROUP)
            || r.rtekind == RTEKind::RTE_RELATION && r.relkind != types_rel::RELKIND_RELATION
        { return None; }
    }
    let pos = usize::try_from(index.scan.scanrelid).ok()?;
    if pos == 0 || pos > p.rtable.len() { return None; }
    let entry = p.rtable.nth(pos - 1).as_range_tbl_entry()?;
    if entry.rtekind != RTEKind::RTE_RELATION || entry.inh { return None; }
    let cols = empty_columns(&limit.plan.targetlist)?;
    Some(What::EmptyOuter(Shape { scan: index, relid: entry.relid, lockmode: entry.rellockmode, page: None }, cols))
}

fn outer_absent<'m>(
    mcx: Mcx<'m>, pstmt: &PlannedStmt<'_>, s: &Shape<'_>, ps: &[ParamExternData],
) -> PgResult<bool> {
    if snapmgr::GetActiveSnapshot().snapshot_type != types_snapshot::SNAPSHOT_MVCC { return Ok(false); }
    super::super::start_checks(pstmt, Cmd::Select, mcx)?;
    let heap = table::table_open(mcx, s.relid, NoLock)?;
    let index = indexam::index_open(mcx, s.scan.indexid, select::index_lockmode(s))?;
    if super::rel::table_refusal(&heap).is_some() || !super::rel::index_of(&heap, &index)
        || index.rd_rel.relam != types_core::BTREE_AM_OID
        || !index.rd_index.as_ref().is_some_and(|f| f.indisvalid && f.indisready && !f.indcheckxmin
            && f.indimmediate && f.indexprs_src.is_none())
    { return Ok(false); }
    let filter = small::filtered(&s.scan.scan, s.relid, 1)
        .and_then(|f| f.bound_key(&heap, ps).map(|k| (i32::from(f.attno), k)));
    let mut ops: probe::KeyOps = [(0, 0); types_core::fmgr::INDEX_MAX_KEYS as usize];
    ops[0] = if probe::ssi_index(&heap, &index, s.scan)
        && index.rd_index.as_ref().is_some_and(|f| !f.has_indpred)
    {
        (probe::BT_EQUAL, types_core::INT4OID)
    } else if let Some(op) = filter.and_then(|_| probe::time_range(&heap, &index, s.scan)) {
        op
    } else {
        return Ok(false);
    };
    // Check the entire statement, including expressions and subplans
    // that a miss will never execute.
    super::super::start_gates::plan_gates(pstmt, None)?;
    let mut scan = probe::Scan::begin(mcx, &heap, &index, &s.scan.indexqual, ps, &ops, snapmgr::GetActiveSnapshot())?;
    let absent = (|| -> PgResult<bool> {
        let direction = if s.scan.indexorderdir > 0 { ScanDirection::ForwardScanDirection } else { ScanDirection::BackwardScanDirection };
        scan.rescan()?;
        let mut found = scan.next_in(mcx, direction)?;
        let Some((attno, key)) = filter else { return Ok(!found); };
        // Only a fully exhausted scan proves absence. Bound the extra
        // work on a hit or an unexpectedly large range.
        for _ in 0..64 {
            if !found { return Ok(true); }
            let mut isnull = false;
            let v = exectuples::slot_getattr(&mut scan.slot, attno, &mut isnull);
            if !isnull && v.as_i32() == key { return Ok(false); }
            found = scan.next_in(mcx, direction)?;
        }
        Ok(!found)
    })();
    let ended = scan.end(mcx);
    let absent = absent?;
    ended?;
    Ok(absent)
}

fn open_empty<'m>(mcx: Mcx<'m>, pstmt: &PlannedStmt<'_>, tlist: &NodeList<'_>) -> PgResult<Bound<'m>> {
    super::super::start_checks(pstmt, Cmd::Select, mcx)?;
    // Never compiling a target must not omit ExecutorStart's EXECUTE checks.
    super::super::start_gates::plan_gates(pstmt, None)?;
    empty_bound(mcx, tlist)
}

fn empty_bound<'m>(mcx: Mcx<'m>, tlist: &NodeList<'_>) -> PgResult<Bound<'m>> {
    let mut cols = PgVec::new_in(mcx);
    let k = tlist.len();
    cols.try_reserve_exact(k).map_err(|_| mcx.oom(k * core::mem::size_of::<OutCol>()))?;
    for t in tlist.iter() {
        let te = t.as_target_entry().expect("checked by closed_result");
        if !te.resjunk {
            cols.push(out_col(te)?);
        }
    }
    Ok(Bound { body: Body::Empty, cols: Columns::New(cols) })
}

#[cold]
fn declined(why: &str) -> Option<PgResult<bool>> {
    if reporting() {
        report(&format!("declined portal ({why})")); // alloc: Cold
    }
    None
}

/// PortalStart's and ExecutorStart's work for the portal, in their order: the snapshot (registered on the portal's owner
/// and pushed), the permission checks, every entry or the probe initialized; then the portal's descriptor and state.
/// `Ok(None)`: S1x's relation tests declined it; all of it is undone and Gravity serves the Bind.
fn open(portal: &Portal<'static>, pstmt: &'static PlannedStmt<'static>, what: What, params: ParamListHandle, page: Option<pkeep::PageKey>) -> PgResult<Option<bool>> {
    let id = memledger::charge::portal_begin_new();
    // the owner ends here on an error below (the portal is not served, so no C4 comes for it)
    let mut c8 = OwnerEnd(Some((memledger::current(), id)));
    let ctx = gravity_driver::mem::root::context("GravityPointPortal", true);
    ctx.set_owner_portal(id);
    let owner = portal.borrow().resowner;
    let snap = snapmgr::RegisterSnapshotOnOwner(&snapmgr::GetTransactionSnapshot()?, owner)?;
    let built = snapmgr::PushActiveSnapshot(&snap).and_then(|()| {
        let r = McxOwned::<BoundTy>::try_new(ctx, |mcx| match what {
            What::Empty(tlist) => open_empty(mcx, pstmt, tlist),
            What::EmptyOuter(s, tlist) => {
                if with_params(params, |ps| outer_absent(mcx, pstmt, &s, ps))? {
                    empty_bound(mcx, tlist)
                } else {
                    Ok(Bound { body: Body::Declined("outer range"), cols: Columns::New(PgVec::new_in(mcx)) })
                }
            }
            What::NoFrom(tlist) => build(mcx, pstmt, tlist, params, None),
            What::InitConst(cols, value) => build(mcx, pstmt, cols, ParamListHandle::NULL, Some(value)),
            What::Probe(s) => build_probe(mcx, pstmt, &s, params, page, None),
            // No parked scan or layout. The AM owns SIREADs and conflict checks.
            What::SerializableProbe(s, count) => build_probe(mcx, pstmt, &s, params, None, Some(count)),
            What::Heap(s) => build_heap(mcx, pstmt, &s, params, page),
            What::Ordered(s) => build_ordered(mcx, pstmt, &s, page),
            What::Lookup(s) => match with_params(params, |ps| lookup::Scan::begin(mcx, pstmt, &s, ps))? {
                Some(scan) => Ok(Bound { body: Body::Lookup(scan), cols: scan_cols(mcx, s.tlist.as_slice(), None)?.0 }),
                None => Ok(Bound { body: Body::Declined("lookup inputs"), cols: Columns::New(PgVec::new_in(mcx)) }),
            },
            What::OneJoin(s) => match one_join::Scan::begin(mcx, pstmt, &s)? {
                Some(scan) => Ok(Bound { body: Body::OneJoin(scan), cols: scan_cols(mcx, s.tlist.as_slice(), None)?.0 }),
                None => Ok(Bound { body: Body::Declined("hash build or heap"), cols: Columns::New(PgVec::new_in(mcx)) }),
            },
        });
        let popped = snapmgr::PopActiveSnapshot();
        r.and_then(|s| popped.map(|()| s))
    });
    let refused = built.as_ref().ok().and_then(|s| {
        s.with(|b| match b.body {
            Body::Declined(why) => Some(why),
            _ => None,
        })
    });
    if let Some(why) = refused {
        // its relations closed with the state, before the snapshot goes
        drop(built);
        snapmgr::UnregisterSnapshotFromOwner(&snap, owner);
        declined(why);
        return Ok(None);
    }
    let desc = built.and_then(|s| {
        let cached = page.and_then(|_| s.with(|b| match &b.cols {
            Columns::Page(layout) => layout.desc(),
            _ => None,
        }));
        if let Some(d) = cached {
            return Ok((s, d));
        }
        let d = execmain_seams::exec_clean_type_from_tl::call(pstmt)?;
        if let Some(key) = page {
            s.with(|b| {
                if let Body::Probe(pr) = &b.body {
                    key.remember(b.cols.slice(), pr.projection, &d);
                }
            });
        }
        Ok((s, d))
    });
    let (state, desc) = match desc {
        Ok(v) => v,
        Err(e) => {
            snapmgr::UnregisterSnapshotFromOwner(&snap, owner);
            return Err(e);
        }
    };
    let seq = SEQ.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    let token = POINT_BIT | (seq << 8);
    {
        // as bind_owned leaves a served SELECT's portal (D2085), with tcop's descriptor (PORTAL_ONE_SELECT's queryDesc
        // tupDesc: the plan's target list)
        let mut p = portal.borrow_mut();
        p.gravity = token;
        p.tupDesc = Some(desc);
        (p.strategy, p.status, p.atStart, p.atEnd, p.portalPos) = (types_portal::PORTAL_ONE_SELECT, types_portal::PORTAL_READY, true, false, 0);
    }
    let c8 = c8.0.take().expect("set above");
    LIVE.with(|l| *l.borrow_mut() = Some(Point { token, state: State::Own(state), snap, owner, c8, done: false, suspended: false }));
    super::super::execute::arm_teardown();
    if reporting() {
        report("bound portal");
    }
    Ok(Some(true))
}

/// `open` for S1x's probe over generic plan `key` under pgrust.point_portal_keep: the portal's memory owner and snapshot
/// as `open` makes them, then the plan's kept probe taken and re-armed or one made (`pkeep::bind`: ExecutorStart's checks
/// and the probe's per-portal part, in `build_probe`'s order), with no context of the portal's; its descriptor is the
/// kept one. `Ok(None)`: S1's tests or the parameters declined it (undone; Gravity serves the Bind).
fn open_kept(portal: &Portal<'static>, pstmt: &'static PlannedStmt<'static>, s: &Shape<'static>, key: gravity_program::PlanKey, params: ParamListHandle) -> PgResult<Option<bool>> {
    let id = memledger::charge::portal_begin_new();
    // the owner ends here on an error below (the portal is not served, so no C4 comes for it)
    let mut c8 = OwnerEnd(Some((memledger::current(), id)));
    let owner = portal.borrow().resowner;
    let snap = snapmgr::RegisterSnapshotOnOwner(&snapmgr::GetTransactionSnapshot()?, owner)?;
    let root = pkeep::root_of(pstmt);
    let bound = snapmgr::PushActiveSnapshot(&snap).and_then(|()| {
        let r = with_run(|run, _| with_params(params, |ps| pkeep::bind(pstmt, s, key, root, ps, run)));
        let popped = snapmgr::PopActiveSnapshot();
        r.and_then(|b| popped.map(|()| b))
    });
    let lent = match bound {
        Ok(Ok(lent)) => lent,
        Ok(Err(why)) => {
            snapmgr::UnregisterSnapshotFromOwner(&snap, owner);
            declined(why);
            return Ok(None);
        }
        Err(e) => {
            snapmgr::UnregisterSnapshotFromOwner(&snap, owner);
            return Err(e);
        }
    };
    let desc = lent.desc();
    let seq = SEQ.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    let token = POINT_BIT | (seq << 8);
    {
        // as `open` leaves it
        let mut p = portal.borrow_mut();
        p.gravity = token;
        p.tupDesc = Some(desc);
        (p.strategy, p.status, p.atStart, p.atEnd, p.portalPos) = (types_portal::PORTAL_ONE_SELECT, types_portal::PORTAL_READY, true, false, 0);
    }
    let c8 = c8.0.take().expect("set above");
    let tlist: &'static NodeList<'static> = &s.scan.scan.plan.targetlist;
    LIVE.with(|l| *l.borrow_mut() = Some(Point { token, state: State::Kept(lent, tlist), snap, owner, c8, done: false, suspended: false }));
    super::super::execute::arm_teardown();
    if reporting() {
        report("bound portal");
    }
    Ok(Some(true))
}

/// ExecutorStart's part in the portal's context: the permission checks, the parameters copied where the states read them,
/// each entry's ExprState (ExecInitResult's projection: an EXECUTE privilege error raises here), the out columns.
fn build<'m>(mcx: Mcx<'m>, pstmt: &'static PlannedStmt<'static>, tlist: &'static NodeList<'static>, params: ParamListHandle, init: Option<types_nodes::Node<'static>>) -> PgResult<Bound<'m>> {
    super::super::start_checks(pstmt, Cmd::Select, mcx)?;
    if init.is_some() {
        super::super::start_gates::plan_gates(pstmt, None)?;
    }
    let n = types_portal::params::num_params(params);
    let mut ext: PgVec<'m, ParamExternData> = PgVec::new_in(mcx);
    ext.try_reserve_exact(n).map_err(|_| mcx.oom(n * core::mem::size_of::<ParamExternData>()))?;
    if n > 0 {
        types_portal::params::with(params, |ps| ext.extend_from_slice(&ps[..n.min(ps.len())]));
    }
    let ext: &'m [ParamExternData] = ext.leak();
    let bind = execexpr::ParamBind { extern_params: Some(ext), ..execexpr::ParamBind::NONE };
    let k = tlist.len();
    let mut states: PgVec<'m, PgBox<'m, execexpr::ExprState<'m>>> = PgVec::new_in(mcx);
    let mut cols: PgVec<'m, OutCol> = PgVec::new_in(mcx);
    states.try_reserve_exact(k).map_err(|_| mcx.oom(k * core::mem::size_of::<usize>()))?;
    cols.try_reserve_exact(k).map_err(|_| mcx.oom(k * core::mem::size_of::<OutCol>()))?;
    for t in tlist.iter() {
        let te = t.as_target_entry().expect("checked by bound_result");
        cols.push(out_col(te)?);
        // Only the value comes from the InitPlan. Describe and the wire use the outer label.
        states.push(execexpr::exec_init_expr(mcx, Some(init.unwrap_or(te.expr)), bind)?.expect("a target entry has an expression"));
    }
    Ok(Bound { body: Body::NoFrom(states), cols: Columns::New(cols) })
}

fn ssi_projection(s: &Shape<'_>, heap: &Relation<'_>) -> bool {
    s.scan.scan.plan.targetlist.iter().all(|entry| entry.as_target_entry().is_some_and(|te| {
        if let Some(v) = te.expr.as_var() {
            v.varattno > 0 && probe::ssi_output(v.vartype)
                && heap.rd_att.attrs.get(v.varattno as usize - 1).is_some_and(|a| {
                    !a.attisdropped && a.atttypid == v.vartype && a.atttypmod == v.vartypmod && a.attcollation == v.varcollid
                })
        } else {
            te.expr.as_const().is_some_and(|c| probe::ssi_output(c.consttype))
        }
    }))
}

/// S1x: ExecutorStart's part for the probe in the portal's context: the permission checks, the table opened
/// (ExecGetRangeTableRelation: AcquireExecutorLocks holds its lock) and the index (ExecInitIndexScan's index_open,
/// `select::index_lockmode`), S1's tests of them under the portal's parameters, the keys' EXECUTE gates
/// (`probe::key_gates`, D4541), the out columns, then the scan begun under
/// the portal's snapshot (the active one, `open` pushed it: es_snapshot) with its keys given to the AM (ExecInitIndexScan's index_rescan; a generic plan's parameter keys
/// are ExecReScanIndexScan's at the first fetch, with nothing between to tell them apart).
fn build_probe<'m>(mcx: Mcx<'m>, pstmt: &'static PlannedStmt<'static>, s: &Shape<'static>, params: ParamListHandle, page: Option<pkeep::PageKey>, ssi_limit: Option<u16>) -> PgResult<Bound<'m>> {
    super::super::start_checks(pstmt, Cmd::Select, mcx)?;
    let heap = table::table_open(mcx, s.relid, NoLock)?;
    let index = indexam::index_open(mcx, s.scan.indexid, select::index_lockmode(s))?;
    if ssi_limit.is_some() && (snapmgr::GetActiveSnapshot().snapshot_type != types_snapshot::SNAPSHOT_MVCC
        || !probe::ssi_index(&heap, &index, s.scan) || !ssi_projection(s, &heap))
    {
        return Ok(Bound { body: Body::Declined("serializable index"), cols: Columns::New(PgVec::new_in(mcx)) });
    }
    let mut ops: probe::KeyOps = [(0, 0); types_core::fmgr::INDEX_MAX_KEYS as usize];
    let tlist = s.scan.scan.plan.targetlist.as_slice();
    let kept = page.and_then(pkeep::PageKey::lookup);
    if !fits(&kept, &heap, tlist, &s.scan.indexqualorig) {
        return Ok(Bound { body: Body::Declined(super::rel::OTHER_TYPES), cols: Columns::New(PgVec::new_in(mcx)) });
    }
    let begun = with_params(params, |ps| match select::relation_refusal(&heap, &index, s, ps, &mut ops)? {
        Some(why) => Ok(Err(why)),
        None => {
            probe::key_gates(&s.scan.indexqual)?;
            probe::Scan::begin(mcx, &heap, &index, &s.scan.indexqual, ps, &ops, snapmgr::GetActiveSnapshot()).map(Ok)
        }
    })?;
    let mut scan = match begun {
        Ok(scan) => scan,
        Err(why) => return Ok(Bound { body: Body::Declined(why), cols: Columns::New(PgVec::new_in(mcx)) }),
    };
    let (cols, projection) = match scan_cols(mcx, tlist, kept).and_then(|cols| scan.rescan().map(|()| cols)) {
        Ok(cols) => cols,
        Err(e) => {
            let _ = scan.end(mcx);
            return Err(e);
        }
    };
    // Keep Shape.page unset for equality probes until after key validation.
    // Under SSI even the fetch after a unique hit might visit another version.
    let remaining = ssi_limit.or(s.page);
    let direction = if remaining.is_some() && s.scan.indexorderdir < 0 { ScanDirection::BackwardScanDirection } else { ScanDirection::ForwardScanDirection };
    let source = Some(Source::Index { scan, direction, _index: index });
    Ok(Bound { body: Body::Probe(Probe { tlist, source, page: remaining, projection, _heap: heap }), cols })
}

/// The table's columns are of the plan's types (`rel::columns_fit`). A layout kept for the plan was made past this test, and
/// a catalog change since would have dropped it (`PageKey::current`).
fn fits(kept: &Option<std::rc::Rc<pkeep::PageLayout>>, heap: &Relation<'_>, tlist: &[types_nodes::Node<'_>], keys: &NodeList<'_>) -> bool {
    kept.is_some() || super::rel::columns_fit(heap, tlist, keys)
}

fn scan_cols<'m>(mcx: Mcx<'m>, tlist: &[types_nodes::Node<'_>], kept: Option<std::rc::Rc<pkeep::PageLayout>>) -> PgResult<(Columns<'m>, Projection)> {
    if let Some(layout) = kept {
        let projection = layout.projection;
        return Ok((Columns::Page(layout), projection));
    }
    let k = tlist.len();
    let mut projection = Projection::new(k);
    let mut cols = PgVec::new_in(mcx);
    cols.try_reserve_exact(k).map_err(|_| mcx.oom(k * core::mem::size_of::<OutCol>()))?;
    for (i, t) in tlist.iter().enumerate() {
        let te = t.as_target_entry().expect("checked by shape");
        projection.record(i, te);
        cols.push(out_col(te)?);
    }
    Ok((Columns::New(cols), projection))
}

fn build_ordered<'m>(mcx: Mcx<'m>, pstmt: &'static PlannedStmt<'static>, s: &ordered::Shape<'static>, page: Option<pkeep::PageKey>) -> PgResult<Bound<'m>> {
    super::super::start_checks(pstmt, Cmd::Select, mcx)?;
    let heap = table::table_open(mcx, s.relid, NoLock)?;
    let kept = page.and_then(pkeep::PageKey::lookup);
    if !fits(&kept, &heap, s.tlist, &NodeList::nil()) {
        return Ok(Bound { body: Body::Declined(super::rel::OTHER_TYPES), cols: Columns::New(PgVec::new_in(mcx)) });
    }
    let Some(scan) = ordered::Scan::begin(mcx, &heap, s)? else {
        return Ok(Bound { body: Body::Declined("ordered heap"), cols: Columns::New(PgVec::new_in(mcx)) });
    };
    let (cols, projection) = scan_cols(mcx, s.tlist, kept)?;
    let source = Some(Source::Ordered(scan));
    Ok(Bound { body: Body::Probe(Probe { tlist: s.tlist, source, page: Some(s.count), projection, _heap: heap }), cols })
}

fn build_heap<'m>(mcx: Mcx<'m>, pstmt: &'static PlannedStmt<'static>, s: &small::Shape<'static>, params: ParamListHandle, page: Option<pkeep::PageKey>) -> PgResult<Bound<'m>> {
    super::super::start_checks(pstmt, Cmd::Select, mcx)?;
    let heap = table::table_open(mcx, s.relid, NoLock)?;
    let Some(key) = with_params(params, |ps| s.key(&heap, ps)) else {
        return Ok(Bound { body: Body::Declined("heap or parameter"), cols: Columns::New(PgVec::new_in(mcx)) });
    };
    let tlist = s.tlist.as_slice();
    let kept = page.and_then(pkeep::PageKey::lookup);
    if !fits(&kept, &heap, tlist, &NodeList::nil()) {
        return Ok(Bound { body: Body::Declined(super::rel::OTHER_TYPES), cols: Columns::New(PgVec::new_in(mcx)) });
    }
    let (cols, projection) = scan_cols(mcx, tlist, kept)?;
    let scan = small::Scan::begin(mcx, &heap, s, key)?;
    let source = Some(Source::Heap(scan));
    Ok(Bound { body: Body::Probe(Probe { tlist, source, page: Some(s.count), projection, _heap: heap }), cols })
}

/// The portal's parameters as a slice (none: empty).
fn with_params<R>(params: ParamListHandle, f: impl FnOnce(&[ParamExternData]) -> R) -> R {
    if types_portal::params::num_params(params) == 0 {
        f(&[])
    } else {
        types_portal::params::with(params, f)
    }
}

/// C2: the portal's Execute (`Some(None)`: suspended at `max_rows`; `Some(Some(qc))`: complete).
pub(in crate::runner) fn step(portal: &Portal<'static>, token: u64, max_rows: i64) -> PgResult<Option<Option<QueryCompletion>>> {
    let mut lent = Lent(LIVE.with(|l| l.borrow_mut().take_if(|p| p.token == token)));
    let Some(p) = lent.0.as_mut() else { return Err(missing()) };
    if p.done {
        // D4639: a portal suspended at its count runs ExecResult once more (its CHECK_FOR_INTERRUPTS, then rs_done)
        if std::mem::take(&mut p.suspended) {
            cancelpoll::interrupts::check()?;
        }
        return Ok(Some(Some(gravity_wire::completion(Cmd::Select, 0))));
    }
    let _portal = memledger::charge::enter_portal(p.c8.1);
    snapmgr::PushActiveSnapshot(&p.snap)?;
    let r = with_run(|run, wire| match &mut p.state {
        State::Own(state) => project(portal, state, max_rows, run, wire),
        State::Kept(lent, tlist) => project_kept(portal, lent, tlist, max_rows, run, wire),
    });
    let popped = snapmgr::PopActiveSnapshot();
    let r = r.and_then(|v| popped.map(|()| v));
    if r.is_err() {
        // a failed Execute: the drop ends a kept probe's scan and keeps nothing
        if let State::Kept(lent, _) = &mut p.state {
            lent.failed = true;
        }
    }
    let (rows, at_end, done) = r?;
    p.done = done;
    p.suspended = !at_end;
    if reporting() {
        report(&format!("served portal rows={rows}")); // alloc: Cold
    }
    // PortalRunSelect: a count the rows reached leaves the portal not at its end (PortalSuspended)
    Ok(Some(at_end.then(|| gravity_wire::completion(Cmd::Select, rows))))
}

pub(super) fn page_row_context() -> mcx::MemoryContext {
    let row = mcx::MemoryContext::new_bump("GravityPageRow");
    row.set_owner(memledger::charge::context().0);
    row
}

#[inline]
fn send_page_row(wire: &mut gravity_wire::WireNode, scratch: &mut Option<mcx::MemoryContext>, row_values: &[u64], row_nulls: &[u8]) -> PgResult<()> {
    if !wire.try_send_page_row(row_values, row_nulls)? {
        let row = scratch.get_or_insert_with(page_row_context);
        wire.send_row_in(row_values, row_nulls, row.mcx())?;
    }
    // A computed value can also be sent by the direct encoder.
    if let Some(row) = scratch {
        row.reset();
    }
    Ok(())
}

/// The Execute's rows in the portal's formats, each DataRow built in the run context, to `max_rows` (0: all); returns the
/// rows sent, whether the portal is at its end (the Execute completes) and whether a later Execute has no row. S0b,
/// ExecResult's projection: the entries in order (their results in the portal's context), one row. S1x, IndexNext: a fetch
/// per row, the row projected from the scan's slot (`select::project`), ExecutePlan's count checked after each row sent,
/// before the next fetch.
fn project(portal: &Portal<'static>, state: &mut McxOwned<BoundTy>, max_rows: i64, run: Mcx<'_>, wire: &mut gravity_wire::WireNode) -> PgResult<(u64, bool, bool)> {
    state.with_mut_mcx(|mcx, b| {
        wire.prepare_portal_cols(b.cols.slice(), portal)?;
        wire.reset();
        let n = b.cols.slice().len();
        let mut values: PgVec<'_, u64> = PgVec::new_in(run);
        let mut isnull: PgVec<'_, u8> = PgVec::new_in(run);
        let direct = matches!(&b.body, Body::Probe(pr) if pr.page.is_some() && pr.projection.attrs.is_some());
        if !direct && !matches!(&b.body, Body::Empty) {
            // Projection lowering charges pending siblings against its depth bound.
            let n = match &b.body {
                Body::OneJoin(s) if s.computed => n + one_join::MAX_DEPTH,
                Body::Lookup(_) => n + lookup::MAX_DEPTH,
                _ => n,
            };
            values.try_reserve_exact(n).map_err(|_| run.oom(n * 8))?;
            isnull.try_reserve_exact(n).map_err(|_| run.oom(n))?;
        }
        match &mut b.body {
            Body::Empty => {
                cancelpoll::interrupts::check()?;
                Ok((0, true, true))
            }
            Body::NoFrom(states) => {
                // ExecResult's CHECK_FOR_INTERRUPTS at its first call
                cancelpoll::interrupts::check()?;
                let mut slots = execexpr::EvalSlots { scan: None, inner: None, outer: None };
                for st in states.iter_mut() {
                    st.arm_result_mcx(mcx);
                    let d = execexpr::exec_eval_expr(st, &mut slots)?;
                    values.push(d.value.as_u64());
                    isnull.push(u8::from(d.isnull));
                }
                wire.send_row_in(&values, &isnull, run)?;
                // D4639: below its count ExecutePlan calls ExecResult again, whose CHECK_FOR_INTERRUPTS comes first (an
                // interrupt the entries raised fires there); a count of 1 the row reached stops before that call
                if max_rows != 1 {
                    cancelpoll::interrupts::check()?;
                }
                // a count of 1 the row reached leaves the portal not at its end; ExecResult's rs_done gives no further row
                Ok((1, max_rows != 1, true))
            }
            Body::Probe(pr) => {
                let source = pr.source.as_mut().ok_or_else(missing)?;
                let mut rows = 0u64;
                if let Some(remaining) = &mut pr.page {
                    let mut scratch = None;
                    let mut packed = [0; STACK_COLS];
                    let mut nulls = [0; STACK_COLS];
                    loop {
                        // A protocol row count suspends even when it coincides
                        // with the limit. Do not fetch beyond the SQL page.
                        if max_rows > 0 && rows == max_rows as u64 {
                            return Ok((rows, false, *remaining == 0));
                        }
                        if *remaining == 0 {
                            cancelpoll::interrupts::check()?;
                            return Ok((rows, true, true));
                        }
                        let Some(slot) = source.next(mcx)? else {
                            return Ok((rows, true, true));
                        };
                        // Deform the projected prefix once, only after the row passed its scan key.
                        if pr.projection.last_attr > 0 {
                            exectuples::slot_getsomeattrs(slot, i32::from(pr.projection.last_attr));
                        }
                        let (row_values, row_nulls) = if let Some(attrs) = &pr.projection.attrs {
                            Projection::fill(slot, &attrs[..n], &mut packed, &mut nulls);
                            (&packed[..n], &nulls[..n])
                        } else {
                            select::project_columns(pr.tlist, slot, &mut values, &mut isnull);
                            (&values[..], &isnull[..])
                        };
                        send_page_row(wire, &mut scratch, row_values, row_nulls)?;
                        *remaining -= 1;
                        rows += 1;
                    }
                }
                loop {
                    if max_rows > 0 && rows == max_rows as u64 {
                        return Ok((rows, false, false));
                    }
                    let Some(slot) = source.next(mcx)? else {
                        return Ok((rows, true, true));
                    };
                    select::project_columns(pr.tlist, slot, &mut values, &mut isnull);
                    wire.send_row_in(&values, &isnull, run)?;
                    rows += 1;
                }
            }
            body @ (Body::OneJoin(_) | Body::Lookup(_)) => {
                let (computed, remaining) = match body {
                    Body::OneJoin(scan) => (scan.computed, scan.remaining),
                    Body::Lookup(scan) => (scan.computed, scan.remaining),
                    _ => unreachable!(),
                };
                let mut scratch = computed.then(page_row_context);
                let mut rows = 0u64;
                loop {
                    if max_rows > 0 && rows == max_rows as u64 {
                        return Ok((rows, false, rows == u64::from(remaining)));
                    }
                    let row = scratch.as_ref().map_or(run, |s| s.mcx());
                    let has_row = match body {
                        Body::OneJoin(scan) => scan.next(row, &mut values, &mut isnull)?,
                        Body::Lookup(scan) => scan.next(row, &mut values, &mut isnull)?,
                        _ => unreachable!(),
                    };
                    if !has_row {
                        return Ok((rows, true, true));
                    }
                    send_page_row(wire, &mut scratch, &values, &isnull)?;
                    rows += 1;
                }
            }
            Body::Declined(_) => Err(missing()),
        }
    })
}

/// S1x's Execute over a kept probe (pkeep.rs): `project`'s probe arm, the fetches in the probe's exec context.
fn project_kept(portal: &Portal<'static>, lent: &mut pkeep::Lent, tlist: &'static NodeList<'static>, max_rows: i64, run: Mcx<'_>, wire: &mut gravity_wire::WireNode) -> PgResult<(u64, bool, bool)> {
    lent.with_probe(|pr| {
        wire.prepare_portal_cols(&pr.cols, portal)?;
        wire.reset();
        let n = pr.cols.len();
        let mut values: PgVec<'_, u64> = PgVec::new_in(run);
        let mut isnull: PgVec<'_, u8> = PgVec::new_in(run);
        values.try_reserve_exact(n).map_err(|_| run.oom(n * 8))?;
        isnull.try_reserve_exact(n).map_err(|_| run.oom(n))?;
        let em = pr.scratch.exec_mcx();
        let scan = pr.scan.as_mut().ok_or_else(missing)?;
        let mut rows = 0u64;
        loop {
            if max_rows > 0 && rows == max_rows as u64 {
                return Ok((rows, false, false));
            }
            if !scan.next(em)? {
                return Ok((rows, true, true));
            }
            select::project(tlist, &mut scan.slot, &mut values, &mut isnull);
            wire.send_row_in(&values, &isnull, run)?;
            rows += 1;
        }
    })
}

/// C4: the portal's drop: its state freed (a kept probe given back, pkeep.rs `put`), its snapshot unregistered from its
/// owner, then its end as a memory owner (its residue, if any, is noted then).
pub(in crate::runner) fn drop_portal(token: u64) {
    let p = LIVE.try_with(|l| l.try_borrow_mut().ok().and_then(|mut g| g.take_if(|p| p.token == token))).ok().flatten();
    if let Some(Point { state, snap, owner, c8, .. }) = p {
        match state {
            State::Own(mut state) => {
                // S1x: ExecEndIndexScan's index_endscan (its error, an AM's own failure, has no caller to reach: C4 runs
                // from PortalDrop's cleanup), then the relations close with the state
                let _ = state.with_mut_mcx(|mcx, b| match &mut b.body {
                    Body::Probe(pr) => match pr.source.take() {
                        Some(Source::Index { scan, _index, .. }) => scan.end(mcx),
                        _ => Ok(()), // The heap scan releases its slot and ends on drop.
                    },
                    _ => Ok(()),
                });
                drop(state);
            }
            State::Kept(lent, _) => pkeep::put(lent),
        }
        snapmgr::UnregisterSnapshotFromOwner(&snap, owner);
        drop(snap);
        drop(OwnerEnd(Some(c8)));
    }
}

/// The session's teardown (`point::drop_state_at_teardown`): a portal still live is dropped with the backend.
pub(super) fn drop_at_teardown() {
    let _ = LIVE.try_with(|l| l.try_borrow_mut().map(|mut g| g.take()));
}

/// The portal's state, out of `LIVE` while its Execute runs (a statement the entries run sees no point portal), back at
/// the end on every exit.
struct Lent(Option<Point>);

impl Drop for Lent {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = LIVE.try_with(|l| l.try_borrow_mut().map(|mut g| *g = Some(p)));
        }
    }
}

/// The portal's end as a memory owner (`memledger::charge::portal_end`), once.
struct OwnerEnd(Option<(memledger::Acct, u64)>);

impl Drop for OwnerEnd {
    fn drop(&mut self) {
        if let Some((a, id)) = self.0.take() {
            let _ = memledger::charge::portal_end(a, id);
        }
    }
}

#[cold]
fn missing() -> Box<PgError> {
    Box::new(PgError::error("point path: an Execute of a point portal whose state is gone").with_sqlstate(types_error::ERRCODE_INTERNAL_ERROR)) // alloc: Cold
}

#[cfg(test)]
#[test]
fn mapped_page_preserves_nulls_and_repeated_attributes() {
    use types_nodes::{primnodes::TargetEntry, Node};
    let ctx = mcx::MemoryContext::new("PageProjectionTest");
    let m = ctx.mcx();
    let entry = |att, resjunk| TargetEntry {
        expr: Node::mk_var(m, 1, att, types_core::INT4OID, -1, 0, 0).unwrap(),
        resno: 1, resname: None, ressortgroupref: 0, resorigtbl: 0, resorigcol: 0, resjunk,
    };
    let mut mapping = Projection::new(4);
    for (i, att) in [3, 1, 3, 2].into_iter().enumerate() {
        mapping.record(i, &entry(att, false));
    }
    let desc = std::rc::Rc::new(tupdesc::CreateTemplateTupleDesc(m, 3).unwrap());
    let mut slot = exectuples::make_tuple_table_slot(m, types_slot::TupleSlotKind::Virtual, Some(desc));
    let b = slot.base_mut();
    b.tts_nvalid = 3;
    b.tts_values[0] = datum::Datum::from_i32(11);
    b.tts_values[2] = datum::Datum::from_i32(33);
    b.tts_isnull.copy_from_slice(&[false, true, false]);
    b.mark_not_empty();
    let mut values = [0; 4];
    let mut nulls = [0; 4];
    Projection::fill(&slot, &mapping.attrs.unwrap()[..4], &mut values, &mut nulls);
    assert_eq!(&values[..3], &[33, 11, 33]);
    assert_eq!(nulls, [0, 0, 0, 1]);
    assert_eq!(mapping.last_attr, 3);

    assert!(Projection::new(STACK_COLS + 1).attrs.is_none());
    for te in [entry(1, true), entry(0, false)] {
        let mut rejected = Projection::new(1);
        rejected.record(0, &te);
        assert!(rejected.attrs.is_none());
    }
}
