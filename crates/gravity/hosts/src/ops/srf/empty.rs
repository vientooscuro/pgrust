//! Empty or short unnest input to a scalar initplan: an array sorted or an integer sum. The normal executor entry has
//! already checked permissions. Inspect the parameter again on every call.
use datum::Datum;
use mcx::Mcx;
use types_core::Oid;
use types_error::PgResult;
use types_nodes::plannodes::{FunctionScan, Plan, PlannedStmt, Sort};
use types_nodes::primnodes::{Aggref, ParamKind, SubLinkType};
use types_portal::{params, ParamListHandle};

enum Output<'m> {
    Rows(&'m FunctionScan<'m>, &'m Sort<'m>, Oid, Datum),
    /// The sum's aggregate, the fallback of a sum over no value, the scan's element type and array.
    Sum(&'m FunctionScan<'m>, &'m Aggref<'m>, (Datum, bool), Oid, Datum),
    Array(Oid),
    Default(Datum, bool),
}

fn only_vars(plan: &Plan<'_>) -> bool {
    plan.targetlist.iter().all(|t| t.as_target_entry().is_some_and(|t| t.expr.as_var().is_some()))
}

fn resolve<'m>(
    ps: &PlannedStmt<'m>,
    params: ParamListHandle,
    expected: Option<(Oid, bool)>,
) -> Option<Output<'m>> {
    if ps.subplans.len() != 1 || ps.hasModifyingCTE || !ps.rowMarks.is_nil() || params.is_null() {
        return None;
    }
    let top = ps.planTree?.as_result()?;
    let t = &top.plan;
    if top.resconstantqual.is_some()
        || t.lefttree.is_some()
        || t.righttree.is_some()
        || t.initPlan.len() != 1
        || !t.qual.is_nil()
        || t.targetlist.len() != 1
    {
        return None;
    }
    let target = t.targetlist.iter().next()?.as_target_entry()?;
    let init = t.initPlan.iter().next()?.as_sub_plan()?;
    if target.resjunk
        || init.plan_id != 1
        || init.setParam.len() != 1
        || !init.parParam.is_nil()
        || !init.args.is_nil()
        || init.testexpr.is_some()
    {
        return None;
    }
    let child = ps.subplans.iter().next()??;
    let mut total = None;
    let (p, result, out) = match init.subLinkType {
        SubLinkType::ARRAY_SUBLINK => {
            let sort = child.as_sort()?;
            if !only_vars(&sort.plan)
                || sort.sortOperators.iter().any(|&oid| oid >= types_core::catalog::FirstUnpinnedObjectId)
                || sort.collations.iter().any(|&oid| oid != 0)
            {
                return None;
            }
            (&sort.plan, target.expr.as_param()?, Output::Array(init.firstColType))
        }
        SubLinkType::EXPR_SUBLINK => {
            let agg = child.as_agg()?;
            if agg.numCols != 0
                || agg.aggstrategy != 0
                || agg.aggsplit != 0
                || !agg.groupingSets.is_nil()
                || !agg.chain.is_nil()
                || agg.plan.targetlist.len() != 1
            {
                return None;
            }
            let sum = agg.plan.targetlist.iter().next()?.as_target_entry()?.expr.as_aggref()?;
            // The built-in sums of integers have no initial value or direct arguments.
            if !matches!(sum.aggfnoid, 2107..=2109)
                || sum.aggfilter.is_some()
                || !sum.aggorder.is_nil()
                || !sum.aggdistinct.is_nil()
                || sum.args.len() != 1
                || sum.args.iter().next()?.as_target_entry()?.expr.as_var().is_none()
            {
                return None;
            }
            let co = target.expr.as_coalesce_expr()?;
            if co.args.len() != 2 || co.coalescetype != sum.aggtype {
                return None;
            }
            let mut args = co.args.iter();
            let param = args.next()?.as_param()?;
            let fallback = args.next()?.as_const()?;
            if fallback.constisnull || fallback.consttype != sum.aggtype || param.paramtype != sum.aggtype {
                return None;
            }
            if expected.is_some() && !fallback.constbyval
                && (fallback.constlen != -1 || fallback.consttype != types_core::catalog::NUMERICOID)
            {
                return None;
            }
            total = Some(sum);
            (&agg.plan, param, Output::Default(fallback.constvalue, fallback.constbyval))
        }
        _ => return None,
    };
    if let Some((oid, byval)) = expected {
        if oid != result.paramtype || byval != matches!(&out, Output::Default(_, true)) {
            return None;
        }
    }
    if result.paramkind != ParamKind::PARAM_EXEC
        || Some(result.paramid) != init.setParam.iter().next()
        || p.righttree.is_some()
        || !p.qual.is_nil()
        || !p.initPlan.is_nil()
    {
        return None;
    }
    let scan = p.lefttree?.as_function_scan()?;
    let fp = &scan.scan.plan;
    if scan.funcordinality
        || scan.functions.len() != 1
        || !fp.initPlan.is_nil()
        || fp.lefttree.is_some()
        || fp.righttree.is_some()
        || !only_vars(fp)
    {
        return None;
    }
    // Plain comparisons cannot introduce another execution boundary.
    // For live elements we additionally check each comparison's function.
    if !fp.qual.iter().all(|q| {
        q.as_op_expr().is_some_and(|op| {
            !op.opretset
                && op.opfuncid < types_core::catalog::FirstUnpinnedObjectId
                && op.args.len() == 2
                && op.args.iter().all(|x| {
                    x.as_var().is_some() || x.as_const().is_some() || x.as_param().is_some_and(|z| z.paramkind == ParamKind::PARAM_EXTERN)
                })
        })
    }) {
        return None;
    }
    let f = scan.functions.iter().next()?.as_range_tbl_function()?.funcexpr?.as_func_expr()?;
    if f.funcid != gravity_decompose::catalog::srf::F_UNNEST_ANYARRAY || f.args.len() != 1 || !f.funcretset {
        return None;
    }
    let arg = f.args.iter().next()?.as_param()?;
    if arg.paramkind != ParamKind::PARAM_EXTERN || params::fetch_hook(params).is_some() {
        return None;
    }
    if let Output::Array(elem) = out {
        if result.paramtype != arg.paramtype || elem != f.funcresulttype {
            return None;
        }
    }
    let slot = params::slot(params, arg.paramid)?;
    if slot.ptype != arg.paramtype || slot.pflags & params::PARAM_FLAG_CONST == 0 {
        return None;
    }
    if !slot.isnull && !super::raw::empty_array(slot.value, f.funcresulttype) {
        let elem = f.funcresulttype;
        if elem < types_core::catalog::FirstNormalObjectId {
            return None;
        }
        if let (Output::Default(value, byval), Some(sum)) = (&out, total) {
            return Some(Output::Sum(scan, sum, (*value, *byval), elem, slot.value));
        }
        let key = p.targetlist.iter().next()?.as_target_entry()?;
        if key.resjunk {
            return None;
        }
        let v = key.expr.as_var()?;
        if v.varno != types_nodes::primnodes::OUTER_VAR || v.varattno != 1 || v.vartype != elem {
            return None;
        }
        let te = fp.targetlist.iter().next()?.as_target_entry()?;
        let row = te.expr.as_var()?;
        if te.resjunk || row.varno != scan.scan.scanrelid as i32 || row.varattno != 0 || row.vartype != elem || row.varlevelsup != 0 {
            return None;
        }
        return Some(Output::Rows(scan, child.as_sort()?, elem, slot.value));
    }
    Some(out)
}

