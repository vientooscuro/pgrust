//! Ordering a preserved input before its lookups may also evaluate a key
//! on rows rejected by a later filter. Admit only pure operations
//! that cannot produce a data-dependent error.

use types_nodes::{Node, NodeTag};
use types_pathnodes::{PathId, PathNode, PlannerInfo, PtId, AGG_SORTED};

use crate::run::PlannerRun;

mod validation;
pub(super) use validation::preserve;

const TEXT_BTREE_FAMILY: u32 = 1994;
const INTEGER_BTREE_FAMILY: u32 = 1976;
const INT4_EQ: u32 = 96;
const TEXT_EQ: u32 = 98;
const TEXT_NE: u32 = 531;
const TEXT_CONCAT: u32 = 654;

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
            TEXT_BTREE_FAMILY => safe(Some((run, target)), expr, 64),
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
    var.as_var().is_some() && safe(Some((run, target)), var, 1)
}

pub(super) fn text_projection<'mcx>(_run: &PlannerRun<'mcx>, expr: Node<'mcx>) -> bool {
    safe_text(expr)
}

pub(crate) fn safe_text(expr: Node<'_>) -> bool {
    safe(None, expr, 64)
}

fn safe<'mcx>(target: Option<(&PlannerRun<'mcx>, PtId)>, expr: Node<'mcx>, depth: u8) -> bool {
    // Bound the extra work during join enumeration for deeply nested keys.
    if depth == 0 {
        return false;
    }
    let check = |n| safe(target, n, depth - 1);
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
