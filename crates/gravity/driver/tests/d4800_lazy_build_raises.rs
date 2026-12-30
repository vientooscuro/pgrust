//! D4800 (op 14 over D824's lazy build): a lazy build runs in its reader's `build_wait`, once a row reaches that reader,
//! which is where PG's outer-first join builds and raises. Its reader takes no deferral over a lazy build (lowerv4 hashjoin
//! probe.rs `defer && !lazy`), but the build's merge kept its DEFER bit (a keyed nest's raising inner under road
//! nest.key.eq), so the build's error, or its feeder's (`defer_fed`), was held for a first row that had already passed:
//! nothing raised it, the build read as failed-empty, and the statement returned (0, 0) where PG raises. Now a lazy
//! build's error is not held: the wait returns it. An eager deferred build still holds its error for the first row, and
//! a lazy held run's fill (a merge that holds its own error and defers no feeder, as exec ops/sort/held.rs `HeldRows`:
//! D1108's plan Material run whole at the nest's first outer row) still holds its error for its reader's record.
//! Programs: own (0 the lazy build of 1, slot 0, deferring; 1 the probe); fed (0 the feeder, slot 0, 1 the lazy build
//! of 2 that reads it, slot 1, deferring; 2 the probe); eager (0 the build, deferring, not lazy; 1 the probe).
use gravity_driver_rig as common;

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicUsize};
use std::sync::Arc;

use common::*;
use gravity_abi::breaker::{Breaker, BreakerKind};
use gravity_abi::ctx::FLAG_PENDING_SHIFT;
use gravity_abi::status::{build_wait, DONE};
use gravity_abi::Ctx;
use gravity_driver::{Binding, Call, Entry, Error, Exec, Grant, Merge, Result, State, Step};
use gravity_program::{Arena, Code, End, Generation, Handle, Layout, OutCol, Pipeline, PlanKey, Program, Reason, SiteDesc, WritePlan};

const THR: [u64; 1] = [7];

/// Whether the probe's outer has a row (else it ends without waiting, as PG's outer-first join over an empty outer).
static PROBE_ROW: AtomicBool = AtomicBool::new(true);
/// The build's count the probe read, -1 before.
static PROBE_READ: AtomicI64 = AtomicI64::new(-1);

/// The probe: waits for its lazy build at its first row while its consumed slot is pending, then reads the build.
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

/// The fed build: its feeder's rows reach it, nothing more.
unsafe extern "C-unwind" fn k_build(_ctx: *mut Ctx) -> i64 {
    DONE
}

struct Plain;

impl Merge for Plain {}

/// JOIN's outer-first build with its DEFER bit: it takes the error (counted).
struct Deferring(AtomicUsize);

impl Merge for Deferring {
    fn defer_error(&self, _leader: &mut State<'_>) -> Result<bool> {
        self.0.fetch_add(1, Relaxed);
        Ok(true)
    }
    fn defers(&self) -> bool {
        true
    }
}

/// A held run's fill (exec ops/sort/held.rs `HeldRows`, D1108's plan Material): it takes its own error (counted), and is
/// not op 14's deferring build variant (`defers` false): its reader raises the error at the record the fill stopped at.
struct HeldRun(AtomicUsize);

impl Merge for HeldRun {
    fn defer_error(&self, _leader: &mut State<'_>) -> Result<bool> {
        self.0.fetch_add(1, Relaxed);
        Ok(true)
    }
}

static PLAIN: Plain = Plain;
static DEFER: Deferring = Deferring(AtomicUsize::new(0));
static HELD_RUN: HeldRun = HeldRun(AtomicUsize::new(0));
/// Whether the build's merge is the held run's (`HELD_RUN`) rather than the deferring build's (`DEFER`).
static RUN_MERGE: AtomicBool = AtomicBool::new(false);

