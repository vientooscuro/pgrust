//! PL expressions and forward SPI cursors with one built-in set-returning
//! function. There is no alternate access path to choose using parameter values.
//! Keep the usual cached plan validation and honor explicit planning modes.
use super::CachedPlanSource;
use types_core::{BOOLOID, INT2OID, INT4OID, INT8OID, NUMERICOID, Oid, TIMESTAMPTZOID};
use types_nodes::parsenodes::{Query, RTEKind, RangeTblFunction};
use types_nodes::primnodes::{BoolExprType, ParamKind, SubLinkType};
use types_nodes::{CmdType, Node, NodeTag};
use types_portal::{params, ParamListHandle};

const ARRAY_UNNEST: Oid = 2331;
const JSONB_TO_RECORDSET: Oid = 3491;

fn plain(q: &Query<'_>) -> bool {
    q.commandType == CmdType::CMD_SELECT && !q.hasRowSecurity && !q.hasForUpdate
        && !q.hasModifyingCTE && !q.hasTargetSRFs && !q.hasWindowFuncs && !q.hasGroupRTE
        && q.utilityStmt.is_none() && q.resultRelation == 0 && q.rteperminfos.is_nil()
        && q.groupClause.is_nil() && q.groupingSets.is_nil() && q.havingQual.is_none()
        && q.rowMarks.is_nil() && q.cteList.is_nil() && q.distinctClause.is_nil()
        && q.setOperations.is_none() && q.constraintDeps.is_nil() && q.withCheckOptions.is_nil()
        && q.limitOffset.is_none() && q.limitCount.is_none() && q.windowClause.is_nil()
}

fn param_type(n: Node<'_>, params: ParamListHandle) -> Option<Oid> {
    let p = n.as_param()?;
    if p.paramkind != ParamKind::PARAM_EXTERN || p.paramid < 1 || p.paramcollid != 0 {
        return None;
    }
    let v = params::slot(params, p.paramid)?;
    (v.ptype == p.paramtype && v.pflags == params::PARAM_FLAG_CONST).then_some(v.ptype)
}

fn field(n: Node<'_>) -> Option<Oid> {
    let v = n.as_var()?;
    (v.varno == 1 && v.varlevelsup == 0 && v.varattno > 0 && v.varcollid == 0)
        .then_some(v.vartype)
}

fn comparison(n: Node<'_>, params: ParamListHandle) -> Option<()> {
    let op = n.as_op_expr()?;
    if n.node_tag() != NodeTag::T_OpExpr || op.args.len() != 2 || op.opretset
        || op.opresulttype != BOOLOID || op.inputcollid != 0
    {
        return None;
    }
    let left = field(op.args.nth(0))?;
    let arg = op.args.nth(1);
    let right = match arg.as_const() {
        Some(c) => c.consttype,
        None => param_type(arg, params)?,
    };
    // Pre-planning operator function IDs can still be unresolved.
    let code = match (op.opno, left, right) {
        (521, INT4OID, INT4OID) => 147,
        (525, INT4OID, INT4OID) => 150,
        (413, INT8OID, INT8OID) => 470,
        (415, INT8OID, INT8OID) => 472,
        (419, INT8OID, INT4OID) => 477,
        (430, INT8OID, INT4OID) => 479,
        (1324, TIMESTAMPTZOID, TIMESTAMPTZOID) => 1157,
        (1325, TIMESTAMPTZOID, TIMESTAMPTZOID) => 1156,
        _ => return None,
    };
    (op.opfuncid == 0 || op.opfuncid == code).then_some(())
}

fn single_scan<'a>(
    q: &Query<'a>, params: ParamListHandle, function: Oid,
) -> Option<(&'a RangeTblFunction<'a>, Oid, Oid)> {
    if !plain(q) || q.hasSubLinks || q.rtable.len() != 1 || q.jointree?.fromlist.len() != 1
        || q.jointree?.fromlist.nth(0).as_range_tbl_ref()?.rtindex != 1
    {
        return None;
    }
    let r = q.rtable.nth(0).as_range_tbl_entry()?;
    if r.rtekind != RTEKind::RTE_FUNCTION || r.funcordinality || r.lateral || r.functions.len() != 1
        || !r.securityQuals.is_nil() || r.security_barrier || r.tablesample.is_some()
    {
        return None;
    }
    let rf = r.functions.nth(0).as_range_tbl_function()?;
    let f = rf.funcexpr?.as_func_expr()?;
    if f.funcid != function || !f.funcretset || f.args.len() != 1 || f.funccollid != 0 || f.inputcollid != 0 {
        return None;
    }
    Some((rf, f.funcresulttype, param_type(f.args.nth(0), params)?))
}

/// For ARRAY the visible target is the whole row. Its keys are resjunk
/// columns. The cursor may also order by a visible column or a simple CASE.
fn ordered(q: &Query<'_>, params: ParamListHandle, whole_row: bool) -> Option<()> {
    if q.hasAggs || !(1..=3).contains(&q.sortClause.len()) { return None; }
    let mut keys = 0;
    for n in q.targetList.iter().skip(usize::from(whole_row)) {
        let t = n.as_target_entry()?;
        if whole_row && (!t.resjunk || t.ressortgroupref == 0) { return None; }
        let ty = if let Some(c) = t.expr.as_case_expr() {
            if whole_row || !t.resjunk || c.casetype != INT4OID || c.arg.is_some() || c.args.len() != 1
                || c.defresult?.as_const()?.consttype != INT4OID
            {
                return None;
            }
            let w = c.args.nth(0).as_case_when()?;
            comparison(w.expr?, params)?;
            w.expr?.as_op_expr()?.args.nth(1).as_const()?;
            if w.result?.as_const()?.consttype != INT4OID { return None; }
            INT4OID
        } else {
            field(t.expr)?
        };
        if t.ressortgroupref == 0 { continue; }
        let k = q.sortClause.iter().find_map(|e| {
            e.as_sort_group_clause().filter(|k| k.tleSortGroupRef == t.ressortgroupref)
        })?;
        match (ty, k.sortop, k.eqop) {
            (INT4OID, 97 | 521, 96) | (INT8OID, 412 | 413, 410)
                | (TIMESTAMPTZOID, 1322 | 1324, 1320) => keys += 1,
            _ => return None,
        }
    }
    (keys == q.sortClause.len()).then_some(())
}

