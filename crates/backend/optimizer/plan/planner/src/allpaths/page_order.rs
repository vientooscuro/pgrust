//! Ordering a preserved input before its lookups may also evaluate a key
//! on rows rejected by a later filter. Admit only pure text operations
//! that cannot produce a data-dependent error.

use types_nodes::{Node, NodeTag};
use types_pathnodes::{PathId, PathNode, PlannerInfo, PtId, AGG_SORTED};

use crate::run::PlannerRun;

const TEXT_BTREE_FAMILY: u32 = 1994;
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

pub(super) fn computable<'mcx>(run: &PlannerRun<'mcx>, target: PtId, expr: Node<'mcx>, family: u32) -> bool {
    let q = run.parse();
    family == TEXT_BTREE_FAMILY && !q.hasRowSecurity && !q.hasModifyingCTE
        && !q.hasTargetSRFs && q.rowMarks.is_nil() && crate::analyzejoins::builtin_ordering(q)
        && safe(run, Some(target), expr, 64)
}

pub(super) fn text_projection<'mcx>(run: &PlannerRun<'mcx>, expr: Node<'mcx>) -> bool {
    safe(run, None, expr, 64)
}

fn safe<'mcx>(run: &PlannerRun<'mcx>, target: Option<PtId>, expr: Node<'mcx>, depth: u8) -> bool {
    // Bound the extra work during join enumeration for deeply nested keys.
    if depth == 0 {
        return false;
    }
    let check = |n| safe(run, target, n, depth - 1);
    match expr.node_tag() {
        NodeTag::T_Const => true,
        NodeTag::T_Var => {
            let v = expr.as_var().expect("Var");
            // The same base column before and after an outer join may have
            // different nulling relations. Require the exact projected Var.
            v.varlevelsup == 0 && v.varattno > 0 && v.vartype < types_core::catalog::FirstNormalObjectId
                && target.is_none_or(|pt| run.root.pathtarget(pt).exprs.iter().any(|&id| {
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
