//! A producer that runs once inside a rerun set's run (a lazy build waited for by a pulled pipeline the set's member
//! reads) keeps its pinned chunks for the statement: neither the set's next run nor the pull's re-arm unpins them, and
//! each of those unpins its own. The later tests: a plan no set starts again, pulled and parked inside a set's run; a
//! member kept by a set nested in an InitPlan's plan; a statement pin inside a pull that is re-armed. The first test's
//! pipelines: 0 the lazy build of 1 (pins one chunk, once), 1 the pulled pipeline (pins one
//! at each pull after a re-arm), 2 the set's member (reads 1's store: it is open, stopped, across the pull), 3 the owner.
use gravity_driver_rig as common;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use common::*;
use gravity_abi::breaker::{Breaker, BreakerKind};
use gravity_abi::ctx::{resume, FLAG_PENDING_SHIFT, RESUME_NONE};
use gravity_abi::status::{build_wait, suspend, DONE};
use gravity_abi::Ctx;
use gravity_driver::{Binding, Call, Entry, Exec, Grant, Pulled, Step};
use gravity_program::lifetime::{Lifetimes, RunLife, RunMember, Runner, SetRearms, NO_PROBE};
use gravity_program::{Arena, Code, End, Generation, Handle, Layout, OutCol, Pipeline, PlanKey, Program, Reason, SiteDesc, WritePlan};

const KEY: PlanKey = PlanKey { handle: Handle(61), generation: Generation(1) };
const THR: [u64; 1] = [7];
const PIN_BYTES: usize = 40 << 10;
const GROW_BYTES: u64 = 64 << 10;
const RUNS: u64 = 30;
const BUILD_STAMP: u8 = 0xB5;

static RUN: AtomicU64 = AtomicU64::new(0);
static BUILDS: AtomicU64 = AtomicU64::new(0);
/// The live pins: chunk and stamp; the build's first.
static PINS: Mutex<Vec<(usize, u8)>> = Mutex::new(Vec::new());
static EVER: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Whether the member stopped in this run.
static STOPPED: AtomicBool = AtomicBool::new(false);
static BAD: AtomicU64 = AtomicU64::new(0);

/// One test at a time, over cleared statics.
fn fresh() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("PGRUST_GRAVITY_REGION_DEBUG", "pins"); // every transfer checked: one owner per pinned chunk
    PINS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    EVER.lock().unwrap_or_else(|e| e.into_inner()).clear();
    for x in [&RUN, &BUILDS, &BAD] {
        x.store(0, Relaxed);
    }
    STOPPED.store(false, Relaxed);
    g
}

fn stamp(run: u64) -> u8 {
    (run % 100) as u8 + 3
}

unsafe fn pin_stamped(ctx: *mut Ctx, s: u8) {
    let p = ((*(*ctx).program).pin.expect("the pin host"))(ctx, PIN_BYTES as u64);
    assert!(!p.is_null(), "a pin under the grant");
    core::ptr::write_bytes(p, s, PIN_BYTES);
    PINS.lock().unwrap().push((p as usize, s));
    let mut e = EVER.lock().unwrap();
    if !e.contains(&(p as usize)) {
        e.push(p as usize);
    }
}

unsafe fn overwrite_free(ctx: *mut Ctx) {
    let grow = (*(*ctx).program).arena_grow.expect("the grow host");
    for _ in 0..3 {
        let n = grow(ctx, GROW_BYTES);
        assert!(n > 0, "an arena grow under the grant");
        core::ptr::write_bytes((*ctx).arena_cur, 0xEE, n as usize);
    }
    for &(p, s) in PINS.lock().unwrap().iter() {
        if core::slice::from_raw_parts(p as *const u8, PIN_BYTES).iter().any(|&b| b != s) {
            BAD.fetch_add(1, Relaxed);
        }
    }
}

unsafe extern "C-unwind" fn k_build(ctx: *mut Ctx) -> i64 {
    BUILDS.fetch_add(1, Relaxed);
    let r = k_range_count(ctx);
    pin_stamped(ctx, BUILD_STAMP);
    r
}

