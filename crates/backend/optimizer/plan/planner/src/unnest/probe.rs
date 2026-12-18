//! A selective left input can probe the grouping key instead of aggregating
//! every key first. Keep GROUP BY and ON intact, including null extension
//! for an absent count group. Compare against the original plan only if
//! both plans feed each aggregate from the same ordered index.

use super::*;
use crate::run::PlannerRun;
use types_core::{BTREE_AM_OID, INT2OID, INT4OID, INT8OID, TEXTOID};
use types_pathnodes::{AGG_SORTED, JOIN_LEFT, PathId, PathNode};

const STRING_AGG_TEXT: Oid = 3538;
const ARRAY_AGG_ELEMENT: Oid = 2335;

#[derive(Clone, Copy)]
pub(crate) struct Probe {
    outer: i32,
    grouped: i32,
    att: i16,
}

fn spine(mut n: Node<'_>) -> Option<i32> {
    while let Some(j) = n.as_join_expr() {
        if j.jointype != JoinType::JOIN_LEFT || j.alias.is_some() || j.isNatural
            || !j.usingClause.is_nil() || j.join_using_alias.is_some() || j.rarg.as_range_tbl_ref().is_none()
        {
            return None;
        }
        n = j.larg;
    }
    Some(n.as_range_tbl_ref()?.rtindex)
}

fn simple(q: &Query<'_>) -> bool {
    q.commandType == CmdType::CMD_SELECT && !q.hasRowSecurity && !q.hasTargetSRFs
        && !q.hasWindowFuncs && !q.hasForUpdate && !q.hasModifyingCTE && !q.hasRecursive
        && q.rowMarks.is_nil() && q.cteList.is_nil() && q.setOperations.is_none()
        && q.distinctClause.is_nil() && q.groupingSets.is_nil() && q.havingQual.is_none()
        && q.jointree.is_some_and(|j| j.fromlist.len() == 1)
}

fn aggregate(mcx: Mcx<'_>, expr: Node<'_>, contained: bool) -> PgResult<bool> {
    let Some(a) = expr.as_aggref() else { return Ok(false) };
    if a.agglevelsup != 0 || !a.aggdirectargs.is_nil() || !a.aggorder.is_nil()
        || !a.aggdistinct.is_nil() || a.aggfilter.is_some()
    {
        return Ok(false);
    }
    if a.aggfnoid == STRING_AGG_TEXT {
        // Strict mode does not move a potentially oversized text expression.
        return Ok(contained && a.aggtype == TEXTOID && a.inputcollid != 0
            && lsyscache::get_collation_isdeterministic(a.inputcollid)?
            && a.args.iter().all(|n| n.as_target_entry().is_some_and(|te| crate::allpaths::safe_text(te.expr))));
    }
    if !a.args.iter().all(|n| n.as_target_entry().and_then(|te| te.expr.as_var())
        .is_some_and(|v| v.varlevelsup == 0 && v.varattno > 0 && matches!(v.vartype, INT2OID | INT4OID | INT8OID)))
    {
        return Ok(false);
    }
    if a.aggfnoid == ARRAY_AGG_ELEMENT {
        // The ordinary path and the probe must visit the same TIDs in
        // the same order, including null-extended and duplicate elements.
        return Ok(contained && a.args.len() == 1 && a.inputcollid == 0);
    }
    Ok(decorrelate::agg_admits(mcx, a)?.is_some()
        && lsyscache::get_func_name(mcx, a.aggfnoid)?.is_some_and(|n| matches!(n.as_str(), "count" | "min" | "max")))
}

fn key<'m>(sub: &Query<'m>, col: i16, op: &OpExpr<'_>) -> Option<Node<'m>> {
    if !simple(sub) || !sub.hasAggs || sub.hasSubLinks || !sub.sortClause.is_nil()
        || sub.limitOffset.is_some() || sub.limitCount.is_some() || sub.groupClause.len() != 1
        || sub.rtable.iter().any(|n| {
            let r = n.as_range_tbl_entry().expect("rtable cell");
            match r.rtekind {
                RTEKind::RTE_JOIN | RTEKind::RTE_GROUP => false,
                RTEKind::RTE_RELATION => r.relkind != b'r' || r.lateral || r.perminfoindex == 0
                    || r.tablesample.is_some() || !r.securityQuals.is_nil() || r.security_barrier,
                _ => true,
            }
        })
    {
        return None;
    }
    let jt = sub.jointree?;
    let base = spine(jt.fromlist.nth(0))?;
    let group = sub.groupClause.nth(0).as_sort_group_clause()?;
    let te = sub.targetList.iter().find_map(|n| n.as_target_entry().filter(|te| te.resno == col))?;
    if jt.quals.is_some() || group.eqop != op.opno || te.resjunk || group.tleSortGroupRef != te.ressortgroupref {
        return None;
    }
    let v = te.expr.as_var()?;
    let rte = sub.rtable.nth((v.varno - 1) as usize).as_range_tbl_entry()?;
    let raw = match rte.rtekind {
        RTEKind::RTE_GROUP if v.varattno == 1 && rte.groupexprs.len() == 1 => rte.groupexprs.nth(0),
        RTEKind::RTE_RELATION => te.expr,
        _ => return None,
    };
    let k = raw.as_var()?;
    (k.varno == base && k.varlevelsup == 0 && k.varattno > 0 && k.varnullingrels.is_empty()).then_some(raw)
}

