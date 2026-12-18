//! A cheap projection below the original sort can raise on rows outside
//! the page. Preserve such evaluations on the same input, before sorting,
//! only if every remaining lookup preserves at least one copy of each row.
use types_core::{BTREE_AM_OID, INT4OID};
use types_error::PgResult;
use types_nodes::parsenodes::RTEKind;
use types_nodes::primnodes::{Param, ParamKind, SubLinkType, Var};
use types_nodes::{JoinExpr, JoinType, Node, NodeTag};
use types_pathnodes::{PathId, PathNode, PathTarget, PtId};

use crate::relnode::{relids_is_subset, relids_num_members};
use crate::run::PlannerRun;

fn projected(run: &PlannerRun<'_>, target: &PathTarget<'_>, x: Node<'_>) -> bool {
    target.exprs.iter().any(|&id| types_nodes::equal(*run.root.expr_node(id), x))
}

// A strict equality between two ordinary, non-null-extended int4 columns.
fn key(j: &JoinExpr<'_>, dimension: i32) -> Option<(i16, i32, i16)> {
    let quals = j.quals?.as_list()?;
    if quals.len() != 1 { return None }
    let op = quals.nth(0).as_op_expr()?;
    if op.opno != 96 || op.args.len() != 2 { return None }
    let (mut a, mut b) = (op.args.nth(0).as_var()?, op.args.nth(1).as_var()?);
    if b.varno == dimension { core::mem::swap(&mut a, &mut b); }
    if a.varno != dimension || b.varno == dimension || [a, b].iter().any(|v| {
        v.varlevelsup != 0 || v.varattno <= 0 || v.vartype != INT4OID || !v.varnullingrels.is_empty()
    }) {
        return None;
    }
    Some((a.varattno, b.varno, b.varattno))
}

// A later LEFT lookup of the same table on the same complete unique key
// as an INNER match cannot be null-extended. Neither join is removed:
// only the copy of the expression used to check for errors is rebound.
fn same_lookup(run: &PlannerRun<'_>, mut item: Node<'_>, outer: i32, v: &Var<'_>) -> bool {
    let Some(right) = run.root.simple_rel_array.get(v.varno as usize).copied().flatten() else { return false };
    let rel = run.root.rel(right);
    if !rel.baserestrictinfo.is_empty() || rel.joininfo.len() != 1 || v.varnullingrels.num_members() != 1 {
        return false;
    }
    let plain = |r: i32| {
        let t = run.rte(r as usize);
        t.rtekind == RTEKind::RTE_RELATION && t.relkind == b'r' && !t.inh
            && !t.security_barrier && t.securityQuals.is_nil() && t.tablesample.is_none()
            && t.perminfoindex > 0
    };
    if !plain(v.varno) || !plain(outer) || run.rte(v.varno as usize).relid != run.rte(outer as usize).relid {
        return false;
    }
    let mut lookup = None;
    while let Some(j) = item.as_join_expr() {
        if j.jointype == JoinType::JOIN_INNER {
            let Some((att, fk, column)) = lookup else { return false };
            return key(j, outer) == Some((att, fk, column)) && rel.indexlist.iter().any(|i| {
                i.unique && i.immediate && !i.hypothetical && i.indpred.is_empty()
                    && i.relam == BTREE_AM_OID && i.nkeycolumns == 1
                    && i.indexkeys.first() == Some(&i32::from(att))
                    && i.opfamily.first() == Some(&1976) // integer_ops
            });
        }
        if j.rarg.as_range_tbl_ref().is_some_and(|r| r.rtindex == v.varno)
            && v.varnullingrels.is_member(j.rtindex)
        {
            lookup = key(j, v.varno);
        }
        item = j.larg;
    }
    false
}

// A dummy relation is a leaf Result gated by a list containing false.
// It returns NULL to a scalar InitPlan without reading any relation.
fn empty_result(node: Node<'_>) -> bool {
    let Some(r) = node.as_result() else { return false };
    let Some(gate) = r.resconstantqual.and_then(|n| n.as_list()) else { return false };
    let p = &r.plan;
    gate.len() == 1 && gate.nth(0).as_const().is_some_and(|c| {
        c.consttype == types_core::BOOLOID && !c.constisnull && !c.constvalue.as_bool()
    }) && p.lefttree.is_none() && p.righttree.is_none() && p.initPlan.is_nil()
        && p.qual.is_nil() && p.targetlist.len() == 1
        && p.targetlist.nth(0).as_target_entry().is_some_and(|t| t.expr.as_var().is_some() || t.expr.as_const().is_some())
}

