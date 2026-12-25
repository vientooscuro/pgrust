//! pglpoint S1: a plain point SELECT after planning. The planner's IndexScan over a unique btree of a heap table, equality
//! on every key column against a Const, a target list of the table's columns and constants: run in ExecutorStart /
//! ExecutorRun's order (the permission checks, the relations opened as ExecGetRangeTableRelation / ExecInitIndexScan open
//! them, the scan keys, the RowDescription, the probe, a DataRow per row, SELECT n) with no Gravity program. Anything
//! else is `Verdict::Not` / `Declined`: Gravity serves it unchanged. A plan S5 served from its memo runs over the pieces its
//! memo entry keeps (keep.rs `ProbeKept`: the parked scan, its keys and slot, the out columns).
use gravity_program::{Cmd, OutCol};
use mcx::{Mcx, PgVec};
use tcop_dest::DestReceiver;
use types_core::Oid;
use types_error::PgResult;
use types_nodes::list::NodeList;
use types_nodes::nodes_enums::{CmdType, LimitOption};
use types_nodes::parsenodes::RTEKind;
use types_nodes::plannodes::{IndexScan, PlannedStmt};
use types_nodes::primnodes::{TargetEntry, OUTER_VAR};
use types_nodes::Node;
use types_portal::params::ParamExternData;
use types_portal::QueryCompletion;
use types_rel::{NoLock, Relation, LOCKMODE};
use types_slot::SlotData;

use super::keep::{self, Kept, KeptBox, Made, ProbeKept};
use super::out::{cstring, out_col};
use super::run::{exec_in, with_run};
use super::{probe, rel, skip};

/// What hook B makes of a planned statement.
pub(super) enum Verdict<'p> {
    /// Not an index scan statement: no word about it.
    Not,
    /// An index scan statement S1 does not take, and why.
    Declined(&'static str),
    Take(Shape<'p>),
}

/// The statement S1 runs: its scan, its table and the RTE's lock mode (ExecInitIndexScan's for the index).
pub(super) struct Shape<'p> {
    pub scan: &'p IndexScan<'p>,
    pub relid: Oid,
    pub lockmode: LOCKMODE,
    /// Only an unnamed portal owns a bounded walk across multiple rows.
    pub page: Option<u16>,
}

/// Caller proves the child can return at most one row. Only a fixed
/// non-trimming limit with an unchanged output descriptor can be skipped.
pub(super) fn single_row_limit_child<'p>(root: Node<'p>, params: &[ParamExternData]) -> Option<Node<'p>> {
    fixed_limit(root, params).map(|(child, _)| child)
}

// Only the current Bind owns these values. A generic plan can serve different
// page sizes and keys on every execution, even when its projection is kept.
pub(super) fn bound_param(n: Node<'_>, typ: Oid, params: &[ParamExternData]) -> Option<datum::Datum> {
    use types_nodes::primnodes::ParamKind;
    use types_portal::params::PARAM_FLAG_CONST;

    let p = n.as_param()?;
    if p.paramkind != ParamKind::PARAM_EXTERN || p.paramtype != typ {
        return None;
    }
    let slot = params.get(usize::try_from(p.paramid).ok()?.checked_sub(1)?)?;
    (slot.ptype == typ && !slot.isnull && slot.pflags & PARAM_FLAG_CONST != 0).then_some(slot.value)
}

pub(super) fn fixed_limit<'p>(root: Node<'p>, params: &[ParamExternData]) -> Option<(Node<'p>, i64)> {
    page_limit(root, params, false)
}

// Only the lookup executor has an expression tape for scan projections.
// Keep the other page and point paths on their original target contract.
pub(super) fn page_limit<'p>(root: Node<'p>, params: &[ParamExternData], projection: bool) -> Option<(Node<'p>, i64)> {
    let limit = root.as_limit()?;
    let plan = &limit.plan;
    let child = plan.lefttree?;
    let bound = |n: Node<'_>| {
        let Some(c) = n.as_const() else {
            return Some(bound_param(n, types_core::INT8OID, params)?.as_i64());
        };
        (c.consttype == types_core::INT8OID && c.constbyval && c.constlen == 8 && !c.constisnull).then(|| c.constvalue.as_i64())
    };
    let count = bound(limit.limitCount?)?;
    if limit.limitOption != LimitOption::LIMIT_OPTION_COUNT || count <= 0
        || limit.limitOffset.is_some_and(|n| bound(n) != Some(0))
        || plan.righttree.is_some() || !plan.initPlan.is_nil() || !plan.qual.is_nil()
    {
        return None;
    }

    identity_projection(plan, child, projection)?;
    Some((child, count))
}

