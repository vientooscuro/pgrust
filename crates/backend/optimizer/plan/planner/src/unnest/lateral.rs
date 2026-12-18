//! Cost a single grouped pass beside repeated plain-aggregate probes on
//! the right of a LEFT JOIN LATERAL ... ON true. Keep the existing join
//! and its nulling relids. AggLift supplies zero for a missing count group.

use super::*;
use types_core::{DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use types_rel::NoLock;

fn plain(r: &RangeTblEntry<'_>) -> bool {
    r.rtekind == RTEKind::RTE_RELATION && r.relkind == b'r' && r.perminfoindex > 0
        && !r.lateral && r.tablesample.is_none() && !r.security_barrier && r.securityQuals.is_nil()
}

// A few probes into a large index are cheaper than grouping every key.
// Require measured coverage as well as the regular planner cost comparison.
fn cardinality(mcx: Mcx<'_>, rte: &RangeTblEntry<'_>, att: i16) -> PgResult<Option<(f64, f64)>> {
    let rel = table::table_open(mcx, rte.relid, NoLock)?;
    let (rows, children) = (rel.rd_rel.reltuples as f64, rel.rd_rel.relhassubclass);
    table::table_close(rel, NoLock)?;
    if rows <= 0.0 || children {
        return Ok(None);
    }
    let Some(s) = syscache_seams::lookup_pg_statistic_shape::call(rte.relid, att, false)? else {
        return Ok(None);
    };
    let n = s.stadistinct as f64;
    let distinct = if n < 0.0 { -n * rows } else { n };
    Ok((distinct > 0.0).then_some((rows, distinct.min(rows))))
}

// Only the leftmost join can bind the inner aggregate. Later joins may
// multiply rows but never filter this input or refer to the lifted values.
fn candidate<'m>(q: &Query<'m>) -> PgResult<Option<(&'m JoinExpr<'m>, i32, i32)>> {
    let Some(jt) = q.jointree else { return Ok(None) };
    if jt.quals.is_some() || jt.fromlist.len() != 1 {
        return Ok(None);
    }
    let mut n = jt.fromlist.nth(0);
    while let Some(j) = n.as_join_expr() {
        if j.jointype != JoinType::JOIN_LEFT || j.alias.is_some() || j.isNatural
            || !j.usingClause.is_nil() || j.join_using_alias.is_some() || j.rtindex <= 0
        {
            return Ok(None);
        }
        let Some(r) = j.rarg.as_range_tbl_ref() else { return Ok(None) };
        if let Some(l) = j.larg.as_range_tbl_ref() {
            let Some(c) = j.quals.and_then(Node::as_const) else { return Ok(None) };
            if c.consttype != BOOLOID || c.constisnull || !c.constvalue.as_bool() {
                return Ok(None);
            }
            return Ok(Some((j, l.rtindex, r.rtindex)));
        }
        n = j.larg;
    }
    Ok(None)
}

fn join_on<'m>(mcx: Mcx<'m>, n: Node<'m>, idx: i32, on: Node<'m>) -> PgResult<Node<'m>> {
    let j = n.as_join_expr().expect("validated left joins");
    let (larg, quals) = if j.rtindex == idx {
        (j.larg, Some(on))
    } else {
        (join_on(mcx, j.larg, idx, on)?, j.quals)
    };
    Node::mk(mcx, JoinExpr {
        larg, quals, rarg: j.rarg, rtindex: j.rtindex, jointype: j.jointype,
        alias: None, isNatural: false, join_using_alias: None, usingClause: NodeList::nil(),
    })
}

fn project<'m>(
    mcx: Mcx<'m>, n: Node<'m>, rti: i32, outputs: &[Node<'m>], valid: &mut bool,
) -> PgResult<Option<Node<'m>>> {
    if let Some(v) = n.as_var() {
        // Whole-row references would expose the new grouping column.
        if v.varattno <= 0 || v.varlevelsup != 0 {
            *valid = false;
        } else if v.varno == rti {
            if let Some(&replacement) = outputs.get((v.varattno - 1) as usize) {
                return Ok(Some(replacement));
            }
            *valid = false;
        }
        return Ok(None);
    }
    nodes_core::expression_tree_mutator(mcx, n, &mut |c| project(mcx, c, rti, outputs, valid))
}

