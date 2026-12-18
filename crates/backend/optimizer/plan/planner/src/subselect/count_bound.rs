//! A correlated count over an indexed foreign key, with a local filter
//! or a unique lookup.
//! If fewer than n+1 fact rows have the outer key, at most n rows can
//! survive the lookup and filters. Otherwise test the original join for
//! an (n+1)st non-NULL argument. Keep both probes inside CASE so neither
//! becomes a join that can reorder a page of the outer table.

pub(crate) mod filtered;

use mcx::Mcx;
use types_core::{BTREE_AM_OID, BOOLOID, INT4OID, INT8OID};
use types_error::PgResult;
use types_nodes::list::NodeList;
use types_nodes::parsenodes::{Query, RTEKind, RangeTblEntry};
use types_nodes::primnodes::{CaseExpr, CaseWhen, FromExpr, NullTest, NullTestType, SubLink, SubLinkType};
use types_nodes::{BoolExprType, CmdType, JoinType, Node, NodeTag};
use types_rel::NoLock;

use crate::run::PlannerRun;

const INT4_EQ: u32 = 96;
const INTEGER_OPS: u32 = 1976;
const COUNT_ANY: u32 = 2147;
const COUNT_STAR: u32 = 2803;

fn simple(q: &Query<'_>) -> bool {
    q.commandType == CmdType::CMD_SELECT && !q.hasRowSecurity && !q.hasForUpdate
        && !q.hasModifyingCTE && !q.hasTargetSRFs && !q.hasWindowFuncs && !q.hasGroupRTE
        && q.groupClause.is_nil() && q.groupingSets.is_nil() && q.havingQual.is_none()
        && q.rowMarks.is_nil() && q.cteList.is_nil() && q.distinctClause.is_nil()
        && q.setOperations.is_none() && q.constraintDeps.is_nil()
        && q.rtable.iter().all(|n| n.as_range_tbl_entry().is_some_and(|r| {
            !r.lateral && !r.security_barrier && r.securityQuals.is_nil() && r.tablesample.is_none()
                && (r.rtekind == RTEKind::RTE_JOIN || (r.rtekind == RTEKind::RTE_RELATION && r.relkind == b'r'))
        }))
}

fn col(n: Node<'_>, tab: i32, level: u32) -> Option<i16> {
    let v = n.as_var()?;
    (v.varno == tab && v.varattno > 0 && v.vartype == INT4OID && v.varlevelsup == level).then_some(v.varattno)
}

// Return the columns of f.x = d.id (or f.k = outer.id) in either order.
fn equality(n: Node<'_>, tab: i32, level: u32) -> Option<(i16, i16)> {
    let op = n.as_op_expr()?;
    if n.node_tag() != NodeTag::T_OpExpr || op.opno != INT4_EQ || op.args.len() != 2 {
        return None;
    }
    let (a, b) = (op.args.nth(0), op.args.nth(1));
    col(a, 1, 0).zip(col(b, tab, level)).or_else(|| col(b, 1, 0).zip(col(a, tab, level)))
}

// The skipped suffix must not raise or run user code.
fn flag(n: Node<'_>) -> bool {
    let n = match n.as_bool_expr() {
        Some(b) if b.boolop == BoolExprType::NOT_EXPR && b.args.len() == 1 => b.args.nth(0),
        _ => n,
    };
    n.as_var().is_some_and(|v| v.varlevelsup == 0 && v.varno == 2 && v.varattno > 0 && v.vartype == BOOLOID)
}

struct Count<'m> {
    query: &'m Query<'m>,
    arg: Option<Node<'m>>,
    correlation: Node<'m>,
    key: i16,
    id: i16,
    offset: i64,
    comparison: u32,
}