unsafe extern "C-unwind" fn k_pulled(ctx: *mut Ctx) -> i64 {
    if (*ctx).flags & 1 << FLAG_PENDING_SHIFT != 0 {
        return build_wait(0);
    }
    pin_stamped(ctx, stamp(RUN.load(Relaxed)));
    DONE
}

/// Stops before the pull, then reads every live pin over its own grows.
unsafe extern "C-unwind" fn k_member(ctx: *mut Ctx) -> i64 {
    if !STOPPED.swap(true, Relaxed) {
        (*ctx).resume = resume::word(resume::EMIT, 0);
        return suspend(false);
    }
    overwrite_free(ctx);
    STOPPED.store(false, Relaxed);
    (*ctx).resume = RESUME_NONE;
    DONE
}

unsafe extern "C-unwind" fn k_owner(ctx: *mut Ctx) -> i64 {
    overwrite_free(ctx);
    if RUN.load(Relaxed) < RUNS {
        (*ctx).resume = resume::word(resume::EMIT, 0);
        return suspend(false);
    }
    (*ctx).resume = RESUME_NONE;
    DONE
}

fn program() -> Program {
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let end = |slot| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(slot));
    let mut build = Pipeline::serial(0, end(0), Reason::Host);
    (build.lazy_for, build.live_through) = (1, 3);
    let pulled = Pipeline::serial(-1, end(1), Reason::NoDrivingSite).consuming(&[0]);
    let member = Pipeline::serial(-1, end(2), Reason::NoDrivingSite).consuming(&[1]);
    let owner = Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming(&[2]);
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    let pipes = [(build, Code::hand(k_build)), (pulled, Code::hand(k_pulled)), (member, Code::hand(k_member)), (owner, Code::hand(k_owner))];
    rerun_set(Program::with_pipelines(Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 }, &sites, &cols, WritePlan::SELECT, pipes), &[2])
}

fn run_whole(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, p: usize) -> gravity_driver::Result<()> {
    match e.run_pipeline(x, b, Call::batch(4))? {
        Step::Done => Ok(()),
        s => panic!("pipeline {p} stopped with {s:?}"),
    }
}

/// The member's run: stopped once, the pull made while it is held, re-armed (by a set nested in the member, before this
/// set's reattach files the run's pins) and made again, then the member run to its end.
fn run_member(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, _p: usize) -> gravity_driver::Result<()> {
    assert!(matches!(e.run_pipeline(x, b, Call::batch(4))?, Step::Suspended { .. }));
    assert_eq!(e.pull_nested(x, b, &[0, 1], &mut run_whole)?, Pulled::Done);
    PINS.lock().unwrap().truncate(1); // the build's; the pull's are dead at its re-arm
    e.rearm_pulled(x, &[1])?;
    assert_eq!(e.pull_nested(x, b, &[0, 1], &mut run_whole)?, Pulled::Done);
    assert_eq!(e.run_pipeline(x, b, Call::resume(4))?, Step::Done);
    Ok(())
}

#[test]
fn a_build_waited_for_in_a_pull_inside_a_sets_run_keeps_its_pins_past_the_next_run_and_re_arm() {
    let _g = fresh();
    let program = Arc::new(program());
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(64 << 20))).unwrap();
    assert!(entry.skip_lazy(&mut exec).unwrap());
    entry.skip_pulled(&mut exec, &[2]).unwrap();
    entry.skip_rerun(&mut exec, 3).unwrap();
    assert!(matches!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Suspended { .. }));
    for run in 1..=RUNS {
        RUN.store(run, Relaxed);
        PINS.lock().unwrap().truncate(1); // the build's; the pull's are dead at its re-arm
        entry.rearm_pulled(&mut exec, &[1]).unwrap();
        entry.rerun_nested(&mut exec, &mut b, &[2], &mut run_member).unwrap();
        assert_eq!((BUILDS.load(Relaxed), PINS.lock().unwrap().len()), (1, 2), "run {run}: the build ran once, the pulled pipeline again");
        entry.run_pipeline(&mut exec, &mut b, Call::resume(4)).unwrap();
        assert_eq!(BAD.load(Relaxed), 0, "run {run}: a live pin was handed out again");
    }
    let ever = EVER.lock().unwrap().len();
    assert!(ever <= 5, "one run's pins held beside the build's: {ever} chunks pinned over {RUNS} runs");
    entry.end(exec, true);
}

