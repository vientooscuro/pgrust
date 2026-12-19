//! An ordered scan probing a filtered unique key may read a long prefix
//! before finding a page of matches. Estimate that risk only when both
//! tables' physical orders give evidence of the same clustering.

use syscache_seams::PgStatisticBundle;
use types_core::{BTREE_AM_OID, INT4OID};
use types_error::PgResult;
use types_nodes::{Node, NodeTag};
use types_pathnodes::{
    IndexOptInfo, IndexPath, PathId, PathNode, RelOptInfo, RinfoId, COMPARE_GT, COMPARE_LT, JOIN_LEFT, RELOPT_BASEREL, RTE_RELATION,
};

use crate::run::PlannerRun;
use crate::selfuncs::{all_rows_selectable, get_att_stats, STATISTIC_KIND_CORRELATION, STATISTIC_KIND_MCV};

const INTEGER_OPS: u32 = 1976;
const INT4_EQ: u32 = 96;

fn column(node: Node<'_>, table: i32) -> Option<i16> {
    let var = node.as_var()?;
    (var.varno == table && var.varattno > 0 && var.varlevelsup == 0
        && var.vartype == INT4OID && var.varnullingrels.is_empty()).then_some(var.varattno)
}

fn equality(node: Node<'_>, table: i32) -> Option<(i16, Node<'_>)> {
    let op = node.as_op_expr()?;
    if node.node_tag() != NodeTag::T_OpExpr || op.opno != INT4_EQ || op.args.len() != 2 {
        return None;
    }
    let (a, b) = (op.args.nth(0), op.args.nth(1));
    column(a, table).map(|v| (v, b)).or_else(|| column(b, table).map(|v| (v, a)))
}

fn unique_key(i: &IndexOptInfo<'_>, att: i16) -> bool {
    i.unique && i.immediate && !i.hypothetical && i.indpred.is_empty()
        && i.relam == BTREE_AM_OID && i.nkeycolumns == 1
        && i.indexkeys.first() == Some(&i32::from(att)) && i.opfamily.first() == Some(&INTEGER_OPS)
}

fn unique(rel: &RelOptInfo<'_>, att: i16) -> bool {
    rel.indexlist.iter().any(|i| unique_key(i, att))
}

fn correlation(stats: &PgStatisticBundle<'_>) -> PgResult<f64> {
    let Some(s) = stats.slots.iter().find(|s| s.kind == STATISTIC_KIND_CORRELATION) else { return Ok(0.0) };
    Ok(s.numbers()?.first().map_or(0.0, |&v| f64::from(v).clamp(-1.0, 1.0)))
}

// Missing values and NULLs add no evidence for a late first match.
fn preceding(stats: &PgStatisticBundle<'_>, value: i32, desc: bool) -> PgResult<f64> {
    let Some(s) = stats.slots.iter().find(|s| s.kind == STATISTIC_KIND_MCV && s.staop == INT4_EQ)
        else { return Ok(0.0) };
    let mut present = false;
    let mut mass = 0.0;
    for (v, &freq) in s.values()?.iter().zip(s.numbers()?) {
        let key = v.as_i32();
        if key == value {
            present = true;
        } else if (key > value) == desc {
            mass += f64::from(freq);
        }
    }
    Ok(if present { mass.min(1.0) } else { 0.0 })
}

