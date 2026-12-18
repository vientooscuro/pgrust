//! Recognize a short, forward-only jsonb_to_recordset cursor after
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

const MAX_COLS: usize = 16;

// pg_qsort uses stable insertion for fewer than seven elements.
pub(super) const MAX_ROWS: usize = 6;
const MAX_KEYS: usize = 3;

pub struct Row {
    pub values: [u64; MAX_COLS],
    pub nulls: [u8; MAX_COLS],
}

pub enum Fetch {
    Empty,
    One(Row),
    Few(Vec<Row>),
}

fn eligible(ps: &'static PlannedStmt<'static>, params: ParamListHandle) -> Option<(&'static types_nodes::plannodes::Sort<'static>, usize)> {
    if ps.hasModifyingCTE || !ps.subplans.is_nil() || !ps.rowMarks.is_nil() || params.is_null() {
        return None;
    }
    let Some(top) = ps.planTree else { return None };
    let Some(sort) = top.as_sort() else { return None };
    let Some(scan) = sort.plan.lefttree.and_then(|n| n.as_function_scan()) else { return None };
    let Some(r) = scan.functions.iter().next().and_then(|x| x.as_range_tbl_function()) else { return None };
    let Some(f) = r.funcexpr.and_then(|x| x.as_func_expr()) else { return None };
    if f.funcid != JSONB_TO_RECORDSET || !f.funcretset || f.funcresulttype != RECORDOID || f.args.len() != 1 {
        return None;
    }
    let Some(a) = f.args.nth(0).as_param() else { return None };
    if a.paramkind != ParamKind::PARAM_EXTERN || a.paramtype != JSONBOID || params::fetch_hook(params).is_some() {
        return None;
    }
    let Some(slot) = params::slot(params, a.paramid) else { return None };
    if slot.ptype != JSONBOID || slot.pflags & params::PARAM_FLAG_CONST == 0 {
        return None;
    }
    let n = if slot.isnull { 0 } else { super::raw::small_jsonb_array(slot.value)? };
    if sort.plan.righttree.is_some()
        || !sort.plan.initPlan.is_nil()
        || !sort.plan.qual.is_nil()
        || sort.sortOperators.iter().any(|&oid| oid >= FirstUnpinnedObjectId)
        || sort.collations.iter().any(|&oid| oid != 0)
        || !sort.plan.targetlist.iter().all(|e| e.as_target_entry().is_some_and(|t| t.expr.as_var().is_some()))
        || scan.funcordinality
        || scan.functions.len() != 1
    {
        return None;
    }
    let p = &scan.scan.plan;
    if p.lefttree.is_some()
        || p.righttree.is_some()
        || !p.initPlan.is_nil()
        || !p.qual.is_nil()
        || !p.targetlist.iter().all(|e| e.as_target_entry().is_some_and(|t| simple_key(t.expr)))
    {
        return None;
    }
    (r.funccolcount > 0
        && r.funccoltypes.len() == r.funccolcount as usize
        && r.funccoltypes.iter().all(|oid| matches!(oid, INT4OID | INT8OID | TIMESTAMPTZOID)))
        .then_some((sort, n))
}

fn supported_projection(scan: &types_nodes::plannodes::FunctionScan<'_>) -> bool {
    let Some(r) = scan.functions.iter().next().and_then(|r| r.as_range_tbl_function()) else { return false };
    let is_column = |expr: Node<'_>| expr.as_var().is_some_and(|v| {
        v.varno == scan.scan.scanrelid as i32 && v.varlevelsup == 0
            && v.varattno > 0 && v.varattno as usize <= r.funccoltypes.len()
            && v.vartype == r.funccoltypes.nth(v.varattno as usize - 1)
    });
    scan.scan.plan.targetlist.iter().all(|item| {
        let Some(te) = item.as_target_entry() else { return false };
        if is_column(te.expr) { return true }
        let Some(c) = te.expr.as_case_expr() else { return false };
        // simple_key has already limited the case to integer constants
        // and a binary operator on a column and a constant.
        c.args.iter().all(|arm| {
            let Some(op) = arm.as_case_when().and_then(|w| w.expr).and_then(|e| e.as_op_expr()) else { return false };
            op.opno < FirstUnpinnedObjectId && is_column(op.args.nth(0))
                && matches!(op.opfuncid, 65 | 66 | 144 | 147 | 149 | 150 | 467..=472 | 474..=479 | 852..=857 | 1152..=1157)
        })
    })
}