// An InitPlan parameter may hide a volatile action even in a cast of
// a plain integer. Admit only an independent, quiet scalar producer.
fn input_param(run: &PlannerRun<'_>, p: &Param) -> bool {
    if p.paramkind == ParamKind::PARAM_EXTERN { return true }
    if p.paramkind != ParamKind::PARAM_EXEC { return false }
    run.root.init_plans.iter().filter_map(|&id| run.root.expr_node(id).as_sub_plan()).any(|sp| {
        sp.subLinkType == SubLinkType::EXPR_SUBLINK && sp.testexpr.is_none()
            && sp.args.is_nil() && sp.parParam.is_nil() && sp.setParam.iter().any(|i| i == p.paramid)
            && (1..=run.glob.subplans.len()).contains(&(sp.plan_id as usize))
            && run.glob.subplans.nth(sp.plan_id as usize - 1).is_some_and(|plan| {
                empty_result(plan) || matches!(crate::createplan::initplan_plan_quiet(plan, true, &|_| false), Ok(true))
            })
    })
}

struct Check<'a, 'm> {
    run: &'a PlannerRun<'m>,
    top: Node<'m>,
    target: PtId,
    outer: i32,
    required: mcx::PgVec<'m, Node<'m>>,
    failed: bool,
}

impl<'m> Check<'_, 'm> {
    fn rewrite(&mut self, n: Node<'m>) -> PgResult<Option<Node<'m>>> {
        use types_core::catalog::FirstNormalObjectId;
        if self.failed {
            return Ok(None);
        }
        match n.node_tag() {
            NodeTag::T_Var => {
                let v = n.as_var().unwrap();
                if v.varlevelsup == 0 && v.varattno > 0 && v.vartype < FirstNormalObjectId {
                    if projected(self.run, self.run.root.pathtarget(self.target), n) {
                        return Ok(None);
                    }
                    if same_lookup(self.run, self.top, self.outer, v) {
                        let replacement = Node::mk(self.run.mcx, Var {
                            varno: self.outer, varnosyn: self.outer as u32, varattno: v.varattno,
                            varattnosyn: v.varattno, vartype: v.vartype, vartypmod: v.vartypmod,
                            varcollid: v.varcollid, ..Default::default()
                        })?;
                        if !self.required.iter().any(|&e| types_nodes::equal(e, replacement)) {
                            self.required.push(replacement);
                        }
                        return Ok(Some(replacement));
                    }
                }
            }
            NodeTag::T_Param if n.as_param().is_some_and(|p| {
                p.paramtype < FirstNormalObjectId && input_param(self.run, p)
            }) => return Ok(None),
            NodeTag::T_Const if n.as_const().unwrap().consttype < FirstNormalObjectId => return Ok(None),
            NodeTag::T_List | NodeTag::T_RelabelType | NodeTag::T_NullTest | NodeTag::T_BooleanTest
            | NodeTag::T_CaseExpr | NodeTag::T_CaseWhen | NodeTag::T_BoolExpr | NodeTag::T_CoalesceExpr
            | NodeTag::T_OpExpr | NodeTag::T_FuncExpr => {
                // Only built-in equality, integer and date arithmetic, substr,
                // timestamp formatting and the scalar JSONB constructors.
                if n.as_op_expr().is_none_or(|o| !o.opretset && (matches!(o.opno, 96 | 98 | 518 | 531)
                    || matches!(o.opfuncid, 154 | 177 | 181 | 1141 | 1142)))
                    && n.as_func_expr().is_none_or(|f| matches!(f.funcid, 877 | 936 | 1770 | 2049 | 3271 | 3273)
                        && !f.funcretset)
                {
                    return nodes_core::expression_tree_mutator(self.run.mcx, n, &mut |c| self.rewrite(c));
                }
            }
            _ => {}
        }
        self.failed = true;
        Ok(None)
    }
}