/// JSON conversion (including errors and time zone) runs on each OPEN.
fn cursor(q: &Query<'_>, params: ParamListHandle) -> Option<()> {
    if !q.canSetTag || q.jointree?.quals.is_some() || !(1..=16).contains(&q.targetList.len()) {
        return None;
    }
    let (rf, result, arg) = single_scan(q, params, JSONB_TO_RECORDSET)?;
    if result != types_core::RECORDOID || arg != types_core::JSONBOID
        || !(1..=16).contains(&rf.funccolcount) || rf.funccolcount as usize != rf.funccoltypes.len()
        || !rf.funccoltypes.iter().all(|ty| matches!(ty, INT4OID | INT8OID | TIMESTAMPTZOID))
    {
        return None;
    }
    ordered(q, params, false)
}

fn sorted(q: &Query<'_>, elem: Oid, params: ParamListHandle) -> Option<()> {
    if q.targetList.len() != q.sortClause.len() + 1 { return None; }
    let t = q.targetList.nth(0).as_target_entry()?;
    let v = t.expr.as_var()?;
    if t.resjunk || v.varno != 1 || v.varlevelsup != 0 || v.varattno != 0 || v.vartype != elem
        || elem < types_core::FirstNormalObjectId
    {
        return None;
    }
    ordered(q, params, true)?;
    if let Some(cond) = q.jointree?.quals {
        if let Some(b) = cond.as_bool_expr() {
            if b.boolop != BoolExprType::AND_EXPR || !(1..=4).contains(&b.args.len()) { return None; }
            for x in b.args.iter() { comparison(x, params)?; }
        } else {
            comparison(cond, params)?;
        }
    }
    Some(())
}

fn total(q: &Query<'_>, ty: Oid) -> Option<()> {
    if !q.hasAggs || !q.sortClause.is_nil() || q.targetList.len() != 1 || q.jointree?.quals.is_some() {
        return None;
    }
    let t = q.targetList.nth(0).as_target_entry()?;
    let a = t.expr.as_aggref()?;
    if t.resjunk || a.aggtype != ty || a.agglevelsup != 0 || a.args.len() != 1
        || a.aggfilter.is_some() || !a.aggdirectargs.is_nil() || !a.aggorder.is_nil()
        || !a.aggdistinct.is_nil() || a.aggstar || a.aggvariadic
    {
        return None;
    }
    let arg = field(a.args.nth(0).as_target_entry()?.expr)?;
    match (a.aggfnoid, arg, ty) {
        (2107, INT8OID, NUMERICOID) | (2108, INT4OID, INT8OID) | (2109, INT2OID, INT8OID) => Some(()),
        _ => None,
    }
}

fn fixed_expr(q: &Query<'_>, params: ParamListHandle) -> Option<()> {
    if !q.canSetTag || !q.hasSubLinks || !plain(q) || q.hasAggs || !q.rtable.is_nil()
        || !q.sortClause.is_nil() || q.targetList.len() != 1 || !q.jointree?.fromlist.is_nil()
        || q.jointree?.quals.is_some()
    {
        return None;
    }
    let te = q.targetList.nth(0).as_target_entry()?;
    if te.resjunk { return None; }
    let (sl, fallback) = if let Some(co) = te.expr.as_coalesce_expr() {
        if co.args.len() != 2 { return None; }
        let d = co.args.nth(1);
        let ty = co.coalescetype;
        if let Some(f) = d.as_func_expr() {
            if !matches!((f.funcid, ty), (481, INT8OID) | (1740, NUMERICOID))
                || f.funcretset || f.funcresulttype != ty || f.args.len() != 1
                || f.args.nth(0).as_const()?.consttype != INT4OID
            {
                return None;
            }
        } else if d.as_const()?.consttype != ty {
            return None;
        }
        (co.args.nth(0).as_sub_link()?, Some(ty))
    } else {
        (te.expr.as_sub_link()?, None)
    };
    if sl.subLinkId != 0 || sl.testexpr.is_some() || !sl.operName.is_nil() { return None; }
    let inner = sl.subselect.as_query()?;
    let (_, elem, _) = single_scan(inner, params, ARRAY_UNNEST)?;
    match (sl.subLinkType, fallback) {
        (SubLinkType::ARRAY_SUBLINK, None) => sorted(inner, elem, params),
        (SubLinkType::EXPR_SUBLINK, Some(ty)) => total(inner, ty),
        _ => None,
    }
}

pub(super) fn prefer(src: &mut CachedPlanSource, p: ParamListHandle, spi_cursor: bool) -> bool {
    if src.num_custom_plans != 0 || !src.is_saved || !src.is_valid || src.depends_on_rls
        || src.reanalyze.is_none() || src.binding.is_some()
        || (spi_cursor && src.cursor_options != types_portal::CURSOR_OPT_NO_SCROLL)
        || (!spi_cursor && !params::is_fetch_hooked(p)) || params::fetch_hook(p).is_some()
    {
        return false;
    }
    let [q] = super::shared::peek(src) else { return false };
    if spi_cursor {
        cursor(q, p).is_some()
    } else {
        !params::defers_to_evaluation(p) && fixed_expr(q, p).is_some()
    }
}