/// The build's merge's takes so far, either merge's.
fn takes() -> usize {
    DEFER.0.load(Relaxed) + HELD_RUN.0.load(Relaxed)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Shape {
    Own,
    Fed,
    Eager,
}

impl Shape {
    /// The build's pipeline (the deferring merge).
    fn build(self) -> usize {
        if self == Shape::Fed {
            1
        } else {
            0
        }
    }

    fn probe(self) -> usize {
        self.build() + 1
    }

    fn program(self) -> Program {
        let st = Arena::new(1 << 14);
        let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
        let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
        let layout = Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 };
        let agg = |slot: u8| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(slot));
        let probe = || Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite);
        match self {
            Shape::Own | Shape::Eager => {
                let mut build = Pipeline::serial(0, agg(0), Reason::Host);
                if self == Shape::Own {
                    build.lazy_for = 1;
                }
                Program::with_pipelines(layout, &sites, &cols, WritePlan::SELECT, [(build, Code::hand(k_range_count)), (probe().consuming(&[0]), Code::hand(k_probe))])
            }
            Shape::Fed => {
                let mut feeder = Pipeline::serial(0, agg(0), Reason::Host);
                feeder.lazy_for = 2;
                let mut build = Pipeline::serial(-1, agg(1), Reason::NoDrivingSite).consuming(&[0]);
                build.lazy_for = 2;
                let pipes = [(feeder, Code::hand(k_range_count)), (build, Code::hand(k_build)), (probe().consuming(&[1]), Code::hand(k_probe))];
                Program::with_pipelines(layout, &sites, &cols, WritePlan::SELECT, pipes)
            }
        }
    }

    fn merge_for(self) -> impl Fn(usize) -> &'static dyn Merge {
        move |p: usize| -> &'static dyn Merge {
            if p == self.build() && RUN_MERGE.load(Relaxed) {
                &HELD_RUN
            } else if p == self.build() {
                &DEFER
            } else {
                &PLAIN
            }
        }
    }
}

/// A producer's run, as the runner's width-1 producer arm: its error held when its merge defers it (`defer_failed`) or
/// the deferring build it feeds takes it (`defer_fed`), else the run's error.
fn run_producer(shape: Shape, e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, p: usize) -> Result<()> {
    let merge_for = shape.merge_for();
    match e.run_pipeline(x, b, Call::batch(4)) {
        Ok(Step::Done) => Ok(()),
        Ok(s) => panic!("producer {p} stopped with {s:?}"),
        Err(err) => e.defer_failed(x, b, merge_for(p), p, err).or_else(|err| e.defer_fed(x, b, &merge_for, p, err)),
    }
}

/// The probe's run: a `BuildWait` runs the lazy build (`run_producer` for each pipeline of its wait), then the call
/// resumes at its row.
fn run_probe(shape: Shape, e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>) -> Result<()> {
    let mut call = Call::batch(4);
    loop {
        match e.run_pipeline(x, b, call)? {
            Step::Done => return Ok(()),
            Step::BuildWait { pipeline } => {
                e.build_wait(x, b, pipeline, &mut |e, x, b, p| run_producer(shape, e, x, b, p))?;
                call = Call::resume(4);
            }
            s => panic!("the probe stopped with {s:?}"),
        }
    }
}

/// One statement of `shape`: the build's range failing (`fails`) or not, the probe's outer with a row or not. The
/// statement's result, the error held at its end, the build's merge's takes and the probe's read.
fn statement(shape: Shape, handle: u64, fails: bool, row: bool) -> (Result<()>, Option<Error>, usize, i64) {
    let program = Arc::new(shape.program());
    let table = RangeTable::new(24, 10);
    table.fail_block.store(if fails { 5 } else { u64::MAX }, Relaxed);
    let mut derive = FakeDerive::ranges(table.clone());
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let key = PlanKey { handle: Handle(handle), generation: Generation(1) };
    let mut exec = entry.start(Some(key), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
    PROBE_ROW.store(row, Relaxed);
    PROBE_READ.store(-1, Relaxed);
    let taken = takes();
    let r = (|| {
        for p in 0..shape.probe() {
            if !entry.skip_lazy(&mut exec)? {
                assert_eq!(shape, Shape::Eager, "pipeline {p} steps past only when lazy");
                run_producer(shape, &mut entry, &mut exec, &mut b, p)?;
            }
        }
        run_probe(shape, &mut entry, &mut exec, &mut b)
    })();
    let held = exec.held_error();
    let ok = r.is_ok();
    entry.end(exec, ok);
    assert_eq!(table.pins.load(Relaxed), 0, "{shape:?}: no pin outlives the statement");
    (r, held, takes() - taken, PROBE_READ.load(Relaxed))
}

/// The tests of this binary one at a time: the probe's and the merges' counters are statics (the build's merge the
/// deferring build's unless a test picks the held run's).
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    RUN_MERGE.store(false, Relaxed);
    g
}

