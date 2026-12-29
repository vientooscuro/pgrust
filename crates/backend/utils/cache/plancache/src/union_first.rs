//! Which of two plans of a statement reads a recursion without an end first. PostgreSQL's own plan may find a joined table
//! empty before it reads such a recursion, or stop at its rows; a plan taken in its place (ladder.rs) that reads the
//! recursion whole first never comes back. Only a recursion whose term reads no table is weighed (`open`): one that walks
//! a table's rows ends with them, but where the rows form a cycle, and a statement over it is worth more than its refusal.
use core::cell::{Cell, RefCell};

use types_error::{PgError, PgResult};
use types_nodes::plannodes::{Plan, RecursiveUnion};
use types_nodes::primnodes::{INNER_VAR, OUTER_VAR};
use types_nodes::{JoinType, Node, NodeTag, PlannedStmt};

const AGG_SORTED: u32 = 1;

/// `stmt` reads an `open` recursion before a table that may end the read.
pub(crate) fn reads_first(stmt: &PlannedStmt<'_>) -> PgResult<bool> {
    any_open(stmt, |w, top| w.first(top, false))
}

/// `stmt` reads an `open` recursion to its end whatever its tables hold: no other plan of it waits longer.
pub(crate) fn never_ends(stmt: &PlannedStmt<'_>) -> PgResult<bool> {
    any_open(stmt, |w, top| w.drained(top, true))
}

