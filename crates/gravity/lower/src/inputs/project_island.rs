//! Root islands: a target entry of a projection that provably runs on a page of rows per pipeline run is evaluated through
//! one call of the expression interpreter (gravity_expr `Builder::compile_root_island`), not lowered inline: the program's
//! first execution lowers, verifies and compiles one call in place of the whole tree. `root_island` is the one predicate:
//! the content key (key.rs: the entry's by-value constants hashed by value, as an island's), the front key's filing (exec
//! admit: a hit needs them equal, `island_consts`) and lowerv4's projection step (step/project.rs) all ask it, from the
//! graph alone (no estimate, no run-time datum). Where the builder then declines the island (`Builder::island`'s own
//! refusals: too many columns, an external image), the entry lowers inline and its constants are words the key also
//! hashes: more keys, never a wrong program. `PGRUST_GRAVITY_PROJECT_ISLAND=off` (exec admit, read once before the first
//! key) turns it off for the key and the builder together.
use core::sync::atomic::{AtomicBool, Ordering};

use gravity_decompose::join::JoinDesc;
use gravity_decompose::ops::shared::sort::SortForm;
use gravity_decompose::ops::shared::subplan::{SubForm, SubPlanDesc};
use gravity_decompose::{Am, Bound, Op, PipelineGraph, PipelineNode, Source};
use types_nodes::jointype::JoinType;
use types_nodes::primnodes::{ParamKind, VarReturningType};
use types_nodes::{Node, NodeTag};

/// The rows a projection may run on per pipeline run to be a root island's: an interpreter call per row costs about what the
/// lowered tree saves in compile time only for a page of rows.
pub const PAGE_ROWS: u64 = 256;

/// The smallest entry worth a root island: below it the lowered tree is a few instructions, which one host call would not
/// undercut.
pub const MIN_NODES: usize = 4;

/// The ops a key walk tracks per pipeline (key.rs `few_mask`'s bit per op); a projection past them is never a root island.
pub const MAX_OPS: usize = 128;

static ON: AtomicBool = AtomicBool::new(true);

