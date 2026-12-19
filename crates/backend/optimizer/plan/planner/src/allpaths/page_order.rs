//! Ordering a preserved input before its lookups may also evaluate a key
//! on rows rejected by a later filter. Admit only pure operations
//! that cannot produce a data-dependent error.

use types_nodes::{Node, NodeTag};
use types_pathnodes::{PathId, PathNode, PlannerInfo, PtId, AGG_SORTED};

use crate::run::PlannerRun;

mod validation;
pub(super) use validation::{preserve, preserve_leaf};

const TEXT_BTREE_FAMILY: u32 = 1994;
const INTEGER_BTREE_FAMILY: u32 = 1976;
const INT4_EQ: u32 = 96;
const TEXT_EQ: u32 = 98;
const TEXT_NE: u32 = 531;
const TEXT_CONCAT: u32 = 654;

// Accept a bounded object or array built from scalar inputs, with no variadic
// argument, nullable key, or call to a user-defined output function.
fn fixed_json<'m>(mcx: mcx::Mcx<'m>, e: Node<'m>, depth: u8, left: &mut usize) -> types_error::PgResult<bool> {
    use types_core::catalog::{BOOLOID, INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
    const JSONB_BUILD_ARRAY: u32 = 3271;
    const JSONB_BUILD_OBJECT: u32 = 3273;
    let Some(f) = e.as_func_expr() else { return Ok(false) };
    let object = f.funcid == JSONB_BUILD_OBJECT;
    if depth == 0 || !object && f.funcid != JSONB_BUILD_ARRAY || f.funcretset || f.funcvariadic || object && f.args.len() % 2 != 0 {
        return Ok(false);
    }
    for (i, a) in f.args.iter().enumerate() {
        if *left == 0 {
            return Ok(false);
        }
        *left -= 1;
        let key = object && i % 2 == 0;
        if let Some(c) = a.as_const() {
            if c.consttype == TEXTOID || c.consttype == JSONBOID && !key {
                if c.constisnull {
                    if key {
                        return Ok(false);
                    }
                } else if crate::selfuncs::varlena_datum_payload_any(mcx, c.constvalue)?.len() > 1024 {
                    return Ok(false);
                }
                continue;
            }
        }
        if key {
            return Ok(false);
        }
        if matches!(a.node_tag(), NodeTag::T_Const | NodeTag::T_Var | NodeTag::T_Param)
            && matches!(::costsize::expr_type_typmod(a).0, BOOLOID | INT2OID | INT4OID | INT8OID)
        {
            continue;
        }
        // A proven predicate has a built-in, bounded JSON output even
        // if its inputs include variable-length data.
        if matches!(a.node_tag(), NodeTag::T_OpExpr | NodeTag::T_BoolExpr | NodeTag::T_CaseExpr)
            && ::costsize::expr_type_typmod(a).0 == BOOLOID
            && safe_projection_tree(mcx, a)?
        {
            continue;
        }
        if !fixed_json(mcx, a, depth - 1, left)? {
            return Ok(false);
        }
    }
    Ok(true)
}

// Subtracting a numeric from zero cannot increase its magnitude.
// Integer subtraction and nonzero minuends can overflow.
fn zero_minus_column<'m>(mcx: mcx::Mcx<'m>, lhs: Node<'m>, rhs: Node<'m>) -> types_error::PgResult<bool> {
    use types_core::catalog::NUMERICOID;
    let (Some(c), Some(v)) = (lhs.as_const(), rhs.as_var()) else { return Ok(false) };
    if c.constisnull || c.consttype != NUMERICOID || v.vartype != NUMERICOID {
        return Ok(false);
    }
    let n = adt_numeric::Num::from_payload(crate::selfuncs::varlena_datum_payload_any(mcx, c.constvalue)?);
    Ok(!n.is_special() && n.ndigits() == 0)
}

