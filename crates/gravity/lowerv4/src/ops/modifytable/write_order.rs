//! The AFTER ROW events of two writes where one, `y`, reads the RETURNING rows of the other, a data-modifying CTE `x` (a
//! foreign key's checks on both tables: `WITH o AS (INSERT INTO orders .. RETURNING id) INSERT INTO items SELECT o.id, ..
//! FROM o, ..`), or of two that read nothing of each other. PostgreSQL queues every event of a statement in one list as its rows go (AfterTriggerSaveEvent), so the
//! order is the plan's pull order. Here `x`'s events all come first, and `ordered` holds where PostgreSQL's do too, by `y`'s
//! plan: each row of `y` is made after its CTE Scan of `x` gave a row or its end, and either `x` writes at most one row, or a
//! Hash, Sort or Agg above that scan has read `x` to its end by then. Neither target fires statement or
//! transition-table triggers on its command: those events queue at the ModifyTable's end.
use gravity_abi::breaker::BreakerKind;
use gravity_decompose::effects::sight::Sight;
use gravity_decompose::ops::modifytable::trig_facts::TrigExt;
use gravity_decompose::join::JoinDesc;
use gravity_decompose::ops::shared::modifytable::WriteDesc;
use gravity_decompose::ops::shared::subplan::{SubForm, SubLink};
use gravity_decompose::{Op, Source};
use gravity_program::Cmd;
use mcx::{CollectIn, GrowIn, PgVec};
use types_nodes::jointype::JoinType;
use types_nodes::plannodes::PlannedStmt;
use types_nodes::primnodes::BoolExprType;
use types_nodes::{Node, NodeTag};

use crate::graph::Gx;