/// `kernels` in program order, the last the owner, every other producing the slot of its index for the next one; `lives`
/// declares what runs again.
fn chain(kernels: &[unsafe extern "C-unwind" fn(*mut Ctx) -> i64], lives: Lifetimes) -> Program {
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let last = kernels.len() - 1;
    let pipes: Vec<_> = kernels.iter().enumerate().map(|(i, &k)| {
        let end = if i == last { End::Sink } else { End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(i as u8)) };
        let p = Pipeline::serial(-1, end, Reason::NoDrivingSite);
        (match i {
            0 => p,
            _ => p.consuming(&[&[0u8][..], &[1], &[2]][i - 1]),
        }, Code::hand(k))
    }).collect();
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    let mut p = Program::with_pipelines(Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 }, &sites, &cols, WritePlan::SELECT, pipes);
    let mut d = p.v4.as_deref().map(|d| d.thaw()).unwrap_or_default();
    d.lifetimes = lives;
    p.set_v4(&d);
    p
}

fn member(pipeline: u16, runner: Runner) -> RunMember {
    RunMember { pipeline, runner, life: RunLife::EveryRun, lazy_probe: NO_PROBE }
}

/// The pulled plan parks at every pull, its one pin (its producers' table, the scratch it resumes over) made at the first.
unsafe extern "C-unwind" fn k_parks(ctx: *mut Ctx) -> i64 {
    if BUILDS.fetch_add(1, Relaxed) == 0 {
        pin_stamped(ctx, BUILD_STAMP);
    }
    (*ctx).resume = resume::word(resume::EMIT, 0);
    suspend(false)
}

fn run_over_parked(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, _p: usize) -> gravity_driver::Result<()> {
    assert!(matches!(e.run_pipeline(x, b, Call::batch(4))?, Step::Suspended { .. }));
    assert_eq!(e.pull_nested(x, b, &[0], &mut run_whole)?, Pulled::Stopped);
    assert_eq!(e.run_pipeline(x, b, Call::resume(4))?, Step::Done);
    Ok(())
}

#[test]
fn a_plan_no_set_starts_again_keeps_its_pins_across_the_runs_it_is_pulled_in() {
    let _g = fresh();
    let program = Arc::new(chain(&[k_parks, k_member, k_owner], Lifetimes::new(vec![member(1, Runner::Set(0))]).unwrap()));
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(64 << 20))).unwrap();
    entry.skip_pulled(&mut exec, &[1]).unwrap();
    entry.skip_rerun(&mut exec, 2).unwrap();
    assert!(matches!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Suspended { .. }));
    for run in 1..=RUNS {
        RUN.store(run, Relaxed);
        entry.rerun_nested(&mut exec, &mut b, &[1], &mut run_over_parked).unwrap();
        entry.run_pipeline(&mut exec, &mut b, Call::resume(4)).unwrap();
        assert_eq!(BAD.load(Relaxed), 0, "run {run}: the parked plan's chunk was handed out again");
    }
    assert_eq!((BUILDS.load(Relaxed), EVER.lock().unwrap().len()), (RUNS, 1));
    entry.end(exec, true);
}

unsafe extern "C-unwind" fn k_kept(ctx: *mut Ctx) -> i64 {
    BUILDS.fetch_add(1, Relaxed);
    pin_stamped(ctx, BUILD_STAMP);
    DONE
}

unsafe extern "C-unwind" fn k_each_run(ctx: *mut Ctx) -> i64 {
    pin_stamped(ctx, stamp(RUN.load(Relaxed)));
    overwrite_free(ctx); // after the pin: a grow before it takes the chunk the last run gave back
    DONE
}

