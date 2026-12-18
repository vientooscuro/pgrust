//! For t -> a and t -> p -> b, where t and p are aliases and a and b
//! look up the same attribute, a.code = k OR b.code = k can match only
//! a row whose own lookup id or whose parent's lookup id is in the set
//! of matching ids. Derive both probes without moving the original OR
//! onto either nullable side or assuming that lookup codes are unique.

use super::*;
use types_core::TEXTOID;

fn comparison(n: Node<'_>) -> Option<(&OpExpr<'_>, &Var<'_>)> {
    let op = n.as_op_expr()?;
    if n.node_tag() != NodeTag::T_OpExpr || op.args.len() != 2 {
        return None;
    }
    let v = op.args.nth(0).as_var()?;
    let builtin = if v.vartype == TEXTOID {
        op.opno == 98 && op.inputcollid == v.varcollid && v.varcollid != 0
    } else {
        equality(n).is_some() && column(op.args.nth(0)).is_some()
    };
    (builtin && v.varlevelsup == 0 && v.varno > 0 && v.varattno > 0).then_some((op, v))
}

fn base(run: &PlannerRun<'_>, varno: i32) -> Option<RelId> {
    let rel = run.root.simple_rel_array.get(varno as usize).copied().flatten()?;
    (run.root.rel(rel).reloptkind == RELOPT_BASEREL && plain_table(run.rte(varno as usize))).then_some(rel)
}

fn fanout(run: &PlannerRun<'_>, rel: RelId, att: i16) -> PgResult<Option<f64>> {
    let input = run.root.rel(rel);
    let oid = run.rte(input.relid as usize).relid;
    let Some(s) = syscache_seams::lookup_pg_statistic_shape::call(oid, att, false)? else { return Ok(None) };
    let nd = s.stadistinct as f64;
    let nd = if nd < 0.0 { -nd * input.tuples } else { nd };
    Ok((nd > 0.0).then(|| (input.tuples * (1.0 - s.stanullfrac as f64) / nd).max(1.0)))
}

pub(in crate::orclauses) fn infer<'a>(
    run: &mut PlannerRun<'a>,
    rid: RinfoId,
    rel: RelId,
) -> PgResult<Option<(RelId, Node<'a>)>> {
    let clause = *run.root.expr_node(run.root.rinfo(rid).clause);
    let args = &clause.as_bool_expr().expect("OR clause").args;
    if args.len() != 2 {
        return Ok(None);
    }
    let Some((eq, a)) = comparison(args.nth(0)) else { return Ok(None) };
    // The clause occurs in both joininfo lists. Process it just once.
    if a.varno != run.root.rel(rel).relid as i32 || !eligible(run, rid) {
        return Ok(None);
    }
    let Some((other, b)) = comparison(args.nth(1)) else { return Ok(None) };
    let key = eq.args.nth(1);
    if a.varno == b.varno || a.varattno != b.varattno || eq.opno != other.opno
        || !safe_key(run, key) || !types_nodes::equal(key, other.args.nth(1))
        || a.varcollid != b.varcollid
        || (a.varcollid != 0 && !lsyscache::get_collation_isdeterministic(a.varcollid)?)
    {
        return Ok(None);
    }
    let Some(jt) = run.parse().jointree else { return Ok(None) };
    if jt.fromlist.len() != 1 || !jt.quals.and_then(Node::as_list).is_some_and(|l| l.iter().any(|x| x.ptr_eq(clause))) {
        return Ok(None);
    }
    let tree = jt.fromlist.nth(0);
    let Some((afk, aid, direct)) = foreign_key(tree, a.varno) else { return Ok(None) };
    let Some((bfk, bid, indirect)) = foreign_key(tree, b.varno) else { return Ok(None) };
    let x = afk.as_var().unwrap();
    let y = bfk.as_var().unwrap();
    let id = aid.as_var().unwrap();
    if x.varno == y.varno || x.varattno != y.varattno || id.varattno != bid.as_var().unwrap().varattno
        || direct.opno != indirect.opno
    {
        return Ok(None);
    }
    let (fk, parent, (parent_fk, parent_id, join)) = match link(tree, x.varno, y.varno) {
        Some(edge) => (afk, y, edge),
        None => match link(tree, y.varno, x.varno) {
            Some(edge) => (bfk, x, edge),
            None => return Ok(None),
        },
    };
    let f = fk.as_var().unwrap();
    if !f.varnullingrels.is_empty() {
        return Ok(None);
    }
    let (Some(driver), Some(p), Some(c), Some(_)) = (
        base(run, f.varno), base(run, parent.varno), base(run, a.varno), base(run, b.varno),
    ) else { return Ok(None) };
    let rhs = run.rte(a.varno as usize);
    let parents = run.rte(parent.varno as usize);
    let ptr = parent_fk.as_var().unwrap();
    let n = run.root.rel(driver).tuples;
    let nc = run.root.rel(c).tuples;
    if rhs.relid != run.rte(b.varno as usize).relid || parents.relid != run.rte(f.varno as usize).relid
        || n < 1024.0 || nc <= 0.0 || (nc > 8192.0 && !indexed(run, c, a.varattno))
        || !indexed(run, driver, f.varattno) || !indexed(run, driver, ptr.varattno)
        || !indexed(run, p, parent.varattno)
    {
        return Ok(None);
    }
    let Some(per_code) = fanout(run, c, a.varattno)? else { return Ok(None) };
    let Some(per_lookup) = fanout(run, driver, f.varattno)? else { return Ok(None) };
    let Some(children) = fanout(run, driver, ptr.varattno)? else { return Ok(None) };
    let selectivity = crate::clausesel::clause_selectivity_node(run, args.nth(0), a.varno, JOIN_INNER, None)?;
    let keys = (nc * selectivity).max(per_code);
    let owners = keys * per_lookup;
    if owners > 512.0 || owners * (1.0 + children) > n * 0.05 {
        return Ok(None);
    }

    let mcx = run.mcx;
    let filter = Node::mk(mcx, OpExpr {
        args: NodeList::make2(mcx, local_col(mcx, a)?, key)?, ..*eq
    })?;
    let ids = lookup_array(run, rhs, id, filter)?;
    let own = any(mcx, direct.opno, fk, ids)?;
    let membership = any(mcx, indirect.opno, local_col(mcx, parent)?, ids)?;
    let parent_ids = lookup_array(run, parents, parent_id.as_var().unwrap(), membership)?;
    let inherited = any(mcx, join.opno, parent_fk, parent_ids)?;
    Ok(Some((driver, clauses::make_orclause(mcx, NodeList::make2(mcx, own, inherited)?)?)))
}
