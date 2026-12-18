//! Estimate a group key and its lookup values once. The actual grouping
//! clauses, target list and join stay intact.
use mcx::PgVec;
use types_core::{INT2OID, INT4OID, INT8OID};
use types_error::PgResult;
use types_nodes::parsenodes::RTEKind;
use types_nodes::{JoinType, Node, NodeTag};
use types_pathnodes::{NodeId, RELOPT_BASEREL};

use crate::run::PlannerRun;

fn input(mut node: Node<'_>) -> Option<i32> {
    while let Some(f) = node.as_from_expr() {
        if f.fromlist.len() != 1 {
            return None;
        }
        node = f.fromlist.nth(0);
    }
    node.as_range_tbl_ref().map(|r| r.rtindex)
}

// GROUP BY fact.key, dimension.a, dimension.b over an inner equality
// has at most one group per surviving dimension row. Even a duplicate
// dimension key or an unmatched fact respects this bound. Further LEFT
// joins can repeat those values but cannot add a new group on them.
pub(super) fn inner_bound<'a>(
    run: &PlannerRun<'a>,
    keys: &[(NodeId, Node<'a>)],
) -> Option<f64> {
    let q = run.parse();
    if keys.len() < 2 || q.hasRowSecurity || q.hasTargetSRFs || run.root.hasLateralRTEs
        || keys.len() != run.root.processed_groupClause.len()
    {
        return None;
    }
    let mut node = q.jointree.filter(|f| f.fromlist.len() == 1)?.fromlist.nth(0);
    while let Some(j) = node.as_join_expr().filter(|j| j.jointype == JoinType::JOIN_LEFT) {
        node = j.larg;
    }
    let join = node.as_join_expr().filter(|j| j.jointype == JoinType::JOIN_INNER)?;
    let (left, right) = (input(join.larg)?, input(join.rarg)?);
    let on = join.quals?.as_list().filter(|l| l.len() == 1)?.nth(0);
    let eq = on.as_op_expr().filter(|o| {
        on.node_tag() == NodeTag::T_OpExpr && o.args.len() == 2 && o.inputcollid == 0
    })?;
    let (a, b) = (eq.args.nth(0).as_var()?, eq.args.nth(1).as_var()?);
    if !((a.varno == left && b.varno == right) || (a.varno == right && b.varno == left))
        || a.varlevelsup != 0 || b.varlevelsup != 0 || a.varattno <= 0 || b.varattno <= 0
        || !a.varnullingrels.is_empty() || !b.varnullingrels.is_empty()
        || a.vartype != b.vartype || a.varcollid != 0 || b.varcollid != 0
        || !matches!((eq.opno, a.vartype), (94, INT2OID) | (96, INT4OID) | (410, INT8OID))
    {
        return None;
    }
    [0, 1].into_iter().filter_map(|side| {
        let table = eq.args.nth(side).as_var()?.varno;
        let other = eq.args.nth(1 - side);
        let mut mapped = false;
        let mut local = false;
        for (&(_, key), &gc) in keys.iter().zip(run.root.processed_groupClause) {
            let v = key.as_var()?;
            if v.varlevelsup != 0 || v.varattno <= 0 || !v.varnullingrels.is_empty() {
                return None;
            }
            if v.varno == table {
                local = true;
            } else if types_nodes::equal(key, other)
                && run.root.expr_node(gc).as_sort_group_clause()?.eqop == eq.opno
            {
                mapped = true;
            } else {
                return None;
            }
        }
        let id = run.root.simple_rel_array.get(table as usize).copied().flatten()?;
        let rel = run.root.rel(id);
        let rte = run.rte(table as usize);
        (local && mapped && rel.reloptkind == RELOPT_BASEREL
            && rte.rtekind == RTEKind::RTE_RELATION && rte.relkind == b'r'
            && !rte.inh && !rte.security_barrier && rte.securityQuals.is_nil()
            && rte.tablesample.is_none() && rel.rows >= 1.0).then_some(rel.rows)
    }).reduce(f64::min)
}

// A grouped outer key determines either one indexed lookup row or its
// NULL extension. All ON predicates must depend on the grouped keys
// alone on the preserved side. Otherwise two members of a group could
// see a match and a NULL extension respectively.
pub(super) fn discount<'a>(
    run: &mut PlannerRun<'a>,
    keys: &mut PgVec<'a, (NodeId, Node<'a>)>,
) -> PgResult<()> {
    let q = run.parse();
    if keys.len() < 2 || q.hasRowSecurity || run.root.hasLateralRTEs || q.hasTargetSRFs {
        return Ok(());
    }
    let Some(from) = q.jointree.filter(|f| f.fromlist.len() == 1) else { return Ok(()) };
    let Some(j) = from.fromlist.nth(0).as_join_expr().filter(|j| j.jointype == JoinType::JOIN_LEFT)
    else { return Ok(()) };
    let (Some(left), Some(right)) = (input(j.larg), input(j.rarg)) else { return Ok(()) };
    let Some(on) = j.quals.and_then(Node::as_list).filter(|l| !l.is_nil() && l.len() < keys.len())
    else { return Ok(()) };
    let dependent = |&(_, n): &(NodeId, Node<'a>)| {
        n.as_var().is_some_and(|v| v.varno == right && v.varlevelsup == 0 && v.varattno > 0)
    };
    if !keys.iter().any(dependent) {
        return Ok(());
    }
    let Some(rel) = run.root.simple_rel_array.get(right as usize).copied().flatten() else {
        return Ok(());
    };
    let rte = run.rte(right as usize);
    let base = run.root.rel(rel);
    if rte.rtekind != RTEKind::RTE_RELATION || rte.relkind != b'r' || rte.inh
        || rte.security_barrier || !rte.securityQuals.is_nil() || rte.tablesample.is_some()
        || base.reloptkind != RELOPT_BASEREL || !base.baserestrictinfo.is_empty()
        || base.indexlist.is_empty()
    {
        return Ok(());
    }
    let mut cols = PgVec::new_in(run.mcx);
    let mut ops = PgVec::new_in(run.mcx);
    for clause in on {
        let Some(eq) = clause.as_op_expr().filter(|o| {
            clause.node_tag() == NodeTag::T_OpExpr && o.args.len() == 2 && o.inputcollid == 0
        }) else { return Ok(()) };
        let (mut fk, mut id) = (eq.args.nth(0), eq.args.nth(1));
        if fk.as_var().is_some_and(|v| v.varno == right) {
            core::mem::swap(&mut fk, &mut id);
        }
        let (Some(v), Some(k)) = (fk.as_var(), id.as_var()) else { return Ok(()) };
        // Strict same-type equality. NULL keys cannot match even when
        // the index allows multiple NULL entries.
        if v.varno != left || k.varno != right || v.varlevelsup != 0 || k.varlevelsup != 0
            || v.varattno <= 0 || k.varattno <= 0 || v.vartype != k.vartype
            || v.varcollid != 0 || k.varcollid != 0
            || !matches!((eq.opno, v.vartype), (94, INT2OID) | (96, INT4OID) | (410, INT8OID))
            || !keys.iter().zip(run.root.processed_groupClause).any(|(&(_, n), &gc)| {
                types_nodes::equal(n, fk) && run.root.expr_node(gc).as_sort_group_clause()
                    .is_some_and(|g| g.eqop == eq.opno)
            })
        {
            return Ok(());
        }
        cols.push(id);
        ops.push(eq.opno);
    }
    if crate::indxpath::relation_has_unique_index_ext(run, rel, &[], &cols, &ops, None)? {
        keys.retain(|k| !dependent(k));
    }
    Ok(())
}
