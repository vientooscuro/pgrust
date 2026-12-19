//! Fuse an unconditional one-row aggregate InitPlan into its only reader.
//! Work after setrefs so that every plan dependency, RT index, permission,
//! filter, sort key, access path and parameter binding stays the same.
use mcx::Mcx;
use types_error::PgResult;
use types_nodes::list::{NodeList, OidList, OptNodeList};
use types_nodes::plannodes::{Plan, PlannedStmt, Result as ResultPlan};
use types_nodes::primnodes::{AGGKIND_NORMAL, AGGSPLIT_SIMPLE, CoalesceExpr, FuncExpr, OUTER_VAR, ParamKind, SubLinkType, TargetEntry, Var};
use types_nodes::{CmdType, Node, NodeTag};

fn literal_or_input(n: Node<'_>) -> bool {
    n.as_const().is_some() || n.as_param().is_some_and(|p| p.paramkind == ParamKind::PARAM_EXTERN)
}

fn project<'m>(m: Mcx<'m>, stmt: &PlannedStmt<'m>) -> PgResult<Option<Node<'m>>> {
    if stmt.commandType != CmdType::CMD_SELECT || stmt.utilityStmt.is_some() || stmt.hasModifyingCTE
        || stmt.hasReturning || stmt.dependsOnRole || stmt.parallelModeNeeded || !stmt.rowMarks.is_nil()
        || !stmt.partPruneInfos.is_nil() || !stmt.rewindPlanIDs.is_empty() || stmt.paramExecTypes.len() != 1
    {
        return Ok(None);
    }
    let Some(r) = stmt.planTree.and_then(Node::as_result) else { return Ok(None) };
    let p = &r.plan;
    if r.resconstantqual.is_some() || !p.qual.is_nil() || p.lefttree.is_some() || p.righttree.is_some()
        || p.initPlan.len() != 1 || p.targetlist.len() != 1 || !p.extParam.is_empty() || p.parallel_aware || p.async_capable
    {
        return Ok(None);
    }
    let Some(s) = p.initPlan.nth(0).as_sub_plan() else { return Ok(None) };
    if s.plan_id != 1 || s.subLinkType != SubLinkType::EXPR_SUBLINK || s.testexpr.is_some()
        || s.setParam.as_slice() != [0] || !s.args.is_nil() || !s.parParam.is_nil()
        || !s.paramIds.is_nil() || s.useHashTable || stmt.paramExecTypes.nth(0) != s.firstColType
    {
        return Ok(None);
    }
    let Some(input) = stmt.subplans.nth(0) else { return Ok(None) };
    let Some(a) = input.as_agg() else { return Ok(None) };
    let q = &a.plan;
    // A plain aggregate, including on empty input, always supplies one row.
    if a.aggstrategy != types_pathnodes::AGG_PLAIN || a.aggsplit != AGGSPLIT_SIMPLE || a.numCols != 0
        || !a.groupingSets.is_nil() || !a.chain.is_nil() || a.gravity_rewrite.is_some() || !a.gravity_finals.is_empty()
        || !a.aggParams.is_empty() || !q.qual.is_nil() || !q.initPlan.is_nil() || !q.extParam.is_empty()
        || !q.allParam.is_empty() || q.righttree.is_some() || q.targetlist.len() != 1 || q.parallel_aware || q.async_capable
    {
        return Ok(None);
    }
    let Some(t) = q.targetlist.nth(0).as_target_entry() else { return Ok(None) };
    let Some(agg) = t.expr.as_aggref() else { return Ok(None) };
    if t.resjunk || t.resno != 1 || agg.aggkind != AGGKIND_NORMAL || agg.aggsplit != AGGSPLIT_SIMPLE
        || agg.aggtype != s.firstColType || agg.aggcollid != s.firstColCollation || s.firstColTypmod != -1
    {
        return Ok(None);
    }
    let base = match q.lefttree {
        Some(n) if n.node_tag() == NodeTag::T_Sort => n.as_plan().and_then(|b| b.lefttree),
        n => n,
    };
    if !base.is_some_and(|n| matches!(n.node_tag(), NodeTag::T_SeqScan | NodeTag::T_IndexScan
        | NodeTag::T_IndexOnlyScan | NodeTag::T_BitmapHeapScan)) {
        return Ok(None);
    }

    // Only the first, unconditionally reached argument. No earlier expression
    // can fail, call a function, or prevent generation of the aggregate input.
    let Some(out) = p.targetlist.nth(0).as_target_entry() else { return Ok(None) };
    let Some(f) = out.expr.as_func_expr() else { return Ok(None) };
    if out.resjunk || out.resno != 1 || f.funcretset || f.args.is_nil() || !f.args.iter().skip(1).all(literal_or_input) {
        return Ok(None);
    }
    let first = f.args.nth(0);
    let value = match first.as_coalesce_expr() {
        Some(c) if c.args.len() == 2 && c.args.nth(1).as_const().is_some() => c.args.nth(0),
        _ => first,
    };
    let Some(x) = value.as_param() else { return Ok(None) };
    if x.paramkind != ParamKind::PARAM_EXEC || x.paramid != 0 || x.paramtype != s.firstColType
        || x.paramtypmod != s.firstColTypmod || x.paramcollid != s.firstColCollation
    {
        return Ok(None);
    }
    let var = Node::mk(m, Var { varno: OUTER_VAR, varattno: 1, vartype: x.paramtype,
        vartypmod: x.paramtypmod, varcollid: x.paramcollid, location: x.location, ..Var::default() })?;
    let mut args = f.args.clone_in(m)?;
    args.as_mut_slice()[0] = match first.as_coalesce_expr() {
        Some(c) => Node::mk(m, CoalesceExpr { args: NodeList::make2(m, var, c.args.nth(1))?, ..*c })?,
        None => var,
    };
    let expr = Node::mk(m, FuncExpr { args, ..*f })?;
    let target = Node::mk(m, TargetEntry { expr, ..*out })?;
    let plan = Plan {
        plan_node_id: p.plan_node_id, disabled_nodes: p.disabled_nodes, startup_cost: p.startup_cost,
        total_cost: p.total_cost, plan_rows: p.plan_rows, plan_width: p.plan_width,
        targetlist: NodeList::make1(m, target)?, lefttree: Some(input), ..Plan::default()
    };
    Node::mk(m, ResultPlan { plan, resconstantqual: None }).map(Some)
}

pub(super) fn apply<'m>(m: Mcx<'m>, stmt: &mut PlannedStmt<'m>, options: i32) -> PgResult<()> {
    use types_portal::{CURSOR_OPT_HOLD, CURSOR_OPT_NO_SCROLL, CURSOR_OPT_SCROLL};
    // A rewind could replay volatile calls in the child that InitPlan retained.
    if stmt.subplans.len() == 1 && options & (CURSOR_OPT_NO_SCROLL | CURSOR_OPT_SCROLL | CURSOR_OPT_HOLD) == CURSOR_OPT_NO_SCROLL {
        if let Some(plan) = project(m, stmt)? {
            stmt.planTree = Some(plan);
            stmt.subplans = OptNodeList::nil();
            stmt.paramExecTypes = OidList::nil();
        }
    }
    Ok(())
}