/// Set 0 runs inside InitPlan 9's plan: both members are declared the InitPlan's, and the set keeps the first.
#[test]
fn a_member_a_nested_set_keeps_holds_its_pins_until_the_runner_around_it_runs_again() {
    let _g = fresh();
    let lives = Lifetimes::new(vec![member(0, Runner::Init(9)), member(1, Runner::Init(9))]).unwrap();
    let mut set = SetRearms::default();
    set.nested.extend([(0, RunLife::FirstRun), (1, RunLife::EveryRun)]);
    let program = Arc::new(chain(&[k_kept, k_each_run, k_owner], lives.with_rearms(vec![set])));
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(64 << 20))).unwrap();
    entry.skip_rerun(&mut exec, 2).unwrap();
    entry.skip_rerun(&mut exec, 2).unwrap();
    assert!(matches!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Suspended { .. }));
    for run in 1..=RUNS {
        RUN.store(run, Relaxed);
        // the InitPlan's own run starts both again every tenth run; the set's runs between keep the first
        let whole = run % 10 == 1;
        PINS.lock().unwrap().truncate(if whole { 0 } else { 1 });
        if !whole {
            exec.next_set(0);
        }
        entry.rerun_nested(&mut exec, &mut b, if whole { &[0, 1] } else { &[1] }, &mut run_whole).unwrap();
        entry.run_pipeline(&mut exec, &mut b, Call::resume(4)).unwrap();
        assert_eq!(BAD.load(Relaxed), 0, "run {run}: a live pin was handed out again");
    }
    assert_eq!(BUILDS.load(Relaxed), RUNS / 10);
    let ever = EVER.lock().unwrap().len();
    assert!(ever <= 5, "{ever} chunks pinned over {RUNS} runs");
    entry.end(exec, true);
}

/// The pulled plan keeps one statement pin over its re-arms (a keyed emit's kept array) and pins one chunk a run.
unsafe extern "C-unwind" fn k_pulled_statement(ctx: *mut Ctx) -> i64 {
    if BUILDS.fetch_add(1, Relaxed) == 0 {
        let p = gravity_abi::program::pin_statement(ctx, PIN_BYTES as u64);
        assert!(!p.is_null());
        core::ptr::write_bytes(p, BUILD_STAMP, PIN_BYTES);
        PINS.lock().unwrap().push((p as usize, BUILD_STAMP));
    }
    pin_stamped(ctx, stamp(RUN.load(Relaxed)));
    DONE
}

fn run_over_rearmed(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, _p: usize) -> gravity_driver::Result<()> {
    assert!(matches!(e.run_pipeline(x, b, Call::batch(4))?, Step::Suspended { .. }));
    for _ in 0..2 {
        PINS.lock().unwrap().truncate(1);
        e.rearm_pulled(x, &[0])?;
        assert_eq!(e.pull_nested(x, b, &[0], &mut run_whole)?, Pulled::Done);
    }
    assert_eq!(e.run_pipeline(x, b, Call::resume(4))?, Step::Done);
    Ok(())
}

#[test]
fn a_statement_pin_inside_a_pull_outlives_the_pulls_re_arm() {
    let _g = fresh();
    let mut set = SetRearms::default();
    set.ctes.push(5);
    let lives = Lifetimes::new(vec![member(0, Runner::Cte(5)), member(1, Runner::Set(0))]).unwrap().with_rearms(vec![set]);
    let program = Arc::new(chain(&[k_pulled_statement, k_member, k_owner], lives));
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(64 << 20))).unwrap();
    entry.skip_rearmed(&mut exec, 2, &[1]).unwrap();
    entry.skip_rerun(&mut exec, 2).unwrap();
    assert!(matches!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Suspended { .. }));
    for run in 1..=RUNS {
        RUN.store(run, Relaxed);
        entry.rerun_nested(&mut exec, &mut b, &[1], &mut run_over_rearmed).unwrap();
        entry.run_pipeline(&mut exec, &mut b, Call::resume(4)).unwrap();
        assert_eq!(BAD.load(Relaxed), 0, "run {run}: a live pin was handed out again");
    }
    let ever = EVER.lock().unwrap().len();
    assert!(ever <= 4, "{ever} chunks pinned over {RUNS} runs");
    entry.end(exec, true);
}

