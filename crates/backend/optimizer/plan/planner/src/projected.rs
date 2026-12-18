//! Read a projected scalar aggregate again from the same row. A page
//! often ends with a ratio guarded by the count it already returns.
//! Keep both the original expression and its place in the evaluation
//! order. Only its later, identical occurrences become column reads.
use mcx::Mcx;
use types_core::catalog::{FirstNormalObjectId, INT8OID, NUMERICOID};
use types_error::PgResult;
use types_nodes::nodes_enums::{CmdType, LimitOption};
use types_nodes::parsenodes::{Query, RTEKind, RangeTblEntry};
use types_nodes::primnodes::{Alias, FromExpr, SubLinkType, TargetEntry};
use types_nodes::{Node, NodeList, NodeTag};

fn plain<'m>(mcx: Mcx<'m>, q: &Query<'m>) -> PgResult<bool> {
    if q.commandType != CmdType::CMD_SELECT || q.hasRowSecurity || q.hasWindowFuncs
        || q.hasDistinctOn || q.hasForUpdate || q.hasTargetSRFs || q.hasModifyingCTE
        || q.setOperations.is_some() || q.havingQual.is_some() || !q.groupingSets.is_nil()
        || !q.groupClause.is_nil() || !q.rowMarks.is_nil() || !q.distinctClause.is_nil()
        || !q.cteList.is_nil() || q.limitOffset.is_some()
    {
        return Ok(false);
    }
    for n in q.rtable.iter() {
        let r = n.as_range_tbl_entry().expect("rtable cell");
        if r.lateral || !r.securityQuals.is_nil() || r.tablesample.is_some() {
            return Ok(false);
        }
        if r.rtekind == RTEKind::RTE_JOIN { continue; }
        if r.rtekind != RTEKind::RTE_RELATION || r.relkind != types_rel::RELKIND_RELATION {
            return Ok(false);
        }
        if r.inh {
            let rel = table::table_open(mcx, r.relid, types_rel::NoLock)?;
            let inherits = rel.rd_rel.relhassubclass;
            table::table_close(rel, types_rel::NoLock)?;
            if inherits { return Ok(false); }
        }
    }
    Ok(true)
}

// A user can declare a function immutable even when evaluating it
// twice is observable. Do not merge such calls across target entries.
struct Qual;
impl<'m> nodes_core::NodeWalker<'m> for Qual {
    fn visit(&mut self, n: Node<'m>) -> PgResult<bool> {
        match n.node_tag() {
            NodeTag::T_Var | NodeTag::T_Const | NodeTag::T_Param
            | NodeTag::T_JoinExpr | NodeTag::T_RangeTblRef | NodeTag::T_FromExpr
            | NodeTag::T_RelabelType | NodeTag::T_BoolExpr | NodeTag::T_BooleanTest
            | NodeTag::T_NullTest | NodeTag::T_ArrayExpr | NodeTag::T_CoalesceExpr | NodeTag::T_CaseExpr
            | NodeTag::T_OpExpr | NodeTag::T_FuncExpr | NodeTag::T_ScalarArrayOpExpr => {}
            _ => return Ok(true),
        }
        if nodes_core::check_functions_in_node(n, &mut |f| Ok(f >= FirstNormalObjectId))? {
            return Ok(true);
        }
        nodes_core::expression_tree_walker(n, self)
    }
}

