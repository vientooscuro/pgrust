//! In a positive filter, EXISTS(key) AND scalar(key) <> constant accepts
//! exactly the same rows as EXISTS(key AND value <> constant). The scalar
//! must have a unique key: a second match would raise a cardinality error.

use mcx::Mcx;
use types_core::catalog::{DEFAULT_COLLATION_OID, NUMERICOID, TEXTOID};
use types_core::{BOOLOID, BTREE_AM_OID, INT4OID};
use types_error::PgResult;
use types_nodes::list::NodeList;
use types_nodes::parsenodes::{ACL_SELECT, Query, RTEKind};
use types_nodes::primnodes::{BoolExpr, FromExpr, OpExpr, SubLink, SubLinkType, Var};
use types_nodes::{BoolExprType, CmdType, Node, NodeTag};
use types_rel::NoLock;
use types_tuple::htup::FirstLowInvalidHeapAttributeNumber;

use crate::run::PlannerRun;

const MAX_DEPTH: usize = 8;
const NUMERIC_GT: u32 = 1756;
const INTEGER_OPS: u32 = 1976;

struct Pair<'m> {
    query: &'m Query<'m>,
    key: i16,
    numeric: Option<&'m Var<'m>>,
    value: Node<'m>,
    test: &'m OpExpr<'m>,
    path: [usize; MAX_DEPTH],
}

pub(super) fn lookup<'m>(n: Node<'m>, kind: SubLinkType) -> Option<&'m Query<'m>> {
    let sl = n.as_sub_link()?;
    if sl.subLinkType != kind || sl.subLinkId != 0 || sl.testexpr.is_some() || !sl.operName.is_nil() {
        return None;
    }
    let q = sl.subselect.as_query()?;
    if q.commandType != CmdType::CMD_SELECT || q.hasAggs || q.hasWindowFuncs || q.hasTargetSRFs
        || q.hasSubLinks || q.hasForUpdate || q.hasRowSecurity || q.hasGroupRTE || q.hasModifyingCTE
        || !q.cteList.is_nil() || !q.distinctClause.is_nil() || !q.groupClause.is_nil()
        || !q.groupingSets.is_nil() || q.havingQual.is_some() || !q.sortClause.is_nil()
        || q.limitOffset.is_some() || q.limitCount.is_some() || !q.rowMarks.is_nil()
        || q.setOperations.is_some() || !q.constraintDeps.is_nil()
        || q.rtable.len() != 1 || q.rteperminfos.len() != 1 || q.targetList.len() != 1
        || q.targetList.nth(0).as_target_entry()?.resjunk
    {
        return None;
    }
    let from = q.jointree?;
    let r = q.rtable.nth(0).as_range_tbl_entry()?;
    let acl = q.rteperminfos.nth(0).as_rte_permission_info()?;
    (from.fromlist.len() == 1 && from.fromlist.nth(0).as_range_tbl_ref()?.rtindex == 1
        && r.rtekind == RTEKind::RTE_RELATION && r.relkind == b'r' && r.perminfoindex == 1
        && !r.lateral && !r.security_barrier && r.securityQuals.is_nil() && r.tablesample.is_none()
        && acl.relid == r.relid && acl.checkAsUser == 0 && acl.requiredPerms == ACL_SELECT).then_some(q)
}

fn pair<'m>(b: &BoolExpr<'m>) -> Option<Pair<'m>> {
    if b.boolop != BoolExprType::AND_EXPR || b.args.len() != 2 { return None }
    let a = lookup(b.args.nth(0), SubLinkType::EXISTS_SUBLINK)?;
    a.targetList.nth(0).as_target_entry()?.expr.as_const()?;
    let test = b.args.nth(1).as_op_expr()?;
    if b.args.nth(1).node_tag() != NodeTag::T_OpExpr || !matches!(test.opno, 98 | 531)
        || test.args.len() != 2 || test.opretset || test.opresulttype != BOOLOID
        || test.inputcollid != DEFAULT_COLLATION_OID
    {
        return None;
    }
    let c = test.args.nth(1).as_const()?;
    if c.consttype != TEXTOID || c.constisnull || c.constcollid != test.inputcollid { return None }
    let q = lookup(test.args.nth(0), SubLinkType::EXPR_SUBLINK)?;
    let value = q.targetList.nth(0).as_target_entry()?.expr;
    let v = value.as_var()?;
    let selected = &q.rteperminfos.nth(0).as_rte_permission_info()?.selectedCols;
    if v.varno != 1 || v.varlevelsup != 0 || v.varattno <= 0 || !v.varnullingrels.is_empty()
        || v.vartype != TEXTOID || v.varcollid != test.inputcollid
        || !types_nodes::equal(a.rtable.nth(0), q.rtable.nth(0))
        || !selected.is_member(i32::from(v.varattno) - FirstLowInvalidHeapAttributeNumber)
        || !a.rteperminfos.nth(0).as_rte_permission_info()?.selectedCols.is_subset(selected)
    {
        return None;
    }
    let condition = q.jointree?.quals?;
    let eq = condition.as_op_expr()?;
    if condition.node_tag() != NodeTag::T_OpExpr || eq.opno != 96 || eq.opretset
        || eq.args.len() != 2 || !types_nodes::equal(condition, a.jointree?.quals?)
    {
        return None;
    }
    let col = eq.args.nth(0).as_var()?;
    let outer = eq.args.nth(1).as_var()?;
    (col.varno == 1 && col.varlevelsup == 0 && col.vartype == INT4OID && col.varattno > 0
        && col.varnullingrels.is_empty() && outer.varlevelsup == 1 && outer.varno > 0
        && outer.varattno > 0 && outer.vartype == INT4OID)
        .then_some(Pair { query: q, key: col.varattno, value, test, numeric: None, path: [usize::MAX; MAX_DEPTH] })
}

