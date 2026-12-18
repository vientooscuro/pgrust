//! A short, parameterized read of raw columns can have a single useful
//! access path: a short heap scan or a primary-key walk in
//! requested order. Build ordinary plan nodes; setrefs, permission checks,
//! the plan's dependencies and execution all use the regular path.
use mcx::Mcx;
use types_core::catalog::{FirstNormalObjectId, BTREE_AM_OID, PG_TOAST_NAMESPACE, RELPERSISTENCE_PERMANENT};
use types_core::{Oid, BOOLOID, INT4OID, INT8OID};
use types_error::PgResult;
use types_nodes::nodes_enums::{CmdType, LimitOption};
use types_nodes::parsenodes::{Query, QuerySource, RTEKind, RangeTblEntry};
use types_nodes::plannodes::{IndexScan, Limit, Plan, Result as ResultPlan, SeqScan};
use types_nodes::primnodes::{ParamKind, Var, VarReturningType};
use types_nodes::{Node, NodeTag};
use types_portal::{params, ParamListHandle};
use types_rel::{AccessShareLock, NoLock, Relation, RELKIND_INDEX, RELKIND_RELATION};

use crate::gucs;

fn literal<'a>(
    node: Node<'_>,
    ty: Oid,
    values: &'a [params::ParamExternData],
) -> Option<&'a params::ParamExternData> {
    let p = node.as_param()?;
    if p.paramkind != ParamKind::PARAM_EXTERN || p.paramtype != ty {
        return None;
    }
    let v = values.get(usize::try_from(p.paramid).ok()?.checked_sub(1)?)?;
    (v.ptype == ty && !v.isnull && v.pflags == params::PARAM_FLAG_CONST).then_some(v)
}

fn plain(q: &Query<'_>) -> bool {
    q.commandType == CmdType::CMD_SELECT
        && q.querySource == QuerySource::QSRC_ORIGINAL
        && q.canSetTag
        && q.utilityStmt.is_none()
        && !q.isReturn
        && q.resultRelation == 0
        && !q.hasRowSecurity
        && !q.hasAggs
        && !q.hasWindowFuncs
        && !q.hasTargetSRFs
        && !q.hasSubLinks
        && !q.hasDistinctOn
        && !q.hasRecursive
        && !q.hasModifyingCTE
        && !q.hasForUpdate
        && !q.hasGroupRTE
        && q.cteList.is_nil()
        && q.rowMarks.is_nil()
        && q.setOperations.is_none()
        && q.groupClause.is_nil()
        && q.groupingSets.is_nil()
        && q.havingQual.is_none()
        && q.windowClause.is_nil()
        && q.distinctClause.is_nil()
        && q.returningList.is_nil()
        && q.constraintDeps.is_nil()
        && q.withCheckOptions.is_nil()
        && !q.targetList.is_nil()
        && q.limitOffset.is_none()
        && q.limitOption == LimitOption::LIMIT_OPTION_COUNT
}

fn column(v: &Var<'_>) -> bool {
    v.varno == 1
        && v.varlevelsup == 0
        && v.varattno > 0
        && v.varreturningtype == VarReturningType::VAR_RETURNING_DEFAULT
        && v.varnullingrels.is_empty()
}

#[derive(Clone, Copy)]
enum Read {
    Constant,
    Filter(i16),
    Ordered(i16, bool),
}