pub(super) fn cost_startup(run: &mut PlannerRun<'_>, path: PathId, joins: &[RinfoId]) -> PgResult<()> {
    let root = &run.root;
    let [join] = joins else { return Ok(()) };
    let [order] = &root.sort_pathkeys[..] else { return Ok(()) };
    if root.limit_tuples <= 0.0 || root.limit_tuples > 256.0 || root.hasLateralRTEs
        || order.pk_opfamily != INTEGER_OPS || !matches!(order.pk_cmptype, COMPARE_LT | COMPARE_GT)
        || run.parse().hasRowSecurity || run.parse().hasModifyingCTE || !run.parse().rowMarks.is_nil()
    {
        return Ok(());
    }
    let PathNode::NestPath(n) = root.path(path) else { return Ok(()) };
    let j = &n.jpath;
    if j.path.param_info.is_some() || j.path.rows <= root.limit_tuples
        || !types_pathnodes::pathkeys_contained_in(&root.sort_pathkeys, &j.path.pathkeys)
    {
        return Ok(());
    }
    let (Some(mut out), Some(inn)) = (j.outerjoinpath, j.innerjoinpath) else { return Ok(()) };
    // A unique LEFT lookup before the test visits the same ordered
    // prefix. Cost it too, or interposing a lookup hides the startup.
    while let PathNode::NestPath(lookup) = root.path(out) {
        if lookup.jpath.jointype != JOIN_LEFT || !lookup.jpath.inner_unique {
            return Ok(());
        }
        let Some(next) = lookup.jpath.outerjoinpath else { return Ok(()) };
        out = next;
    }
    let fact = root.rel(root.path(out).base().parent);
    let dim = root.rel(root.path(inn).base().parent);
    if [fact, dim].iter().any(|r| r.reloptkind != RELOPT_BASEREL || r.rtekind != RTE_RELATION || r.fdwroutine.is_some())
        || !fact.baserestrictinfo.is_empty() || dim.baserestrictinfo.len() != 1
    {
        return Ok(());
    }
    let (f, d) = (fact.relid as i32, dim.relid as i32);
    let Some(ec) = order.pk_eclass else { return Ok(()) };
    let [member] = &root.ec(ec).ec_members[..] else { return Ok(()) };
    let Some(sort) = column(*root.expr_node(root.em(*member).em_expr), f) else { return Ok(()) };
    let clause = |id| *root.expr_node(root.rinfo(id).clause);
    let Some((id, other)) = equality(clause(*join), d) else { return Ok(()) };
    let Some(fk) = column(other, f) else { return Ok(()) };
    let Some((filter, val)) = equality(clause(dim.baserestrictinfo[0]), d) else { return Ok(()) };
    let Some(c) = val.as_const() else { return Ok(()) };
    if c.constisnull || c.consttype != INT4OID || fk == sort || id == filter
        || !unique(fact, sort) || !unique(dim, id)
        || !all_rows_selectable(run, root, f, Some(&[sort, fk]))?
        || !all_rows_selectable(run, root, d, Some(&[id, filter]))?
    {
        return Ok(());
    }
    let stats = |table: i32, att| {
        let r = run.rte(table as usize);
        get_att_stats(run, r.relid, att, r.inh)
    };
    let Some(filtered) = stats(d, filter)? else { return Ok(()) };
    let mut weight = correlation(filtered)?;
    for (t, a) in [(d, id), (f, fk), (f, sort)] {
        if weight.abs() < 0.5 { return Ok(()) }
        let Some(s) = stats(t, a)? else { return Ok(()) };
        weight *= correlation(s)?;
    }
    // This product is a heuristic, not a measured joint distribution.
    // Weak evidence or a value in the leading half keeps the usual cost.
    if weight.abs() < 0.5 || !weight.is_finite() { return Ok(()) }
    let desc = (order.pk_cmptype == COMPARE_GT) != (weight < 0.0);
    let rank = preceding(filtered, c.constvalue.as_i32(), desc)?;
    if rank > 0.5 {
        // Only shift work into startup. Full cost, rows and the actual
        // LIMIT stay unchanged, including for later LEFT lookups.
        let p = run.root.path_mut(path).base_mut();
        p.startup_cost += (p.total_cost - p.startup_cost) * weight.abs() * rank;
    }
    Ok(())
}

