//! Read a projected scalar aggregate again from the same row. A page
//! often ends with a ratio guarded by the count it already returns.
//! Keep both the original expression and its place in the evaluation
//! order. Only its later, identical occurrences become column reads.
use mcx::Mcx;
use types_core::catalog::{FirstNormalObjectId, INT4OID, INT8OID, NUMERICOID};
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
fn scalar<'m>(mcx: Mcx<'m>, n: Node<'m>, row_inputs: bool) -> PgResult<bool> {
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
        && a.args.iter().all(|n| n.as_target_entry().is_some_and(|t| {
            t.expr.as_var().is_some() || (row_inputs && a.aggfnoid == 2147 && t.expr.as_const().is_some())
        }))
        && vars::contain_vars_of_level(filter, 1)? && plain(mcx, q)?)
}

struct Sources<'m> {
    mcx: Mcx<'m>,
    count: usize,
    row_inputs: bool,
}

impl<'m> nodes_core::NodeWalker<'m> for Sources<'m> {
    fn visit(&mut self, n: Node<'m>) -> PgResult<bool> {
        match n.node_tag() {
            NodeTag::T_SubLink => {
                if !scalar(self.mcx, n, self.row_inputs)? { return Ok(true); }
                self.count += 1;
                return Ok(false);
            }
            NodeTag::T_Const | NodeTag::T_RelabelType | NodeTag::T_CoalesceExpr
            | NodeTag::T_FuncExpr | NodeTag::T_OpExpr => {}
            NodeTag::T_Var | NodeTag::T_NullTest | NodeTag::T_CaseExpr if self.row_inputs => {}
            _ => return Ok(true),
        }
        if nodes_core::check_functions_in_node(n, &mut |f| Ok(f >= FirstNormalObjectId))? {
            return Ok(true);
        }
        nodes_core::expression_tree_walker(n, self)
    }
}

// The comparison necessarily evaluates the column before its else arm.
// Preserving the existing projection can then save a second correlated
// execution. Refuse optional reads, even if a matching Var occurs twice.
fn repeated_input(expr: Node<'_>, varno: i32) -> Option<i16> {
    let case = expr.as_case_expr()?;
    if case.arg.is_some() || case.args.len() != 1 { return None; }
    let arm = case.args.nth(0).as_case_when()?;
    let result = arm.result?.as_const()?;
    let fallback = case.defresult?;
    let v = fallback.as_var()?;
    let test = arm.expr?;
    let op = test.as_op_expr()?;
    if v.varno != varno || v.varattno <= 0 || v.varlevelsup != 0 || !v.varnullingrels.is_empty()
        || test.node_tag() != NodeTag::T_OpExpr || op.args.len() != 2 || op.opretset
        || !matches!((v.vartype, op.opno),
            (INT4OID, 96 | 97 | 518 | 521 | 523 | 525) | (INT8OID, 410..=415))
        || !types_nodes::equal(fallback, op.args.nth(0))
        || result.consttype != v.vartype
    {
        return None;
    }
    let bound = op.args.nth(1).as_const()?;
    (!bound.constisnull && bound.consttype == v.vartype).then_some(v.varattno)
}

// Before folding, a small limit literal still has its int4-to-int8 cast.
// Leave parameter validation and evaluation in the original Limit node.
pub(super) fn page_limit(n: Node<'_>) -> bool {
    if let Some(p) = n.as_param() {
        return p.paramtype == INT8OID
            && p.paramkind == types_nodes::primnodes::ParamKind::PARAM_EXTERN;
    }
    if let Some(c) = n.as_const() {
        return c.consttype == INT8OID && !c.constisnull && c.constvalue.as_i64() >= 0;
    }
    n.as_func_expr().is_some_and(|f| {
        f.funcid == 481 && f.funcresulttype == INT8OID && !f.funcretset && f.args.len() == 1
            && f.args.nth(0).as_const().is_some_and(|c| {
                c.consttype == INT4OID && !c.constisnull && c.constvalue.as_i32() >= 0
            })
    })
}

pub(super) fn case_reuses_scalar<'m>(
    mcx: Mcx<'m>, outer: &Query<'m>, varno: i32, sub: &Query<'m>,
) -> PgResult<bool> {
    if !sub.hasSubLinks || outer.commandType != CmdType::CMD_SELECT
        || outer.hasAggs || outer.hasWindowFuncs || outer.hasTargetSRFs || outer.hasModifyingCTE
        || outer.hasForUpdate || outer.hasRowSecurity || !outer.rowMarks.is_nil()
        || outer.setOperations.is_some() || outer.havingQual.is_some() || !outer.groupClause.is_nil()
        || !outer.groupingSets.is_nil() || !outer.distinctClause.is_nil() || !outer.sortClause.is_nil()
        || outer.limitOffset.is_some() || outer.limitOption != LimitOption::LIMIT_OPTION_COUNT
        || !outer.limitCount.is_some_and(page_limit)
    {
        return Ok(false);
    }
    let Some(tree) = outer.jointree else { return Ok(false) };
    if tree.quals.is_some() || tree.fromlist.len() != 1
        || !tree.fromlist.nth(0).as_range_tbl_ref().is_some_and(|r| r.rtindex == varno)
    {
        return Ok(false);
    }
    let mut input = None;
    for n in outer.targetList.iter() {
        let t = n.as_target_entry().expect("target entry");
        if t.resjunk { return Ok(false); }
        if t.expr.as_var().is_some() { continue; }
        if input.is_some() { return Ok(false); }
        input = repeated_input(t.expr, varno);
        if input.is_none() { return Ok(false); }
    }
    let Some(attr) = input else { return Ok(false) };
    // A subquery scan must not make a skipped expression observable.
    let mut source = None;
    for n in sub.targetList.iter() {
        let t = n.as_target_entry().expect("target entry");
        if t.resno == attr && !t.resjunk {
            source = Some(t.expr);
        } else if t.expr.as_var().is_none() && t.expr.as_const().is_none() {
            return Ok(false);
        }
    }
    let Some(expr) = source else { return Ok(false) };
    let mut src = Sources { mcx, count: 0, row_inputs: true };
    if nodes_core::NodeWalker::visit(&mut src, expr)? || src.count == 0
        || clauses::contain_mutable_functions(expr)? || !plain(mcx, sub)?
    {
        return Ok(false);
    }
    let Some(join) = sub.jointree else { return Ok(false) };
    for item in join.fromlist.iter().chain(join.quals) {
        if nodes_core::NodeWalker::visit(&mut Qual, item)? || clauses::contain_volatile_functions(item)? {
            return Ok(false);
        }
    }
    Ok(true)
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
                    let mut src = Sources { mcx: self.mcx, count: 0, row_inputs: false };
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
