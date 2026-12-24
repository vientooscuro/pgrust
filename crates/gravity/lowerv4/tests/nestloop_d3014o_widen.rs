//! D3014O nest.parallel (ops/nestloop/widen.rs): an embedded nest inner's plain btree probe whose outer reaches an
//! order-free end is marked `SiteKind::IndexSource { worker: true }` (a worker probes it through the frozen index image,
//! hosts index_probe.rs); a plain index scan, which no nest re-opens, is never marked.
use gravity_lowerv4_it as common;

use gravity_program::SiteKind;

fn text(rel: &str) -> String {
    let p = common::plans_dir().join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The program's index sites, each with its worker bit.
fn index_sites(rel: &str) -> Vec<(u32, bool)> {
    let l = common::lower_fixture(&text(rel)).expect("decomposes").unwrap_or_else(|r| panic!("{rel} refused: {r:?}"));
    l.descs.sites.iter().filter_map(|s| match s.kind {
        SiteKind::IndexSource { worker, .. } => Some((s.index, worker)),
        _ => None,
    }).collect()
}

/// tpch-003: the customer x orders rows probe lineitem by `l_orderkey = o_orderkey` (a nest whose inner is a bare btree
/// probe), the rows reaching a hash aggregate (the sort and LIMIT above it read its groups): the probe's site is marked.
#[test]
fn a_nest_inner_btree_probe_under_an_order_free_end_is_marked() {
    let sites = index_sites("tpch-003.plan");
    assert!(!sites.is_empty(), "tpch-003 has an index site");
    assert!(sites.iter().all(|s| s.1), "tpch-003's nest inner probe is a worker probe: {sites:?}");
}

/// bench-018: a range over the primary key read by an index scan that drives its pipeline (no nest): never marked.
#[test]
fn a_plain_index_scan_is_not_marked() {
    let sites = index_sites("bench-018.plan");
    assert!(!sites.is_empty(), "bench-018 has an index site");
    assert!(sites.iter().all(|s| !s.1), "bench-018's index scan is not a worker probe: {sites:?}");
}

/// bench-130: the inner probe sits under a Memoize of one int4 key (D3014 M2: each worker keeps its own memo table, exec
/// ops/memoize/proto.rs): marked, and the memo's Cache proto carries its key's hash equality operator (int4eq's `=`, 96)
/// and collation (none) for the leader to resolve the key functions a worker calls.
#[test]
fn a_memoized_inner_is_marked_with_its_key_for_the_leader() {
    let sites = index_sites("bench-130.plan");
    assert!(!sites.is_empty() && sites.iter().all(|s| s.1), "bench-130's memoized probe is a worker probe: {sites:?}");
    let l = common::lower_fixture(&text("bench-130.plan")).expect("decomposes").unwrap_or_else(|r| panic!("bench-130 refused: {r:?}"));
    let memo: Vec<u64> = l.descs.v4.protos.iter().filter(|p| p.kind == gravity_program::protos::ProtoKind::Cache).map(|p| p.arg).collect();
    assert_eq!(memo, vec![96], "one memo, its one key's operator in the proto's arg (collation 0 in the high half)");
}

/// tpch-008 (D3014 phase 3): the filtered orders rows probe one hash table, probe lineitem by a nest step, then probe a
/// second hash table outer-first (PostgreSQL reads the outer's first row before it builds that table) on their way to a
/// sort. The probe and the nest ahead of the second probe raise on no row (effects/visible.rs `joins_quiet`), so no row
/// order decides an error at any width: every nest inner probe of the pipeline is marked, the memoized ones too.
#[test]
fn a_nest_ahead_of_an_outer_first_probe_is_marked() {
    let sites = index_sites("tpch-008.plan");
    assert!(sites.len() >= 3, "tpch-008 has its three nest inner index sites: {sites:?}");
    assert!(sites.iter().all(|s| s.1), "tpch-008's nest inner probes are worker probes: {sites:?}");
}

/// One worker probe as lowered: the program pipeline it names, that pipeline's `pass_of`, and the graph pipeline the two
/// come from.
#[derive(Debug, PartialEq)]
struct Named {
    index: u32,
    pipeline: usize,
    pass_of: Option<usize>,
    graph: usize,
}

/// Every worker probe of `plan`'s lowering, each checked against the decomposed graph: the pipeline it names, or the one
/// that is a pass of, comes from a graph pipeline with a nest over that index. `None` when the plan is refused.
fn named(plan: &str, what: &str) -> Option<Vec<Named>> {
    use gravity_decompose::{join::JoinDesc, Op, Source};
    let l = common::lower_fixture(plan)?.ok()?;
    let (ctx, arena) = (mcx::MemoryContext::new("probe names"), gravity_program::Arena::new(1 << 20));
    let fx = gravity_decompose::corpus::load(ctx.mcx(), plan).unwrap_or_else(|e| panic!("{what}: {e}"));
    let g = gravity_decompose::decompose_in(arena.handle(), fx.stmt, &fx.facts, fx.mcx).ok()?;
    let ps = &l.descs.pipelines;
    // the program keeps the graph's order, each pass right after its pipeline
    let of_graph: Vec<usize> = (0..ps.len()).filter(|&i| ps[i].pass_of().is_none()).collect();
    assert_eq!(of_graph.len(), g.pipelines.len(), "{what}: one program pipeline a graph pipeline, passes apart");
    let nests = |k: usize, index: u32| g.pipelines[k].ops.iter().any(|o| matches!(o, Op::Join(JoinDesc::Nest { inner, .. }) if matches!(inner.source, Source::Index { indexid, .. } if indexid == index)));
    let list = || (0..ps.len()).map(|i| format!("{i}: {:?} pass_of {:?} -> {:?}", ps[i].claims, ps[i].pass_of(), ps[i].ends_in)).collect::<Vec<_>>().join("\n  ");
    Some(l.descs.sites.iter().filter(|d| d.worker_probe()).map(|d| {
        let by: Vec<usize> = (0..ps.len()).filter(|&i| d.probed_by.may(i)).collect();
        assert!(by.len() == 1 && !d.probed_by.may(ps.len()), "{what}: index {} names {by:?} of\n  {}", d.index, list());
        let pass_of = ps[by[0]].pass_of();
        let base = pass_of.unwrap_or(by[0]);
        let graph = of_graph.iter().position(|&i| i == base).expect("a pass of a graph pipeline");
        assert!(nests(graph, d.index), "{what}: index {} names pipeline {}, whose graph pipeline {graph} has no nest over it:\n  {}", d.index, by[0], list());
        Named { index: d.index, pipeline: by[0], pass_of, graph }
    }).collect())
}

/// The exec weighs a probe and captures its index image by the pipeline the site names: over every fixture it is the one
/// that probes, passes added ahead of it (a spill pair of a build it reads) included. A pair never makes a nest again (its
/// probe is followed by filters and projections alone, hashjoin spill/build.rs `ChainTail`).
#[test]
fn every_worker_probe_names_its_pipeline() {
    let (mut sites, mut moved) = (0, Vec::new());
    for e in std::fs::read_dir(common::plans_dir()).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x == "plan")) {
        let plan = std::fs::read_to_string(&e).unwrap();
        if !plan.contains("NESTLOOP") {
            continue;
        }
        let what = e.file_stem().unwrap().to_string_lossy().into_owned();
        for n in named(&plan, &what).unwrap_or_default() {
            sites += 1;
            if n.pipeline != n.graph {
                moved.push((what.clone(), n));
            }
        }
    }
    println!("{sites} worker probes, behind a pass: {moved:?}");
    assert!(sites > 0 && !moved.is_empty(), "{sites} worker probes, {} behind a pass", moved.len());
}