#[test]
fn a_lazy_builds_error_raises_at_its_wait_and_is_never_held() {
    let _g = serial();
    for (shape, handle) in [(Shape::Own, 4800), (Shape::Fed, 4801)] {
        let (r, held, taken, read) = statement(shape, handle, true, true);
        assert_eq!(r, Err(Error::host("range read failed")), "{shape:?}: the wait raises the build's error, as PG's join raises it there");
        assert_eq!(held, None, "{shape:?}: nothing held for a first row that has passed");
        assert_eq!(taken, 0, "{shape:?}: the build's merge never takes the error");
        assert_eq!(read, -1, "{shape:?}: the probe never reads a failed build");
    }
}

#[test]
fn a_lazy_build_with_no_row_at_its_probe_never_runs_and_one_that_succeeds_is_read() {
    let _g = serial();
    for (shape, handle) in [(Shape::Own, 4802), (Shape::Fed, 4803)] {
        let (r, held, taken, read) = statement(shape, handle, true, false);
        assert_eq!((r, held, taken, read), (Ok(()), None, 0, -1), "{shape:?}: an empty outer never builds, never raises");
        let (r, held, taken, read) = statement(shape, handle + 10, false, true);
        assert_eq!((r, held, taken), (Ok(()), None, 0), "{shape:?}: a quiet build");
        assert!(read > 0 || shape == Shape::Fed, "{shape:?}: the probe reads the build's count ({read})");
    }
}

#[test]
fn an_eager_deferred_builds_error_is_still_held_for_the_first_row() {
    let _g = serial();
    let (r, held, taken, _) = statement(Shape::Eager, 4804, true, false);
    assert_eq!(r, Ok(()), "the eager build's error is held: an empty outer never raises it");
    assert_eq!(held, Some(Error::host("range read failed")), "held for the probe's first row");
    assert_eq!(taken, 1, "the build's merge took it once");
}

#[test]
fn a_lazy_held_runs_fill_still_holds_its_error_for_its_readers_record() {
    let _g = serial();
    RUN_MERGE.store(true, Relaxed);
    let (r, held, taken, _) = statement(Shape::Own, 4805, true, true);
    assert_eq!(r, Ok(()), "D1108: the fill's error is held over its lazy run too, not raised at the wait");
    assert_eq!(held, Some(Error::host("range read failed")), "held for the reader, which raises it at its record");
    assert_eq!(taken, 1, "the held run's merge took it once");
}

