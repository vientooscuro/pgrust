//! A streaming page can replace a long ordered probe with a cheaper sorted
//! join. Wait for the original winner: an existing final Sort could be
//! evaluating projections, including errors, on rows outside the page.
use types_core::{BTREE_AM_OID, INT4OID, INT8OID};
use types_error::PgResult;
use types_nodes::{Node, NodeTag};
use types_nodes::nodes_enums::{CmdType, LimitOption};
use types_nodes::parsenodes::RTEKind;
use types_pathnodes::{IndexOptInfo, PathId, PathNode, JOIN_INNER, JOIN_LEFT, RELOPT_BASEREL};

use crate::pathnode;
use crate::run::PlannerRun;

const INTEGER_OPS: u32 = 1976;

fn btree(ix: &IndexOptInfo<'_>, key: i32, unique: bool) -> bool {
    ix.relam == BTREE_AM_OID && !ix.hypothetical && ix.indpred.is_empty()
        && ix.indexprs.is_empty() && ix.nkeycolumns == 1
        && ix.indexkeys.first() == Some(&key) && ix.opfamily.first() == Some(&INTEGER_OPS)
        && (!unique || (ix.unique && ix.immediate))
}

fn column(node: Node<'_>, table: i32) -> Option<i32> {
    let v = node.as_var()?;
    (v.varlevelsup == 0 && v.vartype == INT4OID && v.varno == table && v.varattno > 0
        && v.varnullingrels.is_empty()).then_some(i32::from(v.varattno))
}

fn equality<'m>(node: Node<'m>, table: i32) -> Option<(i32, Node<'m>)> {
    let op = node.as_op_expr()?;
    if node.node_tag() != NodeTag::T_OpExpr || op.opno != 96 || op.args.len() != 2 { return None }
    let (a, b) = (op.args.nth(0), op.args.nth(1));
    column(a, table).map(|k| (k, b)).or_else(|| column(b, table).map(|k| (k, a)))
}

// Match the same logical INNER and output slots. The new plan may read
// additional rows, so permit only raw columns and strict int4 equalities.
fn alternative(run: &PlannerRun<'_>, current: PathId) -> Option<PathId> {
    let root = &run.root;
    let PathNode::NestPath(n) = root.path(current) else { return None };
    let base = &n.jpath;
    let alt = root.rel(base.path.parent).cheapest_total_path?;
    let PathNode::HashPath(h) = root.path(alt) else { return None };
    let hash = &h.jpath;
    if !base.inner_unique || !base.joinrestrictinfo.is_empty() || !hash.inner_unique
        || hash.jointype != JOIN_INNER || hash.path.pathtarget_id != base.path.pathtarget_id
        || hash.path.rows != base.path.rows || hash.path.parent != base.path.parent
        || hash.joinrestrictinfo.len() != 1 || hash.joinrestrictinfo != h.path_hashclauses
    { return None }
    let (left, right) = (hash.outerjoinpath?, hash.innerjoinpath?);
    for path in [alt, left, right] {
        let p = root.path(path).base();
        if p.param_info.is_some() || p.disabled_nodes != 0 || p.parallel_aware
            || !root.pathtarget(p.pathtarget_id?).exprs.iter().all(|&e| {
                root.expr_node(e).as_var().is_some_and(|v| v.varlevelsup == 0 && v.varattno > 0)
            })
        { return None }
    }
    let PathNode::Path(scan) = root.path(left) else { return None };
    let PathNode::IndexPath(idx) = root.path(base.outerjoinpath?) else { return None };
    let dim_id = root.path(right).base().parent;
    let (fact, dim) = (root.rel(scan.parent), root.rel(dim_id));
    if scan.pathtype != pathnode::tag16(NodeTag::T_SeqScan)
        || idx.path.parent != scan.parent || !idx.indexclauses.is_empty()
        || !fact.baserestrictinfo.is_empty() || dim.baserestrictinfo.len() != 1
    { return None }
    for rel in [fact, dim] {
        if rel.reloptkind != RELOPT_BASEREL || rel.fdwroutine.is_some() { return None }
        let t = run.rte(rel.relid as usize);
        if t.rtekind != RTEKind::RTE_RELATION || t.relkind != b'r' || t.inh || t.security_barrier
            || !t.securityQuals.is_nil() || t.tablesample.is_some() || t.perminfoindex == 0
        { return None }
    }
    let (f, d) = (fact.relid as i32, dim.relid as i32);
    let [em] = &root.ec(root.sort_pathkeys[0].pk_eclass?).ec_members[..] else { return None };
    let sort = column(*root.expr_node(root.em(*em).em_expr), f)?;
    if !crate::relnode::relids_is_member(sort, &fact.notnullattnums)
        || !btree(idx.indexinfo?, sort, true) { return None }
    let clause = |id| *root.expr_node(root.rinfo(id).clause);
    let (id, fk) = equality(clause(hash.joinrestrictinfo[0]), d)?;
    let (filter, value) = equality(clause(dim.baserestrictinfo[0]), d)?;
    let c = value.as_const()?;
    if column(fk, f)? == sort || id == filter || c.consttype != INT4OID || c.constisnull { return None }
    let mut probe = base.innerjoinpath?;
    if let PathNode::MemoizePath(m) = root.path(probe) { probe = m.subpath? }
    let PathNode::IndexPath(probe) = root.path(probe) else { return None };
    if probe.path.parent != dim_id || !btree(probe.indexinfo?, id, true) { return None }
    let access = match root.path(right) {
        PathNode::Path(p) if p.pathtype == pathnode::tag16(NodeTag::T_SeqScan) => return Some(alt),
        PathNode::BitmapHeapPath(b) => b.bitmapqual?,
        _ => right,
    };
    let PathNode::IndexPath(i) = root.path(access) else { return None };
    btree(i.indexinfo?, filter, false).then_some(alt)
}