// A scalar count or exact sum on the same snapshot. In particular,
// never assume that order-sensitive aggregates or floating sums repeat.
fn scalar<'m>(mcx: Mcx<'m>, n: Node<'m>) -> PgResult<bool> {
    let Some(s) = n.as_sub_link() else { return Ok(false) };
    let Some(q) = s.subselect.as_query() else { return Ok(false) };
    if s.subLinkType != SubLinkType::EXPR_SUBLINK || s.testexpr.is_some() || !q.hasAggs
        || q.hasSubLinks || q.limitCount.is_some() || !q.sortClause.is_nil()
        || q.targetList.len() != 1
    {
        return Ok(false);
    }
    let Some(a) = q.targetList.nth(0).as_target_entry().and_then(|t| t.expr.as_aggref())
    else { return Ok(false) };
    let Some(join) = q.jointree else { return Ok(false) };
    let Some(filter) = join.quals else { return Ok(false) };
    if nodes_core::NodeWalker::visit(&mut Qual, filter)? { return Ok(false); }
    for item in join.fromlist.iter() {
        if nodes_core::NodeWalker::visit(&mut Qual, item)? { return Ok(false); }
    }
    Ok(matches!(a.aggfnoid, 2107..=2109 | 2114 | 2147 | 2803)
        && matches!(a.aggtype, INT8OID | NUMERICOID) && a.agglevelsup == 0
        && a.aggorder.is_nil() && a.aggdistinct.is_nil() && a.aggfilter.is_none()
        && a.args.iter().all(|n| n.as_target_entry().is_some_and(|t| t.expr.as_var().is_some()))
        && vars::contain_vars_of_level(filter, 1)? && plain(mcx, q)?)
}

struct Sources<'m> {
    mcx: Mcx<'m>,
    count: usize,
}

impl<'m> nodes_core::NodeWalker<'m> for Sources<'m> {
    fn visit(&mut self, n: Node<'m>) -> PgResult<bool> {
        match n.node_tag() {
            NodeTag::T_SubLink => {
                if !scalar(self.mcx, n)? { return Ok(true); }
                self.count += 1;
                return Ok(false);
            }
            NodeTag::T_Const | NodeTag::T_RelabelType | NodeTag::T_CoalesceExpr
            | NodeTag::T_FuncExpr | NodeTag::T_OpExpr => {}
            _ => return Ok(true),
        }
        if nodes_core::check_functions_in_node(n, &mut |f| Ok(f >= FirstNormalObjectId))? {
            return Ok(true);
        }
        nodes_core::expression_tree_walker(n, self)
    }
}

fn column<'m>(mcx: Mcx<'m>, n: Node<'m>, number: i16) -> PgResult<Node<'m>> {
    let (ty, tm) = costsize::expr_type_typmod(n);
    Node::mk_var(mcx, 1, number, ty, tm, crate::pathkeys::expr_collation(n), 0)
}

struct Reuse<'a, 'm> {
    mcx: Mcx<'m>,
    previous: &'a [Node<'m>],
    hits: usize,
    refused: bool,
}

impl<'m> Reuse<'_, 'm> {
    fn replace(&mut self, n: Node<'m>) -> PgResult<Option<Node<'m>>> {
        if self.refused { return Ok(None); }
        if nodes_core::check_functions_in_node(n, &mut |f| Ok(f >= FirstNormalObjectId))? {
            self.refused = true;
            return Ok(None);
        }
        if matches!(n.node_tag(), NodeTag::T_SubLink | NodeTag::T_OpExpr | NodeTag::T_CoalesceExpr) {
            for other in self.previous {
                let t = other.as_target_entry().expect("target entry");
                if !t.resjunk && t.ressortgroupref == 0 && types_nodes::equal(n, t.expr) {
                    let mut src = Sources { mcx: self.mcx, count: 0 };
                    if !nodes_core::NodeWalker::visit(&mut src, n)? && src.count > 0 {
                        self.hits += src.count;
                        return column(self.mcx, n, t.resno).map(Some);
                    }
                }
            }
        }
        match n.node_tag() {
            NodeTag::T_Const | NodeTag::T_RelabelType | NodeTag::T_CoalesceExpr
            | NodeTag::T_FuncExpr | NodeTag::T_OpExpr | NodeTag::T_CaseExpr
            | NodeTag::T_CaseWhen | NodeTag::T_NullTest | NodeTag::T_BoolExpr => {
                nodes_core::expression_tree_mutator(self.mcx, n, &mut |c| self.replace(c))
            }
            _ => {
                self.refused = true;
                Ok(None)
            }
        }
    }
}