pub(super) fn identity_projection<'p>(plan: &types_nodes::plannodes::Plan<'p>, child: Node<'p>, projection: bool) -> Option<()> {
    // set_dummy_tlist_references projects the child slots by position.
    // The portal builds its wire columns from the child, including labels.
    let cols = &child.as_plan()?.targetlist;
    if plan.targetlist.len() != cols.len() {
        return None;
    }
    for (out, src) in plan.targetlist.iter().zip(cols.iter()) {
        let (out, src) = (out.as_target_entry()?, src.as_target_entry()?);
        if out.resno != src.resno || out.resname != src.resname || out.resjunk != src.resjunk || out.resorigtbl != src.resorigtbl || out.resorigcol != src.resorigcol {
            return None;
        }
        let same = match (out.expr.as_var(), src.expr.as_var()) {
            (Some(a), Some(b)) => a.varno == OUTER_VAR && a.varattno == src.resno && a.varlevelsup == 0
                && a.vartype == b.vartype && a.vartypmod == b.vartypmod && a.varcollid == b.varcollid,
            // Match the projected slot, including typmod and collation.
            // The Result and join paths vet the expressions themselves.
            (Some(a), None) if (src.expr.as_func_expr().is_some() && child.as_result().is_some())
                || (src.expr.as_op_expr().is_some() && child.as_hash_join().is_some())
                || ((child.as_nest_loop().is_some()
                    || projection && (child.as_seq_scan().is_some() || child.as_index_scan().is_some() || child.as_hash_join().is_some())
                    || child.as_hash_join().is_some_and(|h| h.join.jointype == types_nodes::jointype::JoinType::JOIN_RIGHT)
                    || child.as_result().is_some_and(|r| r.plan.lefttree.is_some_and(|n| n.as_sort().is_some())))
                    && (src.expr.as_op_expr().is_some() || src.expr.as_null_test().is_some()
                    || src.expr.as_coalesce_expr().is_some() || src.expr.as_case_expr().is_some() || src.expr.as_bool_expr().is_some()
                    || src.expr.as_coerce_via_io().is_some() || src.expr.as_func_expr().is_some()
                    || src.expr.as_scalar_array_op_expr().is_some())) => {
                use gravity_expr::nodes::func::{expr_collation, expr_type, expr_typmod};
                a.varno == OUTER_VAR && a.varattno == src.resno && a.varlevelsup == 0
                    && a.vartype == expr_type(src.expr) && a.vartypmod == expr_typmod(src.expr) && a.varcollid == expr_collation(src.expr)
            }
            (Some(a), None) => src.expr.as_const().is_some_and(|c| a.varno == OUTER_VAR && a.varattno == src.resno
                && a.varlevelsup == 0 && a.vartype == c.consttype && a.vartypmod == c.consttypmod && a.varcollid == c.constcollid),
            _ => out.expr.as_const().is_some() && types_nodes::equal::equal(out.expr, src.expr),
        };
        if !same {
            return None;
        }
    }
    Some(())
}

pub(super) fn plain_relation(p: &PlannedStmt<'_>, scan: &types_nodes::plannodes::Scan<'_>) -> Result<(Oid, LOCKMODE), &'static str> {
    let plain = p.commandType == CmdType::CMD_SELECT && p.utilityStmt.is_none() && p.canSetTag && !p.hasReturning && !p.hasModifyingCTE;
    let empty = p.rowMarks.is_nil() && p.subplans.is_nil() && p.paramExecTypes.is_nil() && p.resultRelations.is_nil() && !p.parallelModeNeeded;
    if !(plain && empty) {
        return Err("statement");
    }
    let Some(rte) = (p.rtable.len() == 1).then(|| p.rtable.nth(0).as_range_tbl_entry()).flatten() else {
        return Err("range table");
    };
    if rte.rtekind != RTEKind::RTE_RELATION || rte.inh || rte.tablesample.is_some() || !rte.securityQuals.is_nil() || scan.scanrelid != 1 {
        return Err("range table");
    }
    Ok((rte.relid, rte.rellockmode))
}