type Choice<'m> = (Option<&'m mut Query<'m>>, Option<Probe>);

pub(crate) fn offer<'m>(mcx: Mcx<'m>, q: &Query<'m>, previous: Option<&'m mut Query<'m>>) -> PgResult<Choice<'m>> {
    if previous.is_some() || q.rtable.len() < 3 || q.hasAggs || !q.groupClause.is_nil()
        || !simple(q) || q.jointree.is_none_or(|jt| jt.quals.is_none())
    {
        return Ok((previous, None));
    }
    let contained = match guc_tables::backing::pgrust_gravity_unnest() {
        guc_tables::consts::GRAVITY_UNNEST_STRICT => false,
        guc_tables::consts::GRAVITY_UNNEST_CONTAINED => true,
        _ => return Ok((None, None)),
    };
    let mut n = q.jointree.expect("from").fromlist.nth(0);
    let Some(outer) = spine(n) else { return Ok((None, None)) };
    let base = q.rtable.nth(outer as usize - 1).as_range_tbl_entry().expect("table");
    if base.rtekind != RTEKind::RTE_RELATION || base.relkind != b'r' || base.tablesample.is_some()
        || base.security_barrier || !base.securityQuals.is_nil()
    {
        return Ok((None, None));
    }
    while let Some(j) = n.as_join_expr() {
        n = j.larg;
        let grouped = j.rarg.as_range_tbl_ref().expect("spine").rtindex;
        let rte = q.rtable.nth(grouped as usize - 1).as_range_tbl_entry().expect("grouped input");
        let Some(sub) = rte.subquery.filter(|s| s.hasAggs && !s.groupClause.is_nil()) else { continue };
        let Some(op) = j.quals.filter(|n| n.node_tag() == NodeTag::T_OpExpr).and_then(|n| n.as_op_expr()) else { continue };
        if rte.rtekind != RTEKind::RTE_SUBQUERY || rte.security_barrier || !rte.securityQuals.is_nil()
            || op.args.len() != 2 || op.inputcollid != 0 || op.opresulttype != BOOLOID || op.opretset
        {
            continue;
        }
        let (Some(x), Some(y)) = (op.args.nth(0).as_var(), op.args.nth(1).as_var()) else { continue };
        let (g, o) = if x.varno == grouped { (x, y) } else { (y, x) };
        if g.varno != grouped || o.varno != outer || g.varattno <= 0 || o.varattno <= 0
            || g.varlevelsup != 0 || o.varlevelsup != 0 || !g.varnullingrels.is_empty() || !o.varnullingrels.is_empty()
            || g.vartype != o.vartype || !matches!((op.opno, g.vartype), (94, INT2OID) | (96, INT4OID) | (410, INT8OID))
        {
            continue;
        }
        let Some(raw) = key(sub, g.varattno, op) else { continue };
        let k = raw.as_var().expect("group key");
        if k.vartype != g.vartype || !level_below_safe(sub)? {
            continue;
        }
        for target in sub.targetList.iter() {
            let te = target.as_target_entry().expect("target");
            if te.resno != g.varattno && (te.resjunk || !aggregate(mcx, te.expr, contained)?) {
                return Ok((None, None));
            }
        }
        let sub_node = Node::mk(mcx, crate::subselect::query_cells_copy(mcx, sub)?)?;
        if vars::contain_vars_of_level(sub_node, 1)? || clauses::contain_volatile_functions(sub_node)?
            || clauses::contain_volatile_functions(Node::mk(mcx, crate::subselect::query_cells_copy(mcx, q)?)?)?
        {
            return Ok((None, None));
        }
        let binding = Node::mk_var(mcx, outer, o.varattno, o.vartype, o.vartypmod, o.varcollid, 1)?;
        let test = Node::mk(mcx, OpExpr { args: NodeList::make2(mcx, raw, binding)?, ..*op })?;
        let mut inner = crate::subselect::query_cells_copy(mcx, sub)?;
        let fromlist = sub.jointree.expect("group from").fromlist.clone_in(mcx)?;
        inner.jointree = Some(mcx::alloc_leak_in(mcx, FromExpr { fromlist, quals: Some(test) })?);
        let new_sub = mcx::alloc_leak_in(mcx, inner)?;
        let mut out = crate::subselect::query_cells_copy(mcx, q)?;
        let copy = crate::prepjointree::rte_copy_with_perminfoindex(mcx, rte, rte.perminfoindex)?;
        // SAFETY: the copy has not entered the query's range table yet.
        unsafe { copy.with_mut::<RangeTblEntry, _>(|r| { r.subquery = Some(new_sub); r.lateral = true; }) };
        out.rtable.as_mut_slice()[grouped as usize - 1] = copy;
        let alt = mcx::leak_in(mcx::alloc_in(mcx, copyfuncs::copy_query(mcx, &out)?)?);
        return Ok((Some(alt), Some(Probe { outer, grouped, att: k.varattno })));
    }
    Ok((None, None))
}