pub(super) fn page<'m>(mcx: Mcx<'m>, q: &Query<'m>) -> PgResult<Option<&'m mut Query<'m>>> {
    if !q.hasSubLinks || q.hasAggs || q.limitCount.is_none() || q.sortClause.is_nil()
        || q.limitOption != LimitOption::LIMIT_OPTION_COUNT || !(3..=128).contains(&q.targetList.len())
    {
        return Ok(None);
    }
    let entries = q.targetList.as_slice();
    let Some(at) = entries.iter().rposition(|n| n.as_target_entry().is_some_and(|t| !t.resjunk))
    else { return Ok(None) };
    let last = entries[at].as_target_entry().expect("target entry");
    if last.ressortgroupref != 0 || !rewrite_manip::checkExprHasSubLink(last.expr)? {
        return Ok(None);
    }
    let mut reuse = Reuse { mcx, previous: &entries[..at], hits: 0, refused: false };
    let Some(expr) = reuse.replace(last.expr)? else { return Ok(None) };
    if reuse.refused || reuse.hits < 2 || clauses::contain_mutable_functions(last.expr)?
        || !plain(mcx, q)?
    {
        return Ok(None);
    }
    let mut inner = rewrite_manip::flat_copy_query(mcx, q)?;
    let mut outer = rewrite_manip::flat_copy_query(mcx, q)?;
    let mut names = NodeList::nil();
    inner.targetList = NodeList::nil();
    outer.targetList = NodeList::nil();
    for (i, n) in entries.iter().enumerate() {
        let t = n.as_target_entry().expect("target entry");
        if t.resno != i as i16 + 1 || (t.resjunk && (i < at || t.ressortgroupref == 0)) {
            return Ok(None);
        }
        // A computed sort key stays below the limit. The outer sort
        // sees its stored value with the original type and collation.
        if t.resjunk && t.expr.as_var().is_none()
            && (t.expr.as_case_expr().is_none() || nodes_core::NodeWalker::visit(&mut Qual, t.expr)?
                || clauses::contain_mutable_functions(t.expr)?)
        {
            return Ok(None);
        }
        let value = if i == at {
            expr
        } else {
            // Expose any hidden order key through the inner level only.
            let resno = inner.targetList.len() as i16 + 1;
            let source = Node::mk(mcx, TargetEntry { resno, resjunk: false, ..*t })?;
            inner.targetList.lappend(mcx, source)?;
            names.lappend(mcx, Node::mk_string(mcx, t.resname.unwrap_or("?column?"))?)?;
            column(mcx, t.expr, resno)?
        };
        outer.targetList.lappend(mcx, Node::mk(mcx, TargetEntry { expr: value, ..*t })?)?;
    }
    let input = Node::mk(mcx, inner)?;
    if clauses::contain_volatile_functions(input)? { return Ok(None); }
    let alias = mcx::alloc_leak_in(mcx, Alias { aliasname: Some("projected_page"), colnames: names })?;
    let rte = Node::mk(mcx, RangeTblEntry {
        rtekind: RTEKind::RTE_SUBQUERY, subquery: input.as_query(),
        eref: Some(alias), inFromCl: true, ..Default::default()
    })?;
    outer.rtable = NodeList::make1(mcx, rte)?;
    outer.rteperminfos = NodeList::nil();
    outer.jointree = Some(mcx::alloc_leak_in(mcx, FromExpr {
        fromlist: NodeList::make1(mcx, Node::mk_range_tbl_ref(mcx, 1)?)?, quals: None
    })?);
    outer.hasSubLinks = false;
    outer.limitCount = None;
    let copy = copyfuncs::copy_query(mcx, &outer)?;
    Ok(Some(mcx::leak_in(mcx::alloc_in(mcx, copy)?)))
}