/// The pulled plan parks over a word it drew from its arena window, as agg_gather's records of a few groups are.
unsafe extern "C-unwind" fn k_parks_over_scratch(ctx: *mut Ctx) -> i64 {
    if BUILDS.fetch_add(1, Relaxed) == 0 {
        if ((*ctx).arena_end as usize) - ((*ctx).arena_cur as usize) < SCRATCH {
            assert!(((*(*ctx).program).arena_grow.expect("the grow host"))(ctx, GROW_BYTES) > 0);
        }
        let p = (*ctx).arena_cur;
        (*ctx).arena_cur = p.add(SCRATCH);
        core::ptr::write_bytes(p, BUILD_STAMP, SCRATCH);
        PARKED.store(p as usize as u64, Relaxed);
    }
    let p = PARKED.load(Relaxed) as usize as *const u8;
    if core::slice::from_raw_parts(p, SCRATCH).iter().any(|&b| b != BUILD_STAMP) {
        BAD.fetch_add(1, Relaxed);
    }
    (*ctx).resume = resume::word(resume::EMIT, 0);
    suspend(false)
}

/// `k_member`, stopped with an arena window of its own open.
unsafe extern "C-unwind" fn k_member_window(ctx: *mut Ctx) -> i64 {
    if !STOPPED.load(Relaxed) {
        let n = ((*(*ctx).program).arena_grow.expect("the grow host"))(ctx, GROW_BYTES);
        assert!(n > 0);
        core::ptr::write_bytes((*ctx).arena_cur, 0xEE, n as usize);
    }
    k_member(ctx)
}

const SCRATCH: usize = 256;
static PARKED: AtomicU64 = AtomicU64::new(0);

#[test]
fn a_parked_plans_scratch_is_not_its_readers() {
    let _g = fresh();
    let program = Arc::new(chain(&[k_parks_over_scratch, k_member_window, k_owner], Lifetimes::new(vec![member(1, Runner::Set(0))]).unwrap()));
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(64 << 20))).unwrap();
    entry.skip_pulled(&mut exec, &[1]).unwrap();
    entry.skip_rerun(&mut exec, 2).unwrap();
    assert!(matches!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Suspended { .. }));
    for run in 1..=RUNS {
        RUN.store(run, Relaxed);
        entry.rerun_nested(&mut exec, &mut b, &[1], &mut run_over_parked).unwrap();
        entry.run_pipeline(&mut exec, &mut b, Call::resume(4)).unwrap();
        assert_eq!(BAD.load(Relaxed), 0, "run {run}: the parked call's scratch was drawn from again");
    }
    entry.end(exec, true);
}

/// The entry, execution and binding of the call on the stack, for a kernel that runs a set or a pull inside its own call as
/// the hosts do through the runner's frame.
static FRAME: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

