//! A filtered count over a single heap can never exceed the number
//! of bare foreign-key entries. Probe those first, then ask for the
//! (n+1)st qualifying row only for keys which might have that many.
use super::*;
use types_core::{DATEOID, DEFAULT_COLLATION_OID, F_TEXTEQ, TEXTOID};
use types_nodes::nodes_enums::LimitOption;

pub(super) fn page(q: &Query<'_>) -> bool {
    if q.sortClause.len() != 1 || q.limitOption != LimitOption::LIMIT_OPTION_COUNT
        || q.limitOffset.is_some() || !q.limitCount.is_some_and(crate::projected::page_limit)
    {
        return false;
    }
    if q.targetList.iter().any(|n| n.as_target_entry().is_none_or(|t|
        !matches!(clauses::contain_volatile_functions(t.expr), Ok(false)))) {
        return false;
    }
    let Some(from) = q.jointree.filter(|f| f.fromlist.len() == 1) else { return false };
    let mut n = from.fromlist.nth(0);
    while let Some(j) = n.as_join_expr() {
        if j.jointype != JoinType::JOIN_LEFT || j.rarg.as_range_tbl_ref().is_none() { return false }
        let Some(op) = j.quals.and_then(|v| v.as_op_expr()) else { return false };
        if op.opno != INT4_EQ || op.args.len() != 2 || !op.args.iter().all(|v| v.as_var().is_some()) {
            return false;
        }
        n = j.larg;
    }
    n.as_range_tbl_ref().is_some_and(|r| r.rtindex == 1)
}

// Whitelist only built-in, strict, error-free tests of heap attributes.
// In particular an arbitrary boolean expression or cast may raise even
// though the preceding rows have already crossed the threshold.
fn local(n: Node<'_>) -> bool {
    let n = match n.as_bool_expr() {
        Some(b) if b.boolop == BoolExprType::NOT_EXPR && b.args.len() == 1 => b.args.nth(0),
        _ => n,
    };
    let inner = |v: Node<'_>, ty| v.as_var().is_some_and(|v|
        v.varno == 1 && v.varlevelsup == 0 && v.varattno > 0 && v.vartype == ty);
    if inner(n, BOOLOID) { return true; }
    let Some(op) = n.as_op_expr() else { return false };
    n.node_tag() == NodeTag::T_OpExpr && op.opno == 98 && matches!(op.opfuncid, 0 | F_TEXTEQ)
        && op.inputcollid == DEFAULT_COLLATION_OID && op.args.len() == 2
        && inner(op.args.nth(0), TEXTOID)
        && op.args.nth(1).as_const().is_some_and(|c| c.consttype == TEXTOID && !c.constisnull)
}

pub(super) fn binding(n: Node<'_>) -> Option<Node<'_>> {
    fn collect<'m>(n: Node<'m>, found: &mut Option<Node<'m>>, depth: u8) -> bool {
        if depth >= 8 { return false; }
        if let Some(b) = n.as_bool_expr().filter(|b| b.boolop == BoolExprType::AND_EXPR) {
            return b.args.iter().all(|a| collect(a, found, depth + 1));
        }
        if equality(n, 1, 1).is_some() {
            return found.replace(n).is_none();
        }
        local(n)
    }
    let mut found = None;
    n.as_bool_expr().filter(|b| b.boolop == BoolExprType::AND_EXPR)?;
    if collect(n, &mut found, 0) { found } else { None }
}

