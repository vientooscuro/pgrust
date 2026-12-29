//! Op 14 inside a pulled set: the error of a producer of the set (`Entry::pull_nested`) goes to a build of the set that
//! defers, which is not run then, never to the build of the set's reader: `defer_fed` walked from the pulled store on to that
//! build, passed the pulled pipeline as done, and the pull called it over a slot no producer had opened (a data-modifying
//! CTE whose UPDATE or DELETE joins another CTE that raises: SIGSEGV).
//! Pipelines: 0 the feeder (a range count, slot 1), 1 a build over it (slot 2), 2 the pulled pipeline (reads 2, slot 0),
//! 3 the reader's build (reads 0, slot 3), 4 the statement's emit.
use gravity_driver_rig as common;

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8};
use std::sync::Arc;

use common::*;
use gravity_abi::breaker::{Breaker, BreakerKind};
use gravity_abi::status::DONE;
use gravity_abi::Ctx;
use gravity_driver::{Binding, Call, Entry, Error, Exec, Grant, Merge, Pulled, Result, State, Step};
use gravity_program::{Arena, Code, End, Generation, Handle, Layout, OutCol, Pipeline, PlanKey, Program, Reason, SiteDesc, WritePlan};

const KEY: PlanKey = PlanKey { handle: Handle(43), generation: Generation(1) };
const THR: [u64; 1] = [7];

static BUILDS: AtomicU32 = AtomicU32::new(0);
static PULLS: AtomicU32 = AtomicU32::new(0);
/// Whether pipeline 1, or pipeline 3, defers.
static INNER: AtomicBool = AtomicBool::new(false);
static OUTER: AtomicBool = AtomicBool::new(false);

unsafe extern "C-unwind" fn k_build(_ctx: *mut Ctx) -> i64 {
    BUILDS.fetch_add(1, Relaxed);
    DONE
}

unsafe extern "C-unwind" fn k_pull(_ctx: *mut Ctx) -> i64 {
    PULLS.fetch_add(1, Relaxed);
    DONE
}

struct Fed(&'static AtomicBool);

impl Merge for Fed {
    fn defer_error(&self, _leader: &mut State<'_>) -> Result<bool> {
        Ok(self.0.load(Relaxed))
    }
    fn defers(&self) -> bool {
        self.0.load(Relaxed)
    }
}

struct Plain;

impl Merge for Plain {}

fn merge_for(p: usize) -> &'static dyn Merge {
    static MERGES: (Plain, Fed, Fed) = (Plain, Fed(&INNER), Fed(&OUTER));
    match p {
        1 => &MERGES.1,
        3 => &MERGES.2,
        _ => &MERGES.0,
    }
}

fn program() -> Program {
    let st = Arena::new(1 << 14);
    let sites = [SiteDesc::range_source(st.handle(), 2001, &[1, 2])];
    let agg = |slot| End::Breaker(Breaker::sized(BreakerKind::PlainAgg, COUNT_SUM_BYTES).in_slot(slot));
    let none = |slot| Pipeline::serial(-1, agg(slot), Reason::NoDrivingSite);
    let pipes = [
        (Pipeline::serial(0, agg(1), Reason::Host), Code::hand(k_range_count)),
        (none(2).consuming(&[1]), Code::hand(k_build)),
        (none(0).consuming(&[2]), Code::hand(k_pull)),
        (none(3).consuming(&[0]), Code::hand(k_noop)),
        (Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite).consuming(&[3]), Code::hand(k_noop)),
    ];
    let cols: [OutCol; 1] = [OutCol::new("c0", 20, -1, 8, true)];
    Program::with_pipelines(Layout { nsites: 1, out_natts: 1, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 }, &sites, &cols, WritePlan::SELECT, pipes)
}

fn run_member(e: &mut Entry, x: &mut Exec, b: &mut Binding<'_>, p: usize) -> Result<()> {
    match e.run_pipeline(x, b, Call::batch(4)) {
        Ok(Step::Done) => Ok(()),
        Ok(s) => panic!("member {p} stopped with {s:?}"),
        Err(err) => e.defer_failed(x, b, merge_for(p), p, err).or_else(|err| e.defer_fed(x, b, &merge_for, p, err)),
    }
}

/// The first pull of the set whose feeder raises, and the error held after it.
fn pull(inner: bool, outer: bool) -> (Result<Pulled>, Option<Error>) {
    INNER.store(inner, Relaxed);
    OUTER.store(outer, Relaxed);
    let program = Arc::new(program());
    let table = RangeTable::new(24, 10);
    table.fail_block.store(5, Relaxed);
    let mut derive = FakeDerive::ranges(table.clone());
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    let mut sink = LegSink::new();
    let mut b = binding(&THR, &[0], &mut sink, &flag);
    let mut exec = entry.start(Some(KEY), &program, &mut derive, &mut b, lease(Grant::of(8 << 20))).unwrap();
    entry.skip_deferred(&mut exec);
    entry.skip_deferred(&mut exec);
    entry.skip_pulled(&mut exec, &[3]).unwrap();
    assert_eq!(exec.next_pipeline(), 3);
    let r = entry.pull_nested(&mut exec, &mut b, &[0, 1, 2], &mut run_member);
    assert_eq!(exec.next_pipeline(), 3, "the reader's place back");
    let held = exec.held_error();
    entry.end(exec, false);
    assert_eq!(table.pins.load(Relaxed), 0);
    (r, held)
}

#[test]
fn a_pulled_sets_error_never_leaves_it_for_its_readers_build() {
    let raised = Error::host("range read failed");
    // no build of the set takes it: the pull's error, though its reader's build defers
    assert_eq!(pull(false, true), (Err(raised.clone()), None));
    assert_eq!((BUILDS.load(Relaxed), PULLS.load(Relaxed)), (0, 0), "nothing runs past the failed producer");
    // the set's own build takes it, and is not run over the feeder's missing rows; its probe goes on to raise it
    assert_eq!(pull(true, true), (Ok(Pulled::Done), Some(raised)));
    assert_eq!((BUILDS.load(Relaxed), PULLS.load(Relaxed)), (0, 1));
}
