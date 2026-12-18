//! Several scalar reads of the same small heap can share its folded
//! key. Keep each scalar's own filter, cardinality check and position in
//! the target list. In particular a duplicate for an unrequested key
//! must not fail the statement.

use mcx::Mcx;
use types_core::{BOOLOID, DEFAULT_COLLATION_OID, F_TEXTEQ, INT4OID, INT8OID, JSONBOID, TEXTOID};
use types_error::PgResult;
use types_nodes::list::{IntList, NodeList, OidList};
use types_nodes::parsenodes::{CTEMaterialize, CommonTableExpr, Query, RTEKind, RangeTblEntry};
use types_nodes::primnodes::{Alias, FromExpr, OpExpr, ParamKind, SubLink, SubLinkType, TargetEntry};
use types_nodes::{CmdType, Node, NodeTag};
use types_rel::NoLock;
use types_tuple::htup::FirstLowInvalidHeapAttributeNumber;

use crate::run::PlannerRun;

const LOWER: u32 = 870;
const TEXT_EQ: u32 = 98;
const BUILD_OBJECT: u32 = 3273;
const HEAP_AM: u32 = 2;
const SOURCE: &str = "folded_keys";

#[derive(Clone, Copy)]
struct Lookup<'m> {
    query: &'m Query<'m>,
    value: Node<'m>,
    folded: Node<'m>,
    key: i16,
}

fn lookup<'m>(n: Node<'m>) -> Option<Lookup<'m>> {
    let q = super::matched_value::lookup(n, SubLinkType::EXPR_SUBLINK)?;
    let target = q.targetList.nth(0).as_target_entry()?;
    let value = target.expr.as_var()?;
    let qual = q.jointree?.quals?;
    let op = qual.as_op_expr()?;
    if qual.node_tag() != NodeTag::T_OpExpr || op.opno != TEXT_EQ || !matches!(op.opfuncid, 0 | F_TEXTEQ)
        || op.opretset || op.opresulttype != BOOLOID || op.inputcollid != DEFAULT_COLLATION_OID
        || op.args.len() != 2 || target.resno != 1 || value.vartype != INT4OID
    {
        return None;
    }
    let literal = op.args.nth(1).as_const()?;
    let folded = op.args.nth(0);
    let f = folded.as_func_expr()?;
    if literal.constisnull || literal.consttype != TEXTOID || literal.constcollid != op.inputcollid
        || f.funcid != LOWER || f.funcresulttype != TEXTOID || f.funcretset || f.args.len() != 1
        || f.funccollid != op.inputcollid || f.inputcollid != op.inputcollid
    {
        return None;
    }
    let key = f.args.nth(0).as_var()?;
    let acl = q.rteperminfos.nth(0).as_rte_permission_info()?;
    if key.vartype != TEXTOID || key.varcollid != f.inputcollid || acl.selectedCols.num_members() != 2
        || ![value, key].iter().all(|v| v.varno == 1 && v.varlevelsup == 0 && v.varattno > 0
            && v.varnullingrels.is_empty() && acl.selectedCols.is_member(i32::from(v.varattno) - FirstLowInvalidHeapAttributeNumber))
    {
        return None;
    }
    Some(Lookup { query: q, value: target.expr, folded, key: key.varattno })
}

#[derive(Default)]
struct Readers<'m> {
    first: Option<Lookup<'m>>,
    count: i32,
    json: bool,
}

impl<'m> Readers<'m> {
    // No conditional contexts or user code. The same snapshot and
    // default deterministic collation apply to every invocation of
    // PostgreSQL's immutable lower(text). No result survives a statement.
    fn accepts(&mut self, n: Node<'m>, depth: u8) -> bool {
        if let Some(l) = lookup(n) {
            let first = self.first.get_or_insert(l);
            self.count += 1;
            return self.count <= 64
                && types_nodes::equal(l.query.rteperminfos.nth(0), first.query.rteperminfos.nth(0))
                && types_nodes::equal(l.value, first.value) && types_nodes::equal(l.folded, first.folded);
        }
        let plain = |oid| matches!(oid, INT4OID | INT8OID | TEXTOID | JSONBOID | BOOLOID | types_core::UUIDOID | types_core::DATEOID);
        if let Some(c) = n.as_const() { return plain(c.consttype); }
        if let Some(p) = n.as_param() {
            return p.paramkind == ParamKind::PARAM_EXTERN && plain(p.paramtype);
        }
        let Some(f) = n.as_func_expr() else { return false };
        self.json = true;
        depth < 8 && f.funcid == BUILD_OBJECT && !f.funcretset && !f.funcvariadic
            && f.args.len() % 2 == 0 && f.args.iter().enumerate().all(|(i, n)| {
                if i % 2 == 0 {
                    n.as_const().is_some_and(|c| c.consttype == TEXTOID && !c.constisnull)
                } else {
                    self.accepts(n, depth + 1)
                }
            })
    }
}