/// An Init's members run ahead of its reader: the feeder's error is held for the build it feeds, which that hold passes, so
/// the build's own turn is stepped past, as in a nested run, never run over the slot the hold freed.
#[test]
fn members_run_ahead_step_past_the_build_a_held_feeder_passed() {
    static BUILT: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C-unwind" fn k_built(_ctx: *mut Ctx) -> i64 {
        BUILT.fetch_add(1, Relaxed);
        DONE
    }
    unsafe extern "C-unwind" fn k_done(_ctx: *mut Ctx) -> i64 {
        DONE
    }
    let _g = serial();
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    let layout = Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 };
    let agg = |slot: u8| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(slot));
    let feeder = Pipeline::serial(0, agg(0), Reason::Host);
    let build = Pipeline::serial(-1, agg(1), Reason::NoDrivingSite).consuming(&[0]);
    let probe = Pipeline::serial(-1, agg(2), Reason::NoDrivingSite).consuming(&[1]);
    let reader = Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming(&[2]);
    let pipes = [(feeder, Code::hand(k_range_count)), (build, Code::hand(k_built)), (probe, Code::hand(k_done)), (reader, Code::hand(k_done))];
    let program = Arc::new(Program::with_pipelines(layout, &sites, &cols, WritePlan::SELECT, pipes));
    for (i, fails) in [false, true].into_iter().enumerate() {
        let table = RangeTable::new(24, 10);
        table.fail_block.store(if fails { 5 } else { u64::MAX }, Relaxed);
        let mut derive = FakeDerive::ranges(table.clone());
        let mut entry = Entry::new(2);
        let flag = AtomicU8::new(0);
        let mut sink = LegSink::new();
        let mut b = binding(&THR, &[0], &mut sink, &flag);
        let key = PlanKey { handle: Handle(4890 + i as u64), generation: Generation(1) };
        let mut exec = entry.start(Some(key), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
        for _ in 0..3 {
            entry.skip_deferred(&mut exec);
        }
        let (built, taken) = (BUILT.load(Relaxed), takes());
        entry.run_ahead(&mut exec, &mut b, &[0, 1, 2], &mut |e, x, b, p| run_producer(Shape::Fed, e, x, b, p)).unwrap();
        assert_eq!((BUILT.load(Relaxed) - built, takes() - taken), if fails { (0, 1) } else { (1, 0) }, "fails {fails}: a held feeder's build never runs");
        assert_eq!(exec.held_error().is_some(), fails);
        assert_eq!(entry.run_pipeline(&mut exec, &mut b, Call::batch(4)).unwrap(), Step::Done);
        entry.end(exec, true);
    }
}

unsafe extern "C-unwind" fn k_waits(ctx: *mut Ctx) -> i64 {
    if (*ctx).flags & 1 << FLAG_PENDING_SHIFT != 0 { build_wait(0) } else { DONE }
}

/// Waits of a rerun set {build, probe} whose lazy build a chain of `chain` pipelines feeds, the first one (over the range)
/// failing at the waits `fails` names: per wait its error, else the runs of the chain's others. `other`:
/// the failing pipeline is a member of a rerun set of its own. `again`: on the Node of an execution that ended well before.
fn waits(handle: u64, chain: usize, fails: &[bool], (other, again): (bool, bool)) -> Vec<Result<usize>> {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    static SLOTS: [[u8; 1]; 5] = [[0], [1], [2], [3], [4]];
    unsafe extern "C-unwind" fn k_link(_ctx: *mut Ctx) -> i64 {
        RUNS.fetch_add(1, Relaxed);
        DONE
    }
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    let layout = Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 };
    let agg = |slot: usize| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(slot as u8));
    let (build, probe) = (chain, chain + 1);
    let mut pipes = vec![(Pipeline::serial(0, agg(0), Reason::Host), Code::hand(k_range_count))];
    for p in 1..=build {
        pipes.push((Pipeline::serial(-1, agg(p), Reason::NoDrivingSite).consuming(&SLOTS[p - 1]), Code::hand(k_link)));
    }
    // as the lowering declares them: deferred to the probe, those outside the set kept to the owner
    for (p, x) in pipes.iter_mut().enumerate() {
        x.0.lazy_for = probe as i16;
        x.0.live_through = if p < build { probe as i16 + 1 } else { -1 };
    }
    pipes.push((Pipeline::serial(-1, agg(probe), Reason::NoDrivingSite).consuming(&SLOTS[build]), Code::hand(k_waits)));
    pipes.push((Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming(&SLOTS[probe]), Code::hand(k_link)));
    let mut program = rerun_set(Program::with_pipelines(layout, &sites, &cols, WritePlan::SELECT, pipes), &[build as u16, probe as u16]);
    if other {
        use gravity_program::lifetime::{Lifetimes, RunLife, RunMember, Runner, NO_PROBE};
        let member = |pipeline: usize, set: u16, lazy_probe: u16| RunMember { pipeline: pipeline as u16, runner: Runner::Set(set), life: RunLife::EveryRun, lazy_probe };
        let mut d = program.v4.as_deref().map(|d| d.thaw()).unwrap_or_default();
        d.lifetimes = Lifetimes::new(vec![member(0, 1, NO_PROBE), member(build, 0, probe as u16), member(probe, 0, NO_PROBE)]).expect("one runner per member");
        program.set_v4(&d);
    }
    let program = Arc::new(program);
    let table = RangeTable::new(24, 10);
    let mut derive = FakeDerive::ranges(table.clone());
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let key = PlanKey { handle: Handle(handle), generation: Generation(1) };
    // pipeline 1's merge defers (`Shape::Fed`), over a slot still pending: the failing feeder's error is the wait's
    let member = &mut |e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, _p: usize| run_probe(Shape::Fed, e, x, b);
    let mut start = |entry: &mut Entry, b: &mut Binding<'_>| {
        let mut exec = entry.start(Some(key), &program, &mut derive, b, lease(Grant::of(8 << 20))).unwrap();
        for _ in 0..=build {
            assert!(entry.skip_lazy(&mut exec).unwrap());
        }
        entry.skip_rerun(&mut exec, probe + 1).unwrap();
        exec
    };
    let mut first = None;
    if again {
        table.fail_block.store(u64::MAX, Relaxed);
        let mut exec = start(&mut entry, &mut b);
        entry.rerun_nested(&mut exec, &mut b, &[build as u16, probe as u16], member).unwrap();
        first = Some(exec.node() as *const _ as usize);
        entry.end(exec, true);
    }
    let mut exec = start(&mut entry, &mut b);
    assert!(first.is_none_or(|n| n == exec.node() as *const _ as usize), "the second execution runs on the first one's Node");
    let mut out = Vec::new();
    for &fail in fails {
        table.fail_block.store(if fail { 5 } else { u64::MAX }, Relaxed);
        let runs = RUNS.load(Relaxed);
        let r = entry.rerun_nested(&mut exec, &mut b, &[build as u16, probe as u16], member);
        assert!(exec.held_error().is_none(), "a pending build's wait raises its feeder's error");
        out.push(r.map(|()| RUNS.load(Relaxed) - runs));
    }
    let ok = out.iter().all(|r| r.is_ok());
    entry.end(exec, ok);
    out
}