/// The statement-level and plan-level test, pointer checks only (the relations' own tests are `relation_refusal`).
pub(super) fn shape<'p>(p: &PlannedStmt<'p>, params: &[ParamExternData]) -> Verdict<'p> {
    let Some((scan, count)) = p.planTree.and_then(|root| {
        if let Some(s) = root.as_index_scan() {
            return Some((s, None));
        }
        let s = root.as_limit()?.plan.lefttree?.as_index_scan()?;
        Some((s, Some(fixed_limit(root, params)?.1)))
    }) else {
        return Verdict::Not;
    };
    let (relid, lockmode) = match plain_relation(p, &scan.scan) {
        Ok(pair) => pair,
        Err(why) => return Verdict::Declined(why),
    };
    let plan = &scan.scan.plan;
    let bare = plan.lefttree.is_none() && plan.righttree.is_none() && plan.initPlan.is_nil() && plan.qual.is_nil() && scan.indexorderby.is_nil();
    if !bare {
        return Verdict::Declined("plan");
    }
    let page = if scan.indexqual.is_nil() {
        let Some(n @ 1..=256) = count else { return Verdict::Declined("unbounded walk") };
        if !scan.indexqualorig.is_nil() || !scan.indexorderbyorig.is_nil() || !scan.indexorderbyops.is_nil() || !matches!(scan.indexorderdir, 1 | -1) {
            return Verdict::Declined("index order");
        }
        Some(n as u16)
    } else {
        None
    };
    if plan.targetlist.is_nil() || !plan.targetlist.iter().all(|t| t.as_target_entry().is_some_and(entry)) {
        return Verdict::Declined("target list");
    }
    Verdict::Take(Shape { scan, relid, lockmode, page })
}

/// A target entry S1 projects: a column of the scanned table (not a system column or the whole row) or a constant, with
/// a name the wire's out row holds and a type it has a form for (no cstring, as S0a and the lowering's `col_of`).
pub(super) fn entry(te: &TargetEntry<'_>) -> bool {
    let named = !te.resjunk && te.resname.is_none_or(|n| n.len() < gravity_program::program::NAME_LEN) && !cstring(te);
    let column = te.expr.as_var().is_some_and(|v| v.varno == 1 && v.varattno > 0 && v.varlevelsup == 0);
    named && (column || te.expr.as_const().is_some())
}

/// The columns' test of what is made once for a plan (`rel::columns_fit`).
pub(super) fn column_refusal(heap: &Relation<'_>, s: &Shape<'_>) -> Option<&'static str> {
    let plan = &s.scan.scan.plan;
    (!rel::columns_fit(heap, plan.targetlist.as_slice(), &s.scan.indexqualorig)).then_some(rel::OTHER_TYPES)
}

