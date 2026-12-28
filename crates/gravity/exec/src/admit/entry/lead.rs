//! Rows a cursor's FETCH computes ahead of the ones that take them, and cursors whose rows a rewind gives again. D2890 asks
//! a program for the rows each FETCH owes, because a row computed early may hold what the session was before (a SET between
//! two FETCHes) or show that it was computed. Where neither can be (decompose `trace_of`, `Ahead::fixed`) a loop of FETCHes
//! runs the program once for many rows; the rest wait in the pull adapter, an error of one behind the rows before it.
use std::rc::Rc;

use types_nodes::plannodes::PlannedStmt;
use types_nodes::{Node, NodeTag};
use types_error::PgResult;
use types_portal::{QueryDescHandle, TuplestoreHandle};
use types_slot::EXEC_FLAG_REWIND;
use types_tuple::TupleDescData;

use super::raw::with_desc;
use super::{is_ours, trace_of, QueryDesc, State};

/// What a cursor over the plan may do (kept with its admission).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    /// A row is the same whenever it is computed, and computing it shows nowhere.
    fixed: bool,
    /// A few of them cost little more than one (`steady`).
    ahead: bool,
    /// No row raises, so a reader of a batch may as well take its rows one by one.
    quiet: bool,
    /// The rows' order and number are the same at a second run (`ordered`, or a kept run: `run::soft_rewind`).
    again: bool,
}

/// The most rows computed ahead: past it one program call per FETCH is spread thin enough.
const MOST: u64 = 64;

const HEAP_TABLE_AM_OID: u32 = 2;
const BTREE_AM_OID: u32 = 403;

fn cursor(qd: &QueryDesc) -> Cursor {
    let Some(s) = qd.serve.as_ref() else { return Cursor::default() };
    if let Some(c) = s.a.cursor.get() {
        return c;
    }
    let pstmt = qd.plannedstmt();
    let found = trace_of(pstmt).ok().filter(|a| a.fixed);
    let fixed = found.is_some();
    let kept = || s.a.is_parallel() && super::run::soft_rewind(&s.a);
    let c = Cursor {
        fixed,
        // a block over a recursion that never ends may never fill (D2230)
        ahead: fixed && s.a.program.v4.is_some() && !crate::runner::thin_pull(&s.a) && pstmt.subplans.len() == 0 && steady(pstmt.planTree, true),
        quiet: found.is_some_and(|a| !a.may_raise),
        again: fixed && (ordered(pstmt, pstmt.planTree) || kept()),
    };
    s.a.cursor.set(Some(c));
    c
}

/// The rows a run computes past the owed ones cost little: they come out of the scan window that gave the last owed row
/// (driver `Lead`), each for a bounded work, or out of rows held already, where every one read (`every`) is one returned.
fn steady(n: Option<Node<'_>>, every: bool) -> bool {
    let Some(n) = n else { return false };
    let Some(p) = n.as_plan() else { return false };
    let every = every && p.qual.is_nil();
    // one inner row at most, found by the join's own key: no chain of rejected ones
    let one = |j: &types_nodes::plannodes::Join<'_>| j.inner_unique && j.joinqual.is_nil();
    match n.node_tag() {
        NodeTag::T_SeqScan | NodeTag::T_IndexScan | NodeTag::T_IndexOnlyScan | NodeTag::T_BitmapHeapScan | NodeTag::T_TidScan
        | NodeTag::T_TidRangeScan => true,
        NodeTag::T_FunctionScan | NodeTag::T_ValuesScan | NodeTag::T_Sort | NodeTag::T_Material => every,
        NodeTag::T_Agg => match n.as_agg().map(|a| a.aggstrategy) {
            Some(gravity_decompose::ops::shared::agg::AGG_PLAIN | gravity_decompose::ops::shared::agg::AGG_HASHED) => every,
            // a group may be all the rows left
            _ => steady(p.lefttree, false),
        },
        NodeTag::T_Result | NodeTag::T_Limit => steady(p.lefttree, every),
        NodeTag::T_SubqueryScan => steady(n.as_subquery_scan().and_then(|s| s.subplan), every),
        NodeTag::T_Append => n.as_append().is_some_and(|a| a.appendplans.iter().all(|c| steady(Some(c), every))),
        NodeTag::T_HashJoin => n.as_hash_join().is_some_and(|h| one(&h.join) && steady(p.lefttree, every && h.join.jointype == types_nodes::jointype::JoinType::JOIN_LEFT)),
        NodeTag::T_NestLoop => n.as_nest_loop().is_some_and(|l| {
            let probe = |r: Node<'_>| matches!(r.node_tag(), NodeTag::T_IndexScan | NodeTag::T_IndexOnlyScan) && r.as_plan().is_some_and(|p| p.qual.is_nil());
            let inner = p.righttree.is_some_and(|r| probe(r) || r.node_tag() == NodeTag::T_Memoize && r.as_plan().and_then(|m| m.lefttree).is_some_and(probe));
            inner && one(&l.join) && steady(p.lefttree, every && l.join.jointype == types_nodes::jointype::JoinType::JOIN_LEFT)
        }),
        _ => false,
    }
}

