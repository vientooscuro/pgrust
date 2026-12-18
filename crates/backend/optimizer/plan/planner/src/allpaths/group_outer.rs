//! Let a full, selective scan provide the order of a grouped left join.
//! Sorting the surviving base rows is often cheaper than walking the
//! whole unique index or sorting after a one-to-many join.
use types_core::catalog::{INT2OID, INT4OID, INT8OID};
use types_error::PgResult;
use types_nodes::{CmdType, NodeTag};
use types_pathnodes::{tag16, RelId, JOIN_LEFT, RELOPT_BASEREL, RTE_RELATION};

use crate::relnode::{relids_is_member, relids_overlap};
use crate::run::PlannerRun;

const INTEGER_BTREE_FAMILY: u32 = 1976;

pub(super) fn eligible(run: &PlannerRun<'_>, rel: RelId) -> PgResult<bool> {
    let root = &run.root;
    let base = root.rel(rel);
    let [key] = root.group_pathkeys else { return Ok(false) };
    if key.pk_opfamily != INTEGER_BTREE_FAMILY || !root.sort_pathkeys.is_empty()
        || base.reloptkind != RELOPT_BASEREL || base.rtekind != RTE_RELATION
        || base.baserestrictinfo.is_empty() || base.rows * 4.0 > base.tuples
        || root.hasLateralRTEs || root.join_info_list.is_empty() || !crate::gucs::enable_sort()
        || !root.join_info_list.iter().all(|s| {
            s.jointype == JOIN_LEFT && !relids_overlap(&s.min_righthand, &base.relids)
        })
    {
        return Ok(false);
    }
    let Some(path) = base.cheapest_total_path else { return Ok(false) };
    let scan = root.path(path).base();
    if scan.pathtype != tag16(NodeTag::T_SeqScan) || scan.disabled_nodes != 0
        || !base.pathlist.iter().any(|&p| {
            let old = root.path(p).base();
            old.param_info.is_none() && old.total_cost > scan.total_cost
                && types_pathnodes::pathkeys_contained_in(root.group_pathkeys, &old.pathkeys)
        })
    {
        return Ok(false);
    }
    // Reproduce the existing order exactly, with no ties even for nulls.
    let Some(id) = key.pk_eclass else { return Ok(false) };
    if !root.ec(id).ec_members.iter().any(|&member| {
        let em = root.em(member);
        let Some(v) = root.expr_node(em.em_expr).as_var() else { return false };
        let att = i32::from(v.varattno);
        !em.em_is_const && !em.em_is_child && v.varlevelsup == 0 && v.varno == base.relid as i32
            && matches!(v.vartype, INT2OID | INT4OID | INT8OID) && v.varnullingrels.is_empty()
            && att > 0 && relids_is_member(att, &base.notnullattnums)
            && base.indexlist.iter().any(|i| {
                i.unique && i.immediate && !i.hypothetical && i.indpred.is_empty()
                    && i.nkeycolumns == 1 && i.indexkeys[0] == att && i.opfamily[0] == key.pk_opfamily
            })
    }) {
        return Ok(false);
    }
    // A sort starts by reading the full base. Reject observable changes
    // to evaluation order, including errors on rows past a parent limit.
    let q = run.parse();
    if q.commandType != CmdType::CMD_SELECT || !q.hasAggs || q.hasRowSecurity
        || q.hasModifyingCTE || q.hasTargetSRFs || q.hasWindowFuncs || q.hasSubLinks
        || !q.groupingSets.is_nil() || !q.distinctClause.is_nil() || !q.rowMarks.is_nil()
        || q.havingQual.is_some() || !crate::analyzejoins::builtin_ordering(q)
        || !q.targetList.iter().all(|n| {
            let x = n.as_target_entry().expect("target list").expr;
            x.as_var().is_some() || x.as_const().is_some() || x.as_aggref().is_some_and(|a| {
                matches!(a.aggfnoid, 2147 | 2803) && a.aggorder.is_nil() && a.aggdistinct.is_nil()
                    && a.aggfilter.is_none() && a.args.iter().all(|t| {
                        t.as_target_entry().is_some_and(|e| e.expr.as_var().is_some())
                    })
            })
        }) || crate::analyzejoins::observes_row_count(q)?
    {
        return Ok(false);
    }
    for &id in root.simple_rel_array.iter().flatten() {
        let r = root.rel(id);
        if r.reloptkind != RELOPT_BASEREL || r.rtekind != RTE_RELATION || r.fdwroutine.is_some()
            || run.rte(r.relid as usize).tablesample.is_some()
        {
            return Ok(false);
        }
        for &rid in r.baserestrictinfo.iter().chain(r.joininfo.iter()) {
            let ri = root.rinfo(rid);
            if ri.security_level != 0 || !crate::createplan::quiet_qual(*root.expr_node(ri.clause), &|_| false)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

// The filtered heap walk fills windows of 1, 2, 4, ... rows (hosts
// index_window::Sizes). A join removes its direct LIMIT
// budget. A sorted group also needs the first row of the next key.
// Price that read-ahead only for short pages below the window cap.
pub(super) fn cost_windows(run: &mut PlannerRun<'_>, rel: RelId) -> PgResult<()> {
    use types_core::catalog::{BTREE_AM_OID, TEXTOID};
    use types_pathnodes::{PathNode, AMFLAG_PGRCOLUMNAR};

    let root = &run.root;
    let base = root.rel(rel);
    let n = root.tuple_fraction;
    if !(1.0..=127.0).contains(&n) || n.fract() != 0.0 || n >= base.rows
        || base.amflags & AMFLAG_PGRCOLUMNAR != 0
    {
        return Ok(());
    }
    // The by-reference input makes the walker precheck these built-in
    // comparisons before copying a row. Otherwise windows count raw
    // index entries instead of the rows that pass the restriction.
    for &rid in base.baserestrictinfo.iter() {
        let x = *root.expr_node(root.rinfo(rid).clause);
        let Some(o) = x.as_op_expr() else { return Ok(()) };
        if x.node_tag() != NodeTag::T_OpExpr || !matches!(o.opno, 98 | 531 | 1209 | 1210)
            || o.args.len() != 2 || !o.args.nth(0).as_var().is_some_and(|v| {
                v.vartype == TEXTOID && v.varattno > 0 && v.varno == base.relid as i32
            }) || !o.args.nth(1).as_const().is_some_and(|c| c.consttype == TEXTOID && !c.constisnull)
        {
            return Ok(());
        }
    }
    let rows = ((n as usize + 2).next_power_of_two() - 1) as f64;
    // For the requested fraction n/N move a share of the run cost to
    // startup so interpolation prices min(rows,N)/N. Keep total intact.
    let share = ((rows - n) / (base.rows - n)).min(1.0);
    let mut changed = false;
    for i in 0..base.pathlist.len() {
        let root = &run.root;
        let id = root.rel(rel).pathlist[i];
        let PathNode::IndexPath(p) = root.path(id) else { continue };
        if p.path.pathtype != tag16(NodeTag::T_IndexScan) || p.path.param_info.is_some()
            || p.path.parallel_aware || !p.indexclauses.is_empty()
            || !p.indexinfo.is_some_and(|idx| idx.relam == BTREE_AM_OID && idx.indpred.is_empty())
            || !types_pathnodes::pathkeys_contained_in(root.group_pathkeys, &p.path.pathkeys)
        {
            continue;
        }
        let path = run.root.path_mut(id).base_mut();
        path.startup_cost += share * (path.total_cost - path.startup_cost);
        changed = true;
    }
    if changed {
        crate::pathnode::set_cheapest(run, rel)?;
    }
    Ok(())
}