fn bound(n: Node<'_>) -> Option<i64> {
    let c = n.as_const()?;
    (!c.constisnull && c.consttype == INT8OID).then(|| c.constvalue.as_i64())
}

pub(super) fn choose<'m>(run: &mut PlannerRun<'m>, chosen: PathId) -> PgResult<PathId> {
    let root = &run.root;
    let PathNode::LimitPath(limit) = root.path(chosen) else { return Ok(chosen) };
    let q = run.parse();
    let Some(count) = q.limitCount.and_then(bound) else { return Ok(chosen) };
    let offset = q.limitOffset.map_or(Some(0), bound).unwrap_or(-1);
    if !(1..=256).contains(&count) || !(0..=256-count).contains(&offset)
        || root.limit_tuples != (offset + count) as f64
        || root.sort_pathkeys[0].pk_opfamily != INTEGER_OPS || root.hasLateralRTEs
        || root.hasPseudoConstantQuals || !root.init_plans.is_empty() || !root.placeholder_list.is_empty()
        || !crate::gucs::enable_sort() || q.commandType != CmdType::CMD_SELECT
        || !q.rowMarks.is_nil() || q.hasModifyingCTE || q.hasRowSecurity || q.hasTargetSRFs
        || q.hasSubLinks || q.hasAggs || q.hasWindowFuncs || !q.cteList.is_nil()
        || !q.distinctClause.is_nil() || !q.groupClause.is_nil() || q.sortClause.len() != 1
        || q.limitOption != LimitOption::LIMIT_OPTION_COUNT || !crate::analyzejoins::builtin_ordering(q)
    { return Ok(chosen) }

    // Copy only the chosen spine. An unordered input, a residual filter
    // or a non-unique lookup cannot certify the same output page.
    let mut chain = [chosen; 10];
    let mut depth = 0;
    let Some(mut current) = limit.subpath else { return Ok(chosen) };
    loop {
        let node = root.path(current);
        if depth == chain.len() || node.base().param_info.is_some() || node.base().disabled_nodes != 0
            || node.base().pathkeys.len() != 1
            || !types_pathnodes::pathkeys_contained_in(&root.sort_pathkeys, &node.base().pathkeys)
        { return Ok(chosen) }
        let next = match node {
            PathNode::ProjectionPath(p) => p.subpath,
            PathNode::NestPath(n) if n.jpath.jointype == JOIN_LEFT && n.jpath.inner_unique
                && n.jpath.joinrestrictinfo.is_empty() => n.jpath.outerjoinpath,
            PathNode::NestPath(n) if n.jpath.jointype == JOIN_INNER && depth > 0 => break,
            _ => return Ok(chosen),
        };
        let Some(next) = next else { return Ok(chosen) };
        if node.base().rows != root.path(next).base().rows { return Ok(chosen) }
        chain[depth] = current;
        depth += 1;
        current = next;
    }
    let Some(hash) = alternative(run, current) else { return Ok(chosen) };
    if crate::analyzejoins::observes_row_count(q)? { return Ok(chosen) }
    let mut top = limit.clone();
    let key = crate::relnode::pgvec_clone_shallow(run.mcx, &root.sort_pathkeys);
    let parent = root.path(current).base().parent;
    let mut inner = pathnode::create_sort_path(run, parent, hash, key, (offset + count) as f64);
    let (old, new) = (run.root.path(current).base(), run.root.path(inner).base());
    let (startup, total) = (new.startup_cost - old.startup_cost, new.total_cost - old.total_cost);
    if old.rows != new.rows || new.disabled_nodes != 0 || !startup.is_finite() || !total.is_finite()
        || pathnode::compare_fractional_path_costs_at(run, inner, current, (offset + count) as f64 / old.rows) >= 0
    { return Ok(chosen) }

    // Only the additive outer cost changes. Preserve the original target,
    // quals, startup of every probe and rescan work for the same row count.
    for &id in chain[..depth].iter().rev() {
        let mut kept = run.root.path(id).clone();
        match &mut kept {
            PathNode::ProjectionPath(p) => p.subpath = Some(inner),
            PathNode::NestPath(n) => n.jpath.outerjoinpath = Some(inner),
            _ => unreachable!(),
        }
        kept.base_mut().startup_cost += startup;
        kept.base_mut().total_cost += total;
        inner = run.root.alloc_path(kept);
    }
    top.subpath = Some(inner);
    let p = &mut top.path;
    let input = run.root.path(inner).base();
    p.startup_cost = input.startup_cost;
    p.total_cost = input.total_cost;
    p.rows = input.rows;
    pathnode::adjust_limit_rows_costs(&mut p.rows, &mut p.startup_cost, &mut p.total_cost, offset, count);
    let candidate = run.root.alloc_path(PathNode::LimitPath(top));
    Ok(if crate::gravity_width_cost::cheaper(run, candidate, run, chosen, 0.0) { candidate } else { chosen })
}