fn any_open<'p>(stmt: &PlannedStmt<'p>, ask: impl Fn(&Walk<'_, 'p>, Node<'p>) -> bool) -> PgResult<bool> {
    let mut read = None;
    for (i, u) in stmt.subplans.iter().enumerate().filter_map(|(i, r)| Some((i, r?.as_recursive_union()?))) {
        let read: &Vec<bool> = read.get_or_insert_with(|| scanned(stmt));
        let w = Walk { stmt, id: i as i32 + 1, seen: read.iter().map(|_| Default::default()).collect(), broke: Default::default() };
        let yes = w.open(u, read) && stmt.planTree.is_some_and(|t| ask(&w, t));
        w.broke.into_inner().map_or(Ok(()), Err)?;
        if yes {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Which subplans are CTEs some CteScan of the statement reads.
fn scanned(stmt: &PlannedStmt<'_>) -> Vec<bool> {
    let mut read = vec![false; stmt.subplans.iter().count()];
    let mut left: Vec<Node<'_>> = stmt.planTree.into_iter().chain(stmt.subplans.iter().flatten()).collect();
    while let Some(n) = left.pop() {
        if let Some(r) = n.as_cte_scan().and_then(|c| read.get_mut((c.ctePlanId as usize).wrapping_sub(1))) {
            *r = true;
        }
        left.extend(kids(n));
    }
    read
}

/// What a walk asks of a CTE's plan.
#[derive(Clone, Copy)]
enum Ask {
    Holds,
    Table,
    Whole,
    First,
    FirstStopped,
    Drained,
    DrainedWhole,
}

struct Walk<'a, 'p> {
    stmt: &'a PlannedStmt<'p>,
    /// The recursion's place among the statement's subplans, from 1 (`CteScan.ctePlanId`).
    id: i32,
    /// Each subplan's answer by `Ask`, found once: CTEs that read each other twice would double the walk at each.
    seen: Vec<[Cell<Option<bool>>; 7]>,
    /// A cancel or a stack too deep, met inside a walk: every question answers no from there on.
    broke: RefCell<Option<Box<PgError>>>,
}

fn kids<'p>(n: Node<'p>) -> impl Iterator<Item = Node<'p>> {
    let list = n.as_append().map(|a| &a.appendplans).or_else(|| n.as_merge_append().map(|a| &a.mergeplans));
    let p = n.as_plan();
    list.into_iter()
        .flat_map(|l| l.iter())
        .chain(n.as_subquery_scan().and_then(|s| s.subplan))
        .chain(p.and_then(|p| p.lefttree))
        .chain(p.and_then(|p| p.righttree))
}

impl<'p> Walk<'_, 'p> {
    /// Another CTE's plan, read by CteScan `n`. A CTE names the ones before it alone, so the walk ends.
    fn cte(&self, n: Node<'p>) -> Option<Node<'p>> {
        let id = n.as_cte_scan()?.ctePlanId;
        (id != self.id && id > 0).then(|| self.stmt.subplans.iter().nth(id as usize - 1)).flatten().flatten().filter(|r| r.as_recursive_union().is_none())
    }

    /// `f` of the plan of the other CTE that `n` reads, `ask`'s one answer for it.
    fn of_cte(&self, n: Node<'p>, ask: Ask, f: impl FnOnce(Node<'p>) -> bool) -> bool {
        let Some(root) = self.cte(n) else { return false };
        let seen = &self.seen[n.as_cte_scan().map_or(0, |c| c.ctePlanId as usize - 1)][ask as usize];
        seen.get().unwrap_or_else(|| {
            let is = f(root);
            seen.set(Some(is));
            is
        })
    }

    /// Asked at every step of a walk.
    fn stopped(&self) -> bool {
        if self.broke.borrow().is_some() {
            return true;
        }
        let interrupts = || if init_small::globals::InterruptPending() { postgres_seams::check_for_interrupts::call() } else { Ok(()) };
        let met = stack_depth_core::check_stack_depth().and_then(|_| interrupts()).err();
        let stopped = met.is_some();
        *self.broke.borrow_mut() = met;
        stopped
    }

    fn holds(&self, n: Node<'p>) -> bool {
        if self.stopped() {
            return false;
        }
        n.as_cte_scan().is_some_and(|c| c.ctePlanId == self.id) || kids(n).any(|k| self.holds(k)) || self.of_cte(n, Ask::Holds, |r| self.holds(r))
    }

    /// Nothing in `u` bounds its rows: its term reads no table, itself or in a SubPlan, and does not count up to a limit.
    fn open(&self, u: &RecursiveUnion<'p>, read: &[bool]) -> bool {
        let per_row = read.iter().enumerate().any(|(i, &r)| !r && i as i32 + 1 != self.id);
        !per_row && !counts_up(u) && u.plan.righttree.is_some_and(|t| !self.reads_table(t))
    }

    fn reads_table(&self, n: Node<'p>) -> bool {
        if self.stopped() {
            return false;
        }
        let table = matches!(
            n.node_tag(),
            NodeTag::T_SeqScan
                | NodeTag::T_SampleScan
                | NodeTag::T_IndexScan
                | NodeTag::T_IndexOnlyScan
                | NodeTag::T_BitmapHeapScan
                | NodeTag::T_TidScan
                | NodeTag::T_TidRangeScan
                | NodeTag::T_ForeignScan
                | NodeTag::T_NamedTuplestoreScan
        );
        table || kids(n).any(|k| self.reads_table(k)) || self.of_cte(n, Ask::Table, |r| self.reads_table(r))
    }

    /// The first pull of `n` reads its input whole.
    fn whole(&self, n: Node<'p>) -> bool {
        if self.stopped() {
            return false;
        }
        match n.node_tag() {
            NodeTag::T_Sort => true,
            NodeTag::T_Agg if n.as_agg().is_some_and(|a| a.aggstrategy != AGG_SORTED) => true,
            NodeTag::T_Agg
            | NodeTag::T_Group
            | NodeTag::T_Unique
            | NodeTag::T_Result
            | NodeTag::T_Limit
            | NodeTag::T_SubqueryScan
            | NodeTag::T_IncrementalSort
            | NodeTag::T_WindowAgg
            | NodeTag::T_Material
            | NodeTag::T_CteScan => kids(n).any(|k| self.whole(k)) || self.of_cte(n, Ask::Whole, |r| self.whole(r)),
            _ => false,
        }
    }

    /// `n` surely reads the recursion to its end once a row of it is asked for; `all`: every row will be.
    fn drained(&self, n: Node<'p>, all: bool) -> bool {
        if n.as_cte_scan().is_some_and(|c| c.ctePlanId == self.id) {
            return all;
        }
        let Some(p) = n.as_plan().filter(|_| self.holds(n)) else { return false };
        let one = |c: Option<Node<'p>>, all| c.is_some_and(|c| self.drained(c, all));
        if let Some(j) = n.as_hash_join() {
            let jt = j.join.jointype;
            let fills_inner = matches!(jt, JoinType::JOIN_RIGHT | JoinType::JOIN_FULL | JoinType::JOIN_RIGHT_ANTI);
            let fills_outer = matches!(jt, JoinType::JOIN_LEFT | JoinType::JOIN_ANTI | JoinType::JOIN_FULL);
            // the build comes first, or after one row of the outer, which may hold none
            let outer_row = !fills_inner && (fills_outer || startup(p.lefttree) < total(p.righttree));
            // one question of the outer: a chain of joins would double two (what a row drains, every row does)
            let outer = if fills_outer { one(p.lefttree, all) } else { outer_row && one(p.lefttree, false) };
            return outer || !outer_row && one(p.righttree, true);
        }
        if let Some(j) = n.as_merge_join() {
            let fills_outer = matches!(j.join.jointype, JoinType::JOIN_LEFT | JoinType::JOIN_ANTI | JoinType::JOIN_FULL);
            return one(p.lefttree, all && fills_outer);
        }
        match n.node_tag() {
            NodeTag::T_NestLoop | NodeTag::T_SetOp => one(p.lefttree, all),
            NodeTag::T_Sort | NodeTag::T_Hash => one(p.lefttree, true),
            NodeTag::T_Agg if n.as_agg().is_some_and(|a| a.aggstrategy != AGG_SORTED) => one(p.lefttree, true),
            // a LIMIT may ask for no row, and a gate or a run condition may end the read
            NodeTag::T_Limit | NodeTag::T_BitmapAnd | NodeTag::T_BitmapOr => false,
            NodeTag::T_Result if n.as_result().is_some_and(|r| r.resconstantqual.is_some()) => false,
            NodeTag::T_WindowAgg => one(p.lefttree, false),
            NodeTag::T_Agg
            | NodeTag::T_Group
            | NodeTag::T_Unique
            | NodeTag::T_Result
            | NodeTag::T_Material
            | NodeTag::T_IncrementalSort
            | NodeTag::T_ProjectSet
            | NodeTag::T_LockRows
            | NodeTag::T_SubqueryScan
            | NodeTag::T_CteScan => {
                let ask = if all { Ask::DrainedWhole } else { Ask::Drained };
                kids(n).any(|k| self.drained(k, all)) || self.of_cte(n, ask, |r| self.drained(r, all))
            }
            NodeTag::T_Append => kids(n).any(|k| all && self.drained(k, true)),
            NodeTag::T_MergeAppend => kids(n).any(|k| self.drained(k, all)),
            _ => false,
        }
    }

    /// `n` reads the recursion before a join input whose rows, or lack of them, may end the read; `stop`: a join above may.
    fn first(&self, n: Node<'p>, stop: bool) -> bool {
        let Some(p) = n.as_plan().filter(|_| self.holds(n)) else { return false };
        let held = |c: Option<Node<'p>>| c.filter(|&c| self.holds(c));
        if let Some(j) = n.as_hash_join() {
            let jt = j.join.jointype;
            // an empty table ends the join before the rest of the outer is read
            let ends = matches!(jt, JoinType::JOIN_INNER | JoinType::JOIN_SEMI | JoinType::JOIN_RIGHT | JoinType::JOIN_RIGHT_SEMI | JoinType::JOIN_RIGHT_ANTI);
            let drains = matches!(jt, JoinType::JOIN_RIGHT | JoinType::JOIN_FULL | JoinType::JOIN_RIGHT_SEMI | JoinType::JOIN_RIGHT_ANTI);
            let outer = held(p.lefttree).is_some_and(|o| (stop || ends) && self.whole(o) || stop && drains || self.first(o, stop || ends));
            let built = held(p.righttree).is_some_and(|h| stop || matches!(jt, JoinType::JOIN_INNER | JoinType::JOIN_SEMI | JoinType::JOIN_RIGHT_SEMI) && !outer_first(jt, p) || self.first(h, false));
            return outer || built;
        }
        if let Some(j) = n.as_merge_join() {
            let jt = j.join.jointype;
            let ends = !matches!(jt, JoinType::JOIN_LEFT | JoinType::JOIN_ANTI | JoinType::JOIN_FULL);
            return stop || held(p.lefttree).is_some_and(|o| ends || self.first(o, stop)) || held(p.righttree).is_some_and(|i| self.first(i, false));
        }
        if let Some(j) = n.as_nest_loop() {
            let ends = matches!(j.join.jointype, JoinType::JOIN_INNER | JoinType::JOIN_SEMI);
            return held(p.lefttree).is_some_and(|o| ends || self.first(o, stop)) || held(p.righttree).is_some_and(|i| stop || self.first(i, false));
        }
        let ask = if stop { Ask::FirstStopped } else { Ask::First };
        kids(n).any(|k| self.first(k, stop)) || self.of_cte(n, ask, |r| self.first(r, stop))
    }
}

