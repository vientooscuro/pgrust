//! D1700 (D1654's runtime): a set run nested (an Init's members, `Entry::run_nested`; a rerun set's, `rerun_nested`) that
//! holds a lazy hash build (D824: PG's outer-first hash join, built when its probe's first row arrives) and its probe ran
//! the build in program order, before its probe, and again at the probe's `BuildWait` over the table it had laid out (the
//! slot still pending: `built_pending` is `build_wait`'s): a doubled table, or (lowerv4's Rerun) a region read as laid out
//! that never was (D1654: "out of memory" over 4 GiB at W0, "region_grow ... past the region's 64 bytes" at W8). The set's
//! run steps the build past now, as the top level's `skip_lazy`, and as PG's rescan of a LEFT / ANTI hash join (every
//! rescan fetches the outer's first row before it builds): the probe's first row builds it once, a run whose probe has no
//! row builds nothing, and the probe reads that one build's table.
//! Pipelines: 0 the lazy build of 1 (slot 0), 1 its probe (slot 1; with 0 the set's members), 2 the set's owner (reads 1).
use gravity_driver_rig as common;

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU8};
use std::sync::Arc;

use common::*;
use gravity_abi::breaker::{Breaker, BreakerKind};
use gravity_abi::ctx::FLAG_PENDING_SHIFT;
use gravity_abi::status::{build_wait, DONE};
use gravity_abi::Ctx;
use gravity_driver::{Binding, Call, Entry, Error, Exec, Grant, Merge, State, Step, REGIONS};
use gravity_program::{Arena, Code, End, Generation, Handle, Layout, OutCol, Pipeline, PlanKey, Program, Reason, SiteDesc, WritePlan};

const KEY: PlanKey = PlanKey { handle: Handle(37), generation: Generation(1) };
const THR: [u64; 1] = [7];

/// The build's calls (one per run: it reads its whole range in one call).
static BUILDS: AtomicU32 = AtomicU32::new(0);
/// Whether the probe's outer has a row this run (else it ends without waiting, as PG's outer-first join on an empty outer).
static PROBE_ROW: AtomicBool = AtomicBool::new(true);
/// The build's count the probe read after its wait, -1 before.
static PROBE_READ: AtomicI64 = AtomicI64::new(-1);

unsafe extern "C-unwind" fn k_build(ctx: *mut Ctx) -> i64 {
    BUILDS.fetch_add(1, Relaxed);
    k_range_count(ctx)
}

/// The probe: waits for its lazy build at its first row while slot 0 is pending, then reads the build's table.
unsafe extern "C-unwind" fn k_probe(ctx: *mut Ctx) -> i64 {
    if !PROBE_ROW.load(Relaxed) {
        return DONE;
    }
    if (*ctx).flags & 1 << FLAG_PENDING_SHIFT != 0 {
        return build_wait(0);
    }
    PROBE_READ.store(count_sum(consumed(ctx, 0)).count(0), Relaxed);
    DONE
}

fn program() -> Program {
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let mut build = Pipeline::serial(0, End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(0)), Reason::Host);
    build.lazy_for = 1;
    let probe = Pipeline::serial(-1, End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(1)), Reason::NoDrivingSite).consuming(&[0]);
    let owner = Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming(&[1]);
    let pipes = [(build, Code::hand(k_build)), (probe, Code::hand(k_probe)), (owner, Code::hand(k_noop))];
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    rerun_set(Program::with_pipelines(Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 }, &sites, &cols, WritePlan::SELECT, pipes), &[0, 1])
}

fn run_whole(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, p: usize) -> gravity_driver::Result<()> {
    match e.run_pipeline(x, b, Call::batch(4))? {
        Step::Done => Ok(()),
        s => panic!("the build (pipeline {p}) stopped with {s:?}"),
    }
}

/// A member's run, as the runner's width-1 producer arm: a `BuildWait` runs the build, then the call resumes at its row.
fn run_member(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, p: usize) -> gravity_driver::Result<()> {
    let mut call = Call::batch(4);
    loop {
        match e.run_pipeline(x, b, call)? {
            Step::Done => return Ok(()),
            Step::BuildWait { pipeline } => {
                e.build_wait(x, b, pipeline, &mut run_whole)?;
                call = Call::resume(4);
            }
            s => panic!("member {p} stopped with {s:?}"),
        }
    }
}