// A selective driver probing one unique key per row before a final sort.
// Discount only repeated random I/O while there is ample estimated cache.
// Neither the first descent nor CPU costs receive a discount.
pub(super) fn price_lookup(
    run: &PlannerRun<'_>, driver: &IndexPath<'_>, probe: &IndexPath<'_>, join: RinfoId, rescan: &mut f64,
) -> PgResult<()> {
    use crate::costsize::{get_tablespace_page_costs, index_pages_fetched};
    let root = &run.root;
    let n = driver.path.rows;
    if root.limit_tuples <= 0.0 || root.limit_tuples >= n || root.sort_pathkeys.is_empty()
        || root.hasLateralRTEs || run.parse().hasRowSecurity || driver.path.param_info.is_some()
        || types_pathnodes::pathkeys_contained_in(&root.sort_pathkeys, &driver.path.pathkeys)
        || driver.indexclauses.is_empty() || probe.path.rows != 1.0
        || probe.path.pathtype != crate::pathnode::tag16(NodeTag::T_IndexScan)
    { return Ok(()) }
    let [lookup] = &probe.indexclauses[..] else { return Ok(()) };
    let (Some(ix), Some(params)) = (probe.indexinfo, probe.path.param_info.as_deref()) else { return Ok(()) };
    let (fact, dim) = (root.rel(driver.path.parent), root.rel(probe.path.parent));
    // Limit the estimate to sparse probes. Larger joins can evict their
    // own working set and compete with a single scan of the inner.
    if n * 32.0 > dim.tuples || n != fact.rows || !dim.baserestrictinfo.is_empty()
        || !crate::relnode::relids_equal(&params.ppi_req_outer, &fact.relids)
        || lookup.lossy || lookup.indexcol != 0 || lookup.rinfo != Some(join)
        || !ix.indexprs.is_empty() || ix.pages == 0 || dim.pages == 0
        || [fact, dim].iter().any(|r| r.reloptkind != RELOPT_BASEREL
            || r.rtekind != RTE_RELATION || r.fdwroutine.is_some())
    { return Ok(()) }
    let clause = *root.expr_node(root.rinfo(join).clause);
    let Some((id, var)) = equality(clause, dim.relid as i32) else { return Ok(()) };
    if !unique_key(ix, id) || column(var, fact.relid as i32).is_none() { return Ok(()) }

    let footprint = root.total_table_pages + f64::from(ix.pages);
    let cache = crate::gucs::effective_cache_size() as f64;
    if cache < 4.0 * footprint || footprint < f64::from(dim.pages) { return Ok(()) }
    let reads = |pages, space| -> PgResult<_> {
        let (random, seq) = get_tablespace_page_costs(run.mcx, space)?;
        Ok((index_pages_fetched(run, n, pages, f64::from(ix.pages)), random, seq))
    };
    let heap = reads(dim.pages, dim.reltablespace)?;
    let index = reads(ix.pages, ix.reltablespace)?;
    *rescan = cached_rescan(*rescan, n, footprint / cache, [heap, index]);
    Ok(())
}

fn cached_rescan(cost: f64, n: f64, pressure: f64, reads: [(f64, f64, f64); 2]) -> f64 {
    let (mut io, mut premium) = (0.0, 0.0);
    for (fetched, random, seq) in reads {
        io += fetched * random / n;
        premium += (fetched - 1.0).max(0.0) * (random - seq).max(0.0) / n;
    }
    // A smaller original cost suggests a different loop count or selectivity.
    if io <= cost { cost - premium * (1.0 - pressure) } else { cost }
}

#[test]
fn repeated_probes_keep_first_pages_and_cpu() {
    let both = [(4.0, 4.0, 1.0); 2];
    assert_eq!(cached_rescan(8.5, 4.0, 0.0, both), 4.0);
    assert_eq!(cached_rescan(8.5, 4.0, 0.25, both), 5.125);
    assert_eq!(cached_rescan(7.5, 4.0, 0.0, both), 7.5);
    assert_eq!(cached_rescan(8.5, 4.0, 0.0, [(1.0, 4.0, 1.0); 2]), 8.5);
    assert_eq!(cached_rescan(8.5, 4.0, 0.0, [(4.0, 1.0, 2.0); 2]), 8.5);
}