/// ExecHashJoin fetches the outer's first row before it builds.
fn outer_first(jt: JoinType, p: &Plan<'_>) -> bool {
    jt != JoinType::JOIN_RIGHT_SEMI && startup(p.lefttree) < total(p.righttree)
}

fn startup(n: Option<Node<'_>>) -> f64 {
    n.and_then(|n| n.as_plan()).map_or(0.0, |p| p.startup_cost)
}

fn total(n: Option<Node<'_>>) -> f64 {
    n.and_then(|n| n.as_plan()).map_or(0.0, |p| p.total_cost)
}

/// The seed is one row that gives some column a constant; the term, a scan of the work table alone, gives the column its
/// own value plus a positive constant where it is below another. One row a generation, and few of them.
fn counts_up(u: &RecursiveUnion<'_>) -> bool {
    const INT4: [u32; 5] = [177, 66, 149, 147, 150]; // int4pl, int4lt, int4le, int4gt, int4ge
    const INT8: [u32; 5] = [463, 469, 471, 470, 472];
    const FAR: i64 = 1 << 20;
    let ws = u.plan.righttree.and_then(|t| t.as_work_table_scan()).filter(|ws| ws.wtParam == u.wtParam);
    let seed = u.plan.lefttree.and_then(|s| s.as_result()).filter(|r| r.plan.lefttree.is_none());
    let (Some(ws), Some(seed)) = (ws, seed) else { return false };
    fn args(e: Node<'_>) -> Option<(u32, Node<'_>, Node<'_>)> {
        let o = e.as_op_expr()?;
        (o.args.len() == 2).then(|| (o.opfuncid, o.args.nth(0), o.args.nth(1)))
    }
    let lit = |e: Node<'_>| {
        let c = e.as_const().filter(|c| c.constbyval && !c.constisnull)?;
        match c.constlen {
            4 => Some(c.constvalue.as_i32() as i64),
            8 => Some(c.constvalue.as_i64()),
            _ => None,
        }
    };
    ws.scan.plan.targetlist.iter().filter_map(|t| t.as_target_entry()).any(|t| {
        let own = |e: Node<'_>| e.as_var().is_some_and(|v| v.varattno == t.resno && v.varlevelsup == 0 && v.varno != OUTER_VAR && v.varno != INNER_VAR);
        let Some((f, a, b)) = args(t.expr) else { return false };
        let Some([_, lt, le, gt, ge]) = [INT4, INT8].into_iter().find(|ops| ops[0] == f) else { return false };
        let step = if own(a) { lit(b) } else if own(b) { lit(a) } else { None };
        let start = seed.plan.targetlist.iter().filter_map(|x| x.as_target_entry()).find(|x| x.resno == t.resno).and_then(|x| lit(x.expr));
        let bound = ws.scan.plan.qual.iter().filter_map(args).find_map(|(f, a, b)| match f {
            f if f == lt || f == le => own(a).then(|| lit(b)).flatten(),
            f if f == gt || f == ge => own(b).then(|| lit(a)).flatten(),
            _ => None,
        });
        step.is_some_and(|s| s > 0) && [start, bound].into_iter().all(|x| x.is_some_and(|x| x.abs() <= FAR))
    })
}