/// Every two of `writes`, the statement's writes that fire row triggers (pipeline, desc), queue their events in
/// PostgreSQL's order.
pub(super) fn ordered(gx: &Gx<'_, '_>, writes: &[(usize, &WriteDesc<'_>)]) -> bool {
    // statement triggers of one relation and command fire once for all its ModifyTables (trigger.c), before the first row and
    // after the last
    let plain = |w: &WriteDesc<'_>| w.merge.is_none() && w.on_conflict.is_none();
    let once = writes.iter().all(|w| plain(w.1) && w.1.cmd == writes[0].1.cmd && w.1.plan.target_rel == writes[0].1.plan.target_rel);
    let quiet = |w: &WriteDesc<'_>| {
        let still = |t: TrigExt| t.known && (t.transition | if once { 0 } else { t.statement }) & super::rowop::write_bits(w) == 0;
        w.route.is_none() && w.targets.len() <= 1 && core::iter::once(w.plan.target_rel).chain(w.targets.iter().map(|t| t.relid)).all(|r| still(gx.facts.trig_ext(r)) || still(shown(gx, r)))
    };
    // two CTEs nothing reads: each runs to its end once the statement's rows are made, the later plan first (post.rs `tails`,
    // or the drain of their stores: rerun/epq/marks.rs `drained`)
    let tails = super::post::tails(gx);
    let drained = drained(gx);
    let apart = |a: usize, b: usize| tails.as_ref().is_some_and(|t| [a, b].iter().all(|k| t.iter().any(|g| g[0] == *k))) || drained.contains(&a) && drained.contains(&b);
    writes.iter().all(|w| quiet(w.1)) && writes.iter().enumerate().all(|(i, &a)| writes[i + 1..].iter().all(|&b| after(gx, a, b) || after(gx, b, a) || apart(a.0, b.0)))
}

/// The child plan of the ModifyTable of pipeline `k`'s write.
fn plan_of<'p>(gx: &Gx<'_, 'p>, k: usize) -> Option<Node<'p>> {
    let p = &gx.pipelines()[k];
    let j = p.ops.iter().position(|o| matches!(o, Op::Write(_)))?;
    let id = p.node_ops.iter().rev().find(|n| n.first_op as usize <= j)?.node_id;
    let (n, _) = gravity_decompose::lifetime::node_of(gx.graph.stmt?, id)?;
    n.as_modify_table()?.plan.lefttree
}

/// Pipeline `k` writes the one row of a Result with no child (`INSERT .. VALUES (..)`).
fn values_row(gx: &Gx<'_, '_>, k: usize) -> bool {
    let p = &gx.pipelines()[k];
    let insert = |o: &Op<'_>| matches!(o, Op::Write(w) if w.cmd == Cmd::Insert);
    matches!(p.source, Source::Const) && p.union.is_none() && p.ops.iter().any(insert) && p.ops.iter().take_while(|o| !matches!(o, Op::Write(_))).all(|o| matches!(o, Op::Filter(_) | Op::Gate(_) | Op::Project(_) | Op::SubPlan(_)))
}

/// No row leaves plan `n` before a CTE Scan of plan `id` in it gave its first row or its end; `whole`: before that scan
/// gave its end. A row made of no row of the side that holds the scan (an outer or anti join's, an aggregate's over no
/// input) proves nothing by coming after that side ended, which may be without a look at the CTE: there the side must read
/// the scan to its end whenever it ends (`drains`).
fn reaches<'p>(s: &'p PlannedStmt<'p>, n: Node<'p>, id: i32, whole: bool) -> bool {
    use JoinType::*;
    crate::stack_check();
    let Some(p) = n.as_plan() else { return false };
    // a row passed every qual, a hashed SubPlan's among them, whose set was built first
    if p.qual.iter().any(|q| set_drains(s, q, id)) {
        return true;
    }
    // a Result's one-time filter comes before its rows, and an InitPlan it tests first with it
    if n.as_result().and_then(|r| r.resconstantqual).is_some_and(|q| gated(s, q, id, whole)) {
        return true;
    }
    let row = |c: Option<Node<'p>>| c.is_some_and(|c| reaches(s, c, id, whole));
    let end = |c: Option<Node<'_>>| c.is_some_and(|c| drains(c, id));
    let (outer, inner) = (p.lefttree, p.righttree);
    match n.node_tag() {
        NodeTag::T_CteScan => !whole && n.as_cte_scan().is_some_and(|c| c.ctePlanId == id),
        NodeTag::T_Hash | NodeTag::T_Sort => end(outer) || row(outer),
        NodeTag::T_Agg => n.as_agg().is_some_and(|a| {
            let groups = a.numCols > 0 && a.groupingSets.is_nil() && a.chain.is_nil();
            (!whole || blocks(n)) && end(outer) || groups && row(outer)
        }),
        NodeTag::T_Material | NodeTag::T_Unique | NodeTag::T_Limit | NodeTag::T_Group | NodeTag::T_WindowAgg | NodeTag::T_IncrementalSort | NodeTag::T_Result => row(outer),
        NodeTag::T_SubqueryScan => row(n.as_subquery_scan().and_then(|s| s.subplan)),
        // each row holds an outer row; and an inner one, or it comes once the inner side ended
        NodeTag::T_NestLoop => n.as_nest_loop().is_some_and(|j| match j.join.jointype {
            JOIN_INNER | JOIN_SEMI => row(outer) || row(inner),
            JOIN_LEFT | JOIN_ANTI => row(outer) || end(inner),
            _ => false,
        }),
        // the hash is built before the first row; an unmatched inner row comes once the outer side ended
        NodeTag::T_HashJoin => n.as_hash_join().is_some_and(|j| match j.join.jointype {
            JOIN_INNER | JOIN_SEMI | JOIN_RIGHT_SEMI => row(outer) || row(inner),
            JOIN_LEFT | JOIN_ANTI => row(outer) || end(inner),
            JOIN_RIGHT | JOIN_RIGHT_ANTI => end(outer) || row(inner),
            JOIN_FULL => end(outer) || end(inner),
            _ => false,
        }),
        NodeTag::T_MergeJoin => n.as_merge_join().is_some_and(|j| matches!(j.join.jointype, JOIN_INNER)) && (row(outer) || row(inner)),
        _ => false,
    }
}

/// One-time filter `q` tests first the value of an InitPlan, or its negation, whose plan reads CTE Scan `id`: an EXISTS to its
/// first row or its end, a scalar subquery to its end.
fn gated<'p>(s: &'p PlannedStmt<'p>, q: Node<'p>, id: i32, whole: bool) -> bool {
    let q = q.as_list().map_or(Some(q), |l| (!l.is_nil()).then(|| l.nth(0)));
    let q = q.map(|q| q.as_bool_expr().filter(|b| b.boolop == BoolExprType::NOT_EXPR && b.args.len() == 1).map_or(q, |b| b.args.nth(0)));
    let Some(p) = q.and_then(|q| q.as_param()).filter(|p| p.paramkind == types_nodes::primnodes::ParamKind::PARAM_EXEC) else { return false };
    let mut hit = false;
    gravity_decompose::rerun::each_plan_node(s, &mut |n| {
        for i in n.as_plan().into_iter().flat_map(|n| n.initPlan.iter()).filter_map(|i| i.as_sub_plan()).filter(|i| i.setParam.iter().any(|x| x == p.paramid)) {
            let all = i.subLinkType == types_nodes::primnodes::SubLinkType::EXPR_SUBLINK;
            hit |= (all || !whole && i.subLinkType == types_nodes::primnodes::SubLinkType::EXISTS_SUBLINK) && gravity_decompose::rerun::subplan_root(s, i.plan_id).is_some_and(|r| drains(r, id));
        }
    });
    hit
}