/// The table's and the index's tests (`None`: S1 takes them): `rel::table_refusal`, the index the table's, and a point
/// probe's (`probe::index_refusal`, the keys' values from `params`, their properties into `ops`).
pub(super) fn relation_refusal(heap: &Relation<'_>, index: &Relation<'_>, s: &Shape<'_>, params: &[ParamExternData], ops: &mut probe::KeyOps) -> PgResult<Option<&'static str>> {
    if let Some(why) = rel::table_refusal(heap) {
        return Ok(Some(why));
    }
    if !rel::index_of(heap, index) {
        return Ok(Some("index of another table"));
    }
    if s.page.is_some() {
        return Ok(probe::btree_refusal(index));
    }
    probe::index_refusal(index, &s.scan.indexqual, params, ops)
}

/// Hook B for an index scan statement: `None` leaves it to Gravity, unchanged. `hit`: S5 served the plan from its memo
/// slot, which keeps the run's pieces (keep.rs `ProbeKept`).
pub(super) fn serve(pstmt: &PlannedStmt<'_>, dest: &mut DestReceiver<'_>, hit: Option<skip::Hit>) -> Option<PgResult<Option<QueryCompletion>>> {
    let s = match shape(pstmt, &[]) {
        Verdict::Not => return None,
        Verdict::Declined(why) => return declined(why),
        Verdict::Take(s) if s.page.is_some() => return None,
        Verdict::Take(s) => s,
    };
    // `strict` raises only where hook A built a plan Gravity would then run (S0a); S1 serves the planner's own plan, so a
    // decline here is a word in the log, in every mode
    if let Some(why) = super::runtime_refusal(dest.mydest()).or_else(|| xact::IsolationIsSerializable().then_some("serializable")) {
        return declined(why);
    }
    // D4572: a slot whose pieces found no room runs as with pgrust.point_keep off (`skip::Taken::NoRoom`)
    let taken = hit.map(|h| (h, skip::take_kept(&h)));
    let r = with_run(|mcx, wire| match taken {
        Some((h, skip::Taken::Kept(kb))) if keep::probe_ids(&kb) == Some((s.relid, s.scan.indexid)) => run_kept(pstmt, &s, mcx, wire, h, kb, None).map(Ok),
        Some((h, skip::Taken::Kept(_) | skip::Taken::Make)) => make_and_run(pstmt, &s, mcx, wire, h),
        Some((_, skip::Taken::NoRoom)) | None => run_in(pstmt, &s, mcx, wire),
    });
    let r = match r {
        Ok(Err(why)) => return declined(why),
        Ok(Ok(qc)) => Ok(qc),
        Err(e) => Err(e),
    };
    if super::reporting() {
        super::report(&match &r {
            Ok(qc) => format!("served select rows={}", qc.nprocessed), // alloc: Cold
            Err(_) => "served select error".to_string(),                // alloc: Cold
        });
    }
    Some(r.map(Some))
}

#[cold]
fn declined(why: &str) -> Option<PgResult<Option<QueryCompletion>>> {
    if super::reporting() {
        super::report(&format!("declined select ({why})")); // alloc: Cold
    }
    None
}

/// ExecGetRangeTableRelation's open of the table (the parser's lock held) and ExecInitIndexScan's of the index
/// (`index_lockmode`), the table's and the index's tests (`Err` with the reason: nothing was sent, Gravity serves it), then
/// ExecutorStart's checks and the keys' EXECUTE gates (`probe::key_gates`), then ExecutorRun: the RowDescription, the probe,
/// one DataRow per row built in the run context (`send_row_in`), SELECT n.
fn run_in<'m>(pstmt: &PlannedStmt<'_>, s: &Shape<'_>, mcx: Mcx<'m>, wire: &mut gravity_wire::WireNode) -> PgResult<Result<QueryCompletion, &'static str>> {
    let heap = table::table_open(mcx, s.relid, NoLock)?;
    let index = indexam::index_open(mcx, s.scan.indexid, index_lockmode(s))?;
    let mut ops: probe::KeyOps = [(0, 0); types_core::fmgr::INDEX_MAX_KEYS as usize];
    let r = match relation_refusal(&heap, &index, s, &[], &mut ops).map(|why| why.or_else(|| column_refusal(&heap, s))) {
        Ok(Some(why)) => Ok(Err(why)),
        Ok(None) => exec_in(pstmt, mcx, |_| probe_rows(s, mcx, wire, &heap, &index, &ops)).map(|n| Ok(gravity_wire::completion(Cmd::Select, n))),
        Err(e) => Err(e),
    };
    let closed = indexam::index_close(index, NoLock).and_then(|()| table::table_close(heap, NoLock));
    let r = r?;
    closed?;
    Ok(r)
}

