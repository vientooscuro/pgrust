//! A LEFT join to an unused relation can be discarded under a grouping
//! that hides multiplicity. A pulled-up join on its right no longer has a
//! single RelOptInfo, so prove it unused here, before join distribution.

use mcx::Mcx;
use nodes_core::NodeWalker;
use types_error::PgResult;
use types_nodes::nodes_enums::CmdType;
use types_nodes::primnodes::ParamKind;
use types_nodes::parsenodes::{Query, RTEKind, RangeTblEntry};
use types_nodes::{Bitmapset, JoinExpr, Node};

// The join's ON and right-side expressions can mention the input. Any
// reference outside it, including a correlated reference from a sibling
// LATERAL subquery, rules out elimination.
struct UsedOutside<'a, 'mcx> {
    right: &'a Bitmapset<'mcx>,
    join: i32,
    depth: u32,
    inside: bool,
}

impl<'mcx> NodeWalker<'mcx> for UsedOutside<'_, 'mcx> {
    fn visit(&mut self, n: Node<'mcx>) -> PgResult<bool> {
        if self.inside {
            // An InitPlan parameter can hide a volatile call or a raise.
            return Ok(n.as_param().is_some_and(|p| p.paramkind == ParamKind::PARAM_EXEC)
                || nodes_core::expression_tree_walker(n, self)?);
        }
        if let Some(j) = n.as_join_expr() {
            if self.depth == 0 && j.rtindex == self.join {
                self.inside = true;
                let depends = self.visit(j.rarg)? || nodes_core::walk_opt(j.quals, self)?;
                self.inside = false;
                return Ok(depends || self.visit(j.larg)?);
            }
        }
        if let Some(v) = n.as_var() {
            return Ok(v.varlevelsup == self.depth
                && (self.right.is_member(v.varno) || self.right.overlap(&v.varnullingrels)));
        }
        if let Some(p) = n.as_place_holder_var() {
            if p.phlevelsup == self.depth
                && (self.right.overlap(&p.phrels) || self.right.overlap(&p.phnullingrels))
            {
                return Ok(true);
            }
        }
        if let Some(q) = n.as_query() {
            return self.visit_query_ref(q);
        }
        nodes_core::expression_tree_walker(n, self)
    }

    fn visit_query_ref(&mut self, q: &'mcx Query<'mcx>) -> PgResult<bool> {
        self.depth += 1;
        let used = nodes_core::query_tree_walker(q, self, 0)?;
        self.depth -= 1;
        Ok(used)
    }
}

// Avoid skipping a lock, a security barrier, sampling or a function in
// FROM. Only permit ordinary count aggregates in a discarded subquery:
// the transition functions of arbitrary aggregates can themselves act.
fn ordinary_input(rte: &RangeTblEntry<'_>) -> bool {
    if rte.security_barrier || !rte.securityQuals.is_nil() || rte.tablesample.is_some() {
        return false;
    }
    match rte.rtekind {
        RTEKind::RTE_RELATION => matches!(rte.relkind, b'r' | b'p'),
        RTEKind::RTE_JOIN | RTEKind::RTE_RESULT | RTEKind::RTE_GROUP => true,
        RTEKind::RTE_SUBQUERY => !rte.inh && rte.subquery.is_some_and(ordinary_query),
        _ => false,
    }
}

fn ordinary_query(q: &Query<'_>) -> bool {
    !q.hasRowSecurity && !q.hasModifyingCTE && !q.hasForUpdate
        && q.limitCount.is_none() && q.limitOffset.is_none() && q.havingQual.is_none()
        && q.setOperations.is_none() && crate::analyzejoins::builtin_ordering(q)
        && (!q.hasAggs || q.targetList.iter().all(|t| {
            let x = t.as_target_entry().expect("target list").expr;
            x.as_var().is_some() || x.as_const().is_some()
                || x.as_aggref().is_some_and(|a| {
                    matches!(a.aggfnoid, 2147 | 2803)
                        && a.aggdistinct.is_nil() && a.aggorder.is_nil()
                })
        }))
        && q.rtable.iter().all(|n| ordinary_input(n.as_range_tbl_entry().expect("rtable")))
}