fn eligible(run: &mut PlannerRun<'_>, l: Lookup<'_>, json: bool) -> PgResult<bool> {
    let rte = l.query.rtable.nth(0).as_range_tbl_entry().expect("lookup");
    let user = miscinit_seams::get_user_id::call();
    if crate::syscache_memo::class_aclmask(run, rte.relid, user, adt_acl::ACL_SELECT, false)? == 0
        || !lsyscache::get_collation_isdeterministic(DEFAULT_COLLATION_OID)?
    {
        return Ok(false);
    }
    let rel = table::table_open(run.mcx, rte.relid, NoLock)?;
    let rows = f64::from(rel.rd_rel.reltuples);
    let plain = rel.rd_rel.relam == HEAP_AM && !rel.rd_rel.relhassubclass && !rel.rd_rel.relrowsecurity
        && !rel.rd_att.constr.as_deref().is_some_and(|c| c.has_generated_virtual);
    table::table_close(rel, NoLock)?;
    if !plain || rows <= 0.0 { return Ok(false); }
    // Budget two copies of each tuple, with header, id and potential
    // UTF-8 expansion. Missing estimates cannot justify a materialization.
    let width = lsyscache::get_attavgwidth(rte.relid, l.key)?;
    if width <= 0 || 2.0 * rows * (40.0 + 4.0 * f64::from(width)) > 1024.0 * f64::from(init_small::globals::work_mem()) {
        return Ok(false);
    }
    // An expression or partial index might already avoid the scans.
    for &oid in relcache_seams::relation_get_index_list::call(run.mcx, rte.relid)?.iter() {
        let idx = indexam::index_open(run.mcx, oid, rte.rellockmode)?;
        let specialized = idx.rd_index.as_ref().is_none_or(|i| i.has_indpred || i.indkey.contains(&0));
        indexam::index_close(idx, NoLock)?;
        if specialized { return Ok(false); }
    }
    let funcs = [LOWER, F_TEXTEQ, BUILD_OBJECT];
    super::public_builtins(run, &funcs[..if json { 3 } else { 2 }])
}

fn replace<'m>(m: Mcx<'m>, n: Node<'m>, cte: &CommonTableExpr<'m>) -> PgResult<Option<Node<'m>>> {
    let Some(sl) = n.as_sub_link() else {
        if n.as_func_expr().is_none() { return Ok(Some(n)); }
        return nodes_core::expression_tree_mutator(m, n, &mut |c| replace(m, c, cte));
    };
    let mut q = super::query_cells_copy(m, sl.subselect.as_query().expect("lookup"))?;
    let t = q.targetList.nth(0).as_target_entry().expect("lookup");
    let key = Node::mk_var(m, 1, 2, TEXTOID, -1, DEFAULT_COLLATION_OID, 0)?;
    let value = Node::mk_var(m, 1, 1, INT4OID, -1, 0, 0)?;
    q.targetList = NodeList::make1(m, Node::mk(m, TargetEntry { expr: value, ..*t })?)?;
    let from = q.jointree.expect("lookup");
    let op = from.quals.and_then(|v| v.as_op_expr()).expect("lookup");
    let qual = Node::mk(m, OpExpr {
        opno: op.opno, opfuncid: op.opfuncid, opresulttype: op.opresulttype, opretset: false,
        opcollid: op.opcollid, inputcollid: op.inputcollid, location: op.location,
        args: NodeList::make2(m, key, op.args.nth(1))?,
    })?;
    q.jointree = Some(mcx::alloc_leak_in(m, FromExpr {
        fromlist: from.fromlist.clone_in(m)?, quals: Some(qual),
    })?);
    let alias = mcx::alloc_leak_in(m, Alias { aliasname: cte.ctename, colnames: cte.ctecolnames.clone_in(m)? })?;
    q.rtable = NodeList::make1(m, Node::mk(m, RangeTblEntry {
        rtekind: RTEKind::RTE_CTE, eref: Some(alias), inFromCl: true, ctename: cte.ctename,
        ctelevelsup: 1, coltypes: cte.ctecoltypes.clone_in(m)?, coltypmods: cte.ctecoltypmods.clone_in(m)?,
        colcollations: cte.ctecolcollations.clone_in(m)?, ..Default::default()
    })?)?;
    q.rteperminfos = NodeList::nil();
    Node::mk(m, SubLink {
        subLinkType: sl.subLinkType, subLinkId: 0, testexpr: None,
        operName: NodeList::nil(), subselect: Node::mk(m, q)?, location: sl.location,
    }).map(Some)
}

