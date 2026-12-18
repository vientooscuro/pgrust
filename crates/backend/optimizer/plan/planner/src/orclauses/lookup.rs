//! A join OR can restrict a scan even when its second arm names only the
//! lookup table. For l left join r on l.fk = r.id, any row passing
//! (l.a = k or r.b = k) must satisfy
//! (l.a = k or l.fk = any(array(select id from r where b = k))).
//! Keep the original join and OR: the extra bitmap restriction never
//! introduces rows, loses overlapping matches, or changes multiplicity.
//! For an inner join supplying several values of k, probe with the
//! selected set instead. The join still matches each row to its own k.

pub(super) mod hierarchy;
pub(super) mod unmatched;

use mcx::Mcx;
use types_core::{Oid, BTREE_AM_OID, INT2OID, INT4OID, INT8OID};
use types_error::PgResult;
use types_nodes::nodes_enums::CmdType;
use types_nodes::parsenodes::{Query, RTEKind, RangeTblEntry};
use types_nodes::primnodes::{FromExpr, OpExpr, ParamKind, ScalarArrayOpExpr, SubLink, SubLinkType, Var};
use types_nodes::{JoinType, Node, NodeList, NodeTag};
use types_pathnodes::{RelId, RinfoId, JOIN_INNER, RELOPT_BASEREL};

use crate::run::PlannerRun;

// Only built-in, strict, same-type integer equality. In particular, no
// overloaded operator can be evaluated a second time by the index probe.
fn equality(n: Node<'_>) -> Option<&OpExpr<'_>> {
    let op = n.as_op_expr()?;
    (n.node_tag() == NodeTag::T_OpExpr && op.args.len() == 2
        && matches!(op.opno, 94 | 96 | 410)).then_some(op)
}

fn column(n: Node<'_>) -> Option<&Var<'_>> {
    let v = n.as_var()?;
    (v.varlevelsup == 0 && v.varno > 0 && v.varattno > 0
        && matches!(v.vartype, INT2OID | INT4OID | INT8OID)).then_some(v)
}

fn safe_key(run: &PlannerRun<'_>, value: Node<'_>) -> bool {
    if let Some(c) = value.as_const() {
        return !c.constisnull;
    }
    let Some(p) = value.as_param() else { return false };
    // A Param produced by a volatile InitPlan must retain its lazy evaluation.
    p.paramkind == ParamKind::PARAM_EXTERN || (p.paramkind == ParamKind::PARAM_EXEC
        && run.suspended_roots.iter().any(|level| level.root.plan_params.iter().any(|&id| {
            let item = level.root.planner_param_item(id);
            item.paramId == p.paramid && level.root.expr_node(item.item).as_var().is_some()
        })))
}

// Follow only direct equalities on the preserved spine.
fn foreign_key<'a>(mut item: Node<'a>, right: i32) -> Option<(Node<'a>, Node<'a>, &'a OpExpr<'a>)> {
    while let Some(j) = item.as_join_expr() {
        if !matches!(j.jointype, JoinType::JOIN_LEFT | JoinType::JOIN_INNER) {
            return None;
        }
        if j.rarg.as_range_tbl_ref().is_some_and(|r| r.rtindex == right) {
            let quals = j.quals?.as_list()?;
            if quals.len() != 1 {
                return None;
            }
            let eq = equality(quals.nth(0))?;
            let (mut fk, mut id) = (eq.args.nth(0), eq.args.nth(1));
            if column(fk)?.varno == right {
                core::mem::swap(&mut fk, &mut id);
            }
            if column(fk)?.varno == right || column(id)?.varno != right {
                return None;
            }
            return Some((fk, id, eq));
        }
        item = j.larg;
    }
    None
}

// The driver itself must not be null-extended.
fn link<'a>(item: Node<'a>, left: i32, right: i32) -> Option<(Node<'a>, Node<'a>, &'a OpExpr<'a>)> {
    let pair = foreign_key(item, right)?;
    let fk = column(pair.0)?;
    (fk.varno == left && fk.varnullingrels.is_empty()).then_some(pair)
}

fn plain_table(rte: &RangeTblEntry<'_>) -> bool {
    rte.rtekind == RTEKind::RTE_RELATION && rte.relkind == b'r'
        && !rte.inh && !rte.security_barrier && rte.securityQuals.is_nil()
        && rte.tablesample.is_none() && rte.perminfoindex > 0
}

fn indexed(run: &PlannerRun<'_>, rel: RelId, attno: i16) -> bool {
    run.root.rel(rel).indexlist.iter().any(|i| i.relam == BTREE_AM_OID && i.indpred.is_empty()
        && i.amhasgetbitmap && i.amsearcharray && i.indexkeys.first() == Some(&(attno as i32)))
}

fn local_col<'a>(mcx: Mcx<'a>, v: &Var<'a>) -> PgResult<Node<'a>> {
    Node::mk(mcx, Var {
        varno: 1, varnosyn: 1, varattno: v.varattno, varattnosyn: v.varattno,
        vartype: v.vartype, vartypmod: v.vartypmod, varcollid: v.varcollid, ..Default::default()
    })
}

