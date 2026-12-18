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