fn candidate(q: &Query<'_>, values: &[params::ParamExternData]) -> Option<(Read, i64)> {
    let count = literal(q.limitCount?, INT8OID, values)?.value.as_i64();
    if !(1..=64).contains(&count) {
        return None;
    }
    let jt = q.jointree?;
    if q.rtable.is_nil()
        && jt.fromlist.is_nil()
        && jt.quals.is_none()
        && q.sortClause.is_nil()
        && q.rteperminfos.is_nil()
        && q.targetList.iter().all(|t| {
            t.as_target_entry().is_some_and(|t| {
                !t.resjunk && t.expr.as_const().is_some_and(|c| matches!(c.consttype, BOOLOID | INT4OID | INT8OID))
            })
        })
    {
        return Some((Read::Constant, count));
    }
    if q.rtable.len() != 1
        || jt.fromlist.len() != 1
        || jt.fromlist.nth(0).as_range_tbl_ref()?.rtindex != 1
        || q.rteperminfos.len() != 1
        || q.sortClause.len() > 1
    {
        return None;
    }
    let rte = q.rtable.nth(0).as_range_tbl_entry()?;
    if rte.rtekind != RTEKind::RTE_RELATION
        || rte.perminfoindex != 1
        || !rte.inFromCl
        || rte.relkind != RELKIND_RELATION
        || rte.rellockmode != AccessShareLock
        || rte.relid < FirstNormalObjectId
        || rte.lateral
        || rte.tablesample.is_some()
        || !rte.securityQuals.is_nil()
        || rte.security_barrier
        || rte.subquery.is_some()
    {
        return None;
    }
    let mut ordered = None;
    let sort = if q.sortClause.is_nil() { None } else { Some(q.sortClause.nth(0).as_sort_group_clause()?) };
    for (i, n) in q.targetList.iter().enumerate() {
        let t = n.as_target_entry()?;
        let v = t.expr.as_var()?;
        if t.resjunk || t.resno as usize != i + 1 || !column(v) {
            return None;
        }
        if let Some(order) = sort {
            if order.tleSortGroupRef == t.ressortgroupref && t.ressortgroupref != 0 {
                if v.vartype != INT4OID
                    || order.eqop != 96
                    || order.sortop != if order.reverse_sort { 521 } else { 97 }
                    || order.nulls_first != order.reverse_sort
                    || ordered.is_some()
                {
                    return None;
                }
                ordered = Some(Read::Ordered(v.varattno, order.reverse_sort));
            }
        }
    }
    if sort.is_some() {
        if jt.quals.is_some() || !gucs::enable_indexscan() {
            return None;
        }
        return Some((ordered?, count));
    }
    let qual = jt.quals?;
    if qual.node_tag() != NodeTag::T_OpExpr || !gucs::enable_seqscan() {
        return None;
    }
    let op = qual.as_op_expr()?;
    if op.opno != 96
        || !matches!(op.opfuncid, 0 | 65)
        || op.opresulttype != BOOLOID
        || op.opretset
        || op.args.len() != 2
    {
        return None;
    }
    let key = op.args.nth(0).as_var()?;
    if !column(key) || key.vartype != INT4OID {
        return None;
    }
    literal(op.args.nth(1), INT4OID, values)?;
    Some((Read::Filter(key.varattno), count))
}

fn primary(idx: &Relation<'_>, id: Oid, key: i16) -> bool {
    const INTEGER_OPS: Oid = 1976;
    idx.rd_rel.relkind == RELKIND_INDEX
        && idx.rd_rel.relam == BTREE_AM_OID
        && idx.rd_opfamily.first() == Some(&INTEGER_OPS)
        && idx.rd_indoption.first() == Some(&0)
        && idx.rd_index.as_ref().is_some_and(|i| {
            i.indrelid == id
                && i.indisprimary
                && i.indisunique
                && i.indimmediate
                && i.indisready
                && i.indisvalid
                && !i.indcheckxmin
                && !i.has_indpred
                && i.indexprs_src.is_none()
                && i.indnkeyatts == 1
                && i.indkey.first() == Some(&key)
        })
}