impl Probe {
    /// Follow the selected join input, excluding partial and parallel
    /// paths. A discarded candidate in a relation's pathlist proves no
    /// ordering for the path that will actually reach the executor.
    pub(crate) fn order(self, run: &PlannerRun<'_>, mut id: PathId, original: bool) -> Option<(Oid, i32)> {
        let parent = &run.root;
        let (root, child) = loop {
            let node = parent.path(id);
            if node.base().parallel_aware || node.base().parallel_workers != 0 {
                return None;
            }
            let side = |join: &types_pathnodes::JoinPath<'_>| {
                let left = join.outerjoinpath?;
                let rel = parent.rel(parent.path(left).base().parent);
                if crate::relnode::relids_is_member(self.grouped, &rel.relids) { Some(left) } else { join.innerjoinpath }
            };
            id = match node {
                PathNode::LimitPath(p) => p.subpath?,
                PathNode::ProjectionPath(p) => p.subpath?,
                PathNode::SortPath(p) => p.subpath?,
                PathNode::IncrementalSortPath(p) => p.spath.subpath?,
                PathNode::MaterialPath(p) => p.subpath?,
                PathNode::MemoizePath(p) => p.subpath?,
                PathNode::NestPath(j) => side(&j.jpath)?,
                PathNode::HashPath(j) => side(&j.jpath)?,
                PathNode::MergePath(j) => side(&j.jpath)?,
                PathNode::SubqueryScanPath(p) => {
                    let rel = parent.rel(p.path.parent);
                    if rel.relid as i32 != self.grouped {
                        return None;
                    }
                    break (&run.rel_subroots[rel.subroot_idx?].root, p.subroot_subpath?);
                }
                _ => return None,
            };
        };
        if original {
            // Do not plan the query twice for a broad input. Ordinary
            // fractional path costing still decides among admitted plans.
            let outer = parent.simple_rel_array.get(self.outer as usize).copied().flatten()?;
            let groups = root.path(child).base().rows;
            if groups < 128.0 || parent.rel(outer).rows * 4.0 >= groups {
                return None;
            }
        }
        let mut input = child;
        let mut grouped = false;
        loop {
            let node = root.path(input);
            if node.base().parallel_aware || node.base().parallel_workers != 0 {
                return None;
            }
            input = match node {
                PathNode::ProjectionPath(p) => p.subpath?,
                PathNode::AggPath(a) if !grouped && a.aggstrategy == AGG_SORTED => {
                    grouped = true;
                    a.subpath?
                }
                PathNode::NestPath(j) if grouped && j.jpath.inner_unique && j.jpath.jointype == JOIN_LEFT => {
                    j.jpath.outerjoinpath?
                }
                PathNode::IndexPath(i) if grouped => {
                    let index = i.indexinfo?;
                    let keyed = match i.indexclauses.as_slice() {
                        [] => false,
                        [clause] if clause.indexcol == 0 && !clause.lossy => true,
                        _ => return None,
                    };
                    if keyed == original || index.relam != BTREE_AM_OID || index.indexkeys.first() != Some(&(self.att as i32))
                        || !i.indexorderbys.is_empty() || !index.indpred.is_empty() || !index.indexprs.is_empty()
                    {
                        return None;
                    }
                    return Some((index.indexoid, i.indexscandir));
                }
                _ => return None,
            };
        }
    }
}