/// One scan under projections and limits, whose rows come in an order the snapshot's rows alone decide: a heap's blocks
/// (no scan here starts where another one is) or a btree's (key, TID).
fn ordered(pstmt: &PlannedStmt<'_>, n: Option<Node<'_>>) -> bool {
    let Some(n) = n else { return false };
    let am = |rel: u32| lsyscache::get_rel_relam(rel).unwrap_or(0);
    let heap = |rti: u32| pstmt.rtable.iter().nth(rti as usize - 1).and_then(|e| e.as_range_tbl_entry()).is_some_and(|e| am(e.relid) == HEAP_TABLE_AM_OID);
    let plan = n.as_plan();
    pstmt.subplans.len() == 0
        && plan.is_some_and(|p| !p.parallel_aware)
        && match n.node_tag() {
            NodeTag::T_SeqScan => n.as_seq_scan().is_some_and(|s| heap(s.scan.scanrelid)),
            NodeTag::T_IndexScan => n.as_index_scan().is_some_and(|s| s.indexorderby.is_nil() && heap(s.scan.scanrelid) && am(s.indexid) == BTREE_AM_OID),
            NodeTag::T_IndexOnlyScan => n.as_index_only_scan().is_some_and(|s| s.indexorderby.is_nil() && heap(s.scan.scanrelid) && am(s.indexid) == BTREE_AM_OID),
            NodeTag::T_Result | NodeTag::T_Limit => ordered(pstmt, plan.and_then(|p| p.lefttree)),
            NodeTag::T_Append => n.as_append().is_some_and(|a| a.nasyncplans == 0 && a.part_prune_index < 0 && a.appendplans.iter().all(|c| ordered(pstmt, Some(c)))),
            NodeTag::T_SubqueryScan => ordered(pstmt, n.as_subquery_scan().and_then(|s| s.subplan)),
            _ => false,
        }
}

/// A plain served SELECT, its rows wanted as PostgreSQL's executor gives them.
fn plain(qd: &QueryDesc) -> bool {
    qd.state == State::Serving
        && !qd.ahead
        && qd.replan_of.is_none()
        && qd.prune.is_none()
        && qd.crosscheck.is_none()
        && qd.instrument_options == 0
        && qd.serve.as_ref().is_some_and(|s| s.cmd == gravity_program::Cmd::Select && s.named_cursor && !s.completion && !s.fill_rows && s.report.is_none())
        // a row read ahead takes a predicate lock
        && !xact::IsolationIsSerializable()
}

/// The rows a FETCH of `count` computes when it finds none waiting: as many as the cursor gave so far, so that one read a
/// little way computes at most twice what it reads.
pub(super) fn set(qd: &mut QueryDesc, count: u64) {
    let sent = qd.serve.as_ref().map_or(0, |s| s.sent);
    let lead = if count < MOST && plain(qd) && cursor(qd).ahead { sent.min(MOST) } else { 0 };
    if let Some(s) = qd.serve.as_mut() {
        s.lead = lead;
    }
}

pub(super) fn reads_ahead(h: QueryDescHandle) -> bool {
    is_ours(h) && with_desc(h, |qd| plain(qd) && cursor(qd).ahead && cursor(qd).quiet)
}

pub(super) fn reruns_same(h: QueryDescHandle) -> bool {
    is_ours(h) && with_desc(h, |qd| qd.eflags & EXEC_FLAG_REWIND != 0 && plain(qd) && cursor(qd).again)
}

pub(super) fn take_ahead(h: QueryDescHandle, store: TuplestoreHandle, take: &mut dyn FnMut(&Rc<TupleDescData<'static>>, &[u64], &[u8]) -> bool) -> PgResult<bool> {
    if !is_ours(h) {
        return Ok(false);
    }
    with_desc(h, |qd| {
        if qd.state != State::Serving {
            return Ok(false);
        }
        let Some(s) = qd.serve.as_mut() else { return Ok(false) };
        let mut stored = Ok(());
        let taken = s.take_ahead(&mut |td, v, n| {
            let taken = take(td, v, n);
            if taken && !store.is_null() {
                stored = put(store, td, v, n);
            }
            taken
        });
        qd.total_processed += taken as u64;
        stored.map(|()| taken)
    })
}

fn put(store: TuplestoreHandle, td: &TupleDescData<'static>, v: &[u64], n: &[u8]) -> PgResult<()> {
    const FEW: usize = 16;
    let mut few = ([datum::Datum::null(); FEW], [false; FEW]);
    let mut many = (Vec::new(), Vec::new()); // alloc: Exec
    let (vals, nulls) = match v.len() {
        k if k <= FEW => (&mut few.0[..k], &mut few.1[..k]),
        k => {
            many = (vec![datum::Datum::null(); k], vec![false; k]); // alloc: Exec
            (&mut many.0[..], &mut many.1[..])
        }
    };
    for (k, (&v, &n)) in v.iter().zip(n).enumerate() {
        (vals[k], nulls[k]) = (datum::Datum::from_u64(v), n != 0);
    }
    tuplestore::hold::putvalues(store, td, vals, nulls)
}