/// The tests of this binary one at a time: the kernels' counters and REGIONS' are process-wide.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn a_rerun_sets_lazy_build_runs_once_at_its_probes_first_row_and_never_without_one() {
    let _g = serial();
    let program = Arc::new(program());
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let l = lease(Grant::of(8 << 20));
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, l.clone()).unwrap();
    assert!(entry.skip_lazy(&mut exec).unwrap(), "the lazy build steps past in order");
    entry.skip_rerun(&mut exec, 2).unwrap();
    let mut once = -1;
    let mut after_first = (0, 0);
    for (i, row) in [true, true, false, true, false, false, true, true, false].into_iter().enumerate() {
        PROBE_ROW.store(row, Relaxed);
        PROBE_READ.store(-1, Relaxed);
        let builds = BUILDS.load(Relaxed);
        entry.rerun_nested(&mut exec, &mut b, &[0, 1], &mut run_member).unwrap();
        assert_eq!(BUILDS.load(Relaxed) - builds, row as u32, "rerun {i}: the build runs once at its probe's first row, never without one");
        if !row {
            assert_eq!(PROBE_READ.load(Relaxed), -1);
            continue;
        }
        let read = PROBE_READ.load(Relaxed);
        assert!(read > 0, "rerun {i}: the probe reads the build's table ({read})");
        if once < 0 {
            (once, after_first) = (read, (REGIONS.stats().takes, l.drawn()));
        }
        assert_eq!(read, once, "rerun {i}: the probe reads one build's rows, never a table built over the one before");
    }
    assert_eq!((REGIONS.stats().takes, l.drawn()), after_first, "the build's kept slot: no region or grant drawn after its first run");
    assert_eq!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Done);
    entry.end(exec, true);
}

#[test]
fn an_init_sets_lazy_build_runs_once_at_its_probes_first_row() {
    let _g = serial();
    let program = Arc::new(program());
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
    assert!(entry.skip_lazy(&mut exec).unwrap(), "the lazy build steps past in order");
    entry.skip_deferred(&mut exec);
    PROBE_ROW.store(true, Relaxed);
    PROBE_READ.store(-1, Relaxed);
    let builds = BUILDS.load(Relaxed);
    entry.run_nested(&mut exec, &mut b, &[0, 1], &mut run_member).unwrap();
    assert_eq!(BUILDS.load(Relaxed) - builds, 1, "the build runs once, at its probe's first row");
    assert!(PROBE_READ.load(Relaxed) > 0, "the probe reads the build's table");
    assert_eq!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Done);
    entry.end(exec, true);
}

/// The feeder (0) of lazy build 1, both lazy for probe 2, and the owner (3) of the set {1, 2}.
static FED: AtomicU32 = AtomicU32::new(0);
unsafe extern "C-unwind" fn k_feed(ctx: *mut Ctx) -> i64 {
    FED.fetch_add(1, Relaxed);
    k_range_count(ctx)
}
unsafe extern "C-unwind" fn k_fed_build(ctx: *mut Ctx) -> i64 {
    BUILDS.fetch_add(1, Relaxed);
    let n = count_sum(consumed(ctx, 0)).count(0);
    PROBE_READ.store(n, Relaxed);
    DONE
}
unsafe extern "C-unwind" fn k_waits(ctx: *mut Ctx) -> i64 {
    if (*ctx).flags & 1 << FLAG_PENDING_SHIFT != 0 { build_wait(0) } else { DONE }
}

fn fed_program() -> Program {
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let breaker = |slot| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(slot));
    let mut feed = Pipeline::serial(0, breaker(0), Reason::Host);
    // kept past its last reader's first run, as the lowering declares it (lowerv4 frame.rs, D1005)
    (feed.lazy_for, feed.live_through) = (2, 3);
    let mut build = Pipeline::serial(-1, breaker(1), Reason::NoDrivingSite).consuming(&[0]);
    build.lazy_for = 2;
    let probe = Pipeline::serial(-1, breaker(2), Reason::NoDrivingSite).consuming(&[1]);
    let owner = Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming(&[2]);
    let pipes = [(feed, Code::hand(k_feed)), (build, Code::hand(k_fed_build)), (probe, Code::hand(k_waits)), (owner, Code::hand(k_noop))];
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    rerun_set(Program::with_pipelines(Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 }, &sites, &cols, WritePlan::SELECT, pipes), &[1, 2])
}