fn recognize<'m>(n: Node<'m>, ordered: bool) -> Option<Count<'m>> {
    let op = n.as_op_expr()?;
    if n.node_tag() != NodeTag::T_OpExpr || op.args.len() != 2 { return None }
    let c = op.args.nth(1).as_const().filter(|c| !c.constisnull)?;
    let offset = match (op.opno, c.consttype) {
        (413, INT8OID) => c.constvalue.as_i64(),
        (419, INT4OID) => i64::from(c.constvalue.as_i32()),
        _ => return None,
    };
    if !(1..=256).contains(&offset) { return None }
    let sl = op.args.nth(0).as_sub_link()?;
    if sl.subLinkType != SubLinkType::EXPR_SUBLINK || sl.testexpr.is_some() || sl.subLinkId != 0 { return None }
    let q = sl.subselect.as_query()?;
    if !q.hasAggs || q.hasSubLinks || q.targetList.len() != 1 || q.limitCount.is_some()
        || q.limitOffset.is_some() || !q.sortClause.is_nil() || q.rtable.len() != (if ordered { 1 } else { 3 })
        || q.rteperminfos.len() != (if ordered { 1 } else { 2 }) || !simple(q)
    {
        return None;
    }
    let a = q.targetList.nth(0).as_target_entry()?.expr.as_aggref()?;
    if a.agglevelsup != 0 || a.aggfilter.is_some() || !a.aggorder.is_nil() || !a.aggdistinct.is_nil()
        || !a.aggdirectargs.is_nil() || a.aggtype != INT8OID { return None }
    let arg = match (a.aggfnoid, a.aggstar, a.args.len()) {
        (COUNT_STAR, true, 0) => None,
        (COUNT_ANY, false, 1) => {
            let x = a.args.nth(0).as_target_entry()?.expr;
            col(x, 1, 0)?;
            Some(x)
        }
        _ => return None,
    };
    let f = q.jointree.filter(|f| f.fromlist.len() == 1)?;
    if ordered {
        if f.fromlist.nth(0).as_range_tbl_ref()?.rtindex != 1 { return None; }
        let correlation = filtered::binding(f.quals?)?;
        let (key, id) = equality(correlation, 1, 1)?;
        return Some(Count { query: q, arg, correlation, key, id, offset, comparison: op.opno });
    }
    let join = f.fromlist.nth(0).as_join_expr()?;
    if !matches!(join.jointype, JoinType::JOIN_INNER | JoinType::JOIN_LEFT)
        || join.larg.as_range_tbl_ref()?.rtindex != 1 || join.rarg.as_range_tbl_ref()?.rtindex != 2
        || q.rtable.nth(2).as_range_tbl_entry()?.rtekind != RTEKind::RTE_JOIN
    {
        return None;
    }
    let (_, id) = equality(join.quals?, 2, 0)?;
    let cond = f.quals?.as_bool_expr().filter(|b| b.boolop == BoolExprType::AND_EXPR && b.args.len() == 2)?;
    let (x, y) = (cond.args.nth(0), cond.args.nth(1));
    let correlation = if flag(x) { y } else if flag(y) { x } else { return None };
    let (key, _) = equality(correlation, 1, 1)?;
    Some(Count { query: q, arg, correlation, key, id, offset, comparison: op.opno })
}

fn indexed(run: &PlannerRun<'_>, r: &RangeTblEntry<'_>, att: i16, primary: bool) -> PgResult<Option<u32>> {
    for &oid in relcache_seams::relation_get_index_list::call(run.mcx, r.relid)?.iter() {
        let idx = indexam::index_open(run.mcx, oid, r.rellockmode)?;
        let fits = idx.rd_rel.relam == BTREE_AM_OID && idx.rd_opfamily.first() == Some(&INTEGER_OPS)
            && idx.rd_index.as_ref().is_some_and(|i| {
                i.indisvalid && i.indisready && !i.indcheckxmin && !i.has_indpred
                    && i.indkey.first() == Some(&att)
                    && (!primary || (i.indisprimary && i.indisunique && i.indimmediate && i.indnkeyatts == 1))
            });
        indexam::index_close(idx, NoLock)?;
        if fits { return Ok(Some(oid)) }
    }
    Ok(None)
}