// A zero or unvalidated parameter must not force even the producer's
// first row. Do not call a paramFetch hook early to find out.
fn reaches_row(run: &PlannerRun<'_>, n: Node<'_>) -> bool {
    use types_portal::params;
    if !crate::projected::page_limit(n) { return false; }
    if let Some(c) = n.as_const() { return c.constvalue.as_i64() > 0; }
    if let Some(f) = n.as_func_expr() {
        return f.args.nth(0).as_const().is_some_and(|c| c.constvalue.as_i32() > 0);
    }
    let Some(p) = n.as_param() else { return false };
    let bound = run.glob.bound_params;
    p.paramid > 0 && !bound.is_null() && !params::is_fetch_hooked(bound)
        && params::with(bound, |values| {
            values.get(p.paramid as usize - 1).is_some_and(|v| {
                v.ptype == INT8OID && v.pflags & params::PARAM_FLAG_CONST != 0 && !v.isnull && v.value.as_i64() > 0
            })
        })
}

pub(crate) fn share<'m>(run: &mut PlannerRun<'m>, q: &mut Query<'m>) -> PgResult<()> {
    if !q.hasSubLinks || run.root.query_level != 1 || q.commandType != CmdType::CMD_SELECT
        || !q.rtable.is_nil() || !q.cteList.is_nil() || q.hasRowSecurity || q.hasModifyingCTE
        || q.hasAggs || q.hasWindowFuncs || q.hasTargetSRFs || q.hasForUpdate
        || q.setOperations.is_some() || !q.groupClause.is_nil() || !q.groupingSets.is_nil()
        || q.havingQual.is_some() || !q.sortClause.is_nil() || !q.distinctClause.is_nil()
        || q.limitOffset.is_some() || q.limitCount.is_some_and(|n| !reaches_row(run, n))
        || q.jointree.is_none_or(|j| j.quals.is_some() || !j.fromlist.is_nil())
    {
        return Ok(());
    }
    // At least three scans amortize filling and rereading the tuplestore.
    let mut readers = Readers::default();
    if !q.targetList.iter().all(|n| n.as_target_entry().is_some_and(|t| !t.resjunk && readers.accepts(t.expr, 0)))
        || readers.count < 3
    {
        return Ok(());
    }
    let l = readers.first.expect("at least three readers");
    if !eligible(run, l, readers.json)? { return Ok(()); }

    // The producer owns the original RTE, its SELECT checks and column
    // bitmap. Each consumer still checks for its own second matching row.
    let m = run.mcx;
    let mut producer = super::query_cells_copy(m, l.query)?;
    producer.jointree = Some(mcx::alloc_leak_in(m, FromExpr {
        fromlist: producer.jointree.expect("lookup").fromlist.clone_in(m)?, quals: None,
    })?);
    producer.targetList = NodeList::make2(m,
        Node::mk_target_entry(m, l.value, 1, Some("value"), false)?,
        Node::mk_target_entry(m, l.folded, 2, Some("folded"), false)?,
    )?;
    let cte = CommonTableExpr {
        ctename: Some(SOURCE), ctematerialized: CTEMaterialize::CTEMaterializeAlways,
        ctequery: Some(Node::mk(m, producer)?), cterefcount: readers.count,
        ctecolnames: NodeList::make2(m, Node::mk_string(m, "value")?, Node::mk_string(m, "folded")?)?,
        ctecoltypes: OidList::make2(m, INT4OID, TEXTOID)?,
        ctecoltypmods: IntList::make2(m, -1, -1)?,
        ctecolcollations: OidList::make2(m, 0, DEFAULT_COLLATION_OID)?, ..Default::default()
    };
    let mut target = NodeList::nil();
    for n in q.targetList.iter() {
        let t = n.as_target_entry().expect("target entry");
        let Some(expr) = replace(m, t.expr, &cte)? else { return Ok(()) };
        target.lappend(m, Node::mk(m, TargetEntry { expr, ..*t })?)?;
    }
    q.cteList = NodeList::make1(m, Node::mk(m, cte)?)?;
    q.targetList = target;
    Ok(())
}