/// Conjunct `q` is an uncorrelated hashed `[NOT] IN (SELECT ..)` whose plan reads CTE Scan `id` to its end.
fn set_drains(s: &PlannedStmt<'_>, q: Node<'_>, id: i32) -> bool {
    let q = q.as_bool_expr().filter(|b| b.boolop == BoolExprType::NOT_EXPR && b.args.len() == 1).map_or(q, |b| b.args.nth(0));
    let set = q.as_sub_plan().filter(|p| p.useHashTable && p.parParam.is_nil());
    set.and_then(|p| usize::try_from(p.plan_id - 1).ok()).filter(|&i| i < s.subplans.len()).and_then(|i| s.subplans.nth(i)).is_some_and(|n| drains(n, id))
}

/// An Agg that reads its input to the end before its first row.
fn blocks(n: Node<'_>) -> bool {
    use gravity_decompose::ops::shared::agg::{AGG_HASHED, AGG_PLAIN};
    n.as_agg().is_some_and(|a| a.groupingSets.is_nil() && matches!(a.aggstrategy, AGG_PLAIN | AGG_HASHED))
}

/// Read to its end, plan `n` has read a CTE Scan of plan `id` to its end.
pub(super) fn drains(n: Node<'_>, id: i32) -> bool {
    crate::stack_check();
    let Some(p) = n.as_plan() else { return false };
    match n.node_tag() {
        NodeTag::T_CteScan => n.as_cte_scan().is_some_and(|c| c.ctePlanId == id),
        NodeTag::T_Hash | NodeTag::T_Sort | NodeTag::T_Agg | NodeTag::T_Unique => p.lefttree.is_some_and(|c| drains(c, id)),
        NodeTag::T_SubqueryScan => n.as_subquery_scan().and_then(|s| s.subplan).is_some_and(|c| drains(c, id)),
        _ => false,
    }
}

/// Two writes of one statement that may write one row, in an order that is not proven PostgreSQL's: the later one finds
/// the row changed by its own command and leaves it (TM_SelfModified), so the order shows in the data.
pub(super) const DATA_ORDER: crate::admit::refusal::ShapeWhy = crate::admit::refusal::ShapeWhy("two writes of one statement into relations they may share, in an order not proven PostgreSQL's");

/// The write pipelines of the CTEs whose RETURNING rows nothing reads, which the statement's end drains. (marks.rs `drained`
/// tells a producer's readers by their slot, which another life may take again: it names a CTE with no RETURNING list too.)
fn drained<'g>(gx: &Gx<'g, '_>) -> PgVec<'g, usize> {
    let ps = gx.pipelines();
    let returns = |k: usize| gx.cte_write(k) && ps[k].ops.iter().any(|o| matches!(o, Op::Write(w) if w.returning.is_some()));
    let unread = |k: usize| !(0..ps.len()).any(|q| ps[q].desc.consumes.iter().enumerate().any(|(j, &s)| match ps[q].desc.consumes_from.get(j) {
        Some(l) => l.0 as usize == k,
        None => (0..q).rev().find(|&x| ps[x].desc.produces() == Some(s)) == Some(k),
    }));
    crate::rerun::epq::marks::drained(gx).into_iter().filter(|&k| returns(k) && unread(k)).collect_in(gx.mcx)
}

/// The statement's writes, a ModifyTable's arms as its first pipeline: (pipeline, desc).
pub(super) fn writes<'g, 'a, 'p>(gx: &'a Gx<'g, 'p>) -> PgVec<'g, (usize, &'a WriteDesc<'p>)> {
    let ps = gx.pipelines();
    let mut out: PgVec<'g, (usize, &'a WriteDesc<'p>)> = PgVec::new_in(gx.mcx);
    let mut own = false;
    for (k, p) in ps.iter().enumerate() {
        let Some(w) = p.ops.iter().find_map(|o| if let Op::Write(w) = o { Some(w) } else { None }).filter(|w| w.cmd != Cmd::Select) else { continue };
        // every write outside the CTEs is the statement's one ModifyTable's
        if !gx.cte_write(k) && core::mem::replace(&mut own, true) {
            continue;
        }
        out.push_in((k, w));
    }
    out
}

/// The relations write `w` names: its target, its result relations (an inheritance tree's children are among them) and its
/// route's root.
fn named<'g>(gx: &Gx<'g, '_>, w: &WriteDesc<'_>) -> PgVec<'g, u32> {
    core::iter::once(w.plan.target_rel).chain(w.targets.iter().map(|t| t.relid)).chain(w.route.as_ref().map(|r| r.root_relid)).collect_in(gx.mcx)
}