fn viable(run: &mut PlannerRun<'_>, count: &Count<'_>, owner: &RangeTblEntry<'_>) -> PgResult<bool> {
    let q = count.query;
    let mut rows = 0.0;
    for i in 0..q.rteperminfos.len() {
        let Some(r) = q.rtable.nth(i).as_range_tbl_entry() else { return Ok(false) };
        if r.rtekind != RTEKind::RTE_RELATION || r.perminfoindex as usize != i + 1 { return Ok(false) }
        let Some(info) = q.rteperminfos.nth(i).as_rte_permission_info() else { return Ok(false) };
        let user = miscinit_seams::get_user_id::call();
        if info.checkAsUser != 0 || crate::syscache_memo::class_aclmask(run, r.relid, user, adt_acl::ACL_SELECT, false)? == 0 {
            return Ok(false);
        }
        let rel = table::table_open(run.mcx, r.relid, NoLock)?;
        // A bare Var may still expand to a throwing expression later.
        let ok = rel.rd_rel.relhasindex && !rel.rd_rel.relhassubclass && !rel.rd_rel.relrowsecurity
            && (q.rtable.len() != 1 || rel.rd_rel.relam == 2)
            && !rel.rd_att.constr.as_deref().is_some_and(|c| c.has_generated_virtual);
        if i == 0 { rows = f64::from(rel.rd_rel.reltuples) }
        table::table_close(rel, NoLock)?;
        if !ok { return Ok(false) }
    }
    let fact = q.rtable.nth(0).as_range_tbl_entry().unwrap();
    if q.rtable.len() == 1 {
        return filtered::viable(run, count, owner, fact, rows);
    }
    let dim = q.rtable.nth(1).as_range_tbl_entry().unwrap();
    // Avoid paying for a second walk where almost every key would pass.
    let Some(stats) = crate::selfuncs::get_att_stats(run, fact.relid, count.key, false)? else { return Ok(false) };
    let d = f64::from(stats.stadistinct);
    let distinct = if d < 0.0 { -d * rows } else { d };
    if !(rows > 0.0 && distinct > 0.0 && rows / distinct <= count.offset as f64)
        || indexed(run, fact, count.key, false)?.is_none() {
        return Ok(false);
    }
    let Some(index) = indexed(run, dim, count.id, true)? else { return Ok(false) };
    let agg = if count.arg.is_some() { COUNT_ANY } else { COUNT_STAR };
    if !super::public_builtins(run, &[agg, lsyscache::get_opcode(count.comparison)?])? { return Ok(false) }
    // The uniqueness proof is required even if the second probe chooses
    // a sequential scan. Invalidate the cached plan when the PK goes away.
    run.glob.relation_oids.lappend(run.mcx, index)?;
    Ok(true)
}

fn exists<'m>(m: Mcx<'m>, c: &Count<'m>, upper: bool) -> PgResult<Node<'m>> {
    let mut q = super::query_cells_copy(m, c.query)?;
    let f = q.jointree.expect("count join");
    let (fromlist, quals) = if upper {
        q.rtable = NodeList::make1(m, c.query.rtable.nth(0))?;
        q.rteperminfos = NodeList::make1(m, c.query.rteperminfos.nth(0))?;
        let source = f.fromlist.nth(0);
        let fact = source.as_join_expr().map_or(source, |join| join.larg);
        (NodeList::make1(m, fact)?, Some(c.correlation))
    } else {
        let mut quals = f.quals;
        if let Some(x) = c.arg {
            let nn = Node::mk(m, NullTest { arg: Some(x), nulltesttype: NullTestType::IS_NOT_NULL, argisrow: false, location: -1 })?;
            quals = Some(clauses::make_andclause(m, NodeList::make2(m, quals.unwrap(), nn)?)?);
        }
        (f.fromlist.clone_in(m)?, quals)
    };
    q.jointree = Some(mcx::alloc_leak_in(m, FromExpr { fromlist, quals })?);
    q.hasAggs = false;
    let int8 = |x| Node::mk_const(m, INT8OID, -1, 0, 8, datum::Datum::from_i64(x), false, true);
    q.targetList = NodeList::make1(m, Node::mk_target_entry(m, int8(1)?, 1, None, false)?)?;
    q.limitCount = Some(int8(1)?);
    q.limitOffset = Some(int8(c.offset)?);
    Node::mk(m, SubLink { subLinkType: SubLinkType::EXISTS_SUBLINK, subLinkId: 0, testexpr: None,
        operName: NodeList::nil(), subselect: Node::mk(m, q)?, location: -1 })
}

pub(crate) fn page(run: &PlannerRun<'_>, outer: &Query<'_>) -> bool {
    run.root.query_level == 1 && outer.limitCount.is_some() && !outer.hasAggs
        && ((outer.sortClause.is_nil() && outer.rtable.len() == 1) || outer.sortClause.len() == 1)
        && costsize::gucs::enable_indexscan()
        && costsize::gucs::enable_indexonlyscan()
}

// Do not substitute a stopping probe whose inner has to rebuild a hash
// or sort on each call. In particular a bitmap-fed hash below LIMIT is
// not a reopenable SubPlan (D1018).
pub(super) fn lookup(run: &PlannerRun<'_>, path: types_pathnodes::PathId, sub: &Query<'_>) -> bool {
    use types_pathnodes::{JOIN_INNER, PathNode};
    let root = &run.root;
    let strip = |mut id| {
        while let PathNode::ProjectionPath(p) = root.path(id) {
            id = p.subpath?;
        }
        Some(id)
    };
    let Some(PathNode::LimitPath(limit)) = strip(path).map(|id| root.path(id)) else { return false };
    let input = limit.subpath.and_then(strip).map(|id| root.path(id));
    if sub.rtable.len() == 1 {
        let Some(PathNode::IndexPath(i)) = input else { return false };
        let ceiling = sub.jointree.and_then(|f| f.quals).is_some_and(|q| q.as_op_expr().is_some());
        return i.path.disabled_nodes == 0 && i.indexclauses.len() == 1
            && (!ceiling || i.path.pathtype == crate::pathnode::tag16(NodeTag::T_IndexOnlyScan));
    }
    let Some(PathNode::NestPath(n)) = input else { return false };
    let indexed = |path: Option<types_pathnodes::PathId>| {
        matches!(path.and_then(strip).map(|id| root.path(id)), Some(PathNode::IndexPath(_)))
    };
    n.jpath.jointype == JOIN_INNER && n.jpath.path.disabled_nodes == 0
        && indexed(n.jpath.outerjoinpath) && indexed(n.jpath.innerjoinpath)
}