// Only an inner join on the preserved spine requires a matching key.
// Keep the supplier's own row filter in place even when it has other quals.
fn inner_supplier(mut item: Node<'_>, key: i32, clause: Node<'_>) -> bool {
    while let Some(j) = item.as_join_expr() {
        if !matches!(j.jointype, JoinType::JOIN_INNER | JoinType::JOIN_LEFT) {
            break;
        }
        if j.rarg.as_range_tbl_ref().is_some_and(|r| r.rtindex == key) {
            return j.jointype == JoinType::JOIN_INNER
                && j.quals.and_then(Node::as_list).is_some_and(|list| list.iter().any(|n| n.ptr_eq(clause)));
        }
        item = j.larg;
    }
    false
}

struct KeySource<'a> {
    rte: &'a RangeTblEntry<'a>,
    column: &'a Var<'a>,
    filter: Node<'a>,
    rows: f64,
}

fn key_source<'a>(
    run: &mut PlannerRun<'a>,
    filters: &NodeList<'a>,
    k: &'a Var<'a>,
) -> PgResult<Option<KeySource<'a>>> {
    let Some(rel) = run.root.simple_rel_array.get(k.varno as usize).copied().flatten() else {
        return Ok(None);
    };
    let rte = run.rte(k.varno as usize);
    if run.root.rel(rel).reloptkind != RELOPT_BASEREL || !plain_table(rte) {
        return Ok(None);
    }
    for filter in filters {
        let Some(eq) = equality(filter) else { continue };
        let Some(v) = column(eq.args.nth(0)) else { continue };
        if v.varno != k.varno || !v.varnullingrels.is_empty() || !safe_key(run, eq.args.nth(1))
            || !indexed(run, rel, v.varattno)
            || crate::selfuncs::get_att_stats(run, rte.relid, v.varattno, false)?.is_none()
        {
            continue;
        }
        let s = crate::clausesel::clause_selectivity_node(run, filter, k.varno, JOIN_INNER, None)?;
        let rows = run.root.rel(rel).tuples * s;
        if rows > 32.0 {
            continue;
        }
        let mcx = run.mcx;
        let filter = Node::mk(mcx, OpExpr {
            args: NodeList::make2(mcx, local_col(mcx, v)?, eq.args.nth(1))?, ..*eq
        })?;
        return Ok(Some(KeySource { rte, column: k, filter, rows: rows.max(1.0) }));
    }
    Ok(None)
}

fn eligible(run: &PlannerRun<'_>, rid: RinfoId) -> bool {
    let q = run.parse();
    let ri = run.root.rinfo(rid);
    q.commandType == CmdType::CMD_SELECT && (q.hasAggs || !q.groupClause.is_nil())
        && ri.is_pushed_down && ri.security_level == 0 && !q.hasRowSecurity
        && q.rowMarks.is_nil() && run.root.plan_params.is_empty()
        && crate::costsize::gucs::enable_bitmapscan()
}