/// The pieces a memo slot keeps for its SELECT (`ProbeKept::make`: `run_in`'s opens and tests, what they read recorded
/// into the slot's reads), then the run over them.
fn make_and_run(pstmt: &PlannedStmt<'_>, s: &Shape<'_>, mcx: Mcx<'_>, wire: &mut gravity_wire::WireNode, hit: skip::Hit) -> PgResult<Result<QueryCompletion, &'static str>> {
    let (made, deps) = gravity_deps::recording(|| ProbeKept::make(s, skip::MEMO_OWNER));
    match made? {
        Err(why) => Ok(Err(why)),
        Ok(k) => run_kept(pstmt, s, mcx, wire, hit, keep::boxed(Made::Probe(k), skip::MEMO_OWNER)?, Some(deps)).map(Ok),
    }
}

/// A SELECT over the memo slot's kept pieces: ExecInitIndexScan's index lock where hook A's left none, then ExecutorStart's
/// checks and the snapshot around the run (`ProbeKept::run`); the pieces back into the slot when it returns, dropped when
/// it raises. The first run (`deps`: the making's reads) makes the scan, its reads recorded with the making's.
fn run_kept(pstmt: &PlannedStmt<'_>, s: &Shape<'_>, mcx: Mcx<'_>, wire: &mut gravity_wire::WireNode, hit: skip::Hit, mut kb: KeptBox, deps: Option<gravity_deps::Deps>) -> PgResult<QueryCompletion> {
    if super::reporting() {
        super::report(if deps.is_some() { "keep made" } else { "keep used" });
    }
    let mode = index_lockmode(s);
    if mode != NoLock {
        lmgr_seams::lock_relation_oid::call(s.scan.indexid, mode)?;
    }
    let mut run = || {
        kb.with_mut(|kin| -> PgResult<u64> {
            let Kept::Probe(k) = &mut kin.kept else {
                return Err(keep::internal("a point SELECT's memo entry keeps another statement's pieces"));
            };
            let k: &mut ProbeKept = k; // the pieces' fields borrowed apart, not through the box each time
            exec_in(pstmt, mcx, |_| k.run(s, mcx, wire))
        })
    };
    let (n, deps) = match deps {
        None => (run()?, None),
        Some(mut d) => {
            let (n, first) = gravity_deps::recording(&mut run);
            d.absorb(&first);
            (n?, Some(d))
        }
    };
    skip::put_kept(&hit, kb, deps.as_ref());
    Ok(gravity_wire::completion(Cmd::Select, n))
}

/// ExecInitIndexScan's index_open(indexid, rellockmode) takes the RTE's lock on the index; where this transaction already
/// holds it in that mode, C's LockAcquire is a local lock table hit (LOCKACQUIRE_ALREADY_CLEAR: the count raised, no
/// invalidation read) and the lock stays to the transaction's end either way. S1 asks the same table (LockHeldByMe, the
/// exact mode) and opens with NoLock on a hit, the lock call's walk saved; on a miss it takes the lock as C does.
/// Hook B's one caller is exec_simple_query with the plan pg_plan_queries made in that call (tcop simple_query.rs, the
/// `simple` seam; execute.rs `simple_at` with no kept snapshot), and get_relation_info opened every valid index of the
/// table with the RTE's rellockmode, closed with NoLock (plancat.rs), so the probe hits. S1x's Bind runs a cached plan:
/// AcquireExecutorLocks locked the range table's relations only, so a transaction's first Bind misses and the index is
/// locked here: never read unlocked.
pub(super) fn index_lockmode(s: &Shape<'_>) -> LOCKMODE {
    if lmgr_seams::check_relation_locked_by_me::call(s.scan.indexid, s.lockmode, false) {
        NoLock
    } else {
        s.lockmode
    }
}

fn probe_rows<'m>(s: &Shape<'_>, mcx: Mcx<'m>, wire: &mut gravity_wire::WireNode, heap: &Relation<'m>, index: &Relation<'m>, ops: &probe::KeyOps) -> PgResult<u64> {
    probe::key_gates(&s.scan.indexqual)?;
    let tlist: &NodeList<'_> = &s.scan.scan.plan.targetlist;
    let n = tlist.len();
    let mut cols: PgVec<'m, OutCol> = PgVec::new_in(mcx);
    cols.try_reserve_exact(n).map_err(|_| mcx.oom(n * core::mem::size_of::<OutCol>()))?;
    for t in tlist.iter() {
        cols.push(out_col(t.as_target_entry().expect("checked by shape"))?);
    }
    wire.prepare_cols(&cols, None)?;
    wire.reset();
    wire.send_rowdesc()?;
    let mut values: PgVec<'m, u64> = PgVec::new_in(mcx);
    let mut isnull: PgVec<'m, u8> = PgVec::new_in(mcx);
    values.try_reserve_exact(n).map_err(|_| mcx.oom(n * 8))?;
    isnull.try_reserve_exact(n).map_err(|_| mcx.oom(n))?;
    probe::run(mcx, heap, index, &s.scan.indexqual, ops, |slot| {
        project(tlist, slot, &mut values, &mut isnull);
        wire.send_row_in(&values, &isnull, mcx)
    })
}

/// ExecProject over the scanned row: each entry's column (slot_getattr) or constant, into `values` / `isnull`.
pub(super) fn project(tlist: &NodeList<'_>, slot: &mut SlotData<'_>, values: &mut PgVec<'_, u64>, isnull: &mut PgVec<'_, u8>) {
    project_columns(tlist.as_slice(), slot, values, isnull)
}