/// Write `w` may put a row in any leaf of its partitioned root: a routed INSERT, a MERGE, or a row that moves. Every other
/// write stays in its result relations.
fn spreads(gx: &Gx<'_, '_>, w: &WriteDesc<'_>) -> bool {
    w.route.as_ref().is_some_and(|r| (r.cross_partition || matches!(w.cmd, Cmd::Insert | Cmd::Merge)) && gx.facts.rel(r.root_relid).is_none_or(|f| f.relkind == b'p'))
}

/// Whether write `w` fires a trigger of the kinds `f` reads off a relation's facts: on a relation it names, or on any leaf
/// its rows may land in (a trigger or a foreign key may sit on one leaf alone); a moved row fires a DELETE's and an
/// INSERT's too (ExecCrossPartitionUpdate). Unknown facts or leaves fire.
///
/// A trigger whose function shows nothing of that order (`Facts::trig_shown`: the usual `NEW.updated_at := now()`) counts for
/// none.
pub(super) fn fires(gx: &Gx<'_, '_>, w: &WriteDesc<'_>, f: &dyn Fn(TrigExt) -> u8) -> bool {
    use gravity_decompose::ops::modifytable::trig_facts::{TRIG_DELETE, TRIG_INSERT};
    let moves = w.route.as_ref().is_some_and(|r| r.cross_partition);
    let bits = super::rowop::write_bits(w) | if moves { TRIG_INSERT | TRIG_DELETE } else { 0 };
    let hit = |r: u32, t: TrigExt| !t.known || f(t) & bits != 0 && {
        let t = shown(gx, r);
        !t.known || f(t) & bits != 0
    };
    named(gx, w).iter().any(|&r| hit(r, gx.facts.trig_ext(r))) || spreads(gx, w) && (!w.leaves_known || w.leaves.iter().any(|l| l.has_triggers && hit(l.relid, l.trig)))
}

/// `Facts::trig_shown` of relation `r`, asked once a lowering.
fn shown(gx: &Gx<'_, '_>, r: u32) -> TrigExt {
    let key = crate::memo::key_of(&gx.graph.pipelines);
    if let Some(Some(t)) = crate::memo::read(key, |m| m.shown_trigs.iter().find(|x| x.0 == r).map(|x| x.1)) {
        return t;
    }
    let t = gx.facts.trig_shown(r, &|e| judge(gx, e));
    crate::memo::write(key, |m| m.shown_trigs.push((r, t))); // alloc: Program
    t
}

fn judge(gx: &Gx<'_, '_>, e: Node<'_>) -> Sight {
    gravity_decompose::rerun::expr_sight(e, gx.facts, *gx.graph.pipelines.allocator())
}

/// A CHECK constraint, or a trigger's WHEN, of a relation write `w` reaches may see or change another table.
pub(super) fn checked(gx: &Gx<'_, '_>, w: &WriteDesc<'_>) -> bool {
    let key = crate::memo::key_of(&gx.graph.pipelines);
    let open = |r: u32| {
        if let Some(Some(o)) = crate::memo::read(key, |m| m.open_checks.iter().find(|x| x.0 == r).map(|x| x.1)) {
            return o;
        }
        let o = gx.facts.check_sight(r, &|e| gravity_decompose::rerun::check_sight(e, gx.facts, *gx.graph.pipelines.allocator())) == Sight::Open;
        crate::memo::write(key, |m| m.open_checks.push((r, o))); // alloc: Program
        o
    };
    named(gx, w).iter().any(|&r| open(r)) || spreads(gx, w) && (!w.leaves_known || w.leaves.iter().any(|l| open(l.relid)))
}

/// Write `w` may put its command in rows of relation `r`.
pub(super) fn may_write(gx: &Gx<'_, '_>, w: &WriteDesc<'_>, r: u32) -> bool {
    named(gx, w).contains(&r) || spreads(gx, w) && (!w.leaves_known || w.leaves.iter().any(|l| l.relid == r))
}

/// Whether writes `a` and `b` may touch one row, or a trigger function of one see or change the other's: they write a
/// common relation, a row one routes may land in a leaf the other writes, or one fires a trigger as its rows go or as it
/// starts (a function may read and write any table).
fn touch(gx: &Gx<'_, '_>, a: &WriteDesc<'_>, b: &WriteDesc<'_>) -> bool {
    let lands = |w: &WriteDesc<'_>, o: &WriteDesc<'_>| spreads(gx, w) && (!w.leaves_known || spreads(gx, o) && !o.leaves_known || {
        let to = named(gx, o);
        w.leaves.iter().any(|l| to.contains(&l.relid) || spreads(gx, o) && o.leaves.iter().any(|x| x.relid == l.relid))
    });
    let now = |w: &WriteDesc<'_>| fires(gx, w, &|t| t.before_row | t.instead_row | t.statement);
    let rb = named(gx, b);
    named(gx, a).iter().any(|r| rb.contains(r)) || lands(a, b) || lands(b, a) || now(a) || now(b)
}