fn publish(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>) {
    for (f, p) in FRAME.iter().zip([e as *mut Entry as usize, x as *mut Exec as usize, b as *mut Binding<'_> as *mut () as usize]) {
        f.store(p as u64, Relaxed);
    }
}

unsafe fn frame<'a>() -> (&'a mut Entry, &'a mut Exec, &'a mut Binding<'static>) {
    let p = |i: usize| FRAME[i].load(Relaxed) as usize;
    (&mut *(p(0) as *mut Entry), &mut *(p(1) as *mut Exec), &mut *(p(2) as *mut Binding<'static>))
}

fn check_live() {
    for &(p, s) in PINS.lock().unwrap().iter() {
        // SAFETY: a chunk of the lease, mapped to the statement's end.
        if unsafe { core::slice::from_raw_parts(p as *const u8, PIN_BYTES) }.iter().any(|&b| b != s) {
            BAD.fetch_add(1, Relaxed);
        }
    }
}

/// A lateral group's table: the last run's is dead.
unsafe extern "C-unwind" fn k_lateral_group(ctx: *mut Ctx) -> i64 {
    PINS.lock().unwrap().clear();
    pin_stamped(ctx, stamp(BUILDS.fetch_add(1, Relaxed)));
    DONE
}

/// The plan of a CTE over a lateral group: each pull goes on over the group it parked in, then runs the group's set.
unsafe extern "C-unwind" fn k_lateral(ctx: *mut Ctx) -> i64 {
    check_live();
    let (e, x, b) = frame();
    x.next_set(1);
    if e.rerun_nested(x, b, &[0], &mut run_whole).is_err() {
        return gravity_abi::status::ERROR;
    }
    (*ctx).resume = resume::word(resume::EMIT, 0);
    suspend(false)
}

fn run_over_lateral(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, _p: usize) -> gravity_driver::Result<()> {
    assert!(matches!(e.run_pipeline(x, b, Call::batch(4))?, Step::Suspended { .. }));
    for _ in 0..2 {
        publish(e, x, b);
        assert_eq!(e.pull_nested(x, b, &[1], &mut run_whole)?, Pulled::Stopped);
    }
    assert_eq!(e.run_pipeline(x, b, Call::resume(4))?, Step::Done);
    Ok(())
}

#[test]
fn a_set_inside_a_parked_plan_keeps_its_last_pins_when_a_run_around_it_pulls_twice() {
    let _g = fresh();
    let lives = Lifetimes::new(vec![member(0, Runner::Set(1)), member(2, Runner::Set(0))]).unwrap();
    let program = Arc::new(chain(&[k_lateral_group, k_lateral, k_member_window, k_reader], lives));
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(64 << 20))).unwrap();
    entry.skip_rerun(&mut exec, 1).unwrap();
    entry.skip_pulled(&mut exec, &[2]).unwrap();
    entry.skip_rerun(&mut exec, 3).unwrap();
    assert!(matches!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Suspended { .. }));
    for run in 1..=RUNS {
        RUN.store(run, Relaxed);
        exec.next_set(0);
        entry.rerun_nested(&mut exec, &mut b, &[2], &mut run_over_lateral).unwrap();
        entry.run_pipeline(&mut exec, &mut b, Call::resume(4)).unwrap();
        assert_eq!(BAD.load(Relaxed), 0, "run {run}: the group the plan parked in was handed out again");
    }
    let ever = EVER.lock().unwrap().len();
    assert!(ever <= 6, "one run's pins held: {ever} chunks pinned over {RUNS} runs");
    entry.end(exec, false);
}

/// The same, a cancel arriving inside the group's run: the statement's end finds every pin where one owner left it.
#[test]
fn a_cancel_inside_a_nested_set_of_a_pull_ends_cleanly() {
    let _g = fresh();
    let lives = Lifetimes::new(vec![member(0, Runner::Set(1)), member(2, Runner::Set(0))]).unwrap();
    let program = Arc::new(chain(&[k_lateral_group, k_lateral, k_member_window, k_owner], lives));
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    for round in 0..3 {
        STOPPED.store(false, Relaxed);
        PINS.lock().unwrap().clear();
        let flag = AtomicU8::new(0);
        let mut sink = LegSink::new();
        let mut b = binding(&THR, &[0], &mut sink, &flag);
        let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(64 << 20))).unwrap();
        entry.skip_rerun(&mut exec, 1).unwrap();
        entry.skip_pulled(&mut exec, &[2]).unwrap();
        entry.skip_rerun(&mut exec, 3).unwrap();
        assert!(matches!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Suspended { .. }));
        exec.next_set(0);
        entry.rerun_nested(&mut exec, &mut b, &[2], &mut run_over_lateral).unwrap();
        flag.store(1, Relaxed);
        exec.next_set(0);
        STOPPED.store(false, Relaxed);
        assert!(entry.rerun_nested(&mut exec, &mut b, &[2], &mut run_over_lateral).is_err(), "round {round}");
        entry.end(exec, false);
    }
}

unsafe extern "C-unwind" fn k_pulled_each(ctx: *mut Ctx) -> i64 {
    pin_stamped(ctx, stamp(RUN.load(Relaxed)));
    DONE
}