/// A fetch larger than the whole input reaches EOF in this step. Decline
/// before running the scan when the caller might need a suspended cursor.
pub fn fetch(
    ps: &'static PlannedStmt<'static>,
    params: ParamListHandle,
    env: types_portal::QueryEnvHandle,
    count: u64,
    desc: &types_tuple::TupleDescData<'_>,
) -> types_error::PgResult<Option<Fetch>> {
    let Some((sort, n)) = eligible(ps, params) else { return Ok(None) };
    if n == 0 {
        return Ok(Some(Fetch::Empty));
    }
    if count <= n as u64 || desc.natts <= 0 || desc.natts as usize > MAX_COLS || desc.attrs.len() < desc.natts as usize
        || sort.gravity_rewrite.is_some()
        || !sort.sortOperators.iter().all(|&oid| matches!(oid, 97 | 521 | 412 | 413 | 1322 | 1324))
    {
        return Ok(None);
    }
    let scan = sort.plan.lefttree.expect("checked scan");
    let fscan = scan.as_function_scan().expect("checked function");
    if !supported_projection(fscan) { return Ok(None) }
    let projected = &fscan.scan.plan.targetlist;
    let mut attrs = [0; MAX_COLS];
    let mut types = [0; MAX_COLS];
    let mut len = 0;
    for item in sort.plan.targetlist.iter() {
        let te = item.as_target_entry().expect("checked target");
        if te.resjunk { continue }
        let v = te.expr.as_var().expect("checked sort variable");
        if v.varno != types_nodes::primnodes::OUTER_VAR || v.varlevelsup != 0
            || v.varattno <= 0 || v.varattno as usize > projected.len()
            || len >= desc.natts as usize || !matches!(v.vartype, INT4OID | INT8OID | TIMESTAMPTZOID)
            || desc.attrs[len].atttypid != v.vartype || !desc.attrs[len].attbyval
        {
            return Ok(None);
        }
        attrs[len] = v.varattno as usize - 1;
        types[len] = v.vartype;
        len += 1;
    }
    if len != desc.natts as usize { return Ok(None) }
    let blank = || Row { values: [0; MAX_COLS], nulls: [1; MAX_COLS] };
    if n == 1 {
        let mut row = blank();
        super::store::projected_rows(ps, scan, params, env, &attrs[..len], &types[..len], core::slice::from_mut(&mut row))?;
        return Ok(Some(Fetch::One(row)));
    }
    // Include resjunk sort keys in the private tail, never in the SPI descriptor.
    // Complete validation before the first call into the executor.
    let k = sort.sortColIdx.len();
    if !(1..=MAX_KEYS).contains(&k) || len + k > MAX_COLS || sort.numCols != k as i32
        || sort.sortOperators.len() != k || sort.collations.len() != k || sort.nullsFirst.len() != k
    {
        return Ok(None);
    }
    for (j, &att) in sort.sortColIdx.iter().enumerate() {
        if att <= 0 || att as usize > projected.len() { return Ok(None); }
        let pos = att as usize - 1;
        let Some(te) = projected.nth(pos).as_target_entry() else { return Ok(None) };
        if te.resno != att { return Ok(None); }
        let ty = if let Some(v) = te.expr.as_var() {
            if v.varcollid != 0 { return Ok(None); }
            v.vartype
        } else if let Some(c) = te.expr.as_case_expr() {
            c.casetype
        } else {
            return Ok(None);
        };
        if !matches!((ty, sort.sortOperators[j]),
            (INT4OID, 97 | 521) | (INT8OID, 412 | 413) | (TIMESTAMPTZOID, 1322 | 1324))
        {
            return Ok(None);
        }
        attrs[len + j] = pos;
        types[len + j] = ty;
    }
    let mut rows = mcx::std_vec_with_capacity("gravity_hosts", n)?; // alloc: Exec
    rows.resize_with(n, blank);
    super::store::projected_rows(ps, scan, params, env, &attrs[..len + k], &types[..len + k], &mut rows)?;
    cancelpoll::interrupts::check()?;
    order(&mut rows, len, sort.sortOperators, sort.nullsFirst);
    Ok(Some(Fetch::Few(rows)))
}

/// As in pg_qsort for n < 7, only exchange strictly inverted pairs.
/// NULL placement is absolute, independent of the direction of the key.
fn order(rows: &mut [Row], start: usize, ops: &[u32], first: &[bool]) {
    let after = |a: &Row, b: &Row| {
        for (j, &op) in ops.iter().enumerate() {
            let i = start + j;
            let (an, bn) = (a.nulls[i] != 0, b.nulls[i] != 0);
            if an != bn { return an != first[j]; }
            if an { continue; }
            let (x, y) = (a.values[i], b.values[i]);
            let cmp = if matches!(op, 97 | 521) {
                (x as i32).cmp(&(y as i32))
            } else {
                (x as i64).cmp(&(y as i64))
            };
            if !cmp.is_eq() { return cmp.is_gt() != matches!(op, 521 | 413 | 1324); }
        }
        false
    };
    for i in 1..rows.len() {
        let mut j = i;
        while j > 0 && after(&rows[j - 1], &rows[j]) {
            rows.swap(j - 1, j);
            j -= 1;
        }
    }
}
