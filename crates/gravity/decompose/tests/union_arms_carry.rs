// rerun.rs `arms_carry`: the forms of a union's later arm that may carry an INSERT, and that any other keeps the union
// filled ahead (and so refused where the write moves what an arm reads).
use gravity_decompose::rerun::arms_carry;
use gravity_program::Arena;
use mcx::{Mcx, MemoryContext};
use types_nodes::list::{IntList, NodeList, OptNodeList};
use types_nodes::plannodes::{Agg, Append, IndexScan, Limit, ModifyTable, NestLoop, PlannedStmt, Result as ResultNode, SeqScan, Sort, SubqueryScan};
use types_nodes::primnodes::{FuncExpr, Param, ParamKind, SubLinkType, SubPlan, TargetEntry};
use types_nodes::Node;

mod harness;

const ASKED: i32 = 1;

fn asks<'m>(m: Mcx<'m>) -> Node<'m> {
    let mut p = Node::build::<Param>(m).unwrap();
    (p.paramkind, p.paramid, p.paramtype) = (ParamKind::PARAM_EXEC, ASKED, 16);
    p.seal()
}

/// A call the facts cannot name.
fn calls<'m>(m: Mcx<'m>, funcid: u32) -> Node<'m> {
    let mut f = Node::build::<FuncExpr<'_>>(m).unwrap();
    f.funcid = funcid;
    f.seal()
}

fn one<'m>(m: Mcx<'m>, e: Node<'m>) -> NodeList<'m> {
    NodeList::make1(m, e).unwrap()
}

fn target<'m>(m: Mcx<'m>, e: Node<'m>) -> NodeList<'m> {
    one(m, Node::mk(m, TargetEntry { expr: e, resno: 1, resname: None, ressortgroupref: 0, resorigtbl: 0, resorigcol: 0, resjunk: false }).unwrap())
}

fn scan<'m>(m: Mcx<'m>, qual: Option<Node<'m>>) -> Node<'m> {
    let mut s = Node::build::<SeqScan<'_>>(m).unwrap();
    if let Some(q) = qual {
        s.scan.plan.qual = one(m, q);
    }
    s.seal()
}

fn append<'m>(m: Mcx<'m>, arms: NodeList<'m>, prune: i32) -> Node<'m> {
    let mut a = Node::build::<Append<'_>>(m).unwrap();
    (a.appendplans, a.part_prune_index) = (arms, prune);
    a.seal()
}

fn limit<'m>(m: Mcx<'m>, qual: Option<Node<'m>>, count: Option<Node<'m>>) -> Node<'m> {
    let mut row = Node::build::<ResultNode<'_>>(m).unwrap();
    if let Some(q) = qual {
        row.plan.qual = one(m, q);
    }
    let mut l = Node::build::<Limit<'_>>(m).unwrap();
    (l.plan.lefttree, l.limitCount) = (Some(row.seal()), count);
    l.seal()
}

/// Whether INSERT .. SELECT over the arms `first` and `later` runs in them.
fn carry(first: &dyn for<'m> Fn(Mcx<'m>) -> Node<'m>, later: &dyn for<'m> Fn(Mcx<'m>) -> Node<'m>) -> bool {
    let ctx = MemoryContext::new_bump("union arms carry");
    let (m, arena) = (ctx.mcx(), Arena::new(1 << 20));
    let mut init = Node::build::<ResultNode<'_>>(m).unwrap();
    init.plan.targetlist = target(m, calls(m, 99_999));
    let mut sub = Node::build::<SubPlan<'_>>(m).unwrap();
    (sub.subLinkType, sub.plan_id, sub.setParam) = (SubLinkType::EXPR_SUBLINK, 1, IntList::make1(m, ASKED).unwrap());
    let mut write = Node::build::<ModifyTable<'_>>(m).unwrap();
    write.plan.lefttree = Some(append(m, NodeList::make2(m, first(m), later(m)).unwrap(), -1));
    write.plan.initPlan = one(m, sub.seal());
    let write = write.seal();
    let mut stmt = Node::build::<PlannedStmt<'_>>(m).unwrap();
    (stmt.planTree, stmt.subplans) = (Some(write), OptNodeList::make1(m, Some(init.seal())).unwrap());
    let stmt = stmt.seal();
    let facts = gravity_decompose::corpus::FixtureFacts::default();
    arms_carry(stmt.as_planned_stmt().unwrap(), &facts, arena.handle(), write.as_modify_table().unwrap(), &|| ())
}