// numeric_gt is strict and total, including NaN and infinities, but
// not leakproof. Keep this exception local to a plain outer column, an
// unchanged predicate, and a pair whose full three-valued result is exact.
fn numeric_column<'m>(n: Node<'m>) -> Option<&'m Var<'m>> {
    let op = n.as_op_expr()?;
    if n.node_tag() != NodeTag::T_OpExpr || op.opno != NUMERIC_GT || op.opretset
        || op.args.len() != 2 || op.opresulttype != BOOLOID || op.inputcollid != 0
    {
        return None;
    }
    let v = op.args.nth(0).as_var()?;
    let c = op.args.nth(1).as_const()?;
    (v.varno > 0 && v.varattno > 0 && v.varlevelsup == 0 && v.vartype == NUMERICOID
        && c.consttype == NUMERICOID && !c.constisnull).then_some(v)
}

fn plain_numeric(run: &mut PlannerRun<'_>, q: &Query<'_>, v: &Var<'_>) -> PgResult<bool> {
    if v.varno as usize > q.rtable.len() || !q.rtable.iter().all(|n| n.as_range_tbl_entry().is_some_and(|r| {
        matches!(r.rtekind, RTEKind::RTE_RELATION | RTEKind::RTE_JOIN | RTEKind::RTE_GROUP)
            && !r.security_barrier && r.securityQuals.is_nil()
    })) {
        return Ok(false);
    }
    let r = q.rtable.nth(v.varno as usize - 1).as_range_tbl_entry().expect("outer relation");
    if r.rtekind != RTEKind::RTE_RELATION || r.relkind != b'r' || r.perminfoindex == 0
        || r.perminfoindex as usize > q.rteperminfos.len() || r.tablesample.is_some()
    {
        return Ok(false);
    }
    let acl = q.rteperminfos.nth(r.perminfoindex as usize - 1).as_rte_permission_info().expect("outer permission");
    let user = miscinit_seams::get_user_id::call();
    if acl.checkAsUser != 0 || acl.requiredPerms != ACL_SELECT || acl.relid != r.relid
        || !acl.selectedCols.is_member(i32::from(v.varattno) - FirstLowInvalidHeapAttributeNumber)
        || crate::syscache_memo::class_aclmask(run, r.relid, user, adt_acl::ACL_SELECT, false)? == 0
    {
        return Ok(false);
    }
    let rel = table::table_open(run.mcx, r.relid, NoLock)?;
    let ok = !rel.rd_rel.relhassubclass && !rel.rd_rel.relrowsecurity
        && !rel.rd_att.constr.as_deref().is_some_and(|c| c.has_generated_virtual);
    table::table_close(rel, NoLock)?;
    Ok(ok)
}

// Only follow the outer WHERE's AND/OR shell. FALSE and NULL are
// interchangeable here, but could change the evaluation of a later qual.
fn find<'m>(n: Node<'m>, depth: usize) -> PgResult<Option<Pair<'m>>> {
    let Some(b) = n.as_bool_expr() else { return Ok(None) };
    if !matches!(b.boolop, BoolExprType::AND_EXPR | BoolExprType::OR_EXPR) { return Ok(None) }
    if let Some(found) = pair(b) { return Ok(Some(found)) }
    if depth == MAX_DEPTH { return Ok(None) }
    for (i, child) in b.args.iter().enumerate() {
        let Some(mut found) = find(child, depth + 1)? else { continue };
        for (j, other) in b.args.iter().enumerate() {
            if j == i { continue }
            if !crate::decorrelate::eager_safe(other)? {
                let Some(v) = numeric_column(other) else { return Ok(None) };
                if found.numeric.replace(v).is_some() { return Ok(None) }
            }
            if clauses::contain_volatile_functions(other)? { return Ok(None) }
        }
        found.path[depth] = i;
        return Ok(Some(found));
    }
    Ok(None)
}