fn append<'m>(run: &mut PlannerRun<'m>, target: &mut PathTarget<'m>, x: Node<'m>) -> PgResult<()> {
    let id = run.intern_expr(x);
    target.exprs.push(id);
    if !target.sortgrouprefs.is_empty() { target.sortgrouprefs.push(0); }
    target.width = target.width.saturating_add(crate::costsize::get_expr_width(run, id)?);
    Ok(())
}

pub(in crate::allpaths) fn preserve<'m>(run: &mut PlannerRun<'m>, path: PathId) -> PgResult<Option<PathId>> {
    let q = run.parse();
    if q.hasAggs || q.hasWindowFuncs || !q.groupClause.is_nil() || !q.distinctClause.is_nil()
        || q.limitCount.is_none()
    {
        return Ok(None);
    }
    let Some(jt) = q.jointree else { return Ok(None) };
    let PathNode::NestPath(nest) = run.root.path(path) else { return Ok(None) };
    let outer = nest.jpath.outerjoinpath.unwrap();
    let scan = run.root.path(outer).base();
    let outer_no = run.root.rel(scan.parent).relid as i32;
    let target = nest.jpath.path.pathtarget_id.unwrap();
    let parent = nest.jpath.path.parent;
    if outer_no <= 0 || jt.fromlist.len() != 1 || relids_num_members(&run.root.rel(parent).relids) != 2 {
        return Ok(None);
    }
    let top = jt.fromlist.nth(0);
    let mut extra = mcx::PgVec::new_in(run.mcx);
    let mut required = mcx::PgVec::new_in(run.mcx);
    for entry in run.processed_tlist() {
        let te = entry.as_target_entry().unwrap();
        let x = te.expr;
        if super::text_projection(run, x)
            || (crate::decorrelate::eager_safe(x)? && !clauses::contain_exec_params(x)?)
        {
            continue;
        }
        // make_sort_input_target already postpones expensive columns.
        let cost = crate::costsize::cost_qual_eval_node(Some(&mut *run), x)?;
        if te.ressortgroupref == 0 && cost.per_tuple > 10.0 * crate::gucs::cpu_operator_cost() {
            continue;
        }
        let mut check = Check { run, top, target, outer: outer_no, required, failed: false };
        let expr = check.rewrite(x)?.unwrap_or(x);
        if check.failed { return Ok(None) }
        required = check.required;
        extra.push(expr);
    }
    if extra.is_empty() { return Ok(Some(path)) }

    if let Some(quals) = jt.quals {
        let used = crate::initsplan::pull_varnos_relids(run, quals)?;
        if !relids_is_subset(&used, &run.root.rel(parent).relids) { return Ok(None) }
    }
    let mut item = top;
    while let Some(j) = item.as_join_expr() {
        if j.jointype != JoinType::JOIN_LEFT { break }
        if j.rarg.as_range_tbl_ref().is_none() { return Ok(None) }
        item = j.larg;
    }
    let Some(j) = item.as_join_expr() else { return Ok(None) };
    if j.jointype != JoinType::JOIN_INNER || j.larg.as_range_tbl_ref().is_none()
        || j.rarg.as_range_tbl_ref().is_none()
    {
        return Ok(None);
    }
    let PathNode::NestPath(n) = run.root.path(path) else { unreachable!() };
    let mut copy = n.clone();
    if !required.is_empty() {
        let PathNode::Path(p) = run.root.path(outer) else { return Ok(None) };
        if p.pathtype != crate::pathnode::tag16(NodeTag::T_SeqScan) { return Ok(None) }
        let mut p = p.clone();
        let mut pt = run.root.pathtarget(p.pathtarget_id.unwrap()).clone();
        for &x in &required {
            if !projected(run, &pt, x) { append(run, &mut pt, x)?; }
        }
        p.pathtarget_id = Some(run.root.alloc_pathtarget(pt));
        copy.jpath.outerjoinpath = Some(run.root.alloc_path(PathNode::Path(p)));
    }
    let mut pt = run.root.pathtarget(target).clone();
    for &x in &extra { append(run, &mut pt, x)?; }
    copy.jpath.path.pathtarget_id = Some(run.root.alloc_pathtarget(pt));
    Ok(Some(run.root.alloc_path(PathNode::NestPath(copy))))
}
