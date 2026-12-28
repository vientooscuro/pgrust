//! Plan shapes the lowering refused, each a fixture of tests/shapes (its statement in it) that lowers now.
use gravity_lowerv4_it as common;

fn lowered(name: &str) -> common::LoweredIn {
    let p = common::manifest_dir().join("tests/shapes").join(name);
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    common::lower_fixture(&text).expect("the fixture decomposes").unwrap_or_else(|e| panic!("{name} refused: {e:?}"))
}

/// The pipeline whose run frees the slot pipeline `p` fills: its last consumer, or the one it is held through.
fn freed_after(l: &common::LoweredIn, p: usize) -> usize {
    let ps = &l.descs.pipelines;
    let s = ps[p].produces().expect("a producer");
    let next = (p + 1..ps.len()).find(|&k| ps[k].produces() == Some(s)).unwrap_or(ps.len());
    let last = (p + 1..next).filter(|&k| ps[k].consumes.contains(&s)).max().unwrap_or(p);
    last.max(usize::try_from(ps[p].live_through).unwrap_or(0).min(next - 1))
}

/// A filled CTE read by an earlier join's aggregate and by a later join's lazy build: the build runs at its probe's first
/// row, past the aggregate that reads the CTE last in program order.
#[test]
fn a_filled_cte_lives_through_a_lazy_builds_probe() {
    let l = lowered("late-and-early-cte-readers.plan");
    let ps = &l.descs.pipelines;
    let late: Vec<(usize, usize)> = (0..ps.len()).filter_map(|m| Some((m, usize::try_from(ps[m].lazy_for).ok()?))).collect();
    let fed = |m: usize| ps[m].consumes_from.iter().map(|l| l.0 as usize).filter(|&x| ps[x].lazy_for < 0);
    let read: Vec<(usize, usize)> = late.iter().flat_map(|&(m, q)| fed(m).map(move |x| (x, q))).collect();
    assert!(!read.is_empty(), "a lazy build's pipeline reads one run in program order");
    for (x, q) in read {
        assert!(freed_after(&l, x) >= q, "pipeline {x}'s slot frees before pipeline {q} runs its reader");
    }
}

/// Two hashed subqueries over one filled CTE, each built at its first probe.
#[test]
fn a_filled_cte_lives_through_the_probes_of_the_sets_over_it() {
    let l = lowered("two-sets-one-cte.plan");
    let probe = l.descs.pipelines.len() - 1;
    assert!((0..probe).any(|p| l.descs.pipelines[p].produces().is_some() && freed_after(&l, p) >= probe));
}

/// One more claimed comparison than the placeholders below the shred lanes' columns hold.
#[test]
fn an_or_of_191_text_comparisons_lowers() {
    lowered("or-text-191.plan");
}

/// A sort by a text column of a row of hundreds of columns.
#[test]
fn a_text_sort_key_of_a_wide_row_lowers() {
    lowered("wide-text-sort.plan");
}

/// A write over two outer-first joins whose fed builds may both raise: the first is held, the second waits for its probe.
#[test]
fn a_raising_build_past_an_earlier_held_one_lowers() {
    let l = lowered("insert-two-raising-builds.plan");
    assert!(l.descs.pipelines.iter().any(|p| p.lazy_for >= 0), "the later build is lazy");
}

/// The planner drops the pathkey of an expression its WHERE equates to a constant: the window's input comes unsorted.
#[test]
fn a_window_ordered_by_an_expression_equal_to_a_constant_lowers() {
    lowered("window-pinned-expression.plan");
}

/// `clock_timestamp()` before a set-returning function whose open may raise: PostgreSQL's call of it shows nowhere.
#[test]
fn a_clock_read_before_a_raising_set_lowers() {
    lowered("clock-before-raising-set.plan");
}

/// A record key a CASE builds, one ROW() layout in every arm that is not NULL.
#[test]
fn a_distinct_case_of_rows_lowers() {
    lowered("distinct-case-of-rows.plan");
}