fn later(arm: &dyn for<'m> Fn(Mcx<'m>) -> Node<'m>) -> bool {
    carry(&|m| scan(m, None), arm)
}

#[test]
fn a_scan_asking_for_each_row_carries_the_write() {
    assert!(later(&|m| scan(m, None)));
    assert!(later(&|m| scan(m, Some(asks(m)))));
    assert!(later(&|m| {
        let mut s = Node::build::<SeqScan<'_>>(m).unwrap();
        s.scan.plan.targetlist = target(m, asks(m));
        s.seal()
    }));
    assert!(later(&|m| {
        let mut s = Node::build::<IndexScan<'_>>(m).unwrap();
        s.indexqual = one(m, asks(m));
        s.seal()
    }));
    assert!(later(&|m| {
        let mut r = Node::build::<ResultNode<'_>>(m).unwrap();
        r.plan.lefttree = Some(scan(m, Some(asks(m))));
        r.seal()
    }));
    assert!(later(&|m| {
        let mut s = Node::build::<SubqueryScan<'_>>(m).unwrap();
        s.subplan = Some(scan(m, Some(asks(m))));
        s.seal()
    }));
    assert!(later(&|m| append(m, NodeList::make2(m, scan(m, Some(asks(m))), scan(m, Some(asks(m)))).unwrap(), -1)));
    // a sequence's next value: a serial column's default
    assert!(later(&|m| scan(m, Some(calls(m, 1574)))));
}

#[test]
fn what_runs_before_the_arm_does_not() {
    assert!(!later(&|m| {
        let mut l = Node::build::<Limit<'_>>(m).unwrap();
        (l.plan.lefttree, l.limitCount) = (Some(scan(m, None)), Some(asks(m)));
        l.seal()
    }));
    assert!(!later(&|m| {
        let mut r = Node::build::<ResultNode<'_>>(m).unwrap();
        (r.plan.lefttree, r.resconstantqual) = (Some(scan(m, None)), Some(asks(m)));
        r.seal()
    }));
    assert!(!later(&|m| {
        let mut a = Node::build::<Agg<'_>>(m).unwrap();
        a.plan.lefttree = Some(scan(m, Some(calls(m, 99_999))));
        a.seal()
    }));
    assert!(!later(&|m| {
        let mut s = Node::build::<Sort<'_>>(m).unwrap();
        s.plan.lefttree = Some(scan(m, None));
        s.seal()
    }));
    assert!(!later(&|m| {
        let mut j = Node::build::<NestLoop<'_>>(m).unwrap();
        (j.join.plan.lefttree, j.join.plan.righttree) = (Some(scan(m, None)), Some(scan(m, Some(asks(m)))));
        j.seal()
    }));
    assert!(!later(&|m| append(m, NodeList::make2(m, scan(m, None), scan(m, None)).unwrap(), 0)), "a pruned Append");
    assert!(!later(&|m| scan(m, Some(calls(m, 99_999)))), "a direct call that may see the write");
    assert!(!later(&|m| Node::build::<ResultNode<'_>>(m).unwrap().seal()), "a row over nothing");
}

#[test]
fn the_first_arm_may_be_any_form_that_sees_nothing() {
    assert!(carry(&|m| limit(m, None, None), &|m| scan(m, Some(asks(m)))));
    assert!(!carry(&|m| limit(m, Some(calls(m, 99_999)), None), &|m| scan(m, Some(asks(m)))));
    // lastval(): the sequence behind a serial column of the row written
    assert!(!carry(&|m| limit(m, Some(calls(m, 2559)), None), &|m| scan(m, Some(asks(m)))));
}
