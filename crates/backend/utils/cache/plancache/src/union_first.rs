//! Which of two plans of a statement reads a recursion without an end first. PostgreSQL's own plan may find a joined table
//! empty before it reads such a recursion, or stop at its rows; a plan taken in its place (ladder.rs) that reads the
//! recursion whole first never comes back. Only a recursion that surely never ends counts (`never`): a statement over any
//! other is worth more than its refusal.
use core::cell::{Cell, RefCell};

use types_error::{PgError, PgResult};
use types_nodes::plannodes::{Plan, RecursiveUnion};
use types_nodes::primnodes::{INNER_VAR, OUTER_VAR};
use types_nodes::{JoinType, Node, NodeTag, PlannedStmt};

const AGG_SORTED: u32 = 1;

/// `stmt` reads an endless recursion before a table that may end the read.
pub(crate) fn reads_first(stmt: &PlannedStmt<'_>) -> PgResult<bool> {
    any_endless(stmt, |w, top| w.first(top, false))
}

/// `stmt` reads an endless recursion whatever its tables hold: no other plan of it waits longer.
pub(crate) fn never_ends(stmt: &PlannedStmt<'_>) -> PgResult<bool> {
    any_endless(stmt, |w, top| w.drained(top, true))
}

fn any_endless<'p>(stmt: &PlannedStmt<'p>, ask: impl Fn(&Walk<'_, 'p>, Node<'p>) -> bool) -> PgResult<bool> {
    let mut read = None;
    for (i, u) in stmt.subplans.iter().enumerate().filter_map(|(i, r)| Some((i, r?.as_recursive_union()?))) {
        if !never(u) {
            continue;
        }
        let read: &Vec<bool> = read.get_or_insert_with(|| scanned(stmt));
        // a plan with a SubPlan or an InitPlan is not judged
        if read.iter().enumerate().any(|(k, &r)| !r && k != i) {
            continue;
        }
        let w = Walk { stmt, id: i as i32 + 1, seen: read.iter().map(|_| Default::default()).collect(), broke: Default::default() };
        let yes = stmt.planTree.is_some_and(|t| ask(&w, t));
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
    seen: Vec<[Cell<Option<bool>>; 6]>,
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
            NodeTag::T_ModifyTable => one(p.lefttree, true),
            NodeTag::T_NestLoop | NodeTag::T_SetOp => one(p.lefttree, all),
            NodeTag::T_Sort | NodeTag::T_Hash => one(p.lefttree, true),
            NodeTag::T_Agg if n.as_agg().is_some_and(|a| a.aggstrategy != AGG_SORTED) => one(p.lefttree, true),
            // a LIMIT may ask for no row, and a gate or a run condition may end the read
            NodeTag::T_Limit => {
                let some = |c: Option<Node<'p>>| c.is_none_or(|c| c.as_const().is_some_and(|c| c.constisnull || c.constvalue.as_i64() > 0));
                n.as_limit().is_some_and(|l| some(l.limitCount)) && one(p.lefttree, false)
            }
            NodeTag::T_Result if n.as_result().is_some_and(|r| r.resconstantqual.is_some()) => false,
            NodeTag::T_WindowAgg => one(p.lefttree, all && n.as_window_agg().is_some_and(|w| w.runCondition.is_nil())),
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

/// ExecHashJoin fetches the outer's first row before it builds. Gravity may build a RIGHT SEMI join's table first, so there
/// the plan it would run counts as building (`first`), and PostgreSQL's as fetching (`drained`).
fn outer_first(jt: JoinType, p: &Plan<'_>) -> bool {
    jt != JoinType::JOIN_RIGHT_SEMI && startup(p.lefttree) < total(p.righttree)
}

fn startup(n: Option<Node<'_>>) -> f64 {
    n.and_then(|n| n.as_plan()).map_or(0.0, |p| p.startup_cost)
}

fn total(n: Option<Node<'_>>) -> f64 {
    n.and_then(|n| n.as_plan()).map_or(0.0, |p| p.total_cost)
}

/// `u` surely never ends: its seed is one row and its term a scan of the work table alone, whose every condition holds
/// for all the rows to come. Under UNION some column must move too, so that no row repeats.
fn never(u: &RecursiveUnion<'_>) -> bool {
    let Some(ws) = u.plan.righttree.and_then(|t| t.as_work_table_scan()).filter(|ws| ws.wtParam == u.wtParam) else { return false };
    let Some(seed) = u.plan.lefttree.and_then(|s| s.as_result()).filter(|r| r.plan.lefttree.is_none() && r.resconstantqual.is_none()) else { return false };
    let next = &ws.scan.plan.targetlist;
    let start = |col| entry(&seed.plan.targetlist, col);
    let holds = |q| {
        let Some(c) = Compared::of(q) else { return false };
        let (Some(from), Some(by)) = (start(c.col).and_then(literal), entry(next, c.col).and_then(|e| step(e, c.col))) else { return false };
        c.met_by(from) && (by == 0 || (by < 0) == c.below)
    };
    let moves = |t: &types_nodes::primnodes::TargetEntry<'_>| {
        let from = start(t.resno).is_some_and(|e| e.as_const().is_some_and(|c| !c.constisnull));
        from && (step(t.expr, t.resno).is_some_and(|by| by != 0) || numeric_step(t.expr, t.resno))
    };
    ws.scan.plan.qual.iter().all(holds) && (u.numCols == 0 || next.iter().filter_map(|t| t.as_target_entry()).any(moves))
}

fn entry<'p>(list: &types_nodes::NodeList<'p>, col: i16) -> Option<Node<'p>> {
    list.iter().filter_map(|t| t.as_target_entry()).find(|t| t.resno == col).map(|t| t.expr)
}