/// tpch-010 with min and max for its sum, under HAVING count(*) > 1000: folds heavy enough (twopass.rs `fold_eighths`) for
/// the group to split in two passes, the second reading the scan and running the nest again (`Px::remake`) with a site of
/// its own, which names the pass and not the pipeline it repeats.
#[test]
fn a_remade_nest_names_its_own_pass() {
    const COUNT: &str = "{OPEXPR :opno 419 :opfuncid 477 :opresulttype 16 :opretset false :opcollid 0 :inputcollid 0 :args ({AGGREF :aggfnoid 2803 :aggtype 20 :aggcollid 0 :inputcollid 0 :aggtranstype 20 :aggargtypes <> :aggdirectargs <> :args <> :aggorder <> :aggdistinct <> :aggfilter <> :aggstar true :aggvariadic false :aggkind n :aggpresorted false :agglevelsup 0 :aggsplit 0 :aggno 1 :aggtransno 1 :location 148} {CONST :consttype 23 :consttypmod -1 :constcollid 0 :constlen 4 :constbyval true :constisnull false :location 159 :constvalue 4 [ 232 3 0 0 0 0 0 0 ]}) :location 157}";
    let plan = text("tpch-010.plan");
    let at = plan.find("{AGG ").expect("tpch-010 groups");
    let sum = &plan[at + plan[at..].find("{AGGREF ").expect("one aggregate")..];
    let mut depth = 0;
    let end = sum.find(|c: char| { depth += (c == '{') as i32 - (c == '}') as i32; depth == 0 }).expect("balanced");
    let fold = |fnoid: u32, no: u32| sum[..=end].replace(":aggfnoid 2114 ", &format!(":aggfnoid {fnoid} ")).replace(":aggtranstype 2281 ", ":aggtranstype 1700 ")
        .replace(":aggno 0 :aggtransno 0 ", &format!(":aggno {no} :aggtransno {no} "));
    let having = format!(":plan.qual ({COUNT} {{NULLTEST :arg {} :nulltesttype 1 :argisrow false :location -1}})", fold(2130, 2));
    let plan = format!("{}{}", &plan[..at], plan[at..].replacen(&sum[..=end], &fold(2146, 0), 1).replacen(":plan.qual <>", &having, 1));
    let got = named(&plan, "tpch-010 having").expect("lowers");
    println!("{got:?}");
    let first = got.iter().find(|n| n.pass_of.is_none()).expect("the first pass's probe");
    assert!(got.iter().any(|n| n.pass_of == Some(first.pipeline) && n.index == first.index), "the second pass's probe names the second pass: {got:?}");
}
