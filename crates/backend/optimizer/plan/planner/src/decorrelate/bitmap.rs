//! A sorted page can probe a small number of index entries after
//! limiting the output. Repeated common index pages are cheaper than
//! charging a cold random read for every execution of the SubPlan.
use types_error::PgResult;
use types_nodes::list::NodeList;
use types_nodes::{JoinType, Node, NodeTag};
use types_pathnodes::AGG_PLAIN;

use crate::run::PlannerRun;

fn small_scan(n: Node<'_>) -> bool {
    let Some(p) = n.as_plan() else { return false };
    p.plan_rows <= 4.0 && p.disabled_nodes == 0
        && (n.as_index_scan().is_some() || n.as_index_only_scan().is_some()
            || (n.as_seq_scan().is_some() && p.total_cost <= 4.0))
}

// Other projected aggregates must themselves have a cheap direct
// path. Never force a correlated pipeline with a sort or hash build.
fn companion(n: Node<'_>) -> bool {
    if let Some(nest) = n.as_nest_loop() {
        let j = &nest.join;
        matches!(j.jointype, JoinType::JOIN_INNER | JoinType::JOIN_LEFT)
            && j.plan.lefttree.is_some_and(small_scan) && j.plan.righttree.is_some_and(small_scan)
    } else {
        small_scan(n)
    }
}

fn key_lookup(quals: &NodeList<'_>) -> PgResult<bool> {
    if quals.len() != 1 { return Ok(false); }
    let clause = quals.nth(0);
    let Some(eq) = clause.as_op_expr().filter(|o| clause.node_tag() == NodeTag::T_OpExpr
        && matches!(o.opno, 94 | 96 | 410) && o.args.len() == 2 && o.inputcollid == 0)
    else { return Ok(false) };
    Ok(eq.args.nth(0).as_var().is_some() && eq.args.nth(1).as_param().is_some()
        && clauses::contain_exec_params(eq.args.nth(1))?)
}

pub(super) fn page(run: &PlannerRun<'_>, limit: f64) -> PgResult<bool> {
    let q = run.parse();
    if limit > 64.0 || run.glob.subplans.len() > 8 || q.hasRowSecurity || q.hasAggs
        || q.hasTargetSRFs || q.hasWindowFuncs || q.hasModifyingCTE || !q.distinctClause.is_nil()
        || !q.rowMarks.is_nil() || !q.cteList.is_nil() || q.setOperations.is_some()
    {
        return Ok(false);
    }
    let mut probes = 0.0;
    let mut projected = 0;
    for (i, sub) in run.glob.subplans.iter().enumerate() {
        let Some(agg) = sub.and_then(|n| n.as_agg()) else { return Ok(false) };
        if agg.aggstrategy != AGG_PLAIN || agg.numCols != 0 || !agg.plan.initPlan.is_nil()
            || agg.plan.total_cost > 32.0 || agg.plan.disabled_nodes > 0
        {
            return Ok(false);
        }
        let Some(child) = agg.plan.lefttree else { return Ok(false) };
        let Some(root) = run.subroots.get(i).map(|s| &s.root) else { return Ok(false) };
        // The global list includes subplans inside a lateral input.
        // Such probes run before the page in both alternatives. Only
        // discount a direct keyed scan one level below that input.
        if root.query_level != run.root.query_level + 1 {
            if !run.root.hasLateralRTEs || root.query_level != run.root.query_level + 2
                || !small_scan(child)
            {
                return Ok(false);
            }
            let Some(quals) = child.as_index_scan().map(|s| &s.indexqual)
                .or_else(|| child.as_index_only_scan().map(|s| &s.indexqual))
            else { return Ok(false) };
            if !key_lookup(quals)? { return Ok(false); }
            continue;
        }
        projected += 1;
        let Some(heap) = child.as_bitmap_heap_scan() else {
            if !companion(child) { return Ok(false); }
            continue;
        };
        let Some(index) = heap.scan.plan.lefttree.and_then(|n| n.as_bitmap_index_scan())
        else { return Ok(false) };
        if heap.scan.plan.plan_rows > 2.0
            || index.scan.plan.plan_rows > 4.0 || index.isshared
        {
            return Ok(false);
        }
        if !key_lookup(&index.indexqual)? { return Ok(false); }
        let Some(rel) = root.simple_rel_array.get(heap.scan.scanrelid as usize).copied().flatten()
        else { return Ok(false) };
        // Use the index's candidate count before the heap filter. A
        // selective residual qual alone cannot make a wide probe cheap.
        let candidates = limit * index.scan.plan.plan_rows.max(1.0);
        if candidates * 16.0 > root.rel(rel).tuples {
            return Ok(false);
        }
        probes += candidates;
    }
    Ok(probes > 0.0 && probes <= 256.0 && super::projected_only(run, projected)?)
}