pub(super) fn alternative<'m>(mcx: Mcx<'m>, q: &Query<'m>) -> PgResult<Option<&'m mut Query<'m>>> {
    if q.rtable.len() < 3 || q.commandType != CmdType::CMD_SELECT || q.hasRowSecurity || q.hasAggs || q.hasTargetSRFs
        || q.hasWindowFuncs || q.hasForUpdate || q.hasGroupRTE || q.setOperations.is_some()
        || !q.cteList.is_nil() || !q.rowMarks.is_nil() || !q.distinctClause.is_nil()
        || !q.groupClause.is_nil() || !q.groupingSets.is_nil() || q.havingQual.is_some()
        || !q.rtable.iter().any(|n| n.as_range_tbl_entry().is_some_and(|r| r.lateral))
    {
        return Ok(None);
    }
    let Some((j, left, right)) = candidate(q)? else { return Ok(None) };
    let outer = q.rtable.nth(left as usize - 1).as_range_tbl_entry().expect("outer rte");
    let lateral = q.rtable.nth(right as usize - 1).as_range_tbl_entry().expect("lateral rte");
    if lateral.rtekind != RTEKind::RTE_SUBQUERY || !lateral.lateral || lateral.security_barrier
        || !lateral.securityQuals.is_nil() || !plain(outer)
        || q.rtable.iter().enumerate().any(|(i, n)| {
            let r = n.as_range_tbl_entry().expect("rtable cell");
            i + 1 != right as usize && r.rtekind != RTEKind::RTE_JOIN && !plain(r)
        })
    {
        return Ok(None);
    }
    let Some(sub) = lateral.subquery else { return Ok(None) };
    if !static_aggregate(sub) || sub.hasRowSecurity || !sub.distinctClause.is_nil() || !sub.sortClause.is_nil()
        || sub.rtable.len() != 1 || !(1..=8).contains(&sub.targetList.len())
    {
        return Ok(None);
    }
    let inner = sub.rtable.nth(0).as_range_tbl_entry().expect("inner rte");
    let jt = sub.jointree.expect("aggregate from");
    if !plain(inner) || jt.fromlist.len() != 1 || jt.fromlist.nth(0).as_range_tbl_ref().is_none() {
        return Ok(None);
    }
    let Some(c) = jt.quals.filter(|x| x.node_tag() == NodeTag::T_OpExpr) else { return Ok(None) };
    let Some((key, binding, op, key_left)) = decorrelate::correlation_key(c)? else { return Ok(None) };
    let (Some(k), Some(b)) = (key.as_var(), binding.as_var()) else { return Ok(None) };
    if k.varno != 1 || k.varlevelsup != 0 || b.varno != left || b.varlevelsup != 1
        || k.varattno <= 0 || b.varattno <= 0 || !k.varnullingrels.is_empty() || !b.varnullingrels.is_empty()
        || k.vartype != b.vartype || !matches!(k.vartype, INT2OID | INT4OID | INT8OID | TEXTOID)
        || k.varcollid != b.varcollid || op.inputcollid != k.varcollid
        || (k.varcollid != 0 && !lsyscache::get_collation_isdeterministic(k.varcollid)?)
    {
        return Ok(None);
    }
    let Some(group) = sort_group(mcx, k.vartype, 1)? else { return Ok(None) };
    if group.as_sort_group_clause().expect("group").eqop != op.opno {
        return Ok(None);
    }
    let from = q.jointree.expect("outer from").fromlist.nth(0);
    if decorrelate::names_rte(from, right, 0)?
        || clauses::contain_volatile_functions(Node::mk(mcx, crate::subselect::query_cells_copy(mcx, q)?)?)?
    {
        return Ok(None);
    }
    let Some((_, keys)) = cardinality(mcx, outer, b.varattno)? else { return Ok(None) };
    if keys < 16.0 {
        return Ok(None);
    }
    let Some((rows, groups)) = cardinality(mcx, inner, k.varattno)? else { return Ok(None) };
    if rows < 1024.0 || keys * 2.0 < groups {
        return Ok(None);
    }

    let mut nulling = Bitmapset::empty();
    nulling.add_member(mcx, j.rtindex)?;
    let mut lift = AggLift {
        mcx, sub_rti: right, nkeys: 0, next: 0, tlist: NodeList::nil(), colnames: NodeList::nil(), nulling,
    };
    let mut outputs = Vec::new();
    for n in sub.targetList.iter() {
        let te = n.as_target_entry().expect("aggregate target");
        let Some(agg) = te.expr.as_aggref() else { return Ok(None) };
        if te.resjunk || te.resno as usize != outputs.len() + 1 || agg.aggfilter.is_some()
            || !agg.aggorder.is_nil() || !agg.aggdistinct.is_nil() || decorrelate::agg_admits(mcx, agg)?.is_none()
        {
            return Ok(None);
        }
        let Some(name) = lsyscache::get_func_name(mcx, agg.aggfnoid)? else { return Ok(None) };
        if !matches!(name.as_str(), "count" | "min" | "max") {
            return Ok(None);
        }
        for a in agg.args.iter() {
            let Some(v) = a.as_target_entry().expect("aggregate argument").expr.as_var() else { return Ok(None) };
            if v.varlevelsup != 0 || v.varno != 1 || v.varattno <= 0
                || !matches!(v.vartype, INT2OID | INT4OID | INT8OID | TEXTOID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
            {
                return Ok(None);
            }
        }
        outputs.push(lift.mutate(te.expr)?.expect("lifted aggregate"));
    }
    let mut out = crate::subselect::query_cells_copy(mcx, q)?;
    let mut ordered = false;
    let mut valid = true;
    for cell in out.targetList.as_mut_slice() {
        let te = cell.as_target_entry().expect("target");
        if let Some(expr) = project(mcx, te.expr, right, &outputs, &mut valid)? {
            ordered |= q.sortClause.iter().any(|s| s.as_sort_group_clause().expect("sort").tleSortGroupRef == te.ressortgroupref);
            *cell = Node::mk(mcx, TargetEntry { expr, ..*te })?;
        }
    }
    if !valid || (!ordered && (q.limitCount.is_some() || q.limitOffset.is_some())) {
        return Ok(None);
    }
    let mut grouped = crate::subselect::query_cells_copy(mcx, sub)?;
    let resno = (outputs.len() + 1) as i16;
    lift.tlist.lappend(mcx, Node::mk(mcx, TargetEntry {
        expr: key, resno, resname: Some(KEY_NAMES[0]), ressortgroupref: 1, resorigtbl: 0, resorigcol: 0, resjunk: false,
    })?)?;
    lift.colnames.lappend(mcx, Node::mk_string(mcx, KEY_NAMES[0])?)?;
    grouped.targetList = lift.tlist;
    grouped.groupClause = NodeList::make1(mcx, group)?;
    grouped.jointree = Some(mcx::alloc_leak_in(mcx, FromExpr { fromlist: jt.fromlist.clone_in(mcx)?, quals: None })?);
    let eref = mcx::alloc_leak_in(mcx, Alias { aliasname: lateral.eref.and_then(|a| a.aliasname), colnames: lift.colnames })?;
    out.rtable.as_mut_slice()[right as usize - 1] = Node::mk(mcx, RangeTblEntry {
        rtekind: RTEKind::RTE_SUBQUERY, subquery: Some(mcx::alloc_leak_in(mcx, grouped)?),
        alias: lateral.alias, eref: Some(eref), lateral: false, inFromCl: true, ..Default::default()
    })?;
    let gvar = Node::mk(mcx, Var {
        varno: right, varattno: resno, vartype: k.vartype, vartypmod: k.vartypmod, varcollid: k.varcollid,
        varnosyn: right as u32, varattnosyn: resno, ..Default::default()
    })?;
    let outer_var = ovar(mcx, &(left, b.varattno, b.vartype, b.vartypmod, b.varcollid))?;
    let args = if key_left { NodeList::make2(mcx, gvar, outer_var)? } else { NodeList::make2(mcx, outer_var, gvar)? };
    let on = Node::mk(mcx, OpExpr { args, ..*op })?;
    let fromlist = NodeList::make1(mcx, join_on(mcx, from, j.rtindex, on)?)?;
    out.jointree = Some(mcx::alloc_leak_in(mcx, FromExpr { fromlist, quals: None })?);
    Ok(Some(mcx::leak_in(mcx::alloc_in(mcx, copyfuncs::copy_query(mcx, &out)?)?)))
}
