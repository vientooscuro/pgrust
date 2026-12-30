// rerun.rs `source_moves`: a chain of CTEs each read twice is walked once per CTE, not once per path to it (2^40 here),
// and the walk polls for an interrupt at each node.
use std::cell::Cell;

use gravity_decompose::rerun::source_moves;
use gravity_program::Arena;
use mcx::{Mcx, MemoryContext};
use types_nodes::jointype::JoinType;
use types_nodes::list::{IntList, NodeList, OptNodeList};
use types_nodes::plannodes::{Append, CteScan, ModifyTable, NestLoop, PlannedStmt, Result as ResultNode};
use types_nodes::primnodes::{Param, ParamKind, SubLinkType, SubPlan};
use types_nodes::Node;

mod harness;

const CTES: i32 = 40;
/// The InitPlan's parameter and plan id: past the CTEs'.
const ASKED: i32 = 1;

fn param<'m>(m: Mcx<'m>) -> Node<'m> {
    let mut p = Node::build::<Param>(m).unwrap();
    (p.paramkind, p.paramid, p.paramtype) = (ParamKind::PARAM_EXEC, ASKED, 16);
    p.seal()
}

fn row<'m>(m: Mcx<'m>, asks: bool) -> Node<'m> {
    let mut r = Node::build::<ResultNode<'m>>(m).unwrap();
    if asks {
        r.plan.qual = NodeList::make1(m, param(m)).unwrap();
    }
    r.seal()
}

fn cte<'m>(m: Mcx<'m>, id: i32) -> Node<'m> {
    let mut c = Node::build::<CteScan<'m>>(m).unwrap();
    c.ctePlanId = id;
    c.seal()
}

/// INSERT .. SELECT over two arms: the last CTE of the chain, and a row that asks for the InitPlan. `asks`: the chain's
/// first CTE does too, for each of its rows.
fn moves(asks: bool) -> (bool, usize) {
    let ctx = MemoryContext::new_bump("union source moves");
    let (m, arena) = (ctx.mcx(), Arena::new(1 << 20));
    let mut plans = OptNodeList::make1(m, Some(row(m, asks))).unwrap();
    for id in 2..=CTES {
        let mut j = Node::build::<NestLoop<'_>>(m).unwrap();
        (j.join.jointype, j.join.plan.lefttree, j.join.plan.righttree) = (JoinType::JOIN_INNER, Some(cte(m, id - 1)), Some(cte(m, id - 1)));
        plans.lappend(m, Some(j.seal())).unwrap();
    }
    // its plan calls what the facts cannot name: it may see the write
    let mut call = Node::build::<types_nodes::primnodes::FuncExpr<'_>>(m).unwrap();
    call.funcid = 99_999;
    let mut init = Node::build::<ResultNode<'_>>(m).unwrap();
    init.plan.qual = NodeList::make1(m, call.seal()).unwrap();
    plans.lappend(m, Some(init.seal())).unwrap();
    let mut sub = Node::build::<SubPlan<'_>>(m).unwrap();
    (sub.subLinkType, sub.plan_id, sub.setParam) = (SubLinkType::EXPR_SUBLINK, CTES + 1, IntList::make1(m, ASKED).unwrap());
    let mut union = Node::build::<Append<'_>>(m).unwrap();
    union.appendplans = NodeList::make2(m, cte(m, CTES), row(m, true)).unwrap();
    let mut write = Node::build::<ModifyTable<'_>>(m).unwrap();
    (write.plan.lefttree, write.plan.initPlan) = (Some(union.seal()), NodeList::make1(m, sub.seal()).unwrap());
    let write = write.seal();
    let mut stmt = Node::build::<PlannedStmt<'_>>(m).unwrap();
    (stmt.planTree, stmt.subplans) = (Some(write), plans);
    let stmt = stmt.seal();
    let polls = Cell::new(0);
    let facts = gravity_decompose::corpus::FixtureFacts::default();
    let moves = source_moves(stmt.as_planned_stmt().unwrap(), &facts, arena.handle(), write.as_modify_table().unwrap(), &|| {
        polls.set(polls.get() + 1);
        assert!(polls.get() < 5_000, "the walk repeats");
    });
    (moves, polls.get())
}

/// The InitPlan hangs on the arm's own node, read by its filter (planner: a scalar subquery of that arm alone).
#[test]
fn an_initplan_is_known_to_the_node_it_hangs_on() {
    let ctx = MemoryContext::new_bump("own initplan");
    let (m, arena) = (ctx.mcx(), Arena::new(1 << 20));
    let mut call = Node::build::<types_nodes::primnodes::FuncExpr<'_>>(m).unwrap();
    call.funcid = 99_999;
    let mut init = Node::build::<ResultNode<'_>>(m).unwrap();
    init.plan.qual = NodeList::make1(m, call.seal()).unwrap();
    let mut sub = Node::build::<SubPlan<'_>>(m).unwrap();
    (sub.subLinkType, sub.plan_id, sub.setParam) = (SubLinkType::EXPR_SUBLINK, 1, IntList::make1(m, ASKED).unwrap());
    let mut arm = Node::build::<ResultNode<'_>>(m).unwrap();
    (arm.plan.qual, arm.plan.initPlan) = (NodeList::make1(m, param(m)).unwrap(), NodeList::make1(m, sub.seal()).unwrap());
    let mut union = Node::build::<Append<'_>>(m).unwrap();
    union.appendplans = NodeList::make2(m, row(m, false), arm.seal()).unwrap();
    let mut write = Node::build::<ModifyTable<'_>>(m).unwrap();
    write.plan.lefttree = Some(union.seal());
    let write = write.seal();
    let mut stmt = Node::build::<PlannedStmt<'_>>(m).unwrap();
    (stmt.planTree, stmt.subplans) = (Some(write), OptNodeList::make1(m, Some(init.seal())).unwrap());
    let stmt = stmt.seal();
    let facts = gravity_decompose::corpus::FixtureFacts::default();
    assert!(source_moves(stmt.as_planned_stmt().unwrap(), &facts, arena.handle(), write.as_modify_table().unwrap(), &|| ()));
}

#[test]
fn a_chain_of_ctes_each_read_twice_is_walked_once() {
    let (first_asks, polls) = moves(true);
    assert!(!first_asks, "each row of the first arm asked before it was written");
    assert!(polls > CTES as usize, "each CTE polled");
    assert!(moves(false).0, "the first arm's row is written before the second asks");
}