/// Two writes whose statement triggers fire once for both (trigger.c: one relation, one command), before either's rows.
fn one_event(a: &WriteDesc<'_>, b: &WriteDesc<'_>) -> bool {
    let plain = |w: &WriteDesc<'_>| w.merge.is_none() && w.on_conflict.is_none() && w.route.is_none();
    plain(a) && plain(b) && a.cmd == b.cmd && a.plan.target_rel == b.plan.target_rel
}

/// Two of the statement's writes may touch one row (`touch`).
pub(super) fn touching(gx: &Gx<'_, '_>) -> bool {
    let ws = writes(gx);
    ws.iter().enumerate().any(|(i, a)| ws[i + 1..].iter().any(|b| touch(gx, a.1, b.1)))
}

/// Every two writes of the statement that may touch one row run in PostgreSQL's order here (fail closed):
/// - one reads the other's RETURNING rows, which it has all, or the one, before its first row (`after`), or row by row as
///   its own pipeline's source, here as in PostgreSQL's plan (`streams`), or where its one row reads them (`lends`);
/// - nothing reads either: the statement's own first, then the CTEs, the later plan first (post.rs `set`, `tails`; the
///   drained ones after the emit, rerun/epq/marks.rs `drained`), as ExecPostprocessPlan runs `es_auxmodifytables`;
/// - the statement reads one to its end and the other is drained after it.
pub(super) fn data(gx: &Gx<'_, '_>) -> bool {
    in_order(gx, &|_, _| false)
}

/// `data`, a pair the order of which is not proven passing where it cannot show but in a row both take (`apart`), which the
/// later of the two refuses (`WritePlan::alone`).
pub(super) fn unmet(gx: &Gx<'_, '_>) -> bool {
    in_order(gx, &|a, b| apart(gx, a, b))
}

fn in_order(gx: &Gx<'_, '_>, or: &dyn Fn(&WriteDesc<'_>, &WriteDesc<'_>) -> bool) -> bool {
    let ws = writes(gx);
    let plan_id = |k: usize| gx.graph.init_plans.iter().find(|i| i.pipeline as usize == k && matches!(i.link, SubLink::Cte)).map_or(0, |i| i.plan_id);
    let post = super::post::set(gx);
    let tails = super::post::tails(gx);
    let drained = drained(gx);
    let last = |k: usize| post.as_ref().is_some_and(|s| s.contains(&k));
    let tail = |k: usize| tails.as_ref().is_some_and(|t| t.iter().any(|g| g[0] == k));
    let main = gx.graph.stmt.and_then(|s| s.planTree);
    let ordered = |a: (usize, &WriteDesc<'_>), b: (usize, &WriteDesc<'_>)| {
        let (x, y) = (gx.cte_write(a.0), gx.cte_write(b.0));
        // both unread: the drain runs after every other pipeline
        // (the `tails` writers bind at the statement's start, where PostgreSQL's ModifyTables fire BEFORE STATEMENT triggers as
        // each starts)
        let still = one_event(a.1, b.1) || !fires(gx, a.1, &|t| t.statement) && !fires(gx, b.1, &|t| t.statement);
        let two = |p: usize, q: usize| last(p) && last(q) || still && tail(p) && tail(q) || drained.contains(&p) && drained.contains(&q) || still && tail(p) && drained.contains(&q) && plan_id(p) > plan_id(q);
        // the statement's own, `m`, before unread `c`
        let own = |c: usize| last(c) || drained.contains(&c);
        // `r` read to its end by the statement's emit, `d` drained after it
        let read = |r: usize, d: usize| drained.contains(&d) && !drained.contains(&r) && !tail(r) && main.is_some_and(|m| m.as_modify_table().is_none() && drains(m, plan_id(r)));
        let unread = match (x, y) {
            (true, true) => two(a.0, b.0) || two(b.0, a.0) || read(a.0, b.0) || read(b.0, a.0),
            (true, false) => own(a.0),
            (false, true) => own(b.0),
            (false, false) => false,
        };
        unread || after(gx, a, b) || after(gx, b, a) || streams(gx, a, b) || streams(gx, b, a) || lends(gx, a, b) || lends(gx, b, a)
    };
    ws.iter().enumerate().all(|(i, &a)| ws[i + 1..].iter().all(|&b| !touch(gx, a.1, b.1) || ordered(a, b) || or(a.1, b.1)))
}