pub(crate) fn rewrite<'m>(
    run: &mut PlannerRun<'m>,
    outer: &Query<'m>,
    filter: Node<'m>,
) -> PgResult<Option<Node<'m>>> {
    let m = run.mcx;
    let ordered = !outer.sortClause.is_nil();
    let conjunction = filter.as_bool_expr().filter(|b| b.boolop == BoolExprType::AND_EXPR);
    let (index, count) = if let Some(and) = conjunction {
        let mut candidates = and.args.iter().enumerate().filter_map(|(i, n)| Some((i, recognize(n, ordered)?)));
        let Some(one) = candidates.next() else { return Ok(None) };
        if candidates.next().is_some() { return Ok(None) }
        for (i, sibling) in and.args.iter().enumerate() {
            if i != one.0 && (clauses::contain_volatile_functions(sibling)?
                || (!crate::decorrelate::eager_safe(sibling)? && !(ordered && filtered::date_test(sibling)?))) {
                return Ok(None);
            }
        }
        one
    } else if let Some(count) = recognize(filter, ordered) {
        (0, count)
    } else {
        return Ok(None);
    };
    // Check the full range table and target expressions only when
    // there is a count that could use the stopping probes.
    if !simple(outer) || (ordered && !filtered::page(outer)) { return Ok(None); }
    let Some(owner) = outer.rtable.iter().next().and_then(|n| n.as_range_tbl_entry()) else { return Ok(None) };
    if owner.rtekind != RTEKind::RTE_RELATION { return Ok(None) }
    let rel = table::table_open(run.mcx, owner.relid, NoLock)?;
    let guarded = rel.rd_rel.relrowsecurity || rel.rd_att.constr.as_deref().is_some_and(|c| c.has_generated_virtual);
    table::table_close(rel, NoLock)?;
    if guarded || !run.root.plan_params.is_empty() { return Ok(None) }

    // Before create_plan this simple query can only allocate a parameter
    // and record dependencies. Restore those on rejection as well as the
    // parent planner state restored by pop_root_discard.
    let indexed_probe = |run: &mut PlannerRun<'m>, upper: bool| -> PgResult<Option<Node<'m>>> {
        let params = run.glob.param_exec_types.len();
        let deps = run.glob.inval_items.len();
        let relations = run.glob.relation_oids.len();
        let transient = run.glob.transient_plan;
        if !upper && !viable(run, &count, owner)? { return Ok(None); }
        let sub = exists(m, &count, upper)?;
        let probe = super::make_subplan_inner(run, sub.as_sub_link().unwrap(), None, false, true)?;
        if probe.is_none() {
            run.glob.param_exec_types.truncate(params);
            run.glob.inval_items.truncate(deps);
            run.glob.relation_oids.truncate(relations);
            run.glob.transient_plan = transient;
        }
        Ok(probe)
    };
    let Some(exact) = indexed_probe(run, false)? else { return Ok(None); };
    let upper = if ordered {
        // Keep the exact stopping probe if the ceiling cannot be index-only.
        indexed_probe(run, true)?
    } else {
        let sub = exists(m, &count, true)?;
        Some(super::make_subplan(run, sub.as_sub_link().unwrap(), None, false)?)
    };
    let case = if let Some(upper) = upper {
        let when = Node::mk(m, CaseWhen { expr: Some(upper), result: Some(exact), location: -1 })?;
        Node::mk(m, CaseExpr { casetype: BOOLOID, casecollid: 0, arg: None,
            args: NodeList::make1(m, when)?, defresult: Some(clauses::make_bool_const(m, false, false)?), location: -1 })?
    } else {
        exact
    };
    let Some(and) = conjunction else { return Ok(Some(case)) };
    let mut out = NodeList::nil();
    for (i, n) in and.args.iter().enumerate() {
        out.lappend(m, if i == index { case } else { n })?;
    }
    Ok(Some(clauses::make_andclause(m, out)?))
}