/// The lazy build's feeder is no member of the set (PG keeps the Sort or Hash it fills across the rescans): each wait runs
/// the build again and the feeder at the first one only.
#[test]
fn a_rerun_sets_lazy_build_leaves_a_feeder_outside_the_set_as_it_ran() {
    let _g = serial();
    FED.store(0, Relaxed);
    let program = Arc::new(fed_program());
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
    assert!(entry.skip_lazy(&mut exec).unwrap() && entry.skip_lazy(&mut exec).unwrap(), "the build and its feeder step past in order");
    entry.skip_rerun(&mut exec, 3).unwrap();
    let mut once = -1;
    for i in 1..=4 {
        let builds = BUILDS.load(Relaxed);
        entry.rerun_nested(&mut exec, &mut b, &[1, 2], &mut run_member).unwrap();
        assert_eq!((BUILDS.load(Relaxed) - builds, FED.load(Relaxed)), (1, 1), "rerun {i}: the build runs again, its feeder does not");
        let read = PROBE_READ.load(Relaxed);
        once = if once < 0 { read } else { once };
        assert!(read > 0 && read == once, "rerun {i}: the build reads the rows the feeder left ({read})");
    }
    assert_eq!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Done);
    entry.end(exec, true);
}

/// The same feeder failing in the set's first run: opened is not filled, so the next run's wait runs it from its start, and the
/// build reads all its rows, neither the first run's part of them nor both.
#[test]
fn a_feeder_that_failed_runs_from_its_start_at_the_next_wait() {
    let _g = serial();
    let program = Arc::new(fed_program());
    let read = |fails: bool| {
        FED.store(0, Relaxed);
        let table = RangeTable::new(24, 10);
        let mut derive = FakeDerive::ranges(table.clone());
        let mut entry = Entry::new(2);
        let flag = AtomicU8::new(0);
        let mut sink = LegSink::new();
        let mut b = binding(&THR, &[0], &mut sink, &flag);
        let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
        assert!(entry.skip_lazy(&mut exec).unwrap() && entry.skip_lazy(&mut exec).unwrap());
        entry.skip_rerun(&mut exec, 3).unwrap();
        if fails {
            table.fail_block.store(5, Relaxed);
            entry.rerun_nested(&mut exec, &mut b, &[1, 2], &mut run_member).unwrap_err();
            table.fail_block.store(u64::MAX, Relaxed);
        }
        PROBE_READ.store(-1, Relaxed);
        entry.rerun_nested(&mut exec, &mut b, &[1, 2], &mut run_member).unwrap();
        entry.end(exec, true);
        (FED.load(Relaxed), PROBE_READ.load(Relaxed))
    };
    let (once, rows) = read(false);
    assert!(once == 1 && rows > 0);
    assert_eq!(read(true), (2, rows), "the failed run's rows are dropped, all are read again");
}

/// The outer row, and what each build and the reader last took from the one below it.
static ROW: AtomicI64 = AtomicI64::new(0);
static TOOK: [AtomicI64; 3] = [AtomicI64::new(-1), AtomicI64::new(-1), AtomicI64::new(-1)];
static GENERATIONS: AtomicU32 = AtomicU32::new(0);

/// Waits for the build it reads (its first consumed slot) while that is pending, then takes its value.
unsafe fn take(ctx: *mut Ctx, i: usize) -> i64 {
    if (*ctx).flags & 1 << FLAG_PENDING_SHIFT != 0 {
        return build_wait(0);
    }
    TOOK[i].store(if i == 0 { ROW.load(Relaxed) } else { TOOK[i - 1].load(Relaxed) }, Relaxed);
    DONE
}

unsafe extern "C-unwind" fn k_first(ctx: *mut Ctx) -> i64 {
    BUILDS.fetch_add(1, Relaxed);
    take(ctx, 0)
}

