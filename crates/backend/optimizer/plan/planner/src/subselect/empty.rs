//! Fold a boolean qualifier only after SubPlans have been built. Leave the
//! parked plans, their IDs, range tables and dependencies in place for
//! finalization. In particular an empty result estimate is never a proof.

use super::*;

fn empty(run: &PlannerRun<'_>, sp: &SubPlan<'_>) -> bool {
    if !sp.setParam.is_nil() || sp.plan_id <= 0 || sp.plan_id as usize > run.glob.subplans.len()
        || !sp.args.iter().all(|n| n.as_var().is_some_and(|v| v.varattno > 0 && v.varlevelsup == 0))
    {
        return false;
    }
    match sp.subLinkType {
        SubLinkType::EXISTS_SUBLINK if sp.testexpr.is_none() => {}
        SubLinkType::ANY_SUBLINK => {
            let Some(op) = sp.testexpr.and_then(|n| n.as_op_expr()) else { return false };
            if !matches!(op.opno, 94 | 96 | 410) || op.args.len() != 2 || sp.paramIds.len() != 1 {
                return false;
            }
            let (Some(input), Some(value)) = (op.args.nth(0).as_var(), op.args.nth(1).as_param()) else { return false };
            if input.varattno <= 0 || input.varlevelsup != 0 || value.paramkind != ParamKind::PARAM_EXEC
                || value.paramid != sp.paramIds.nth(0)
            {
                return false;
            }
        }
        _ => return false,
    }
    let Some(r) = run.glob.subplans.nth(sp.plan_id as usize - 1).and_then(|n| n.as_result()) else { return false };
    let Some(gate) = r.resconstantqual.and_then(|q| q.as_list()) else { return false };
    r.plan.lefttree.is_none() && r.plan.righttree.is_none() && r.plan.qual.is_nil()
        && r.plan.initPlan.is_nil() && gate.len() == 1
        && gate.nth(0).as_const().is_some_and(|c| c.consttype == BOOLOID && !c.constisnull && !c.constvalue.as_bool())
}

fn always_false(run: &PlannerRun<'_>, n: Node<'_>, depth: u8) -> bool {
    if let Some(sp) = n.as_sub_plan() {
        return empty(run, sp);
    }
    if let Some(alt) = n.as_alternative_sub_plan() {
        return !alt.subplans.is_nil() && alt.subplans.iter().all(|p| p.as_sub_plan().is_some_and(|sp| empty(run, sp)));
    }
    let Some(case) = n.as_case_expr() else { return false };
    depth != 0 && case.casetype == BOOLOID && case.arg.is_none() && !case.args.is_nil()
        && case.args.iter().all(|a| a.as_case_when().and_then(|w| w.expr).is_some_and(|c| always_false(run, c, depth - 1)))
        && case.defresult.is_some_and(|c| {
            c.as_const().is_some_and(|v| v.consttype == BOOLOID && !v.constisnull && !v.constvalue.as_bool())
                || always_false(run, c, depth - 1)
        })
}

fn quiet(n: Node<'_>) -> PgResult<bool> {
    Ok(crate::decorrelate::eager_safe(n)? && !clauses::contain_exec_params(n)?)
}

fn input_safe(n: Node<'_>) -> PgResult<bool> {
    if n.as_range_tbl_ref().is_some() {
        return Ok(true);
    }
    let Some(j) = n.as_join_expr() else { return Ok(false) };
    Ok(j.quals.map_or(Ok(true), quiet)? && input_safe(j.larg)? && input_safe(j.rarg)?)
}

pub(crate) fn where_qual<'m>(
    run: &PlannerRun<'m>, q: &Query<'m>, inputs: &NodeList<'m>, quals: Option<Node<'m>>,
) -> PgResult<Option<Node<'m>>> {
    let Some(terms) = quals.and_then(|n| n.as_list()) else { return Ok(quals) };
    let Some(index) = terms.iter().position(|n| always_false(run, n, 8)) else { return Ok(quals) };
    if run.root.query_level != 1 || !run.root.init_plans.is_empty() || run.root.hasLateralRTEs
        || q.commandType != types_nodes::nodes_enums::CmdType::CMD_SELECT || q.hasModifyingCTE || q.hasRowSecurity
        || q.hasAggs || q.hasWindowFuncs || q.hasTargetSRFs || q.havingQual.is_some() || !q.groupClause.is_nil()
        || !q.rowMarks.is_nil() || !q.cteList.is_nil() || q.setOperations.is_some()
        || q.rtable.iter().any(|n| {
            let r = n.as_range_tbl_entry().expect("rtable cell");
            let plain = match r.rtekind {
                // subquery_planner has already checked relhassubclass.
                RTEKind::RTE_RELATION => r.relkind == b'r' && !r.inh && r.tablesample.is_none(),
                RTEKind::RTE_JOIN => true,
                _ => false,
            };
            !plain || r.lateral || r.security_barrier || !r.securityQuals.is_nil()
        })
    {
        return Ok(quals);
    }
    // Neither join conditions nor sibling predicates can raise or run
    // volatile code. PARAM_EXEC can hide a separately evaluated InitPlan.
    for input in inputs.iter() {
        if !input_safe(input)? {
            return Ok(quals);
        }
    }
    for (i, term) in terms.iter().enumerate() {
        if i != index && !quiet(term)? {
            return Ok(quals);
        }
    }
    let never = clauses::make_bool_const(run.mcx, false, false)?;
    Ok(Some(Node::mk_list(run.mcx, NodeList::make1(run.mcx, never)?)?))
}
