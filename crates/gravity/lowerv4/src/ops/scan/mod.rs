//! `ops::scan` (v5 serial step, landing 5: module lines written by modexit.py).
pub(crate) mod bitmap;
pub(crate) mod bitmap_tree;
pub mod heap;
pub(crate) mod index;
pub(crate) mod index_am;
pub(crate) mod index_array;
pub(crate) mod index_only;
pub mod pgrc;
pub(crate) mod premise;
pub(crate) mod sample;
pub mod strategies;
pub(crate) mod tid;

/// A page with one driving scan. Only projections, sorts and at-most-one
/// left joins may separate the driver from the limit. Replayed inputs,
/// unions and other arms retain the general scan loop.
fn page_driver<'p>(gx: &crate::graph::Gx<'_, 'p>, k: usize)
    -> Option<(&'p types_nodes::plannodes::Limit<'p>, types_nodes::Node<'p>)>
{
    use gravity_abi::BreakerKind;
    use types_nodes::jointype::JoinType;

    let p = &gx.pipelines()[k];
    if gx.graph.recheck || !gx.graph.reruns.is_empty() || p.union.is_some()
        || gx.pipelines().owner_of(k).is_some()
        || p.desc.breaker().is_some_and(|b| !matches!(b.kind, BreakerKind::TopK | BreakerKind::Sort))
    {
        return None;
    }
    let stmt = gx.graph.stmt?;
    if stmt.commandType != types_nodes::CmdType::CMD_SELECT || stmt.hasModifyingCTE
        || !stmt.rowMarks.is_nil() || !stmt.subplans.is_nil()
    {
        return None;
    }
    let limit = stmt.planTree?.as_limit()?;
    let mut n = limit.plan.lefttree?;
    loop {
        let plan = n.as_plan()?;
        if n.as_seq_scan().is_some() || n.as_index_scan().is_some() {
            return (plan.plan_node_id == p.node_id).then_some((limit, n));
        }
        if let Some(join) = n.as_nest_loop().map(|j| &j.join).or_else(|| n.as_hash_join().map(|j| &j.join)) {
            if join.jointype != JoinType::JOIN_LEFT || !join.inner_unique { return None; }
        } else if n.as_result().is_none() && n.as_sort().is_none() {
            return None;
        }
        n = plan.lefttree?;
    }
}