// By join removal time the ON clauses can be split between the join
// and the inner scan. Neither may disappear if it could raise, including
// through a PARAM_EXEC supplied by an InitPlan.
pub(crate) fn single_input_safe(run: &crate::run::PlannerRun<'_>, id: types_pathnodes::RelId) -> PgResult<bool> {
    let rel = run.root.rel(id);
    for &rid in rel.baserestrictinfo.iter().chain(rel.joininfo.iter()) {
        let expr = *run.root.expr_node(run.root.rinfo(rid).clause);
        if !crate::decorrelate::eager_safe(expr)? || clauses::contain_exec_params(expr)? {
            return Ok(false);
        }
    }
    let rte = run.rte(rel.relid as usize);
    if rte.rtekind == RTEKind::RTE_CTE {
        if rte.self_reference || !rte.securityQuals.is_nil() {
            return Ok(false);
        }
        // Resolve a parent WITH at the same level as resolve_cte_plan.
        let up = rte.ctelevelsup as usize;
        let root = if up == 0 {
            &run.root
        } else if up <= run.suspended_roots.len() {
            &run.suspended_roots[run.suspended_roots.len() - up].root
        } else {
            return Ok(false);
        };
        let Some(cte) = root.cte_list.iter()
            .filter_map(|n| n.as_common_table_expr())
            .find(|c| c.ctename == rte.ctename) else { return Ok(false) };
        if !crate::cte::cte_plain_select(cte)? {
            return Ok(false);
        }
        let Some(body) = cte.ctequery.and_then(|n| n.as_query()) else { return Ok(false) };
        return Ok(ordinary_query(body) && crate::cte_or::body_eager_safe(body)?);
    }
    Ok(ordinary_input(rte) && rte.subquery.map_or(Ok(true), crate::cte_or::body_eager_safe)?)
}

pub(super) fn unused_right<'mcx>(
    mcx: Mcx<'mcx>,
    q: &Query<'mcx>,
    j: &JoinExpr<'mcx>,
    has_having: bool,
    hides_duplicates: &mut Option<bool>,
) -> PgResult<bool> {
    if j.rtindex == 0 || j.rarg.as_range_tbl_ref().is_some()
        || q.commandType != CmdType::CMD_SELECT || q.hasRowSecurity || !q.rowMarks.is_nil()
        || *hides_duplicates == Some(false)
    {
        return Ok(false);
    }
    let mut right = Bitmapset::empty();
    crate::prepjointree::get_relids_in_jointree(mcx, j.rarg, &mut right)?;
    if right.num_members() < 2 {
        return Ok(false);
    }
    if hides_duplicates.is_none() {
        *hides_duplicates = Some(crate::analyzejoins::group_hides_duplicates(q, has_having)?);
    }
    if *hides_duplicates != Some(true)
        || !j.quals.map_or(Ok(true), crate::decorrelate::eager_safe)?
        || !crate::cte_or::item_eager_safe(j.rarg)?
    {
        return Ok(false);
    }
    right.add_member(mcx, j.rtindex)?;
    let mut usage = UsedOutside { right: &right, join: j.rtindex, depth: 0, inside: false };
    if nodes_core::query_tree_walker(q, &mut usage, nodes_core::QTW_IGNORE_RANGE_TABLE)? {
        return Ok(false);
    }
    for (i, n) in q.rtable.iter().enumerate() {
        if right.is_member(i as i32 + 1) {
            let rte = n.as_range_tbl_entry().expect("rtable");
            if !ordinary_input(rte) {
                return Ok(false);
            }
            if let Some(sub) = rte.subquery {
                if !crate::cte_or::body_eager_safe(sub)? {
                    return Ok(false);
                }
            }
        } else if nodes_core::range_table_entry_walker(n, &mut usage, 0)? {
            return Ok(false);
        }
    }
    Ok(true)
}