fn args(e: Node<'_>) -> Option<(u32, Node<'_>, Node<'_>)> {
    let o = e.as_op_expr()?;
    (o.args.len() == 2).then(|| (o.opfuncid, o.args.nth(0), o.args.nth(1)))
}

fn own(e: Node<'_>) -> Option<i16> {
    e.as_var().filter(|v| v.varattno > 0 && v.varlevelsup == 0 && v.varno != OUTER_VAR && v.varno != INNER_VAR).map(|v| v.varattno)
}

fn literal(e: Node<'_>) -> Option<i64> {
    let c = e.as_const().filter(|c| c.constbyval && !c.constisnull)?;
    match c.constlen {
        4 => Some(c.constvalue.as_i32() as i64),
        8 => Some(c.constvalue.as_i64()),
        _ => None,
    }
}

/// A condition that column `col` lies `below` a literal, or above it, or at it where `or_at`.
struct Compared {
    col: i16,
    below: bool,
    or_at: bool,
    bound: i64,
}

impl Compared {
    fn of(e: Node<'_>) -> Option<Compared> {
        // int4, int8, int84, int48, date
        const LT: [u32; 5] = [66, 469, 476, 854, 1087];
        const LE: [u32; 5] = [149, 471, 478, 856, 1088];
        const GT: [u32; 5] = [147, 470, 477, 855, 1089];
        const GE: [u32; 5] = [150, 472, 479, 857, 1090];
        let (f, a, b) = args(e)?;
        let or_at = LE.contains(&f) || GE.contains(&f);
        let less = LT.contains(&f) || LE.contains(&f);
        if !less && !GT.contains(&f) && !GE.contains(&f) {
            return None;
        }
        match (own(a), own(b)) {
            (Some(col), None) => Some(Compared { col, below: less, or_at, bound: literal(b)? }),
            (None, Some(col)) => Some(Compared { col, below: !less, or_at, bound: literal(a)? }),
            _ => None,
        }
    }

    fn met_by(&self, x: i64) -> bool {
        self.or_at && x == self.bound || if self.below { x < self.bound } else { x > self.bound }
    }
}

/// What the term adds to column `col` a generation, `e` giving its next value: a literal.
fn step(e: Node<'_>, col: i16) -> Option<i64> {
    // int4, int8, int84, int48, date: pl; mi
    const PLUS: [u32; 5] = [177, 463, 1274, 1278, 1141];
    const MINUS: [u32; 4] = [181, 464, 1275, 1142];
    if own(e) == Some(col) {
        return Some(0);
    }
    let (f, a, b) = args(e)?;
    match (own(a) == Some(col), own(b) == Some(col)) {
        (true, _) if PLUS.contains(&f) => literal(b),
        (true, _) if MINUS.contains(&f) => literal(b).and_then(i64::checked_neg),
        (_, true) if PLUS.contains(&f) => literal(a),
        _ => None,
    }
}