// Constant folding preserves a stable date input over a cstring. A
// well-formed four-digit ISO date cannot raise under any DateStyle.
// Do not invoke the input function during planning.
pub(super) fn date_test(n: Node<'_>) -> PgResult<bool> {
    let Some(op) = n.as_op_expr().filter(|o| n.node_tag() == NodeTag::T_OpExpr
        && o.args.len() == 2 && o.opresulttype == BOOLOID) else { return Ok(false) };
    let left = match op.opno {
        1097 => DATEOID,                  // date > date
        2375 => types_core::TIMESTAMPOID,  // timestamp > date
        2388 => types_core::TIMESTAMPTZOID, // timestamptz > date
        _ => return Ok(false),
    };
    if !op.args.nth(0).as_var().is_some_and(|v| v.varno == 1 && v.varlevelsup == 0
        && v.varattno > 0 && v.vartype == left) {
        return Ok(false);
    }
    let Some(b) = op.args.nth(1).as_coerce_via_io().filter(|c| c.resulttype == DATEOID)
        .and_then(|c| c.arg.as_const()).and_then(crate::setrefs::const_cstring)
        else { return Ok(false) };
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' { return Ok(false); }
    let parse = |s: &[u8]| s.iter().try_fold(0u32, |x, d|
        d.is_ascii_digit().then(|| x * 10 + u32::from(d - b'0')));
    let (Some(y), Some(m), Some(d)) = (parse(&b[..4]), parse(&b[5..7]), parse(&b[8..])) else { return Ok(false) };
    let days = match m {
        2 => 28 + u32::from(y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => 0,
    };
    Ok(y > 0 && d > 0 && d <= days && lsyscache::func_strict(lsyscache::get_opcode(op.opno)?)?)
}

pub(super) fn viable(
    run: &mut PlannerRun<'_>, c: &Count<'_>, owner: &RangeTblEntry<'_>, fact: &RangeTblEntry<'_>, rows: f64,
) -> PgResult<bool> {
    if !lsyscache::get_collation_isdeterministic(DEFAULT_COLLATION_OID)?
        || indexed(run, fact, c.key, false)?.is_none() || indexed(run, owner, c.id, true)?.is_none()
    {
        return Ok(false);
    }
    let rel = table::table_open(run.mcx, owner.relid, NoLock)?;
    let parents = f64::from(rel.rd_rel.reltuples);
    let plain = !rel.rd_rel.relhassubclass && rel.rd_rel.relam == 2;
    table::table_close(rel, NoLock)?;
    let Some(stats) = crate::selfuncs::get_att_stats(run, fact.relid, c.key, false)? else { return Ok(false) };
    let d = f64::from(stats.stadistinct);
    let distinct = if d < 0.0 { -d * rows } else { d };
    // Every possible hit needs a distinct key and at least n+1
    // non-null entries. Expect most outer keys to avoid the heap probe.
    let entries = rows * (1.0 - f64::from(stats.stanullfrac));
    let possible = distinct.min(entries / (c.offset + 1) as f64);
    if !plain || !(possible > 0.0 && possible * 2.0 <= parents) { return Ok(false); }
    let agg = if c.arg.is_some() { COUNT_ANY } else { COUNT_STAR };
    super::super::public_builtins(run, &[agg, lsyscache::get_opcode(c.comparison)?, lsyscache::get_opcode(INT4_EQ)?, F_TEXTEQ])
}

// The planner charges both CASE arms on every row. Prefer the two probes
// only when their combined candidate count, even before applying LIMIT,
// is smaller than the input of a full grouping scan. CASE has default
// selectivity one half, so undo that estimate on the outer restriction.
pub(crate) fn indexed_page(run: &PlannerRun<'_>) -> bool {
    if run.glob.subplans.len() != 2 || run.subroots.len() != 2 { return false; }
    let q = run.parse();
    let Some(quals) = q.jointree.and_then(|j| j.quals).and_then(|n| n.as_list()) else { return false };
    let paired = quals.iter().any(|e| {
        let Some(c) = e.as_case_expr().filter(|c| c.args.len() == 1 && c.arg.is_none()) else { return false };
        let Some(w) = c.args.nth(0).as_case_when() else { return false };
        let probe = |n: Option<Node<'_>>, id| n.and_then(|v| v.as_sub_plan()).is_some_and(|s|
            s.subLinkType == SubLinkType::EXISTS_SUBLINK && s.plan_id == id && s.parParam.len() == 1);
        probe(w.expr, 2) && probe(w.result, 1)
            && c.defresult.and_then(|n| n.as_const()).is_some_and(|v| v.consttype == BOOLOID && !v.constisnull && !v.constvalue.as_bool())
    });
    if !paired { return false; }
    let input = |i| run.glob.subplans.nth(i).and_then(|v| v.as_limit()).and_then(|v| v.plan.lefttree);
    let (Some(a), Some(b)) = (input(0).and_then(|n| n.as_index_scan()), input(1).and_then(|n| n.as_index_only_scan()))
        else { return false };
    if a.indexid != b.indexid || a.scan.plan.disabled_nodes != 0 || b.scan.plan.disabled_nodes != 0 { return false; }
    let Some(owner) = run.root.simple_rel_array.get(1).copied().flatten() else { return false; };
    let root = &run.subroots[1].root;
    let Some(source) = root.simple_rel_array.get(b.scan.scanrelid as usize).copied().flatten() else { return false };
    let rows = run.root.rel(owner).rows * 2.0;
    rows * (a.scan.plan.plan_rows + b.scan.plan.plan_rows) < root.rel(source).tuples
}