/// A feeder that failed starts over at the next wait, with all it feeds; the waits after that run the set's build alone, over
/// what its feeders made.
#[test]
fn a_failed_feeder_starts_over_and_then_stands() {
    let _g = serial();
    let mut w = waits(4895, 3, &[true, false, false], (false, false)).into_iter();
    let first = w.next().unwrap();
    assert!(matches!(&first, Err(Error::Host(why)) if why.contains("range read failed")), "{first:?}");
    assert_eq!(w.map(|w| w.unwrap()).collect::<Vec<_>>(), [3, 1]);
}

/// The feeder of the set's own build fails again at each wait: each raises the error, none builds over the failed run's rows.
#[test]
fn a_feeder_of_the_sets_own_build_raises_at_each_wait() {
    let _g = serial();
    for (i, w) in waits(4896, 1, &[true; 3], (false, false)).into_iter().enumerate() {
        assert!(matches!(&w, Err(Error::Host(why)) if why.contains("range read failed")), "wait {i}: {w:?}");
    }
}

/// The failed feeder is a rerun set's member, whose set has a state of its own: it cannot start over by itself, so the next
/// wait is refused by name, never built over the rows the failed run left with its error gone.
#[test]
fn a_failed_feeder_that_cannot_start_over_refuses_the_next_wait() {
    let _g = serial();
    // a prepared statement's next execution too, on the Node whose feeder ran to its end the time before
    for again in [false, true] {
        let mut w = waits(4897 + 10 * again as u64, 1, &[true; 2], (true, again)).into_iter();
        let first = w.next().unwrap();
        assert!(matches!(&first, Err(Error::Host(why)) if why.contains("range read failed")), "again {again}: the first wait: {first:?}");
        match w.next().unwrap() {
            Err(Error::Refused(why)) => assert!(why.contains("pipeline 0 failed under a lazy build"), "{why}"),
            r => panic!("again {again}: the second wait: {r:?}"),
        }
    }
}