/// Two writes of one relation, in either order, leave the same rows unless both take one row. Each reads the statement's
/// snapshot, so neither sees a row the other made, and nothing else of the statement sees one (pg_order.rs `noticed`); what
/// is left is a unique or exclusion key one frees or takes:
/// - an INSERT meets no row of an UPDATE's or of another INSERT's. A key both take raises in either order; an UPDATE that
///   changes one, or a DELETE, may free the INSERT's;
/// - of two UPDATEs one may change such keys, beside a DELETE none.
///
/// ON CONFLICT DO NOTHING finds the keys an UPDATE of none leaves where they are. DO UPDATE and MERGE look for the other's
/// rows, and a RETURNING of `ctid` reads where a row went: no.
fn apart(gx: &Gx<'_, '_>, a: &WriteDesc<'_>, b: &WriteDesc<'_>) -> bool {
    use gravity_decompose::ops::shared::modifytable::TargetKind::{Heap, Partitioned};
    use Cmd::{Delete, Insert, Update};
    let nothing = |w: &WriteDesc<'_>| w.on_conflict.as_ref().is_some_and(|oc| !oc.update);
    let plain = |w: &WriteDesc<'_>| w.merge.is_none() && (w.on_conflict.is_none() || nothing(w)) && !places(w) && w.targets.iter().all(|t| matches!(t.kind, Heap | Partitioned));
    plain(a) && plain(b) && match (a.cmd, b.cmd) {
        (Insert, Insert) => !nothing(a) && !nothing(b),
        (Delete, Delete) => true,
        (Insert, Update) | (Delete, Update) => !rekeys(gx, b),
        (Update, Insert) | (Update, Delete) => !rekeys(gx, a),
        (Update, Update) => !rekeys(gx, a) || !rekeys(gx, b),
        _ => false,
    }
}

/// A RETURNING list of write `w` reads a row's place or a system column of it (but tableoid).
fn places(w: &WriteDesc<'_>) -> bool {
    fn sys(n: Node<'_>) -> bool {
        crate::stack_check();
        let mut hit = n.as_var().is_some_and(|v| v.varattno < 0 && v.varattno != -6);
        let known = gravity_decompose::expr::kids(n, &mut |k| hit |= sys(k));
        hit || !known
    }
    w.returning.into_iter().chain(w.targets.iter().filter_map(|t| t.returning)).flat_map(|l| l.iter()).any(sys)
}

/// UPDATE `w` may change a key of a unique or exclusion index of a relation it writes (its SET list, its BEFORE ROW triggers,
/// a generated column), or move a row to another partition. An index over an expression or a part of the rows counts.
fn rekeys(gx: &Gx<'_, '_>, w: &WriteDesc<'_>) -> bool {
    use gravity_decompose::ops::modifytable::trig_facts::TRIG_UPDATE;
    w.route.as_ref().is_some_and(|r| r.cross_partition) || w.targets.iter().any(|t| {
        let Some(set) = t.set else { return true };
        let trig = gx.facts.trig_ext(t.relid);
        let own = match trig.known && trig.before_row & TRIG_UPDATE == 0 {
            true => Some(Vec::new()), // alloc: Cold
            false => gx.facts.trig_sets(t.relid, &|e| judge(gx, e)),
        };
        let Some(own) = own else { return true };
        let sets = |a: i16| set.iter().any(|x| x == i32::from(a)) || own.contains(&a) || t.generated.iter().any(|g| g.0 == a);
        t.indexes.iter().filter(|i| i.unique || i.exclusion || !i.known).any(|i| !i.known || i.partial || i.expression || gx.facts.index(i.indexid).is_none_or(|f| f.keys().iter().any(|&k| k <= 0 || sets(k))))
    })
}