fn relation<'m>(m: Mcx<'m>, q: &Query<'m>, heap: &Relation<'_>, read: Read) -> PgResult<Option<(Oid, f64, i32)>> {
    let r = &heap.rd_rel;
    if r.relkind != RELKIND_RELATION
        || r.relam != tableam_vocab::HEAP_TABLE_AM_OID
        || !r.relhasindex
        || r.relpersistence != RELPERSISTENCE_PERMANENT
        || r.relrowsecurity
        || r.relhassubclass
        || r.relispartition
        || heap.rd_hasrules
        || r.relnamespace == PG_TOAST_NAMESPACE
    {
        return Ok(None);
    }
    let key = match read {
        Read::Filter(att) => {
            // Statistics alone can lag behind an insert or truncate.
            if r.relpages > 1
                || bufmgr_seams::relation_get_number_of_blocks_in_fork::call(
                    heap,
                    types_core::ForkNumber::MAIN_FORKNUM,
                )? > 1
            {
                return Ok(None);
            }
            att
        }
        Read::Ordered(att, _) => att,
        Read::Constant => unreachable!(),
    };
    if !heap.rd_att.attrs.get((key - 1) as usize).is_some_and(|a| {
        !a.attisdropped && a.attgenerated == 0 && a.atttypid == INT4OID && a.attlen == 4 && a.attbyval
    }) {
        return Ok(None);
    }
    let mut width = 0;
    for n in q.targetList.iter() {
        let v = n.as_target_entry().unwrap().expr.as_var().unwrap();
        let Some(a) = heap.rd_att.attrs.get((v.varattno - 1) as usize) else { return Ok(None) };
        if a.attisdropped
            || a.attgenerated != 0
            || a.atttypid != v.vartype
            || a.atttypmod != v.vartypmod
            || a.attcollation != v.varcollid
        {
            return Ok(None);
        }
        width += if a.attlen > 0 { i32::from(a.attlen) } else { 32 };
    }
    // Match get_relation_info's lock order. Only the primary index can
    // supply this path. Open it under its lock before trusting its key.
    let indexes = relcache_seams::relation_get_index_list::call(m, heap.rd_id)?;
    // An invalidation during the lookup can replace the held relcache
    // entry. A missing or stale hint just leaves all indexes eligible.
    let pk = heap.rd_indexlist.borrow().as_ref()
        .filter(|l| l.pkindex != 0 && l.list.as_slice() == indexes.as_slice())
        .map(|l| l.pkindex);
    let mut chosen = None;
    for &oid in indexes.iter() {
        if pk.is_some_and(|id| id != oid) {
            lmgr_seams::lock_relation_oid::call(oid, AccessShareLock)?;
            continue;
        }
        let idx = indexam::index_open(m, oid, AccessShareLock)?;
        if primary(&idx, heap.rd_id, key) {
            chosen = Some(oid);
        }
        indexam::index_close(idx, NoLock)?;
    }
    Ok(chosen.map(|oid| (oid, (r.reltuples as f64).max(1.0), width)))
}

fn target<'m>(m: Mcx<'m>, q: &Query<'m>, plan: &mut Plan<'m>, rows: f64, width: i32) -> PgResult<()> {
    plan.targetlist = q.targetList.clone_in(m)?;
    plan.plan_rows = rows;
    plan.plan_width = width;
    Ok(())
}

// For an ordered page close to the whole table, a small sort avoids
// fetching the btree metadata and leaf before the first heap block.
fn small_sort(rows: f64, pages: i32, count: i64) -> bool {
    (0..=2).contains(&pages) && rows <= 2.0 * count as f64
}