/// Root islands on or off for every key and lowering from here on (exec admit's lever, set before the first key).
pub fn set_project_island(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

pub fn project_island_on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Whether entry `entry` (a TargetEntry or its expression) of the projection at op `j` of graph pipeline `k` is evaluated
/// as a root island: the projection runs on at most `PAGE_ROWS` rows per run (`few_rows`) and the entry is worth one
/// (`worth`).
pub fn root_island(graph: &PipelineGraph<'_>, k: usize, j: usize, entry: Node<'_>) -> bool {
    few_rows(graph, k, j) && worth(entry)
}

/// Whether any projection entry of `graph` is a root island.
pub fn any(graph: &PipelineGraph<'_>) -> bool {
    let mut hit = false;
    each_entry(graph, &mut |_| hit = true);
    hit
}

/// Every by-value non-NULL constant under a root-island entry of `graph`: the program's own Const nodes, never words.
pub fn island_consts<'p>(graph: &PipelineGraph<'p>, f: &mut dyn FnMut(Node<'p>)) {
    each_entry(graph, &mut |e| {
        gravity_decompose::expr::walk(e, &mut |n| {
            if n.as_const().is_some_and(|c| c.constbyval && !c.constisnull) {
                f(n);
            }
            true
        });
    });
}

fn each_entry<'p>(graph: &PipelineGraph<'p>, f: &mut dyn FnMut(Node<'p>)) {
    if !project_island_on() {
        return;
    }
    for (k, p) in graph.pipelines.iter().enumerate() {
        for (j, op) in p.ops.iter().enumerate().take(MAX_OPS) {
            let Op::Project(list) = op else { continue };
            if few_rows(graph, k, j) {
                list.iter().filter(|&e| worth(e)).for_each(&mut *f);
            }
        }
    }
}

/// Bit `j` for each op `j` of graph pipeline `k` that is a `few_rows` projection (key.rs reads it per pipeline).
pub fn few_mask(graph: &PipelineGraph<'_>, k: usize) -> u128 {
    let Some(p) = graph.pipelines.get(k).filter(|_| project_island_on()) else { return 0 };
    (0..p.ops.len().min(MAX_OPS)).filter(|&j| few_rows(graph, k, j)).fold(0, |m, j| m | 1u128 << j)
}

/// Whether op `j` of graph pipeline `k` is a projection that runs on at most `PAGE_ROWS` rows per run of the pipeline,
/// decided from the graph alone, in a graph no pool thread runs a part of. An embedded inner (lowerv4 numbers it past the
/// graph pipelines) is a rerun and never one.
pub fn few_rows(graph: &PipelineGraph<'_>, k: usize, j: usize) -> bool {
    let Some(p) = graph.pipelines.get(k) else { return false };
    if !project_island_on() || j >= MAX_OPS || !matches!(p.ops.get(j), Some(Op::Project(_))) {
        return false;
    }
    // a rerun pipeline runs once per outer row: its page is per run, its rows are not
    if graph.reruns.iter().any(|r| r.pipelines.contains(&(k as u16))) {
        return false;
    }
    // an island keeps every heap source of the program on the leader (lowerv4 hir.rs `hosted_serial` asks every expression of
    // the program, Px::hosted_unsafe): only where no source could run on a pool thread is that no change
    let own = matches!(p.source, Source::Index { am: Am::Heap, .. } | Source::Breaker { .. } | Source::Const | Source::Values { .. });
    if !own || !graph.pipelines.iter().all(serial_sources) {
        return false;
    }
    // a RETURNING list's images and the written row are the write's (step/project.rs `ret`)
    if p.ops[..j].iter().any(|op| matches!(op, Op::Write(_))) {
        return false;
    }
    after(&p.ops[j + 1..]).or_else(|| before(graph, p, j)).is_some_and(|n| n <= PAGE_ROWS)
}

/// The rows a constant LIMIT (no ties) after the projection lets it run on: reached through steps that hand on at least one
/// row for every row they take (a projection, a LEFT nested loop), the loop stops after `count + offset` rows.
fn after(ops: &[Op<'_>]) -> Option<u64> {
    for op in ops {
        match op {
            Op::Project(_) | Op::Join(JoinDesc::Nest { jointype: JoinType::JOIN_LEFT, .. }) => {}
            Op::Limit { count, offset, ties: None } => return page(count, offset),
            _ => return None,
        }
    }
    None
}

/// The rows the source hands the projection, through steps that never add one: a constant source's one row, a VALUES list's
/// rows, a top-k sort's page (no ties).
fn before(graph: &PipelineGraph<'_>, p: &PipelineNode<'_>, j: usize) -> Option<u64> {
    if !p.ops[..j].iter().all(|op| matches!(op, Op::Filter(_) | Op::Gate(_) | Op::Project(_) | Op::Limit { .. })) {
        return None;
    }
    match &p.source {
        Source::Const => Some(1),
        Source::Values { lists, .. } => Some(lists.len() as u64),
        Source::Breaker { slot } => {
            let producer = graph.pipelines.get(usize::from(graph.breakers.get(usize::from(*slot))?.producer))?;
            match producer.ops.last() {
                Some(Op::Sort(s)) => match &s.form {
                    SortForm::TopK { count, offset, ties: false } => page(count, offset),
                    _ => None,
                },
                _ => None,
            }
        }
        _ => None,
    }
}

fn page(count: &Bound<'_>, offset: &Bound<'_>) -> Option<u64> {
    let Bound::Const(n) = count else { return None };
    let skip = match offset {
        Bound::All => 0,
        Bound::Const(o) => u64::try_from(*o).ok()?,
        Bound::Expr(_) => return None,
    };
    u64::try_from(*n).ok()?.checked_add(skip)
}

/// No source of `p` or of an inner it embeds scans a heap or columnar range a pool thread may split (a range, a bitmap
/// walk, a sample).
fn serial_sources(p: &PipelineNode<'_>) -> bool {
    crate::stack_check();
    !matches!(p.source, Source::Range { .. } | Source::Bitmap { .. } | Source::Sample { .. })
        && p.ops.iter().all(|op| match op {
            Op::Join(JoinDesc::Nest { inner, .. }) | Op::SubPlan(SubPlanDesc { form: SubForm::Nested { inner }, .. }) => serial_sources(inner),
            _ => true,
        })
}

/// Whether the entry (a TargetEntry or its expression) is worth a root island: at least `MIN_NODES` nodes with a call, a
/// CASE, a COALESCE or a coercion among them, and nothing the island or the lowerer around it would refuse or claim: a
/// whole-row, system, outer-level or RETURNING column, a parameter other than an extern one, an aggregate, window or
/// grouping cell, a SubPlan (an island runs its arguments first), a set-returning call, an `= ANY` (the lowerer's claim),
/// a node that compiles to an island already (`island_capable`), the write-side forms, or a node the walk does not know.
pub fn worth(entry: Node<'_>) -> bool {
    let e = entry.as_target_entry().map_or(entry, |t| t.expr);
    let (mut nodes, mut calls, mut ok) = (0usize, false, true);
    let known = gravity_decompose::expr::walk(e, &mut |n| {
        nodes += 1;
        ok &= !gravity_expr::nodes::island_capable(n)
            && match n.node_tag() {
                NodeTag::T_Var => n.as_var().is_some_and(|v| v.varattno > 0 && v.varlevelsup == 0 && v.varreturningtype == VarReturningType::VAR_RETURNING_DEFAULT),
                NodeTag::T_Param => n.as_param().is_some_and(|p| p.paramkind == ParamKind::PARAM_EXTERN),
                NodeTag::T_FuncExpr => n.as_func_expr().is_some_and(|f| !f.funcretset),
                NodeTag::T_OpExpr => n.as_op_expr().is_some_and(|o| !o.opretset),
                NodeTag::T_Aggref | NodeTag::T_WindowFunc | NodeTag::T_GroupingFunc | NodeTag::T_SubPlan | NodeTag::T_AlternativeSubPlan | NodeTag::T_SubLink
                | NodeTag::T_ScalarArrayOpExpr | NodeTag::T_CurrentOfExpr | NodeTag::T_NextValueExpr | NodeTag::T_ReturningExpr
                | NodeTag::T_MergeSupportFunc | NodeTag::T_SetToDefault | NodeTag::T_List => false,
                _ => true,
            };
        calls |= matches!(n.node_tag(), NodeTag::T_FuncExpr | NodeTag::T_OpExpr | NodeTag::T_DistinctExpr | NodeTag::T_NullIfExpr | NodeTag::T_CaseExpr | NodeTag::T_CoalesceExpr | NodeTag::T_CoerceViaIO | NodeTag::T_CoerceToDomain);
        ok
    });
    known && ok && calls && nodes >= MIN_NODES
}

#[cfg(test)]
mod tests {
    use super::*;
    use gravity_program::{Arena, ArenaRef, End, Pipeline, Reason, SiteDesc};
    use mcx::{Mcx, MemoryContext};
    use types_nodes::list::NodeList;

    const INT4OID: u32 = 23;
    const TEXTOID: u32 = 25;

    fn cx() -> Mcx<'static> {
        Box::leak(Box::new(MemoryContext::new("project_island test"))).mcx() // alloc: Cold
    }

    fn arena() -> ArenaRef {
        Box::leak(Box::new(Arena::new(1 << 24))).handle() // alloc: Cold
    }

    fn var(m: Mcx<'static>, attno: i16) -> Node<'static> {
        Node::mk_var(m, 1, attno, INT4OID, -1, 0, 0).unwrap()
    }

    fn int4(m: Mcx<'static>, v: i32) -> Node<'static> {
        Node::mk_const(m, INT4OID, -1, 0, 4, datum::Datum::from_i32(v), false, true).unwrap()
    }

    fn op(m: Mcx<'static>, f: u32, args: &[Node<'static>]) -> Node<'static> {
        Node::mk(m, types_nodes::primnodes::OpExpr { opno: 0, opfuncid: f, opresulttype: INT4OID, opretset: false, opcollid: 0, inputcollid: 0, args: NodeList::from_slice(m, args).unwrap(), location: -1 }).unwrap()
    }

    /// `(a + 1) * (b - 2)`: seven nodes, three calls.
    fn worthy(m: Mcx<'static>) -> Node<'static> {
        op(m, 141, &[op(m, 177, &[var(m, 1), int4(m, 1)]), op(m, 181, &[var(m, 2), int4(m, 2)])])
    }

    fn tlist(m: Mcx<'static>, exprs: &[Node<'static>]) -> &'static NodeList<'static> {
        let tes: Vec<Node<'static>> = exprs.iter().enumerate().map(|(i, &e)| Node::mk_target_entry(m, e, i as i16 + 1, None, false).unwrap()).collect(); // alloc: Cold
        mcx::alloc_leak_in(m, NodeList::from_slice(m, &tes).unwrap()).unwrap()
    }

    fn pipe(a: ArenaRef, source: Source<'static>, ops: Vec<Op<'static>>) -> PipelineNode<'static> {
        let mut p = PipelineNode::new(a, 1, source, Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite));
        ops.into_iter().for_each(|o| p.push(o));
        p
    }

    fn graph(a: ArenaRef, pipes: Vec<PipelineNode<'static>>) -> PipelineGraph<'static> {
        let mut g = PipelineGraph::new(a);
        pipes.into_iter().for_each(|p| g.pipelines.push(p));
        g
    }

    fn limit(n: i64, o: Option<i64>) -> Op<'static> {
        Op::Limit { count: Bound::Const(n), offset: o.map_or(Bound::All, Bound::Const), ties: None }
    }

    fn range(a: ArenaRef) -> Source<'static> {
        Source::Range { site: SiteDesc::none_in(a), am: Am::Heap, scanrelid: 1, relid: 7 }
    }

    /// A breaker source fed by a projection pipeline over a constant source (the producer's last op decides `before`).
    fn graph_over_breaker(a: ArenaRef, m: Mcx<'static>, ops: Vec<Op<'static>>) -> PipelineGraph<'static> {
        let producer = pipe(a, Source::Const, vec![Op::Project(tlist(m, &[var(m, 1)]))]); // alloc: Cold
        graph(a, vec![producer, pipe(a, Source::Breaker { slot: 0 }, ops)]) // alloc: Cold
    }

    #[test]
    fn the_rule() {
        let (a, m) = (arena(), cx());
        let tl = tlist(m, &[worthy(m)]);
        let at = |g: &PipelineGraph<'static>, k: usize, j: usize| root_island(g, k, j, tl.nth(0));
        // a projection before a constant LIMIT, through projections and LEFT nested loops (a breaker source: the rule)
        let g = graph_over_breaker(a, m, vec![Op::Project(tl), limit(10, None)]); // alloc: Cold
        assert!(at(&g, 1, 0), "Project, Limit 10");
        let g = graph_over_breaker(a, m, vec![Op::Project(tl), Op::Project(tlist(m, &[var(m, 1)])), limit(200, Some(56))]); // alloc: Cold
        assert!(at(&g, 1, 0), "Project, Project, Limit 200 OFFSET 56: 256 rows");
        let g = graph_over_breaker(a, m, vec![Op::Project(tl), limit(200, Some(57))]); // alloc: Cold
        assert!(!at(&g, 1, 0), "257 rows");
        let g = graph_over_breaker(a, m, vec![Op::Project(tl), Op::Filter(int4(m, 1)), limit(10, None)]); // alloc: Cold
        assert!(!at(&g, 1, 0), "a filter between the projection and the LIMIT");
        let ties = Some(gravity_decompose::ops::TieDesc { keys: gravity_program::ArenaVec::new_in(a), colls: gravity_program::ArenaVec::new_in(a), rows: gravity_program::ArenaVec::new_in(a), over: 0 });
        let g = graph_over_breaker(a, m, vec![Op::Project(tl), Op::Limit { count: Bound::Const(10), offset: Bound::All, ties }]); // alloc: Cold
        assert!(!at(&g, 1, 0), "WITH TIES");
        let g = graph_over_breaker(a, m, vec![Op::Project(tl), Op::Limit { count: Bound::Expr(int4(m, 10)), offset: Bound::All, ties: None }]); // alloc: Cold
        assert!(!at(&g, 1, 0), "a parametrized LIMIT");
        let g = graph_over_breaker(a, m, vec![Op::Project(tl)]); // alloc: Cold
        assert!(!at(&g, 1, 0), "no LIMIT over a breaker that is no top-k");
        let g = graph_over_breaker(a, m, vec![Op::Project(tl), limit(10, None)]); // alloc: Cold
        assert!(!at(&g, 1, 1), "the LIMIT is no projection");
        // a rerun member
        let mut g = graph_over_breaker(a, m, vec![Op::Project(tl), limit(10, None)]); // alloc: Cold
        let mut pipes = gravity_program::ArenaVec::new_in(a);
        pipes.push(1u16);
        g.reruns.push(gravity_decompose::graph::Rerun { node_id: 1, plan_id: 1, pipelines: pipes, slots: [0; 4] });
        assert!(!at(&g, 1, 0), "a rerun member");
        // a range source: its own, or any pipeline's of the program (the island keeps them all on the leader)
        let g = graph(a, vec![pipe(a, range(a), vec![Op::Project(tl), limit(10, None)])]); // alloc: Cold
        assert!(!at(&g, 0, 0), "a range source");
        let mut g = graph_over_breaker(a, m, vec![Op::Project(tl), limit(10, None)]); // alloc: Cold
        g.pipelines.push(pipe(a, range(a), vec![])); // alloc: Cold
        assert!(!at(&g, 1, 0), "another pipeline's range source");
        // a constant source and a small VALUES list, whatever follows; a long list does not
        let g = graph(a, vec![pipe(a, Source::Const, vec![Op::Project(tl)])]); // alloc: Cold
        assert!(at(&g, 0, 0), "a constant source");
        let rows = |n: usize| -> &'static NodeList<'static> { mcx::alloc_leak_in(m, NodeList::from_slice(m, &vec![tlist(m, &[int4(m, 1)]).nth(0); n]).unwrap()).unwrap() }; // alloc: Cold
        let g = graph(a, vec![pipe(a, Source::Values { scanrelid: 1, lists: rows(3) }, vec![Op::Filter(int4(m, 1)), Op::Project(tl)])]); // alloc: Cold
        assert!(at(&g, 0, 1), "three VALUES rows");
        let g = graph(a, vec![pipe(a, Source::Values { scanrelid: 1, lists: rows(300) }, vec![Op::Project(tl)])]); // alloc: Cold
        assert!(!at(&g, 0, 0), "300 VALUES rows");
        // the lever
        set_project_island(false);
        let g = graph(a, vec![pipe(a, Source::Const, vec![Op::Project(tl)])]); // alloc: Cold
        assert!(!at(&g, 0, 0) && !any(&g) && few_mask(&g, 0) == 0, "off");
        set_project_island(true);
        assert!(any(&g) && few_mask(&g, 0) == 1, "on again");
    }

    #[test]
    fn worth_it() {
        let m = cx();
        assert!(worth(worthy(m)), "(a + 1) * (b - 2)");
        assert!(worth(tlist(m, &[worthy(m)]).nth(0)), "through its TargetEntry");
        assert!(!worth(var(m, 1)), "a bare column");
        assert!(!worth(int4(m, 1)), "a constant");
        assert!(!worth(op(m, 177, &[var(m, 1), int4(m, 1)])), "three nodes");
        let whole = Node::mk_var(m, 1, 0, INT4OID, -1, 0, 0).unwrap();
        assert!(!worth(op(m, 141, &[op(m, 177, &[whole, int4(m, 1)]), int4(m, 2)])), "a whole-row column");
        let exec = Node::mk(m, types_nodes::primnodes::Param { paramkind: ParamKind::PARAM_EXEC, paramid: 1, paramtype: INT4OID, paramtypmod: -1, paramcollid: 0, location: -1 }).unwrap();
        assert!(!worth(op(m, 141, &[op(m, 177, &[exec, int4(m, 1)]), int4(m, 2)])), "an executor parameter");
        let ext = Node::mk(m, types_nodes::primnodes::Param { paramkind: ParamKind::PARAM_EXTERN, paramid: 1, paramtype: INT4OID, paramtypmod: -1, paramcollid: 0, location: -1 }).unwrap();
        assert!(worth(op(m, 141, &[op(m, 177, &[ext, int4(m, 1)]), var(m, 2)])), "an extern parameter");
        let txt = Node::mk(m, types_nodes::primnodes::CoerceViaIO { arg: op(m, 141, &[op(m, 177, &[var(m, 1), int4(m, 1)]), int4(m, 2)]), resulttype: TEXTOID, resultcollid: 0, coerceformat: types_nodes::primnodes::CoercionForm::COERCE_EXPLICIT_CAST, location: -1 }).unwrap();
        assert!(worth(txt), "a cast over arithmetic");
    }
}