/// The order two writes queue their AFTER ROW and AFTER STATEMENT events in may show: two of them queue any, and one's act.
/// Checks alone (a foreign key's) raise or pass whatever their order. An UPDATE that changes no unique key queues nothing for
/// the keys that refer to its table.
pub(super) fn events_show(gx: &Gx<'_, '_>) -> bool {
    use gravity_decompose::ops::modifytable::trig_facts::{AfterRow, TRIG_DELETE, TRIG_INSERT, TRIG_UPDATE};
    let (mut queue, mut act) = (0, false);
    for (_, w) in writes(gx) {
        let moves = w.route.as_ref().is_some_and(|r| r.cross_partition);
        let bits = super::rowop::write_bits(w) | if moves { TRIG_INSERT | TRIG_DELETE } else { 0 };
        let keyed = bits & TRIG_UPDATE != 0 && (w.cmd != Cmd::Update || rekeys(gx, w));
        let mut all = AfterRow::default();
        let leaves = w.leaves.iter().filter(|l| spreads(gx, w) && l.has_triggers).map(|l| l.relid);
        for r in named(gx, w).into_iter().chain(leaves) {
            let t = after_row(gx, r);
            all = AfterRow { acts: all.acts | t.acts, checks: all.checks | t.checks, acts_key: all.acts_key || t.acts_key, checks_key: all.checks_key || t.checks_key };
        }
        let blind = spreads(gx, w) && !w.leaves_known;
        let acts = blind || all.acts & bits != 0 || keyed && all.acts_key || fires(gx, w, &|t| t.statement | t.transition);
        queue += usize::from(acts || all.checks & bits != 0 || keyed && all.checks_key);
        act |= acts;
    }
    queue > 1 && act
}

/// `Facts::after_row` of relation `r`, asked once a lowering.
fn after_row(gx: &Gx<'_, '_>, r: u32) -> gravity_decompose::ops::modifytable::trig_facts::AfterRow {
    let key = crate::memo::key_of(&gx.graph.pipelines);
    if let Some(Some(t)) = crate::memo::read(key, |m| m.after_rows.iter().find(|x| x.0 == r).map(|x| x.1)) {
        return t;
    }
    let t = match gx.facts.trig_ext(r) {
        t if t.known && t.after_row == 0 => Default::default(),
        _ => gx.facts.after_row(r, &|e| judge(gx, e)),
    };
    crate::memo::write(key, |m| m.after_rows.push((r, t))); // alloc: Program
    t
}

/// Write `x`, a CTE's, has written its one row, or all of them, before write `y`, which reads its RETURNING rows, writes
/// its first.
pub(super) fn after(gx: &Gx<'_, '_>, x: (usize, &WriteDesc<'_>), y: (usize, &WriteDesc<'_>)) -> bool {
    let Some(((id, top), s)) = read_by(gx, x, y).zip(gx.graph.stmt) else { return false };
    match super::rowop::one_row(gx, x.0, x.1) || values_row(gx, x.0) {
        true => reaches(s, top, id, false),
        false => reaches(s, top, id, true) && read_whole(gx, x.0, y.0),
    }
}

/// Write `y`, the statement's own, is of one row made of no input (`INSERT .. VALUES (..)`, its ON CONFLICT arm too), and
/// CTE `x` is pulled and read by nothing else (another CTE that reads it may run first): here as in PostgreSQL `x` runs
/// where that one row's expressions first read it, else once `y` ended.
fn lends(gx: &Gx<'_, '_>, x: (usize, &WriteDesc<'_>), y: (usize, &WriteDesc<'_>)) -> bool {
    let ps = gx.pipelines();
    let feeds = gx.with_producers([y.0]);
    let alone = || ps[x.0].desc.produces().is_some_and(|s| (0..ps.len()).all(|q| q == x.0 || feeds.contains(&q) || !ps[q].desc.consumes.contains(&s)));
    gx.cte_write(x.0) && !gx.cte_write(y.0) && values_row(gx, y.0) && crate::frame::iface::cte_pulled_write(gx, x.0) && alone()
}

/// A hash build or a merge join's sorted inner that pulls a writing CTE runs before its join here, where PostgreSQL fetches
/// the join's first outer row first and reads no inner beside an empty outer (nodeHashjoin.c HJ_BUILD_HASHTABLE,
/// nodeMergejoin.c EXEC_MJ_INITIALIZE_OUTER): the CTE's events then queue after the other write's, not before. Not where no
/// other write has a row, or a statement trigger, without a row of that CTE.
pub(super) fn skips(gx: &Gx<'_, '_>) -> bool {
    use JoinType::{JOIN_FULL, JOIN_RIGHT, JOIN_RIGHT_ANTI};
    let ps = gx.pipelines();
    let writes = writes(gx);
    let first = |q: usize| ps[q].ops.iter().any(|o| match o {
        Op::Join(JoinDesc::Probe { outer_first, .. }) => *outer_first,
        Op::Join(JoinDesc::Merge { jointype, .. }) => !matches!(jointype, JOIN_RIGHT | JOIN_RIGHT_ANTI | JOIN_FULL),
        _ => false,
    });
    let builds = |b: usize| ps[b].desc.breaker().is_some_and(|k| matches!(k.kind, BreakerKind::HashBuild | BreakerKind::Sort));
    let source = |q: usize, t: u8| matches!(ps[q].source, Source::Breaker { slot } if slot == t);
    let joined = |b: usize| ps[b].desc.produces().is_some_and(|t| (0..ps.len()).any(|q| first(q) && !source(q, t) && gx.life_of(q, t).is_some_and(|l| l.0 as usize == b)));
    let skipped = |x: usize| (0..ps.len()).any(|b| b != x && builds(b) && joined(b) && gx.with_producers([b]).contains(&x));
    let needs = |x: (usize, &WriteDesc<'_>), y: (usize, &WriteDesc<'_>)| read_by(gx, x, y).zip(gx.graph.stmt).is_some_and(|((id, top), s)| reaches(s, top, id, false));
    let still = |w: &WriteDesc<'_>| !fires(gx, w, &|t| t.statement | t.transition);
    writes.iter().any(|&x| gx.cte_write(x.0) && skipped(x.0) && !writes.iter().all(|&y| y.0 == x.0 || still(x.1) && still(y.1) && needs(x, y)))
}

