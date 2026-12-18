use types_error::PgResult;
use types_nodes::parsenodes::{Query, RTEKind, SetOperation};
use types_nodes::Node;
use types_pathnodes::RelId;

use crate::run::PlannerRun;

// When differently typed arms need coercions, UNION ALL retains a
// separate planning level. No set operation that merges or removes
// duplicates can pass a page estimate to its children.
pub(crate) fn union_all(tree: Node<'_>) -> bool {
    let mut pending = vec![tree];
    while let Some(node) = pending.pop() {
        if node.as_range_tbl_ref().is_some() {
            continue;
        }
        let Some(op) = node.as_set_operation_stmt() else { return false };
        if op.op != SetOperation::SETOP_UNION || !op.all {
            return false;
        }
        let (Some(l), Some(r)) = (op.larg, op.rarg) else { return false };
        pending.push(r);
        pending.push(l);
    }
    true
}

// A page can be priced through the preserved side of LEFT joins and
// through UNION ALL. No row bound is added to the query.
// Refuse a filter above this input, a blocking operator or a rescan.
pub(crate) fn estimate(run: &PlannerRun<'_>, rel: RelId, rti: usize, sub: &Query<'_>) -> f64 {
    use types_nodes::nodes_enums::{CmdType, LimitOption};

    let q = run.parse();
    let page = run.root.limit_tuples;
    if !(1.0..=256.0).contains(&page) || q.commandType != CmdType::CMD_SELECT
        || !q.sortClause.is_nil() || !q.rowMarks.is_nil() || q.hasRowSecurity || q.hasModifyingCTE
        || q.limitOption == LimitOption::LIMIT_OPTION_WITH_TIES || run.root.hasLateralRTEs
        || run.rte(rti).security_barrier || !run.root.rel(rel).baserestrictinfo.is_empty()
        || !crate::relnode::relids_is_empty(&run.root.rel(rel).lateral_relids)
        || run.suspended_roots.iter().any(|parent| !parent.root.plan_params.is_empty())
        || sub.commandType != CmdType::CMD_SELECT || sub.limitCount.is_some() || sub.limitOffset.is_some()
        || sub.hasRowSecurity || !sub.rowMarks.is_nil() || sub.hasForUpdate || sub.hasModifyingCTE
        || sub.hasRecursive || sub.hasAggs || sub.hasWindowFuncs || sub.hasTargetSRFs
        || !sub.distinctClause.is_nil() || !sub.groupClause.is_nil() || !sub.groupingSets.is_nil()
        || sub.havingQual.is_some()
        || (sub.sortClause.is_nil() && !sub.jointree.is_some_and(|j| {
            j.fromlist.len() == 1 && j.fromlist.nth(0).as_join_expr()
                .is_some_and(|j| j.jointype == types_nodes::JoinType::JOIN_LEFT)
        }) && !sub.rtable.iter().any(|n| {
            n.as_range_tbl_entry().is_some_and(|r| matches!(r.rtekind, RTEKind::RTE_SUBQUERY | RTEKind::RTE_CTE))
        }))
    {
        return 0.0;
    }
    if sub.setOperations.is_some_and(|tree| !sub.sortClause.is_nil() || !union_all(tree)) {
        return 0.0;
    }
    // A set-operation query can inherit a positive estimate only via
    // the whole-tree check above. Its jointree has no ordinary FROM.
    if q.setOperations.is_some() {
        return page;
    }
    let clear = |q: Option<Node<'_>>| q.is_none_or(|n| n.as_list().is_some_and(|l| l.is_nil()));
    let Some(jt) = q.jointree.filter(|f| f.fromlist.len() == 1 && clear(f.quals)) else { return 0.0 };
    let mut n = jt.fromlist.nth(0);
    loop {
        if let Some(j) = n.as_join_expr().filter(|j| j.jointype == types_nodes::JoinType::JOIN_LEFT) {
            n = j.larg;
        } else if let Some(f) = n.as_from_expr().filter(|f| f.fromlist.len() == 1 && clear(f.quals)) {
            n = f.fromlist.nth(0);
        } else {
            break;
        }
    }
    let Some(driver) = n.as_range_tbl_ref() else { return 0.0 };
    let mut index = rti as u32;
    while index != driver.rtindex as u32 {
        let Some(member) = run.root.append_rel_list.iter().find(|m| m.child_relid == index) else {
            return 0.0;
        };
        let parent = run.rte(member.parent_relid as usize);
        if parent.rtekind != RTEKind::RTE_SUBQUERY || !parent.inh {
            return 0.0;
        }
        index = member.parent_relid;
    }
    page
}

// Check after subquery preprocessing so a folded constant or an InitPlan
// output is a Const or Param. An ordered outer input can postpone evaluating
// a projected expression on rows beyond the page.
pub(crate) fn projection_safe(run: &PlannerRun<'_>) -> PgResult<bool> {
    let q = run.parse();
    if run.root.hasLateralRTEs || run.suspended_roots.iter().any(|p| !p.root.plan_params.is_empty()) {
        return Ok(false);
    }
    let Some(jt) = q.jointree.filter(|f| f.fromlist.len() == 1) else { return Ok(false) };
    let mut n = jt.fromlist.nth(0);
    while let Some(j) = n.as_join_expr() {
        let Some(r) = j.rarg.as_range_tbl_ref() else { return Ok(false) };
        let rte = q.rtable.nth(r.rtindex as usize - 1).as_range_tbl_entry().expect("lookup rte");
        if j.jointype != types_nodes::JoinType::JOIN_LEFT || rte.rtekind != RTEKind::RTE_RELATION
            || rte.relkind != b'r' || rte.tablesample.is_some() || !rte.securityQuals.is_nil()
        {
            return Ok(false);
        }
        if let Some(on) = j.quals {
            if !crate::decorrelate::eager_safe(on)? || clauses::contain_volatile_functions(on)? {
                return Ok(false);
            }
        }
        n = j.larg;
    }
    let Some(driver) = n.as_range_tbl_ref() else { return Ok(false) };
    if q.sortClause.is_nil() {
        if let Some(qual) = jt.quals.filter(|n| n.as_list().is_none_or(|l| !l.is_nil())) {
            // A filter above the lookup could discard every early row.
            // A restriction on a plain driving table is already included
            // in its row count before any of these LEFT joins.
            let rte = q.rtable.nth(driver.rtindex as usize - 1).as_range_tbl_entry().expect("lookup rte");
            if rte.rtekind != RTEKind::RTE_RELATION || rte.relkind != b'r'
                || rte.tablesample.is_some() || !rte.securityQuals.is_nil()
                || !crate::decorrelate::eager_safe(qual)? || clauses::contain_exec_params(qual)?
                || clauses::contain_volatile_functions(qual)?
            {
                return Ok(false);
            }
            let refs = vars::pull_varnos(run.mcx, qual)?;
            if refs.num_members() != 1 || !refs.is_member(driver.rtindex as i32) {
                return Ok(false);
            }
        }
    }
    for cell in q.targetList.iter() {
        let expr = cell.as_target_entry().expect("target entry").expr;
        // An unsorted arm keeps its projection above all lookups.
        // Also admit pure text formatting on those joined columns.
        let safe = crate::decorrelate::eager_safe(expr)?
            || (q.sortClause.is_nil() && super::page_order::text_projection(run, expr));
        if !safe || clauses::contain_volatile_functions(expr)? {
            return Ok(false);
        }
    }
    Ok(true)
}