pub(super) fn infer<'a>(
    run: &mut PlannerRun<'a>,
    rid: RinfoId,
    rel: RelId,
) -> PgResult<Option<Node<'a>>> {
    if !eligible(run, rid) {
        return Ok(None);
    }
    let q = run.parse();
    let ri = run.root.rinfo(rid);
    let clause = *run.root.expr_node(ri.clause);
    let args = &clause.as_bool_expr().expect("OR clause").args;
    if args.len() != 2 {
        return Ok(None);
    }
    let Some(jt) = q.jointree else { return Ok(None) };
    let Some(a) = equality(args.nth(0)) else { return Ok(None) };
    let Some(b) = equality(args.nth(1)) else { return Ok(None) };
    let lno = run.root.rel(rel).relid as i32;
    let (l, r) = if column(a.args.nth(0)).is_some_and(|v| v.varno == lno) { (0, 1) } else { (1, 0) };
    let (first, second) = if l == 0 { (a, b) } else { (b, a) };
    let Some(lcol) = column(first.args.nth(0)) else { return Ok(None) };
    let Some(rcol) = column(second.args.nth(0)) else { return Ok(None) };
    let key = first.args.nth(1);
    if lcol.varno != lno || rcol.varno == lno || !lcol.varnullingrels.is_empty()
        || !types_nodes::equal(key, second.args.nth(1))
    {
        return Ok(None);
    }
    let Some(filters) = jt.quals.and_then(Node::as_list) else { return Ok(None) };
    let source = if safe_key(run, key) {
        // An OR in an outer join's ON clause must not filter preserved rows.
        if !filters.iter().any(|n| n.ptr_eq(clause)) {
            return Ok(None);
        }
        None
    } else {
        let Some(k) = column(key) else { return Ok(None) };
        if k.varno == lno || k.varno == rcol.varno || !k.varnullingrels.is_empty()
            || !jt.fromlist.iter().any(|item| inner_supplier(item, k.varno, clause))
        {
            return Ok(None);
        }
        let Some(src) = key_source(run, filters, k)? else { return Ok(None) };
        Some(src)
    };
    let rno = rcol.varno as usize;
    let Some(other) = run.root.simple_rel_array.get(rno).copied().flatten() else { return Ok(None) };
    let Some((fk, id, eq)) = jt.fromlist.iter().find_map(|n| link(n, lno, rcol.varno)) else {
        return Ok(None);
    };
    let fkcol = fk.as_var().unwrap();
    let idcol = id.as_var().unwrap();
    let lhs = run.rte(lno as usize);
    let rhs = run.rte(rno);
    if run.root.rel(other).reloptkind != RELOPT_BASEREL || !plain_table(lhs) || !plain_table(rhs)
        || !indexed(run, rel, lcol.varattno) || !indexed(run, rel, fkcol.varattno)
        || !indexed(run, other, rcol.varattno) || !indexed(run, other, idcol.varattno)
    {
        return Ok(None);
    }

    // Materializing many lookup keys to filter a large part of the left
    // relation would lose to a plain join. Require analyzed tables and
    // a small key set, taking skew on both filters into account.
    let nl = run.root.rel(rel).tuples;
    let nr = run.root.rel(other).tuples;
    if nl < 1024.0 || nr < 1024.0
        || crate::selfuncs::get_att_stats(run, lhs.relid, lcol.varattno, false)?.is_none()
        || crate::selfuncs::get_att_stats(run, rhs.relid, rcol.varattno, false)?.is_none()
    {
        return Ok(None);
    }
    let Some(stats) = crate::selfuncs::get_att_stats(run, lhs.relid, fkcol.varattno, false)? else {
        return Ok(None);
    };
    let nd = stats.stadistinct as f64;
    let nd = if nd < 0.0 { -nd * nl } else { nd };
    let direct = crate::clausesel::clause_selectivity_node(run, args.nth(l), lno, JOIN_INNER, None)?;
    let keys = nr * crate::clausesel::clause_selectivity_node(run, args.nth(r), rcol.varno, JOIN_INNER, None)?;
    let values = source.as_ref().map_or(1.0, |s| s.rows);
    if nd <= 0.0 || values * keys > 512.0 || values * (direct + keys / nd) > 0.05 {
        return Ok(None);
    }

    let mcx = run.mcx;
    let local = local_col(mcx, rcol)?;
    let (direct, filter) = match source {
        None => (args.nth(l), Node::mk(mcx, OpExpr {
            args: NodeList::make2(mcx, local, key)?, ..*second
        })?),
        Some(src) => {
            let keys = lookup_array(run, src.rte, src.column, src.filter)?;
            (any(mcx, first.opno, first.args.nth(0), keys)?, any(mcx, second.opno, local, keys)?)
        }
    };
    let ids = lookup_array(run, rhs, idcol, filter)?;
    let matches = any(mcx, eq.opno, fk, ids)?;
    Ok(Some(clauses::make_orclause(mcx, NodeList::make2(mcx, direct, matches)?)?))
}

fn any<'a>(mcx: Mcx<'a>, opno: Oid, value: Node<'a>, keys: Node<'a>) -> PgResult<Node<'a>> {
    Node::mk(mcx, ScalarArrayOpExpr {
        opno, opfuncid: lsyscache::get_opcode(opno)?, useOr: true,
        args: NodeList::make2(mcx, value, keys)?, location: -1, ..Default::default()
    })
}

fn lookup_array<'a>(
    run: &mut PlannerRun<'a>,
    rhs: &RangeTblEntry<'a>,
    idcol: &Var<'a>,
    qual: Node<'a>,
) -> PgResult<Node<'a>> {
    let mcx = run.mcx;
    let rte = crate::prepjointree::rte_copy_with_perminfoindex(mcx, rhs, 1)?;
    let perms = run.parse().rteperminfos.nth((rhs.perminfoindex - 1) as usize);
    let query = Query {
        commandType: CmdType::CMD_SELECT, canSetTag: true,
        rtable: NodeList::make1(mcx, rte)?, rteperminfos: NodeList::make1(mcx, perms)?,
        targetList: NodeList::make1(mcx, Node::mk_target_entry(mcx, local_col(mcx, idcol)?, 1, None, false)?)?,
        jointree: Some(mcx::alloc_leak_in(mcx, FromExpr {
            fromlist: NodeList::make1(mcx, Node::mk_range_tbl_ref(mcx, 1)?)?, quals: Some(qual),
        })?),
        ..Default::default()
    };
    let lookup = Node::mk(mcx, SubLink {
        subLinkType: SubLinkType::ARRAY_SUBLINK, subLinkId: 0, testexpr: None,
        operName: NodeList::nil(), subselect: Node::mk(mcx, query)?, location: -1,
    })?;
    crate::subselect::ss_process_sublinks(run, lookup, false)
}