fn run_over_partly_rearmed(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, _p: usize) -> gravity_driver::Result<()> {
    assert!(matches!(e.run_pipeline(x, b, Call::batch(4))?, Step::Suspended { .. }));
    for _ in 0..2 {
        PINS.lock().unwrap().truncate(1);
        e.rearm_pulled(x, &[1])?;
        assert_eq!(e.pull_nested(x, b, &[0, 1], &mut run_whole)?, Pulled::Done);
    }
    assert_eq!(e.run_pipeline(x, b, Call::resume(4))?, Step::Done);
    Ok(())
}

#[test]
fn a_producer_a_pulls_re_arm_leaves_out_keeps_its_pins() {
    let _g = fresh();
    let mut set = SetRearms::default();
    set.ctes.push(5);
    let lives = Lifetimes::new(vec![member(1, Runner::Cte(5)), member(2, Runner::Set(0))]).unwrap().with_rearms(vec![set]);
    let program = Arc::new(chain(&[k_kept, k_pulled_each, k_member_window, k_owner], lives));
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(64 << 20))).unwrap();
    entry.skip_deferred(&mut exec);
    entry.skip_rearmed(&mut exec, 3, &[2]).unwrap();
    entry.skip_rerun(&mut exec, 3).unwrap();
    assert!(matches!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Suspended { .. }));
    for run in 1..=RUNS {
        RUN.store(run, Relaxed);
        entry.rerun_nested(&mut exec, &mut b, &[2], &mut run_over_partly_rearmed).unwrap();
        entry.run_pipeline(&mut exec, &mut b, Call::resume(4)).unwrap();
        assert_eq!(BAD.load(Relaxed), 0, "run {run}: a live pin was handed out again");
    }
    assert_eq!(BUILDS.load(Relaxed), 1);
    entry.end(exec, true);
}

/// A recursive term's body: scratch drawn, then parked over it.
unsafe extern "C-unwind" fn k_term(ctx: *mut Ctx) -> i64 {
    assert!(((*(*ctx).program).arena_grow.expect("the grow host"))(ctx, GROW_BYTES) > 0);
    let p = (*ctx).arena_cur as usize;
    let mut e = EVER.lock().unwrap();
    if !e.contains(&p) {
        e.push(p);
    }
    (*ctx).resume = resume::word(resume::EMIT, 0);
    suspend(false)
}

/// The CTE around it: one generation a pull.
unsafe extern "C-unwind" fn k_generation(ctx: *mut Ctx) -> i64 {
    let (e, x, b) = frame();
    e.rearm_pulled(x, &[0]).unwrap();
    assert_eq!(e.pull_nested(x, b, &[0], &mut run_whole).unwrap(), Pulled::Stopped);
    (*ctx).resume = resume::word(resume::EMIT, 0);
    suspend(false)
}

/// A caller that takes no chunk of its own: what is pinned under it is the runs' alone.
unsafe extern "C-unwind" fn k_reader(ctx: *mut Ctx) -> i64 {
    (*ctx).resume = resume::word(resume::EMIT, 0);
    suspend(false)
}

#[test]
fn a_term_parked_over_its_scratch_holds_no_chunk_per_generation() {
    let _g = fresh();
    let program = Arc::new(chain(&[k_term, k_generation, k_reader], Lifetimes::new(vec![member(0, Runner::Set(0))]).unwrap()));
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(64 << 20))).unwrap();
    entry.skip_rerun(&mut exec, 1).unwrap();
    entry.skip_pulled(&mut exec, &[2]).unwrap();
    assert!(matches!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Suspended { .. }));
    for _ in 0..100 {
        publish(&mut entry, &mut exec, &mut b);
        assert_eq!(entry.pull_nested(&mut exec, &mut b, &[1], &mut run_whole).unwrap(), Pulled::Stopped);
    }
    let ever = EVER.lock().unwrap().len();
    assert!(ever <= 4, "{ever} chunks over 100 generations");
    entry.end(exec, false);
}

/// A member its set keeps, filled again.
unsafe extern "C-unwind" fn k_refilled(ctx: *mut Ctx) -> i64 {
    PINS.lock().unwrap().clear();
    pin_stamped(ctx, stamp(BUILDS.fetch_add(1, Relaxed)));
    DONE
}

