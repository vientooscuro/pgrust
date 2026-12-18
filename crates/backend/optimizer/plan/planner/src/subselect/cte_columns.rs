//! Scalar reads of distinct columns from a single materialized CTE have
//! the same cardinality. One MULTIEXPR InitPlan can fill all their Params.
//! Only bare Vars qualify, so asking for one column cannot evaluate an
//! expression on behalf of another reader. The producer stays untouched.

use super::*;
use types_nodes::primnodes::TargetEntry;

pub(super) struct Lookups<'m> {
    pub(super) seen: mcx::PgVec<'m, (LookupKey, Node<'m>, Param)>,
    scope: Option<Node<'m>>,
    columns: mcx::PgVec<'m, (i16, Node<'m>)>,
}

fn column<'m>(sl: &SubLink<'m>) -> Option<i16> {
    let att = cte_column(sl)?;
    let q = sl.subselect.as_query()?;
    let te = q.targetList.nth(0).as_target_entry()?;
    let r = q.rtable.nth(0).as_range_tbl_entry()?;
    (q.jointree?.fromlist.nth(0).as_range_tbl_ref()?.rtindex == 1
        && !q.hasRecursive && !q.hasGroupRTE && q.windowClause.is_nil()
        && q.rteperminfos.is_nil() && q.constraintDeps.is_nil()
        && r.perminfoindex == 0 && r.tablesample.is_none() && r.ctename.is_some()
        && !te.resjunk && te.expr.as_var()?.varnullingrels.is_empty()).then_some(att)
}

impl<'m> NodeWalker<'m> for Lookups<'m> {
    fn visit(&mut self, n: Node<'m>) -> PgResult<bool> {
        if let Some(sl) = n.as_sub_link() {
            if let Some(att) = column(sl) {
                self.columns.push((att, sl.subselect));
            }
            return Ok(self.columns.len() >= 128);
        }
        // Match process_sublinks_mutator's query-level boundary.
        if n.as_query().is_some() || n.as_sub_plan().is_some()
            || n.as_place_holder_var().is_some_and(|v| v.phlevelsup > 0)
            || n.as_aggref().is_some_and(|a| a.agglevelsup > 0)
            || n.as_grouping_func().is_some_and(|g| g.agglevelsup > 0)
            || n.as_returning_expr().is_some_and(|r| r.retlevelsup > 0)
        {
            return Ok(false);
        }
        nodes_core::expression_tree_walker(n, self)
    }
}

impl<'m> Lookups<'m> {
    pub(super) fn new(mcx: Mcx<'m>, expr: Node<'m>) -> Self {
        Self { seen: mcx::PgVec::new_in(mcx), scope: Some(expr), columns: mcx::PgVec::new_in(mcx) }
    }

    pub(super) fn combine(&mut self, run: &mut PlannerRun<'m>, sl: &SubLink<'m>) -> PgResult<Option<Node<'m>>> {
        let Some(att) = column(sl) else { return Ok(None) };
        if let Some(expr) = self.scope.take() {
            self.visit(expr)?;
        }
        if self.columns.len() < 2 || self.seen.len() >= 127 {
            return Ok(None);
        }
        let mcx = run.mcx;
        let source = sl.subselect.as_query().expect("CTE query");
        let mut cols = mcx::PgVec::new_in(mcx);
        cols.push((att, sl.subselect));
        for &(other, query) in self.columns.iter() {
            if cols.iter().any(|&(a, _)| a == other) {
                continue;
            }
            let q = query.as_query().expect("CTE query");
            if types_nodes::equal(q.rtable.nth(0), source.rtable.nth(0)) {
                cols.push((other, query));
                if cols.len() == 16 || self.seen.len() + cols.len() == 128 {
                    break;
                }
            }
        }
        if cols.len() == 1 {
            return Ok(None);
        }

        let mut query = query_cells_copy(mcx, source)?;
        query.targetList = NodeList::nil();
        for (i, &(_, node)) in cols.iter().enumerate() {
            let te = node.as_query().unwrap().targetList.nth(0).as_target_entry().unwrap();
            query.targetList.lappend(mcx, Node::mk(mcx, TargetEntry {
                expr: te.expr, resno: (i + 1) as i16, resname: te.resname, ressortgroupref: 0,
                resorigtbl: te.resorigtbl, resorigcol: te.resorigcol, resjunk: false,
            })?)?;
        }
        // Borrow a fresh MULTIEXPR slot just for planning. Return its actual
        // PARAM_EXEC nodes directly, leaving all parsed subLinkIds intact.
        let bundle = SubLink {
            subLinkType: SubLinkType::MULTIEXPR_SUBLINK,
            subLinkId: (run.root.multiexpr_params.len() + 1) as i32,
            testexpr: None, operName: NodeList::nil(), subselect: Node::mk(mcx, query)?, location: sl.location,
        };
        let result = make_subplan(run, &bundle, None, false)?;
        let ids = run.root.multiexpr_params.pop().expect("MULTIEXPR parameters");
        if result.as_const().is_none() || ids.len() != cols.len() {
            return Ok(None);
        }
        for (&(att, query), &id) in cols.iter().zip(ids.iter()) {
            let param = run.root.expr_node(id).as_param().expect("MULTIEXPR parameter");
            self.seen.push((LookupKey::Cte(att), query, *param));
        }
        Ok(Some(*run.root.expr_node(ids[0])))
    }
}