pub fn scalar(ps: &PlannedStmt<'_>, params: ParamListHandle, mcx: Mcx<'_>) -> PgResult<Option<Datum>> {
    scalar_in(ps, params, mcx, None)
}

/// A direct PL result outlives the plan pin. Array constructors already
/// place their images in mcx. Copy a pass-by-reference fallback there too.
pub fn scalar_in(
    ps: &PlannedStmt<'_>,
    params: ParamListHandle,
    mcx: Mcx<'_>,
    expected: Option<(Oid, bool)>,
) -> PgResult<Option<Datum>> {
    match resolve(ps, params, expected) {
        Some(Output::Rows(scan, sort, elem, value)) => super::singleton::sorted(mcx, scan, sort, params, elem, value),
        Some(Output::Sum(scan, sum, fallback, elem, value)) => {
            use super::singleton::Total;
            match super::singleton::total(mcx, scan, sum, params, elem, value)? {
                None => Ok(None),
                Some(Total::Value(d)) => Ok(Some(d)),
                Some(Total::Null) if expected.is_some() && !fallback.1 => super::raw::copy_inline_numeric(mcx, fallback.0),
                Some(Total::Null) => Ok(Some(fallback.0)),
            }
        }
        Some(Output::Array(elem)) => {
            let image = arrayfuncs::construct_empty_array(mcx, elem)?;
            Ok(Some(Datum::from_u64(image.leak().as_ptr() as u64)))
        }
        Some(Output::Default(d, false)) if expected.is_some() => super::raw::copy_inline_numeric(mcx, d),
        Some(Output::Default(d, _)) => Ok(Some(d)),
        None => Ok(None),
    }
}