/// A reader asks for the held error only over a region whose fill failed: with the error dropped since, the statement is
/// refused, never answered over an empty region.
#[test]
fn a_failed_region_without_its_error_is_refused_at_its_reader() {
    unsafe extern "C-unwind" fn k_reads_failed(ctx: *mut Ctx) -> i64 {
        gravity_abi::program::raise_held(ctx, 0)
    }
    let _g = serial();
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    let layout = Layout { nsites: 0, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 };
    let pipes = [(Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite), Code::hand(k_reads_failed))];
    let program = Arc::new(Program::with_pipelines(layout, &[], &cols, WritePlan::SELECT, pipes));
    let mut derive = FakeDerive::ranges(RangeTable::new(24, 10));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let key = PlanKey { handle: Handle(4898), generation: Generation(1) };
    let mut exec = entry.start(Some(key), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
    match entry.run_pipeline(&mut exec, &mut b, Call::batch(4)) {
        Err(Error::Refused(why)) => assert!(why.contains("after its held error was dropped"), "{why}"),
        r => panic!("the read of a failed region: {r:?}"),
    }
    entry.end(exec, false);
}

/// A rerun set of feeder, link, deferring build and probe run again and again, the feeder failing at some runs: a hold passes
/// the link before its slot ever opened, and the next run opens and runs it as the first, or holds the feeder's error again.
#[test]
fn a_link_a_hold_passed_opens_at_the_sets_next_run() {
    static LINKS: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C-unwind" fn k_link(ctx: *mut Ctx) -> i64 {
        LINKS.fetch_add(1, Relaxed);
        count_sum(own(ctx)).add_count(0, 1);
        DONE
    }
    unsafe extern "C-unwind" fn k_done(_ctx: *mut Ctx) -> i64 {
        DONE
    }
    let _g = serial();
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    let layout = Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 };
    let agg = |slot: u8| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(slot));
    let pipes = vec![
        (Pipeline::serial(0, agg(0), Reason::Host), Code::hand(k_range_count)),
        (Pipeline::serial(-1, agg(1), Reason::NoDrivingSite).consuming(&[0]), Code::hand(k_link)),
        (Pipeline::serial(-1, agg(2), Reason::NoDrivingSite).consuming(&[1]), Code::hand(k_done)),
        (Pipeline::serial(-1, agg(3), Reason::NoDrivingSite).consuming(&[2]), Code::hand(k_done)),
        (Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming(&[3]), Code::hand(k_done)),
    ];
    let set = [0u16, 1, 2, 3];
    let program = Arc::new(rerun_set(Program::with_pipelines(layout, &sites, &cols, WritePlan::SELECT, pipes), &set));
    let table = RangeTable::new(24, 10);
    let mut derive = FakeDerive::ranges(table.clone());
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let key = PlanKey { handle: Handle(4920), generation: Generation(1) };
    let mut exec = entry.start(Some(key), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
    for _ in set {
        entry.skip_rerun(&mut exec, 4).unwrap();
    }
    let merge_for = |p: usize| -> &'static dyn Merge { if p == 2 { &DEFER } else { &PLAIN } };
    for (i, fails) in [true, true, false, true, false].into_iter().enumerate() {
        table.fail_block.store(if fails { 5 } else { u64::MAX }, Relaxed);
        let (links, taken) = (LINKS.load(Relaxed), takes());
        let r = entry.rerun_nested(&mut exec, &mut b, &set, &mut |e, x, b, p| match e.run_pipeline(x, b, Call::batch(4)) {
            Ok(s) => Ok(assert_eq!(s, Step::Done, "run {i}, pipeline {p}")),
            Err(err) => e.defer_failed(x, b, merge_for(p), p, err).or_else(|err| e.defer_fed(x, b, &merge_for, p, err)),
        });
        assert!(r.is_ok(), "run {i}: no row reached the probe: {r:?}");
        assert_eq!((LINKS.load(Relaxed) - links, takes() - taken), if fails { (0, 1) } else { (1, 0) }, "run {i}");
    }
    entry.end(exec, true);
}