// A trailing escape or an indeterminate collation can fail only on
// a later row. Prove simple LIKE predicates inside CASE separately.
fn safe_projection_tree<'m>(mcx: mcx::Mcx<'m>, e: Node<'m>) -> types_error::PgResult<bool> {
    use types_core::catalog::{DEFAULT_COLLATION_OID, C_COLLATION_OID, POSIX_COLLATION_OID, TEXTOID};
    const TEXT_LIKE: u32 = 1209;
    const NUMERIC_SUB: u32 = 1759;
    struct Proof<'m>(mcx::Mcx<'m>);
    impl<'m> nodes_core::NodeWalker<'m> for Proof<'m> {
        fn visit(&mut self, n: Node<'m>) -> types_error::PgResult<bool> {
            match n.node_tag() {
                NodeTag::T_List | NodeTag::T_CaseExpr | NodeTag::T_CaseWhen | NodeTag::T_BoolExpr
                | NodeTag::T_CoalesceExpr | NodeTag::T_NullTest | NodeTag::T_BooleanTest => {}
                NodeTag::T_Var | NodeTag::T_Param | NodeTag::T_Const | NodeTag::T_CaseTestExpr => return Ok(false),
                NodeTag::T_OpExpr => {
                    let op = n.as_op_expr().expect("OpExpr");
                    if op.opretset || op.args.len() != 2 {
                        return Ok(true);
                    }
                    match op.opno {
                        INT4_EQ => {}
                        NUMERIC_SUB if zero_minus_column(self.0, op.args.nth(0), op.args.nth(1))? => {}
                        TEXT_EQ | TEXT_NE if op.inputcollid != 0 => {}
                        TEXT_LIKE if matches!(op.inputcollid, DEFAULT_COLLATION_OID | C_COLLATION_OID | POSIX_COLLATION_OID) => {
                            let Some(c) = op.args.nth(1).as_const() else { return Ok(true) };
                            if c.constisnull || c.consttype != TEXTOID {
                                return Ok(true);
                            }
                            let pattern = crate::selfuncs::varlena_datum_payload_any(self.0, c.constvalue)?;
                            if pattern.len() > 128 || pattern.contains(&b'\\') || pattern.iter().filter(|&&c| c == b'%').count() > 1 {
                                return Ok(true);
                            }
                        }
                        _ => return Ok(true),
                    }
                }
                _ => return Ok(true),
            }
            nodes_core::expression_tree_walker(n, self)
        }
    }
    Ok(!nodes_core::NodeWalker::visit(&mut Proof(mcx), e)?)
}