fn permitted(run: &mut PlannerRun<'_>, outer: &Query<'_>, pair: &Pair<'_>) -> PgResult<bool> {
    if let Some(v) = pair.numeric {
        if !plain_numeric(run, outer, v)? { return Ok(false) }
    }
    let r = pair.query.rtable.nth(0).as_range_tbl_entry().expect("lookup");
    let user = miscinit_seams::get_user_id::call();
    if crate::syscache_memo::class_aclmask(run, r.relid, user, adt_acl::ACL_SELECT, false)? == 0
        || !lsyscache::get_collation_isdeterministic(pair.test.inputcollid)?
    {
        return Ok(false);
    }
    let rel = table::table_open(run.mcx, r.relid, NoLock)?;
    let value = pair.value.as_var().expect("lookup value");
    let ok = rel.rd_rel.relhasindex && !rel.rd_rel.relhassubclass && !rel.rd_rel.relrowsecurity
        && !rel.rd_att.constr.as_deref().is_some_and(|c| c.has_generated_virtual)
        // attnotnull alone permits a NOT VALID constraint over existing NULLs.
        && (pair.numeric.is_none() || rel.rd_att.compact_attrs.get(value.varattno as usize - 1).is_some_and(|attr| {
            !attr.attisdropped && attr.attnullability == types_tuple::tupdesc::ATTNULLABLE_VALID
        }));
    table::table_close(rel, NoLock)?;
    if !ok { return Ok(false) }
    for &oid in relcache_seams::relation_get_index_list::call(run.mcx, r.relid)?.iter() {
        let idx = indexam::index_open(run.mcx, oid, r.rellockmode)?;
        let unique = idx.rd_rel.relam == BTREE_AM_OID && idx.rd_opfamily.first() == Some(&INTEGER_OPS)
            && idx.rd_index.as_ref().is_some_and(|i| {
                i.indisvalid && i.indisready && !i.indcheckxmin && !i.has_indpred
                    && i.indisunique && i.indimmediate && i.indnkeyatts == 1 && i.indkey.first() == Some(&pair.key)
            });
        // Keep the index lock and invalidate even when the chosen path is a scan.
        indexam::index_close(idx, NoLock)?;
        if unique {
            let mut functions = [lsyscache::get_opcode(96)?, lsyscache::get_opcode(pair.test.opno)?, 0];
            let n = if pair.numeric.is_some() {
                functions[2] = lsyscache::get_opcode(NUMERIC_GT)?;
                3
            } else { 2 };
            if !super::public_builtins(run, &functions[..n])? { return Ok(false) }
            run.glob.relation_oids.lappend(run.mcx, oid)?;
            return Ok(true);
        }
    }
    Ok(false)
}

fn replace<'m>(m: Mcx<'m>, filter: Node<'m>, path: &[usize], replacement: Node<'m>) -> PgResult<Node<'m>> {
    let Some((&at, rest)) = path.split_first().filter(|(i, _)| **i != usize::MAX) else { return Ok(replacement) };
    let b = filter.as_bool_expr().expect("positive filter");
    let mut args = NodeList::nil();
    for (i, n) in b.args.iter().enumerate() {
        args.lappend(m, if i == at { replace(m, n, rest, replacement)? } else { n })?;
    }
    Node::mk(m, BoolExpr { boolop: b.boolop, location: b.location, args })
}

pub(crate) fn rewrite<'m>(
    run: &mut PlannerRun<'m>, outer: &Query<'m>, filter: Node<'m>,
) -> PgResult<Node<'m>> {
    if run.root.query_level != 1 || outer.commandType != CmdType::CMD_SELECT
        || outer.hasRowSecurity || outer.hasForUpdate || outer.hasModifyingCTE
        || !outer.rowMarks.is_nil() || !outer.cteList.is_nil()
    {
        return Ok(filter);
    }
    let Some(pair) = find(filter, 0)? else { return Ok(filter) };
    if !permitted(run, outer, &pair)? { return Ok(filter) }
    let m = run.mcx;
    // Keep the scalar query and its complete permission info, including
    // the value column, even after simplify_exists_query drops its target.
    let mut q = super::query_cells_copy(m, pair.query)?;
    let t = pair.test;
    let test = Node::mk(m, OpExpr {
        opno: t.opno, opfuncid: t.opfuncid, opresulttype: t.opresulttype, opretset: false,
        opcollid: t.opcollid, inputcollid: t.inputcollid, location: t.location,
        args: NodeList::make2(m, pair.value, t.args.nth(1))?,
    })?;
    let from = q.jointree.expect("unique lookup");
    let terms = NodeList::make2(m, from.quals.expect("correlation"), test)?;
    q.jointree = Some(mcx::alloc_leak_in(m, FromExpr {
        fromlist: from.fromlist.clone_in(m)?, quals: Some(clauses::make_andclause(m, terms)?),
    })?);
    let exists = Node::mk(m, SubLink {
        subLinkType: SubLinkType::EXISTS_SUBLINK, subLinkId: 0, testexpr: None,
        operName: NodeList::nil(), subselect: Node::mk(m, q)?, location: -1,
    })?;
    replace(m, filter, &pair.path, exists)
}
