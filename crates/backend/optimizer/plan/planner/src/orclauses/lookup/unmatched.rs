//! In a full join on strict equality, a row with a null key can only
//! contribute an unmatched row. For a filter (l.x = c or (r.y = k and ...))
//! it must satisfy r.y = k, since l.x is null. Keep every possible match,
//! and leave the full join and original filter in place.

use super::*;
use types_nodes::primnodes::{NullTest, NullTestType};

fn unwrap_from(mut node: Node<'_>) -> Option<Node<'_>> {
    while let Some(from) = node.as_from_expr() {
        if from.fromlist.len() != 1 || from.quals.is_some() {
            return None;
        }
        node = from.fromlist.nth(0);
    }
    Some(node)
}

// Follow the preserved side only. A later null-extension or an ON
// condition in place of the WHERE filter invalidates the inference.
fn edge<'a>(mut n: Node<'a>, rel: i32) -> Option<(Node<'a>, i32, i32)> {
    loop {
        let j = unwrap_from(n)?.as_join_expr()?;
        let quals = j.quals?.as_list()?;
        if quals.len() != 1 {
            return None;
        }
        let eq = equality(quals.nth(0))?;
        let (a, b) = (eq.args.nth(0), eq.args.nth(1));
        let (x, y) = (column(a)?, column(b)?);
        if j.jointype == JoinType::JOIN_LEFT {
            n = j.larg;
            continue;
        }
        if j.jointype != JoinType::JOIN_FULL || j.rtindex == 0 || x.varno == y.varno
            || !x.varnullingrels.is_empty() || !y.varnullingrels.is_empty()
        {
            return None;
        }
        let l = unwrap_from(j.larg)?.as_range_tbl_ref()?.rtindex;
        let r = unwrap_from(j.rarg)?.as_range_tbl_ref()?.rtindex;
        if (x.varno, y.varno) != (l, r) && (x.varno, y.varno) != (r, l) {
            return None;
        }
        return if x.varno == rel { Some((a, y.varno, j.rtindex)) }
            else if y.varno == rel { Some((b, x.varno, j.rtindex)) }
            else { None };
    }
}

fn comparison<'a>(run: &PlannerRun<'a>, arm: Node<'a>, rel: i32, rt: i32) -> Option<Node<'a>> {
    let mut test = None;
    let mut accept = |n: Node<'a>| {
        let v = if let Some(nt) = n.as_null_test() {
            if nt.argisrow {
                return None;
            }
            nt.arg?.as_var()?
        } else {
            let op = equality(n)?;
            if test.is_some() || !safe_key(run, op.args.nth(1)) {
                return None;
            }
            test = Some(n);
            column(op.args.nth(0))?
        };
        (v.varno == rel && v.varattno > 0 && v.varlevelsup == 0
            && v.varnullingrels.num_members() == 1 && v.varnullingrels.is_member(rt)).then_some(())
    };
    if clauses::is_andclause(arm) {
        for part in &arm.as_bool_expr()?.args {
            accept(part)?;
        }
    } else {
        accept(arm)?;
    }
    test
}

fn candidate<'a>(run: &PlannerRun<'a>, rid: RinfoId, rel: RelId) -> Option<(Node<'a>, Node<'a>, i32)> {
    let q = run.parse();
    let ri = run.root.rinfo(rid);
    let base = run.root.rel(rel);
    if q.commandType != CmdType::CMD_SELECT || !ri.is_pushed_down || ri.security_level != 0
        || q.hasRowSecurity || q.hasModifyingCTE || !q.rowMarks.is_nil() || base.indexlist.len() < 2
        || !crate::costsize::gucs::enable_bitmapscan()
    {
        return None;
    }
    let clause = *run.root.expr_node(ri.clause);
    let args = &clause.as_bool_expr()?.args;
    let jt = q.jointree?;
    let filters = jt.quals?.as_list()?;
    if args.len() != 2 || jt.fromlist.len() != 1 || filters.len() != 1 || !filters.nth(0).ptr_eq(clause) {
        return None;
    }
    let relno = base.relid as i32;
    let (key, other, rt) = edge(jt.fromlist.nth(0), relno)?;
    if !plain_table(run.rte(relno as usize)) || !plain_table(run.rte(other as usize))
        || !indexed(run, rel, column(key)?.varattno)
    {
        return None;
    }
    let (a, b) = (args.nth(0), args.nth(1));
    for (here, there) in [(a, b), (b, a)] {
        if let Some(test) = comparison(run, here, relno, rt) {
            comparison(run, there, other, rt)?;
            let col = column(equality(test)?.args.nth(0))?;
            if col.varattno != column(key)?.varattno && indexed(run, rel, col.varattno) {
                return Some((key, test, rt));
            }
        }
    }
    None
}

pub(in crate::orclauses) fn infer<'a>(run: &PlannerRun<'a>, rid: RinfoId, rel: RelId) -> PgResult<Option<Node<'a>>> {
    let Some((key, test, rt)) = candidate(run, rid, rel) else { return Ok(None) };
    let mcx = run.mcx;
    let not_null = Node::mk(mcx, NullTest { arg: Some(key), nulltesttype: NullTestType::IS_NOT_NULL, argisrow: false, location: -1 })?;
    let nulling = crate::relnode::relids_singleton(mcx, rt as u32);
    let local = crate::relnode::strip_nulling_relids(mcx, test, &nulling)?;
    Ok(Some(clauses::make_orclause(mcx, NodeList::make2(mcx, not_null, local)?)?))
}