// Sorting the preserved side can stop its joins at the page boundary.
// A cheap SELECT expression normally runs on every row below the final Sort.
// Do not hide its errors, even when the sort key itself is just a Var.
pub(super) fn projection_may_stop<'m>(run: &mut PlannerRun<'m>) -> types_error::PgResult<bool> {
    let Some(list) = run.processed_tlist else { return Ok(false) };
    for n in list.iter() {
        let t = n.as_target_entry().expect("processed target");
        if !may_stop_column(run, t.expr, t.ressortgroupref != 0)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn may_stop_column<'m>(run: &mut PlannerRun<'m>, e: Node<'m>, sort: bool) -> types_error::PgResult<bool> {
    if matches!(e.node_tag(), NodeTag::T_Var | NodeTag::T_Const | NodeTag::T_Param) {
        return Ok(true);
    }
    // make_sort_input_target postpones volatile and costly non-key
    // projections on a limited query. Keep that decision unchanged.
    if !sort && clauses::contain_volatile_functions(e)? {
        return Ok(true);
    }
    if safe::<true>(None, e, 64) || fixed_json(run.mcx, e, 8, &mut 256)? || crate::decorrelate::eager_safe(e)? || safe_projection_tree(run.mcx, e)? {
        return Ok(true);
    }
    if !sort && run.parse().limitCount.is_some()
        && crate::grouping::expensive_sort_projection(run, e)?
    {
        return Ok(true);
    }
    Ok(false)
}

/// Moving the sort below a lateral lookup can make an aggregate stream
/// instead of reading its entire input before the page is returned. A
/// group boundary inside a joined input cannot resume the closing row.
/// The one-group form has no boundary until EOF (see group_run).
pub(super) fn needs_drain(run: &PlannerRun<'_>) -> bool {
    run.root.simple_rel_array.iter().flatten().any(|&id| {
        let rel = run.root.rel(id);
        let Some(idx) = rel.subroot_idx else { return false };
        if rel.subplan_params.is_empty() {
            return false;
        }
        let root = &run.rel_subroots[idx].root;
        rel.pathlist.iter().any(|&path| {
            let PathNode::SubqueryScanPath(scan) = run.root.path(path) else { return false };
            scan.subroot_subpath.is_some_and(|p| joined_groups(root, p))
        })
    })
}

fn joined_groups(root: &PlannerInfo<'_>, path: PathId) -> bool {
    let mut current = Some(path);
    let mut grouped = None;
    while let Some(id) = current {
        current = match root.path(id) {
            PathNode::ProjectionPath(p) => p.subpath,
            PathNode::LimitPath(p) if grouped.is_none() => p.subpath,
            PathNode::AggPath(a) if a.aggstrategy == AGG_SORTED && grouped.is_none() => {
                grouped = Some(!a.groupClause.is_empty());
                a.subpath
            }
            PathNode::NestPath(n) if grouped.is_some() => {
                if grouped == Some(true) || !n.jpath.inner_unique {
                    return true;
                }
                n.jpath.outerjoinpath
            }
            PathNode::HashPath(_) | PathNode::MergePath(_) => return grouped.is_some(),
            _ => return false,
        };
    }
    false
}

// A selective dimension can pick the most frequent foreign keys.
// The average across its entire key space may estimate fewer joined
// rows than a single index probe. Offer an early sort without adjusting
// that estimate globally or applying a limit below any filters.
pub(super) fn uncertain_fanout(run: &PlannerRun<'_>, path: PathId) -> types_error::PgResult<bool> {
    use types_pathnodes::{JOIN_INNER, JOIN_LEFT, RTE_RELATION};

    let root = &run.root;
    let PathNode::NestPath(n) = root.path(path) else { return Ok(false) };
    if n.jpath.jointype != JOIN_INNER || n.jpath.inner_unique || root.limit_tuples > 256.0 {
        return Ok(false);
    }
    let Some(inner) = n.jpath.innerjoinpath.map(|id| root.path(id)) else { return Ok(false) };
    if !matches!(inner, PathNode::IndexPath(_) | PathNode::BitmapHeapPath(_))
        || inner.base().param_info.is_none() || inner.base().rows <= n.jpath.path.rows
    {
        return Ok(false);
    }
    let q = run.parse();
    if root.hasLateralRTEs || q.hasRowSecurity || q.hasModifyingCTE || q.hasTargetSRFs
        || !q.rowMarks.is_nil() || !crate::gucs::enable_sort() || !crate::analyzejoins::builtin_ordering(q)
    {
        return Ok(false);
    }
    for sj in root.join_info_list.iter() {
        let Some(rt) = crate::relnode::relids_singleton_member(&sj.min_righthand) else { return Ok(false) };
        let Some(id) = root.simple_rel_array.get(rt as usize).copied().flatten() else { return Ok(false) };
        let rel = root.rel(id);
        if sj.jointype != JOIN_LEFT || rel.rtekind != RTE_RELATION || rel.fdwroutine.is_some() {
            return Ok(false);
        }
        for &rid in rel.baserestrictinfo.iter().chain(rel.joininfo.iter()) {
            let expr = *root.expr_node(root.rinfo(rid).clause);
            if !crate::decorrelate::eager_safe(expr)? || clauses::contain_exec_params(expr)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(super) fn computable<'mcx>(run: &PlannerRun<'mcx>, target: PtId, expr: Node<'mcx>, family: u32) -> bool {
    let q = run.parse();
    !q.hasRowSecurity && !q.hasModifyingCTE
        && !q.hasTargetSRFs && q.rowMarks.is_nil() && crate::analyzejoins::builtin_ordering(q)
        && match family {
            TEXT_BTREE_FAMILY => safe::<false>(Some((run, target)), expr, 64),
            INTEGER_BTREE_FAMILY => priority(run, target, expr),
            _ => false,
        }
}

// A constant priority chosen by a built-in equality on a projected
// column. Never move a cast, arithmetic or a function from either arm.
fn priority<'m>(run: &PlannerRun<'m>, target: PtId, expr: Node<'m>) -> bool {
    let Some(c) = expr.as_case_expr() else { return false };
    let integer = |n: Node<'_>| n.as_const().is_some_and(|v| v.consttype == types_core::INT4OID);
    if c.casetype != types_core::INT4OID || c.arg.is_some() || c.args.len() != 1 || !c.defresult.is_some_and(integer) {
        return false;
    }
    let Some(arm) = c.args.nth(0).as_case_when() else { return false };
    let Some(test) = arm.expr else { return false };
    let Some(op) = test.as_op_expr() else { return false };
    if test.node_tag() != NodeTag::T_OpExpr || op.opretset || op.args.len() != 2
        || !(op.opno == INT4_EQ || (op.opno == TEXT_EQ && op.inputcollid != 0))
        || !arm.result.is_some_and(integer) || op.args.nth(1).as_const().is_none()
    {
        return false;
    }
    let col = op.args.nth(0);
    let var = col.as_relabel_type().map_or(col, |r| r.arg);
    var.as_var().is_some() && safe::<false>(Some((run, target)), var, 1)
}

pub(super) fn text_projection<'mcx>(_run: &PlannerRun<'mcx>, expr: Node<'mcx>) -> bool {
    safe_text(expr)
}

pub(crate) fn safe_text(expr: Node<'_>) -> bool {
    safe::<false>(None, expr, 64)
}

fn safe<'mcx, const OUTPUT: bool>(target: Option<(&PlannerRun<'mcx>, PtId)>, expr: Node<'mcx>, depth: u8) -> bool {
    // Bound the extra work during join enumeration for deeply nested keys.
    if depth == 0 {
        return false;
    }
    let check = |n| safe::<OUTPUT>(target, n, depth - 1);
    match expr.node_tag() {
        NodeTag::T_Const => true,
        NodeTag::T_Var => {
            let v = expr.as_var().expect("Var");
            // The same base column before and after an outer join may have
            // different nulling relations. Require the exact projected Var.
            v.varlevelsup == 0 && v.varattno > 0 && v.vartype < types_core::catalog::FirstNormalObjectId
                && target.is_none_or(|(run, pt)| run.root.pathtarget(pt).exprs.iter().any(|&id| {
                    types_nodes::equal(*run.root.expr_node(id), expr)
                }))
        }
        // A pulled-up literal is either the original constant or null
        // on the unmatched side. Never unwrap a computed placeholder.
        NodeTag::T_PlaceHolderVar if OUTPUT => {
            let ph = expr.as_place_holder_var().expect("PlaceHolderVar");
            ph.phlevelsup == 0 && ph.phexpr.as_const().is_some()
        }
        NodeTag::T_CoerceViaIO if OUTPUT => {
            let io = expr.as_coerce_via_io().expect("CoerceViaIO");
            // Only built-in integer and boolean output, never text input
            // conversion or a user-defined output function.
            io.resulttype == types_core::TEXTOID
                && matches!(::costsize::expr_type_typmod(io.arg).0,
                    types_core::INT2OID | types_core::INT4OID | types_core::INT8OID | types_core::BOOLOID)
                && check(io.arg)
        }
        NodeTag::T_RelabelType => check(expr.as_relabel_type().expect("RelabelType").arg),
        NodeTag::T_NullTest => {
            let n = expr.as_null_test().expect("NullTest");
            !n.argisrow && n.arg.is_some_and(check)
        }
        NodeTag::T_BooleanTest => expr.as_boolean_test().expect("BooleanTest").arg.is_some_and(check),
        NodeTag::T_BoolExpr => expr.as_bool_expr().expect("BoolExpr").args.iter().all(check),
        NodeTag::T_CoalesceExpr => expr.as_coalesce_expr().expect("CoalesceExpr").args.iter().all(check),
        NodeTag::T_CaseExpr => {
            let c = expr.as_case_expr().expect("CaseExpr");
            c.arg.is_none() && c.args.iter().all(check) && c.defresult.is_none_or(check)
        }
        NodeTag::T_CaseWhen => {
            let w = expr.as_case_when().expect("CaseWhen");
            w.expr.is_some_and(check) && w.result.is_some_and(check)
        }
        NodeTag::T_OpExpr => {
            let o = expr.as_op_expr().expect("OpExpr");
            // textcat never invokes a type output function. textanycat and
            // anytextcat do, even though their SQL spelling is identical.
            (o.opno == TEXT_CONCAT || (matches!(o.opno, TEXT_EQ | TEXT_NE) && o.inputcollid != 0))
                && o.args.iter().all(check)
        }
        _ => false,
    }
}
