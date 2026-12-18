//! When the projection reads the same column from two lookups on the
//! same unique key, use the first Var. Normal LEFT join removal decides
//! whether other clauses still need the second relation.

use crate::run::PlannerRun;
use types_error::PgResult;
use types_nodes::jointype::JoinType::{JOIN_INNER, JOIN_LEFT};
use types_nodes::nodes_enums::CmdType;
use types_nodes::parsenodes::RTEKind;
use types_nodes::primnodes::{TargetEntry, Var};
use types_nodes::{JoinExpr, Node, NodeList};

fn relation(mut n: Node<'_>) -> Option<i32> {
    // A pulled-up "select *" may keep a singleton FromExpr.
    while let Some(f) = n.as_from_expr() {
        if f.fromlist.len() != 1 || f.quals.is_some() {
            return None;
        }
        n = f.fromlist.nth(0);
    }
    Some(n.as_range_tbl_ref()?.rtindex)
}

#[derive(PartialEq)]
struct Lookup {
    table: u32,
    key: i16,
    source: i32,
    column: i16,
}

fn lookup(run: &PlannerRun<'_>, j: &JoinExpr<'_>, right: i32) -> Option<Lookup> {
    const INTEGER_BTREE_FAMILY: u32 = 1976;
    let quals = j.quals?.as_list()?;
    if quals.len() != 1 {
        return None;
    }
    let eq = quals.nth(0).as_op_expr()?;
    // Only the built-in int2, int4 and int8 equalities.
    if !matches!(eq.opno, 94 | 96 | 410) || eq.args.len() != 2 {
        return None;
    }
    let (a, b) = (eq.args.nth(0).as_var()?, eq.args.nth(1).as_var()?);
    let (key, src) = if a.varno == right { (a,b) } else { (b,a) };
    if key.varno != right || src.varno <= 0 || src.varno == right
        || [key, src].iter().any(|v| v.varlevelsup != 0 || v.varattno <= 0 || !v.varnullingrels.is_empty())
    {
        return None;
    }
    let rel = crate::relnode::find_base_rel_noerr(&run.root, right)?;
    let rte = run.rte(right as usize);
    if rte.rtekind != RTEKind::RTE_RELATION || rte.relkind != b'r' || rte.inh
        || rte.tablesample.is_some() || !rte.securityQuals.is_nil()
        || !run.root.rel(rel).indexlist.iter().any(|idx| {
            idx.unique && idx.immediate && !idx.hypothetical && idx.indpred.is_empty()
                && idx.nkeycolumns == 1 && idx.indexkeys.first() == Some(&i32::from(key.varattno))
                && idx.relam == types_core::catalog::BTREE_AM_OID
                && idx.opfamily.first() == Some(&INTEGER_BTREE_FAMILY)
        })
    {
        return None;
    }
    Some(Lookup { table: rte.relid, key: key.varattno, source: src.varno, column: src.varattno })
}

fn direct(v: &Var<'_>, rel: i32, join: &JoinExpr<'_>) -> bool {
    v.varlevelsup == 0 && v.varno == rel && v.varattno > 0
        && if join.jointype == JOIN_LEFT {
            v.varnullingrels.num_members() == 1 && v.varnullingrels.is_member(join.rtindex)
        } else {
            v.varnullingrels.is_empty()
        }
}

pub(super) fn share_projection<'m>(run: &mut PlannerRun<'m>) -> PgResult<()> {
    let q = run.parse();
    if q.rtable.len() < 5 || q.commandType != CmdType::CMD_SELECT || q.hasForUpdate
        || q.hasRowSecurity || q.hasWindowFuncs || q.hasAggs || q.hasTargetSRFs
        || !q.groupClause.is_nil() || !q.distinctClause.is_nil() || !q.rowMarks.is_nil()
        || !crate::gucs::enable_self_join_elimination()
    {
        return Ok(());
    }
    let from = &q.jointree.expect("from").fromlist;
    if from.len() != 1 {
        return Ok(());
    }
    let Some(last) = from.nth(0).as_join_expr().filter(|j| j.jointype == JOIN_LEFT) else { return Ok(()) };
    let Some(first) = last.larg.as_join_expr().filter(|j| matches!(j.jointype, JOIN_LEFT | JOIN_INNER)) else { return Ok(()) };
    let (Some(kept), Some(other)) = (relation(first.rarg), relation(last.rarg)) else { return Ok(()) };
    if kept == other || run.rte(kept as usize).relid != run.rte(other as usize).relid {
        return Ok(());
    }
    let Some(key) = lookup(run, last, other) else { return Ok(()) };
    if lookup(run, first, kept) != Some(key) {
        return Ok(());
    }
    let targets = run.processed_tlist();
    let replacement = |te: &TargetEntry<'m>| {
        let v = te.expr.as_var().filter(|v| direct(v, other, last))?;
        targets.iter().filter_map(|t| t.as_target_entry()).find_map(|candidate| {
            let prev = candidate.expr.as_var()?;
            (direct(prev, kept, first) && prev.varattno == v.varattno && prev.vartype == v.vartype
                && prev.vartypmod == v.vartypmod && prev.varcollid == v.varcollid).then_some(candidate.expr)
        })
    };
    if !targets.iter().filter_map(|n| n.as_target_entry()).any(|t| replacement(t).is_some()) {
        return Ok(());
    }
    let mut out = NodeList::nil();
    for n in targets {
        let te = n.as_target_entry().expect("target");
        let n = match replacement(te) {
            Some(expr) => Node::mk(run.mcx, TargetEntry { expr, ..*te })?,
            None => n,
        };
        out.lappend(run.mcx, n)?;
    }
    run.processed_tlist = Some(mcx::leak_in(mcx::alloc_in(run.mcx, out)?));
    Ok(())
}
