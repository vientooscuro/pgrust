//! Recognize an empty, forward-only jsonb_to_recordset cursor after
//! admission. Restrict the scan to built-in output types and simple keys.
use types_core::catalog::{FirstUnpinnedObjectId, INT4OID, INT8OID, JSONBOID, RECORDOID, TIMESTAMPTZOID};
use types_nodes::plannodes::PlannedStmt;
use types_nodes::primnodes::ParamKind;
use types_nodes::Node;
use types_portal::{params, ParamListHandle};

const JSONB_TO_RECORDSET: u32 = 3491;

fn simple_key(expr: Node<'_>) -> bool {
    if expr.as_var().is_some() {
        return true;
    }
    let Some(c) = expr.as_case_expr() else { return false };
    if c.casetype != INT4OID || c.arg.is_some() || c.defresult.and_then(|n| n.as_const()).is_none() {
        return false;
    }
    c.args.iter().all(|w| {
        let Some(arm) = w.as_case_when() else { return false };
        let Some(op) = arm.expr.and_then(|n| n.as_op_expr()) else { return false };
        !op.opretset
            && op.opfuncid != 0
            && op.opfuncid < FirstUnpinnedObjectId
            && op.inputcollid == 0
            && op.args.len() == 2
            && op.args.nth(0).as_var().is_some()
            && op.args.nth(1).as_const().is_some()
            && arm.result.and_then(|n| n.as_const()).is_some()
    })
}

pub fn empty(ps: &PlannedStmt<'_>, params: ParamListHandle) -> bool {
    if ps.hasModifyingCTE || !ps.subplans.is_nil() || !ps.rowMarks.is_nil() || params.is_null() {
        return false;
    }
    let Some(top) = ps.planTree else { return false };
    let Some(sort) = top.as_sort() else { return false };
    let Some(scan) = sort.plan.lefttree.and_then(|n| n.as_function_scan()) else { return false };
    let Some(r) = scan.functions.iter().next().and_then(|x| x.as_range_tbl_function()) else { return false };
    let Some(f) = r.funcexpr.and_then(|x| x.as_func_expr()) else { return false };
    if f.funcid != JSONB_TO_RECORDSET || !f.funcretset || f.funcresulttype != RECORDOID || f.args.len() != 1 {
        return false;
    }
    let Some(a) = f.args.nth(0).as_param() else { return false };
    if a.paramkind != ParamKind::PARAM_EXTERN || a.paramtype != JSONBOID || params::fetch_hook(params).is_some() {
        return false;
    }
    let Some(slot) = params::slot(params, a.paramid) else { return false };
    // Most cursors have rows. Do not walk their projections and sort keys.
    if slot.ptype != JSONBOID || slot.pflags & params::PARAM_FLAG_CONST == 0 || (!slot.isnull && !super::raw::empty_jsonb_array(slot.value))
    {
        return false;
    }
    if sort.plan.righttree.is_some()
        || !sort.plan.initPlan.is_nil()
        || !sort.plan.qual.is_nil()
        || sort.sortOperators.iter().any(|&oid| oid >= FirstUnpinnedObjectId)
        || sort.collations.iter().any(|&oid| oid != 0)
        || !sort.plan.targetlist.iter().all(|e| e.as_target_entry().is_some_and(|t| t.expr.as_var().is_some()))
        || scan.funcordinality
        || scan.functions.len() != 1
    {
        return false;
    }
    let p = &scan.scan.plan;
    if p.lefttree.is_some()
        || p.righttree.is_some()
        || !p.initPlan.is_nil()
        || !p.qual.is_nil()
        || !p.targetlist.iter().all(|e| e.as_target_entry().is_some_and(|t| simple_key(t.expr)))
    {
        return false;
    }
    r.funccolcount > 0
        && r.funccoltypes.len() == r.funccolcount as usize
        && r.funccoltypes.iter().all(|oid| matches!(oid, INT4OID | INT8OID | TIMESTAMPTZOID))
}