unsafe extern "C-unwind" fn k_second(ctx: *mut Ctx) -> i64 {
    take(ctx, 1)
}

unsafe extern "C-unwind" fn k_term(ctx: *mut Ctx) -> i64 {
    GENERATIONS.fetch_add(1, Relaxed);
    take(ctx, 2)
}

/// A recursion inside a plan an outer row runs again: a build over a once-run input waits for a second build, which waits
/// for the term, a member of the recursion's own set. Pipelines: 0 the once-run input (slot 0), 1 the first build (slot 1),
/// 2 the second (slot 2), 3 the term (slot 3), 4 the CTE's plan (slot 4), 5 the owner.
#[test]
fn a_chain_of_builds_waiting_inside_a_re_armed_plan_runs_again_for_each_outer_row() {
    use gravity_program::lifetime::{Lifetimes, RunLife, RunMember, Runner, SetRearms, NO_PROBE};
    let _g = serial();
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let end = |slot| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(slot));
    let pipe = |slot, reads: &'static [u8]| Pipeline::serial(-1, end(slot), Reason::NoDrivingSite).consuming(reads);
    let input = Pipeline::serial(0, end(0), Reason::Host);
    let (mut first, mut second) = (pipe(1, &[0]), pipe(2, &[1]));
    (first.lazy_for, second.lazy_for) = (2, 3);
    let owner = Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming(&[4]);
    let pipes = [(input, Code::hand(k_build)), (first, Code::hand(k_first)), (second, Code::hand(k_second)), (pipe(3, &[2]), Code::hand(k_term)), (pipe(4, &[3]), Code::hand(k_noop)), (owner, Code::hand(k_noop))];
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    let mut program = Program::with_pipelines(Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 }, &sites, &cols, WritePlan::SELECT, pipes);
    let m = |pipeline, runner| RunMember { pipeline, runner, life: RunLife::EveryRun, lazy_probe: NO_PROBE };
    let mut outer = SetRearms::default();
    outer.ctes.push(9);
    let mut d = program.v4.as_deref().map(|d| d.thaw()).unwrap_or_default();
    d.lifetimes = Lifetimes::new(vec![m(1, Runner::Cte(9)), m(2, Runner::Cte(9)), m(3, Runner::Set(1)), m(4, Runner::Cte(9))]).unwrap().with_rearms(vec![outer, SetRearms::default()]);
    program.set_v4(&d);
    let program = Arc::new(program);
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
    run_whole(&mut entry, &mut exec, &mut b, 0).unwrap();
    assert!(entry.skip_lazy(&mut exec).unwrap() && entry.skip_lazy(&mut exec).unwrap());
    entry.skip_rerun(&mut exec, 4).unwrap();
    entry.skip_rearmed(&mut exec, 5, &[5]).unwrap();
    let builds = BUILDS.load(Relaxed);
    for row in 1..=4 {
        ROW.store(row, Relaxed);
        entry.rearm_pulled(&mut exec, &[1, 2, 4]).unwrap();
        for _ in 0..3 {
            TOOK[2].store(-1, Relaxed);
            entry.rerun_nested(&mut exec, &mut b, &[3], &mut run_waiting).unwrap();
            assert_eq!(TOOK[2].load(Relaxed), row, "row {row}: the term reads this row's builds");
        }
        assert_eq!(BUILDS.load(Relaxed) - builds, row as u32, "row {row}: built once a row, never once a generation");
        assert!(exec.node().slot_live(0), "row {row}: the once-run input stays");
    }
    entry.end(exec, false);
}

/// `run_member` whose builds may wait in turn.
fn run_waiting(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, p: usize) -> gravity_driver::Result<()> {
    let mut call = Call::batch(4);
    loop {
        match e.run_pipeline(x, b, call)? {
            Step::Done => return Ok(()),
            Step::BuildWait { pipeline } => {
                e.build_wait(x, b, pipeline, &mut run_waiting)?;
                call = Call::resume(4);
            }
            s => panic!("pipeline {p} stopped with {s:?}"),
        }
    }
}