/// `step` of a numeric column, where it is not zero: a numeric of a digit or more is longer than its 2-byte header.
fn numeric_step(e: Node<'_>, col: i16) -> bool {
    const NUMERIC: u32 = 1700;
    const PLUS: u32 = 1724;
    const MINUS: u32 = 1725;
    let Some((f, a, b)) = args(e) else { return false };
    let by = match (own(a) == Some(col), own(b) == Some(col)) {
        (true, _) if f == PLUS || f == MINUS => b,
        (_, true) if f == PLUS => a,
        _ => return false,
    };
    by.as_const().filter(|c| c.consttype == NUMERIC && !c.constisnull).is_some_and(|c| {
        let p = c.constvalue.as_usize() as *const u8;
        // SAFETY: a plan's non-NULL numeric constant points at its whole image, inline and not compressed.
        let (size, short) = unsafe { (types_tuple::varatt::varsize_any(p), *p & 1 == 1) };
        size > 2 + if short { 1 } else { 4 }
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

    fn one_row(m: Mcx<'_>) -> Node<'_> {
        Node::mk(m, types_nodes::plannodes::Result { plan: Plan::default(), resconstantqual: None }).unwrap()
    }

    fn nest<'p>(m: Mcx<'p>, outer: Node<'p>, inner: Node<'p>) -> Node<'p> {
        let plan = Plan { lefttree: Some(outer), righttree: Some(inner), ..Plan::default() };
        Node::mk(m, NestLoop { join: Join { plan, ..Join::default() }, ..NestLoop::default() }).unwrap()
    }

    /// Subplan 1 is a recursion over `term`; subplans 2 to `levels` + 1 each join the one before it to itself.
    fn stmt<'p>(m: Mcx<'p>, term: Node<'p>, levels: i32, top: impl Fn(Node<'p>) -> Node<'p>) -> PlannedStmt<'p> {
        let plan = Plan { lefttree: Some(one_row(m)), righttree: Some(term), ..Plan::default() };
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
            assert!(!w.drained(top, true) && !w.holds(top) && !w.whole(top) && !w.first(top, true));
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

    /// `with recursive r as (select <start> x union [all] select <next> from r where <cond>)`
    #[test]
    fn a_recursion_never_ends_only_where_every_row_to_come_passes() {
        use types_nodes::primnodes::{OpExpr, TargetEntry, Var};
        use types_nodes::NodeList;
        let ctx = MemoryContext::new("union first");
        let m = ctx.mcx();
        let lit = |v: i32| Node::mk_const(m, 23, -1, 0, 4, datum::Datum::from_i32(v), false, true).unwrap();
        let null = || Node::mk_const(m, 23, -1, 0, 4, datum::Datum::from_i32(0), true, true).unwrap();
        let big = |v: i64| Node::mk_const(m, 20, -1, 0, 8, datum::Datum::from_i64(v), false, true).unwrap();
        let x = || Node::mk(m, Var { varno: 1, varattno: 1, ..Var::default() }).unwrap();
        let op = |f, a, b| {
            let mut args = NodeList::make1(m, a).unwrap();
            args.lappend(m, b).unwrap();
            Node::mk(m, OpExpr { opfuncid: f, args, ..OpExpr::default() }).unwrap()
        };
        let list = |e| {
            let t = TargetEntry { expr: e, resno: 1, resname: None, ressortgroupref: 0, resorigtbl: 0, resorigcol: 0, resjunk: false };
            NodeList::make1(m, Node::mk(m, t).unwrap()).unwrap()
        };
        let endless = |start, next, cond, distinct: bool| {
            let mut ws = WorkTableScan::default();
            ws.scan.plan.targetlist = list(next);
            if let Some(q) = cond {
                ws.scan.plan.qual = NodeList::make1(m, q).unwrap();
            }
            let seed = types_nodes::plannodes::Result { plan: Plan { targetlist: list(start), ..Plan::default() }, resconstantqual: None };
            let plan = Plan { lefttree: Some(Node::mk(m, seed).unwrap()), righttree: Some(Node::mk(m, ws).unwrap()), ..Plan::default() };
            never(&RecursiveUnion { plan, numCols: distinct as i32, ..RecursiveUnion::default() })
        };
        let (up, down) = (|| op(177, x(), lit(1)), || op(181, x(), lit(1)));
        let (lt, gt) = (|a, b| Some(op(66, a, b)), |a, b| Some(op(147, a, b)));
        for distinct in [false, true] {
            assert!(endless(lit(1), up(), None, distinct), "nothing stops x + 1");
            assert!(endless(lit(1), down(), None, distinct), "nor x - 1");
            assert!(endless(lit(1), op(1141, x(), lit(1)), None, distinct), "nor a date");
            assert!(endless(lit(1), up(), gt(x(), lit(0)), distinct), "x > 0, rising");
            assert!(endless(lit(1), down(), lt(x(), lit(60)), distinct), "x < 60, falling");
            assert!(endless(lit(1), down(), gt(lit(60), x()), distinct), "60 > x, falling");
            assert!(!endless(lit(1), up(), lt(x(), lit(60)), distinct), "x < 60, rising");
            assert!(!endless(lit(1), up(), lt(x(), lit(i32::MAX)), distinct), "far, but an end");
            assert!(!endless(lit(1), op(999, x(), lit(3)), lt(x(), lit(60)), distinct), "another function's step");
            assert!(!endless(lit(1), up(), Some(op(999, x(), lit(60))), distinct), "another condition");
            assert!(!endless(lit(0), up(), gt(x(), lit(0)), distinct), "the seed fails it");
            assert!(!endless(null(), up(), gt(x(), lit(0)), distinct), "as a NULL does");
            assert!(!endless(big(1), op(464, x(), big(i64::MIN)), Some(op(469, x(), big(60))), distinct), "a step with no opposite");
        }
        assert!(endless(lit(1), x(), None, false) && !endless(lit(1), x(), None, true), "UNION drops a row seen before");
        assert!(endless(lit(1), x(), lt(x(), lit(60)), false), "a column that stays below");
        assert!(endless(lit(1), op(177, x(), lit(0)), lt(x(), lit(60)), false), "x + 0");
        assert!(endless(null(), up(), None, false) && !endless(null(), up(), None, true), "NULL + 1 repeats");
    }

    #[test]
    fn a_numeric_step_is_told_from_zero() {
        use types_nodes::primnodes::{OpExpr, Var};
        let ctx = MemoryContext::new("union first");
        let m = ctx.mcx();
        let x = Node::mk(m, Var { varno: 1, varattno: 1, ..Var::default() }).unwrap();
        // the short images of 0 (a header, no digit) and of 1 (a header and a digit)
        for (image, moves) in [(&[0x07u8, 0x00, 0x80][..], false), (&[0x0b, 0x00, 0x80, 0x01, 0x00][..], true)] {
            let by = Node::mk_const(m, 1700, -1, 0, -1, datum::Datum::from_usize(image.as_ptr() as usize), false, false).unwrap();
            let mut args = types_nodes::NodeList::make1(m, x).unwrap();
            args.lappend(m, by).unwrap();
            let e = Node::mk(m, OpExpr { opfuncid: 1724, args, ..OpExpr::default() }).unwrap();
            assert_eq!(numeric_step(e, 1), moves);
        }
    }

    #[test]
    fn a_write_a_limit_over_a_sort_and_a_window_read_it_to_its_end() {
        use types_nodes::plannodes::{Limit, ModifyTable, Sort, WindowAgg};
        let ctx = MemoryContext::new("union first");
        let m = ctx.mcx();
        let work = || Node::mk(m, WorkTableScan::default()).unwrap();
        let over = |n| Plan { lefttree: Some(n), ..Plan::default() };
        let sort = |n| Node::mk(m, Sort { plan: over(n), ..Default::default() }).unwrap();
        let limit = |n| Node::mk(m, Limit { plan: over(n), ..Default::default() }).unwrap();
        assert!(never_ends(&stmt(m, work(), 0, |r| Node::mk(m, ModifyTable { plan: over(r), ..Default::default() }).unwrap())).unwrap());
        assert!(never_ends(&stmt(m, work(), 0, |r| limit(sort(r)))).unwrap());
        assert!(!never_ends(&stmt(m, work(), 0, limit)).unwrap());
        assert!(never_ends(&stmt(m, work(), 0, |r| Node::mk(m, WindowAgg { plan: over(r), ..Default::default() }).unwrap())).unwrap());
    }
}