#[cfg(test)]
mod tests {
    use mcx::{Mcx, MemoryContext};
    use types_nodes::list::OptNodeList;
    use types_nodes::plannodes::{CteScan, HashJoin, Join, NestLoop, SeqScan, WorkTableScan};
    use types_nodes::CmdType;

    use super::*;

    fn cte(m: Mcx<'_>, id: i32) -> Node<'_> {
        Node::mk(m, CteScan { ctePlanId: id, ..CteScan::default() }).unwrap()
    }

    fn table(m: Mcx<'_>) -> Node<'_> {
        Node::mk(m, SeqScan::default()).unwrap()
    }

    fn nest<'p>(m: Mcx<'p>, outer: Node<'p>, inner: Node<'p>) -> Node<'p> {
        let plan = Plan { lefttree: Some(outer), righttree: Some(inner), ..Plan::default() };
        Node::mk(m, NestLoop { join: Join { plan, ..Join::default() }, ..NestLoop::default() }).unwrap()
    }

    /// Subplan 1 is a recursion over `term`; subplans 2 to `levels` + 1 each join the one before it to itself.
    fn stmt<'p>(m: Mcx<'p>, term: Node<'p>, levels: i32, top: impl Fn(Node<'p>) -> Node<'p>) -> PlannedStmt<'p> {
        let plan = Plan { lefttree: Some(table(m)), righttree: Some(term), ..Plan::default() };
        let mut subplans = OptNodeList::make1(m, Some(Node::mk(m, RecursiveUnion { plan, ..RecursiveUnion::default() }).unwrap())).unwrap();
        for id in 1..=levels {
            subplans.lappend(m, Some(nest(m, cte(m, id), cte(m, id)))).unwrap();
        }
        PlannedStmt { commandType: CmdType::CMD_SELECT, planTree: Some(top(cte(m, levels + 1))), subplans, ..PlannedStmt::default() }
    }

    #[test]
    fn a_recursion_is_read_first_only_where_a_table_may_spare_it() {
        let ctx = MemoryContext::new("union first");
        let m = ctx.mcx();
        let work = || Node::mk(m, WorkTableScan::default()).unwrap();
        let before = |r| nest(m, r, table(m));
        let after = |r| nest(m, table(m), r);
        assert!(reads_first(&stmt(m, work(), 0, before)).unwrap());
        assert!(!reads_first(&stmt(m, work(), 0, after)).unwrap());
        assert!(!reads_first(&stmt(m, work(), 0, |r| r)).unwrap(), "no other table");
        assert!(!reads_first(&stmt(m, nest(m, table(m), work()), 0, before)).unwrap(), "a walk over a table's rows");
        let hashed = |r| {
            let plan = Plan { lefttree: Some(r), righttree: Some(table(m)), ..Plan::default() };
            Node::mk(m, HashJoin { join: Join { plan, ..Join::default() }, ..HashJoin::default() }).unwrap()
        };
        assert!(!reads_first(&stmt(m, work(), 0, hashed)).unwrap(), "the build comes after one row");
        let sorted = |r| hashed(Node::mk(m, types_nodes::plannodes::Sort { plan: Plan { lefttree: Some(r), ..Plan::default() }, ..Default::default() }).unwrap());
        assert!(reads_first(&stmt(m, work(), 0, sorted)).unwrap(), "a sort reads it whole, under no other join");
        // the plan it replaces excuses it only where that one has no end either
        assert!(never_ends(&stmt(m, work(), 0, before)).unwrap(), "every row of an outer is asked for");
        assert!(!never_ends(&stmt(m, work(), 0, after)).unwrap(), "the table may be empty");
        assert!(!never_ends(&stmt(m, work(), 0, |r| nest(m, table(m), sorted(r)))).unwrap(), "the same, over a sort");
        assert!(!never_ends(&stmt(m, work(), 0, hashed)).unwrap(), "an empty build ends the join after one row");
        let limited = |r| Node::mk(m, types_nodes::plannodes::Limit { plan: Plan { lefttree: Some(before(r)), ..Plan::default() }, ..Default::default() }).unwrap();
        assert!(!never_ends(&stmt(m, work(), 0, limited)).unwrap(), "a LIMIT may stop the stream");
    }

    #[test]
    fn ctes_that_read_each_other_twice_are_walked_once() {
        let ctx = MemoryContext::new("union first");
        let m = ctx.mcx();
        let work = || Node::mk(m, WorkTableScan::default()).unwrap();
        let deep = || stmt(m, work(), 100, |r| nest(m, r, table(m)));
        assert!(reads_first(&deep()).unwrap() && never_ends(&deep()).unwrap());
        // each question answered no: 2^100 visits when a CTE is walked at every reference
        let w = |s: &PlannedStmt<'_>| {
            let read = scanned(s);
            let w = Walk { stmt: s, id: 9999, seen: read.iter().map(|_| Default::default()).collect(), broke: Default::default() };
            let top = s.planTree.unwrap();
            assert!(!w.drained(top, true) && !w.holds(top) && !w.reads_table(top) && !w.whole(top) && !w.first(top, true));
        };
        w(&stmt(m, work(), 100, |r| r));
    }

    #[test]
    fn a_chain_of_outer_joins_is_walked_once() {
        let ctx = MemoryContext::new("union first");
        let m = ctx.mcx();
        let work = Node::mk(m, WorkTableScan::default()).unwrap();
        for jointype in [JoinType::JOIN_LEFT, JoinType::JOIN_FULL, JoinType::JOIN_INNER] {
            let left = |outer| {
                let plan = Plan { lefttree: Some(outer), righttree: Some(table(m)), ..Plan::default() };
                Node::mk(m, HashJoin { join: Join { plan, jointype, ..Join::default() }, ..HashJoin::default() }).unwrap()
            };
            let chain = stmt(m, work, 0, |r| (0..100).fold(r, |n, _| left(n)));
            assert_eq!(never_ends(&chain).unwrap(), jointype != JoinType::JOIN_INNER, "{jointype:?}");
            assert!(!reads_first(&chain).unwrap(), "{jointype:?}");
            let limited = Node::mk(m, types_nodes::plannodes::Limit { plan: Plan { lefttree: chain.planTree, ..Plan::default() }, ..Default::default() }).unwrap();
            assert!(!never_ends(&PlannedStmt { planTree: Some(limited), subplans: stmt(m, work, 0, |r| r).subplans, ..PlannedStmt::default() }).unwrap());
        }
    }
}