/// CTE `x`'s plan id and write `y`'s child plan, `x` with a RETURNING list.
fn read_by<'p>(gx: &Gx<'_, 'p>, x: (usize, &WriteDesc<'_>), y: (usize, &WriteDesc<'_>)) -> Option<(i32, Node<'p>)> {
    let id = gx.graph.init_plans.iter().find(|i| i.pipeline as usize == x.0 && matches!(i.link, SubLink::Cte)).map(|i| i.plan_id)?;
    x.1.returning.map(|_| ())?;
    Some((id, plan_of(gx, y.0)?))
}

/// Write `y` writes for each row its CTE Scan of `x` pulls before it pulls the next, here and in its plan: only a Subquery
/// Scan or a Result between the two, `y`'s pipeline filtering and projecting `x`'s pulled store.
fn streams(gx: &Gx<'_, '_>, x: (usize, &WriteDesc<'_>), y: (usize, &WriteDesc<'_>)) -> bool {
    fn plain(n: Node<'_>, id: i32) -> bool {
        match n.node_tag() {
            NodeTag::T_CteScan => n.as_cte_scan().is_some_and(|c| c.ctePlanId == id),
            NodeTag::T_Result => n.as_plan().and_then(|p| p.lefttree).is_some_and(|c| plain(c, id)),
            NodeTag::T_SubqueryScan => n.as_subquery_scan().and_then(|s| s.subplan).is_some_and(|c| plain(c, id)),
            _ => false,
        }
    }
    let ps = gx.pipelines();
    let Some((id, top)) = read_by(gx, x, y) else { return false };
    let s = ps[x.0].desc.produces();
    let source = matches!(ps[y.0].source, Source::Breaker { slot } if Some(slot) == s);
    let ops = ps[y.0].ops.iter().take_while(|o| !matches!(o, Op::Write(_))).all(|o| matches!(o, Op::Filter(_) | Op::Gate(_) | Op::Project(_)));
    let readers = (0..ps.len()).filter(|&q| s.is_some_and(|s| ps[q].desc.consumes.contains(&s))).count();
    plain(top, id) && source && ops && readers == 1 && crate::frame::iface::cte_pulled_write(gx, x.0)
}

/// Every read of `x`'s rows that feeds write pipeline `y` is a hash build's, a hashed SubPlan's set's, a sort's or an aggregate's, whole: `y` itself
/// (its nest inners among it) pulls none of them row by row.
fn read_whole(gx: &Gx<'_, '_>, x: usize, y: usize) -> bool {
    let ps = gx.pipelines();
    let Some(s) = ps[x].desc.produces() else { return false };
    let feeds = gx.with_producers([y]);
    let whole = |q: usize| {
        let set = matches!(ps[q].ops.last(), Some(Op::SubPlan(d)) if matches!(d.form, SubForm::Build));
        let sink = set || ps[q].desc.breaker().is_some_and(|b| matches!(b.kind, BreakerKind::HashBuild | BreakerKind::HashAgg | BreakerKind::PlainAgg | BreakerKind::Sort | BreakerKind::Distinct));
        let plain = ps[q].ops.iter().all(|o| matches!(o, Op::Filter(_) | Op::Project(_) | Op::Sort(_) | Op::Join(JoinDesc::Build { .. })) || matches!(o, Op::SubPlan(d) if matches!(d.form, SubForm::Build)));
        sink && plain && matches!(ps[q].source, Source::Breaker { slot } if slot == s)
    };
    !ps[y].desc.consumes.contains(&s) && feeds.iter().filter(|&&q| q != x && ps[q].desc.consumes.contains(&s)).all(|&q| whole(q))
}