/// A plan whose set's kept member is filled again twice a pull, parked over the last fill.
unsafe extern "C-unwind" fn k_refills(ctx: *mut Ctx) -> i64 {
    check_live();
    let (e, x, b) = frame();
    for _ in 0..2 {
        x.next_set(1);
        e.refill_nested(x, b, &[0], &mut run_whole).unwrap();
        check_live();
    }
    (*ctx).resume = resume::word(resume::EMIT, 0);
    suspend(false)
}

#[test]
fn a_kept_member_filled_again_inside_a_pull_holds_one_fills_pins() {
    let _g = fresh();
    let kept = RunMember { life: RunLife::FirstRun, ..member(0, Runner::Set(1)) };
    let program = Arc::new(chain(&[k_refilled, k_refills, k_reader], Lifetimes::new(vec![kept]).unwrap()));
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(64 << 20))).unwrap();
    entry.skip_rerun(&mut exec, 1).unwrap();
    entry.skip_pulled(&mut exec, &[2]).unwrap();
    assert!(matches!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Suspended { .. }));
    for _ in 0..100 {
        publish(&mut entry, &mut exec, &mut b);
        assert_eq!(entry.pull_nested(&mut exec, &mut b, &[1], &mut run_whole).unwrap(), Pulled::Stopped);
    }
    assert_eq!((BUILDS.load(Relaxed), BAD.load(Relaxed)), (200, 0));
    let ever = EVER.lock().unwrap().len();
    // the live fill, the one before it (unpinned at the set's next run) and the one being made
    assert!(ever <= 3, "{ever} chunks pinned over 200 fills");
    entry.end(exec, false);
}

/// A plan that has its set's kept member filled at its first pull only, and reads that fill at every later one.
unsafe extern "C-unwind" fn k_fills_once(ctx: *mut Ctx) -> i64 {
    check_live();
    if BUILDS.load(Relaxed) == 0 {
        let (e, x, b) = frame();
        x.next_set(1);
        e.refill_nested(x, b, &[0], &mut run_whole).unwrap();
    }
    (*ctx).resume = resume::word(resume::EMIT, 0);
    suspend(false)
}

unsafe extern "C-unwind" fn k_filled_each(ctx: *mut Ctx) -> i64 {
    pin_stamped(ctx, stamp(BUILDS.fetch_add(1, Relaxed)));
    DONE
}

/// The member filled again while the plan is parked over its first fill, by a run the plan is no part of.
#[test]
fn a_fill_a_parked_plan_stopped_over_outlives_a_refill_outside_it() {
    let _g = fresh();
    let kept = RunMember { life: RunLife::FirstRun, ..member(0, Runner::Set(1)) };
    let program = Arc::new(chain(&[k_filled_each, k_fills_once, k_owner], Lifetimes::new(vec![kept]).unwrap()));
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(64 << 20))).unwrap();
    entry.skip_rerun(&mut exec, 1).unwrap();
    entry.skip_pulled(&mut exec, &[2]).unwrap();
    assert!(matches!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Suspended { .. }));
    publish(&mut entry, &mut exec, &mut b);
    assert_eq!(entry.pull_nested(&mut exec, &mut b, &[1], &mut run_whole).unwrap(), Pulled::Stopped);
    for run in 1..=RUNS {
        RUN.store(run, Relaxed);
        exec.next_set(1);
        entry.refill_nested(&mut exec, &mut b, &[0], &mut run_whole).unwrap();
        entry.run_pipeline(&mut exec, &mut b, Call::resume(4)).unwrap();
        PINS.lock().unwrap().truncate(1); // the parked plan's; the refills' are dead at the next
        assert_eq!(BAD.load(Relaxed), 0, "refill {run}: the parked plan's fill was handed out again");
        publish(&mut entry, &mut exec, &mut b);
        if run < RUNS {
            assert_eq!(entry.pull_nested(&mut exec, &mut b, &[1], &mut run_whole).unwrap(), Pulled::Stopped);
        }
    }
    entry.end(exec, true);
}