pub(super) fn project_columns(tlist: &[Node<'_>], slot: &mut SlotData<'_>, values: &mut PgVec<'_, u64>, isnull: &mut PgVec<'_, u8>) {
    values.clear();
    isnull.clear();
    for t in tlist.iter() {
        let te = t.as_target_entry().expect("checked by shape");
        let (v, null) = match te.expr.as_var() {
            Some(var) => {
                let mut null = false;
                let d = exectuples::slot_getattr(slot, var.varattno as i32, &mut null);
                (d.as_u64(), null)
            }
            None => {
                let c = te.expr.as_const().expect("checked by shape");
                (c.constvalue.as_u64(), c.constisnull)
            }
        };
        values.push(v);
        isnull.push(u8::from(null));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use types_core::{INT4OID, INT8OID};
    use types_nodes::nodes_enums::LimitOption::{LIMIT_OPTION_COUNT, LIMIT_OPTION_WITH_TIES};
    use types_nodes::parsenodes::RangeTblEntry;
    use types_nodes::plannodes::Limit;
    use types_nodes::primnodes::{OpExpr, Param, INDEX_VAR};

    #[test]
    fn point_limit_preserves_unique_probe() {
        let ctx = gravity_driver::mem::root::context("PointLimitTest", true);
        let mcx = ctx.mcx();
        let var = |varno, varattno| Node::mk_var(mcx, varno, varattno, INT4OID, -1, 0, 0).unwrap();
        let target = |expr, name| {
            let te = TargetEntry { expr, resno: 1, resname: Some(name), ressortgroupref: 0, resorigtbl: 70_000, resorigcol: 2, resjunk: false };
            NodeList::make1(mcx, Node::mk(mcx, te).unwrap()).unwrap()
        };
        let count = |n| Node::mk_const(mcx, INT8OID, -1, 0, 8, datum::Datum::from_i64(n), false, true).unwrap();
        let param = |typ| Node::mk(mcx, Param { paramid: 1, paramtype: typ, ..Param::default() }).unwrap();
        let mut rte = Node::build::<RangeTblEntry>(mcx).unwrap();
        rte.rtekind = RTEKind::RTE_RELATION;
        rte.relid = 70_000;
        rte.rellockmode = 1;
        let mut stmt = PlannedStmt { commandType: CmdType::CMD_SELECT, canSetTag: true, rtable: NodeList::make1(mcx, rte.seal()).unwrap(), ..PlannedStmt::default() };
        let mut scan = Node::build::<IndexScan>(mcx).unwrap();
        scan.scan.scanrelid = 1;
        scan.scan.plan.targetlist = target(var(1, 2), "v");
        let args = NodeList::make2(mcx, var(INDEX_VAR, 1), param(INT4OID)).unwrap();
        let eq = OpExpr { opno: 96, opfuncid: 65, opresulttype: 16, opretset: false, opcollid: 0, inputcollid: 0, args, location: -1 };
        scan.indexqual = NodeList::make1(mcx, Node::mk(mcx, eq).unwrap()).unwrap();
        let scan = scan.seal();
        stmt.planTree = Some(scan);
        assert!(matches!(shape(&stmt, &[]), Verdict::Take(_)));
        let mut takes = |n, offset, option, col, name| {
            let mut limit = Node::build::<Limit>(mcx).unwrap();
            limit.plan.lefttree = Some(scan);
            limit.plan.targetlist = target(var(OUTER_VAR, col), name);
            limit.limitCount = Some(n);
            limit.limitOffset = offset;
            limit.limitOption = option;
            stmt.planTree = Some(limit.seal());
            matches!(shape(&stmt, &[]), Verdict::Take(_))
        };
        assert!(takes(count(50), None, LIMIT_OPTION_COUNT, 1, "v"));
        assert!(takes(count(1), Some(count(0)), LIMIT_OPTION_COUNT, 1, "v"));
        assert!(!takes(count(0), None, LIMIT_OPTION_COUNT, 1, "v"));
        assert!(!takes(count(-1), None, LIMIT_OPTION_COUNT, 1, "v"));
        assert!(!takes(count(1), Some(count(1)), LIMIT_OPTION_COUNT, 1, "v"));
        assert!(!takes(count(1), Some(param(INT8OID)), LIMIT_OPTION_COUNT, 1, "v"));
        assert!(!takes(param(INT8OID), None, LIMIT_OPTION_COUNT, 1, "v"));
        assert!(!takes(count(1), None, LIMIT_OPTION_WITH_TIES, 1, "v"));
        assert!(!takes(count(1), None, LIMIT_OPTION_COUNT, 2, "v"));
        assert!(!takes(count(1), None, LIMIT_OPTION_COUNT, 1, "other"));
    }

    #[test]
    fn portal_limit_uses_the_current_bind_only() {
        let ctx = gravity_driver::mem::root::context("BoundLimitTest", true);
        let m = ctx.mcx();
        let param = |id| Node::mk(m, Param { paramid: id, paramtype: INT8OID, ..Param::default() }).unwrap();
        let mut limit = Node::build::<Limit>(m).unwrap();
        limit.plan.lefttree = Some(Node::build::<types_nodes::plannodes::Result>(m).unwrap().seal());
        limit.limitCount = Some(param(2));
        limit.limitOffset = Some(param(1));
        limit.limitOption = LIMIT_OPTION_COUNT;
        let root = limit.seal();
        let arg = |n| ParamExternData {
            value: datum::Datum::from_i64(n), isnull: false,
            pflags: types_portal::params::PARAM_FLAG_CONST, ptype: INT8OID,
        };
        let read = |args: &[ParamExternData]| fixed_limit(root, args).map(|(_, n)| n);
        assert_eq!(read(&[arg(0), arg(1)]), Some(1));
        assert_eq!(read(&[arg(0), arg(97)]), Some(97));
        assert_eq!(read(&[arg(0)]), None);
        assert_eq!(read(&[arg(2), arg(7)]), None);
        for bad in [arg(0), arg(-1), ParamExternData { isnull: true, ..arg(9) },
                    ParamExternData { ptype: INT4OID, ..arg(9) }, ParamExternData { pflags: 0, ..arg(9) }] {
            assert_eq!(read(&[arg(0), bad]), None);
        }
    }

    #[test]
    fn portal_page_needs_a_bounded_unfiltered_ordered_scan() {
        let ctx = gravity_driver::mem::root::context("PortalPageTest", true);
        let m = ctx.mcx();
        let target = |source| {
            let e = TargetEntry { expr: Node::mk_var(m, source, 1, INT4OID, -1, 0, 0).unwrap(),
                resno: 1, resname: Some("id"), ressortgroupref: 0, resorigtbl: 70_000, resorigcol: 1, resjunk: false };
            NodeList::make1(m, Node::mk(m, e).unwrap()).unwrap()
        };
        let mut rte = Node::build::<RangeTblEntry>(m).unwrap();
        rte.rtekind = RTEKind::RTE_RELATION;
        rte.relid = 70_000;
        let mut stmt = PlannedStmt { commandType: CmdType::CMD_SELECT, canSetTag: true, rtable: NodeList::make1(m, rte.seal()).unwrap(), ..PlannedStmt::default() };
        let num = |n| Node::mk_const(m, INT8OID, -1, 0, 8, datum::Datum::from_i64(n), false, true).unwrap();
        let mut takes = |dir, n, off: Option<i64>, filtered, option| {
            let mut scan = Node::build::<IndexScan>(m).unwrap();
            scan.scan.scanrelid = 1;
            scan.indexorderdir = dir;
            scan.scan.plan.targetlist = target(1);
            if filtered {
                scan.scan.plan.qual = NodeList::make1(m, Node::mk_const(m, 16, -1, 0, 1, datum::Datum::from_i64(0), false, true).unwrap()).unwrap();
            }
            let mut limit = Node::build::<Limit>(m).unwrap();
            limit.plan.lefttree = Some(scan.seal());
            limit.plan.targetlist = target(OUTER_VAR);
            limit.limitCount = Some(num(n));
            limit.limitOffset = off.map(num);
            limit.limitOption = option;
            stmt.planTree = Some(limit.seal());
            matches!(shape(&stmt, &[]), Verdict::Take(_))
        };
        assert!(takes(1, 50, None, false, LIMIT_OPTION_COUNT));
        assert!(takes(-1, 1, Some(0), false, LIMIT_OPTION_COUNT));
        assert!(!takes(0, 1, None, false, LIMIT_OPTION_COUNT));
        assert!(!takes(1, 0, None, false, LIMIT_OPTION_COUNT));
        assert!(!takes(1, 257, None, false, LIMIT_OPTION_COUNT));
        assert!(!takes(1, 3, Some(1), false, LIMIT_OPTION_COUNT));
        assert!(!takes(1, 6, None, true, LIMIT_OPTION_COUNT));
        assert!(!takes(-1, 7, None, false, LIMIT_OPTION_WITH_TIES));
    }
}