pub(super) fn offer<'m>(m: Mcx<'m>, q: &mut Query<'m>, params: ParamListHandle) -> PgResult<Option<Node<'m>>> {
    if params.is_null()
        || q.limitCount.is_none()
        || q.rtable.len() > 1
        || !plain(q)
        || params::is_fetch_hooked(params)
        || gucs::debug_parallel_query() != guc_tables::consts::DEBUG_PARALLEL_OFF
    {
        return Ok(None);
    }
    let Some((read, count)) = params::with(params, |values| candidate(q, values)) else {
        return Ok(None);
    };
    let child = if let Read::Constant = read {
        crate::prep::replace_empty_jointree(m, q)?;
        let mut plan = Node::build::<ResultPlan>(m)?;
        let width = q
            .targetList
            .iter()
            .map(|n| i32::from(n.as_target_entry().unwrap().expr.as_const().unwrap().constlen))
            .sum();
        target(m, q, &mut plan.plan, 1.0, width)?;
        plan.plan.total_cost = gucs::cpu_tuple_cost();
        plan.seal()
    } else {
        let n = q.rtable.nth(0);
        let rte = n.as_range_tbl_entry().expect("checked relation");
        let heap = table::table_open(m, rte.relid, NoLock)?;
        let info = relation(m, q, &heap, read).and_then(|data| {
            let Some((oid, rows, width)) = data else { return Ok(None) };
            let pages = if matches!(read, Read::Ordered(_, _))
                && small_sort(rows, heap.rd_rel.relpages, count)
                && gucs::enable_seqscan() && gucs::enable_sort()
            {
                Some(bufmgr_seams::relation_get_number_of_blocks_in_fork::call(
                    &heap, types_core::ForkNumber::MAIN_FORKNUM,
                )?).filter(|blocks| *blocks <= 2)
            } else {
                None
            };
            Ok(Some((oid, rows, width, pages)))
        });
        table::table_close(heap, NoLock)?;
        let Some((oid, rows, width, pages)) = info? else {
            return Ok(None);
        };
        // SAFETY: The unsealed planner input is private; no shared rte borrow
        // survives this point. The locked heap has no child relations.
        unsafe {
            n.with_mut::<RangeTblEntry, _>(|r| r.inh = false);
        }
        match read {
            Read::Filter(_) => {
                let mut seq = Node::build::<SeqScan>(m)?;
                seq.scan.scanrelid = 1;
                let plan = &mut seq.scan.plan;
                target(m, q, plan, 1.0, width)?;
                plan.qual.lappend(m, q.jointree.unwrap().quals.unwrap())?;
                plan.total_cost = gucs::seq_page_cost() + rows * (gucs::cpu_tuple_cost() + gucs::cpu_operator_cost());
                seq.seal()
            }
            Read::Ordered(_, desc) if pages.is_some() => {
                let mut seq = Node::build::<SeqScan>(m)?;
                seq.scan.scanrelid = 1;
                target(m, q, &mut seq.scan.plan, rows, width)?;
                let scan = f64::from(pages.unwrap()) * gucs::seq_page_cost() + rows * gucs::cpu_tuple_cost();
                seq.scan.plan.total_cost = scan;
                let clause = q.sortClause.nth(0).as_sort_group_clause().unwrap();
                let key = q.targetList.iter().find_map(|n| {
                    let t = n.as_target_entry()?;
                    (t.ressortgroupref == clause.tleSortGroupRef).then_some(t.resno)
                }).expect("checked order key");
                let mut sort = Node::build::<types_nodes::plannodes::Sort>(m)?;
                target(m, q, &mut sort.plan, rows, width)?;
                sort.plan.lefttree = Some(seq.seal());
                sort.numCols = 1;
                sort.sortColIdx = mcx::slice_borrow_in(m, &[key])?;
                sort.sortOperators = mcx::slice_borrow_in(m, &[clause.sortop])?;
                sort.collations = mcx::slice_borrow_in(m, &[0])?;
                sort.nullsFirst = mcx::slice_borrow_in(m, &[desc])?;
                sort.plan.startup_cost = scan + 2.0 * gucs::cpu_operator_cost() * rows * rows.log2();
                sort.plan.total_cost = sort.plan.startup_cost + rows * gucs::cpu_operator_cost();
                sort.seal()
            }
            Read::Ordered(_, desc) => {
                let mut idx = Node::build::<IndexScan>(m)?;
                idx.indexid = oid;
                idx.indexorderdir = if desc { -1 } else { 1 };
                idx.scan.scanrelid = 1;
                let plan = &mut idx.scan.plan;
                target(m, q, plan, rows, width)?;
                plan.startup_cost = gucs::cpu_operator_cost() * 50.0;
                plan.total_cost = plan.startup_cost
                    + gucs::random_page_cost()
                    + rows * (gucs::cpu_tuple_cost() + gucs::cpu_index_tuple_cost());
                idx.seal()
            }
            Read::Constant => unreachable!(),
        }
    };
    let c = child.as_plan().unwrap();
    let mut lim = Node::build::<Limit>(m)?;
    let rows = c.plan_rows.min(count as f64);
    target(m, q, &mut lim.plan, rows, c.plan_width)?;
    lim.plan.startup_cost = c.startup_cost;
    lim.plan.total_cost = c.startup_cost + (c.total_cost - c.startup_cost) * rows / c.plan_rows;
    lim.plan.lefttree = Some(child);
    lim.limitOption = q.limitOption;
    lim.limitCount = q.limitCount;
    Ok(Some(lim.seal()))
}