/// The merge of a held run's fill (exec ops/sort/held.rs `HeldRows`): it takes its own error, over a waiting fill too, and
/// no feeder's (`defers`).
struct HeldFill;

impl Merge for HeldFill {
    fn defer_error(&self, _leader: &mut State<'_>) -> gravity_driver::Result<bool> {
        Ok(true)
    }
}

/// `run_waiting`, pipeline 0's error held.
fn run_deferring(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, p: usize) -> gravity_driver::Result<()> {
    let mut call = Call::batch(4);
    loop {
        match e.run_pipeline(x, b, call) {
            Ok(Step::Done) => return Ok(()),
            Ok(Step::BuildWait { pipeline }) => {
                e.build_wait(x, b, pipeline, &mut run_deferring)?;
                call = Call::resume(4);
            }
            Ok(s) => panic!("pipeline {p} stopped with {s:?}"),
            Err(err) if p == 0 => return e.defer_failed(x, b, &HeldFill, p, err),
            Err(err) => return Err(err),
        }
    }
}

/// A build held failed for one outer row runs again for the next: its error is the earlier row's, and while it is held the
/// wait leaves the build out. Pipelines: 0 the failing build (slot 0), 1 the build it feeds (slot 1), both waiting for 2, the
/// term (slot 2), 3 the CTE's plan (slot 3), 4 the owner.
#[test]
fn a_build_held_failed_for_an_earlier_outer_row_runs_again_after_a_re_arm() {
    use gravity_program::lifetime::{Lifetimes, RunLife, RunMember, Runner, SetRearms, NO_PROBE};
    let _g = serial();
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let end = |slot| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(slot));
    let pipe = |slot, reads: &'static [u8]| Pipeline::serial(-1, end(slot), Reason::NoDrivingSite).consuming(reads);
    let (mut failing, mut fed) = (Pipeline::serial(0, end(0), Reason::Host), pipe(1, &[0]));
    (failing.lazy_for, fed.lazy_for) = (2, 2);
    let owner = Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming(&[3]);
    let pipes = [(failing, Code::hand(k_build)), (fed, Code::hand(k_noop)), (pipe(2, &[1]), Code::hand(k_term)), (pipe(3, &[2]), Code::hand(k_noop)), (owner, Code::hand(k_noop))];
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    let mut program = Program::with_pipelines(Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 }, &sites, &cols, WritePlan::SELECT, pipes);
    let m = |pipeline, runner| RunMember { pipeline, runner, life: RunLife::EveryRun, lazy_probe: NO_PROBE };
    let mut outer = SetRearms::default();
    outer.ctes.push(9);
    let mut d = program.v4.as_deref().map(|d| d.thaw()).unwrap_or_default();
    d.lifetimes = Lifetimes::new(vec![m(0, Runner::Cte(9)), m(1, Runner::Cte(9)), m(2, Runner::Set(1)), m(3, Runner::Cte(9))]).unwrap().with_rearms(vec![outer, SetRearms::default()]);
    program.set_v4(&d);
    let program = Arc::new(program);
    let table = RangeTable::new(24, 10);
    let mut derive = FakeDerive::ranges(table.clone());
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
    assert!(entry.skip_lazy(&mut exec).unwrap() && entry.skip_lazy(&mut exec).unwrap());
    entry.skip_rerun(&mut exec, 3).unwrap();
    entry.skip_rearmed(&mut exec, 4, &[4]).unwrap();
    for (row, fails) in [true, false, true, true, false].into_iter().enumerate() {
        table.fail_block.store(if fails { 5 } else { u64::MAX }, Relaxed);
        entry.rearm_pulled(&mut exec, &[0, 1, 3]).unwrap();
        assert_eq!(exec.held_error(), None, "row {row}: the earlier row's error is dropped");
        let builds = BUILDS.load(Relaxed);
        entry.rerun_nested(&mut exec, &mut b, &[2], &mut run_deferring).unwrap();
        assert_eq!(BUILDS.load(Relaxed) - builds, 1, "row {row}: the build runs for this row");
        assert_eq!(exec.held_error(), fails.then(|| Error::host("range read failed")), "row {row}: its own error, or none");
    }
    entry.end(exec, false);
}
