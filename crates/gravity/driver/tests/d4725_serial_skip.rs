//! D4725: under `slots::serial_skip` a worker slot never binds the source of a site that only serial pipelines drive (a
//! pgrc merged sorted site's, whose bind is not at-claim). The open of a parallel section over another site then binds
//! no slot on the leader, each claimed slot binds that site's source alone at its claim, and the serial site's source is
//! bound by no slot. With `Skip::Off` the serial site's source, which does not bind at claim, makes the open bind every
//! slot of the width, both sources, on the leader.

use gravity_driver_rig as common;

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use common::*;
use gravity_abi::MorselRange;
use gravity_driver::{Claimed, Entry};
use gravity_program::{End, Pipeline, Program, Reason, SiteDesc, WritePlan};

/// The switches are the process's: one test at a time.
static SWITCH: pgsync::Mutex<()> = pgsync::Mutex::new(());
const NULLS: [u8; 1] = [0];
const WIDTH: u16 = 4;
const CLAIMED: u16 = 2;

/// A parallel arm over range site 0 (binds at claim) and a serial arm over index site 1 (does not); `nested`: index site 1
/// is instead a nest's inner in its leader form, which no pipeline drives.
fn program(nested: bool, code: unsafe extern "C-unwind" fn(*mut gravity_abi::Ctx) -> i64) -> Program {
    let st = gravity_program::Arena::new(1 << 14);
    let a = st.handle();
    let sites = [SiteDesc::range_source(a, 2001, &[1, 2]), SiteDesc::index_source(a, 1008, 1108, &[1, 2, 3], &[0, 1, 2], &[3, 4, 5])];
    let pipes = [(Pipeline::eligible(0, End::Sink, 1000), gravity_program::Code::hand(code)), (Pipeline::serial(if nested { -1 } else { 1 }, End::Sink, Reason::Host), gravity_program::Code::hand(k_range_rows_1))];
    let layout = gravity_program::Layout { nsites: 2, out_natts: 2, out_rows: 4, scratch_bytes: 0, exec_bytes: 0 };
    let cols: [gravity_program::OutCol; 2] = core::array::from_fn(|i| gravity_program::OutCol::new(["c0", "c1"][i], 20, -1, 8, true));
    Program::with_pipelines(layout, &sites, &cols, WritePlan::SELECT, pipes)
}

#[test]
fn a_slot_never_binds_a_site_only_serial_pipelines_drive() {
    binds_at_the_open(false);
}

/// A leader-form index site keeps relations opened on the leader's thread: a worker reads an index in a form of its own.
#[test]
fn a_slot_never_binds_a_leader_form_index_site() {
    binds_at_the_open(true);
}

fn binds_at_the_open(nested: bool) {
    let _one = pgsync::lock(&SWITCH);
    gravity_driver::slots::set_bind_at_claim(true);
    let table = RangeTable::new(24, 10);
    table.at_claim.store(true, Ordering::Relaxed);
    let (mut derive, stats) = FakeDerive::ranges(table.clone()).with_stats();
    let program = Arc::new(program(nested, k_range_rows));
    let mut entry = Entry::new(2);
    let flag = AtomicU8::new(0);
    for skip in [false, true] {
        gravity_driver::slots::set_serial_skip(skip);
        let mut sink = LegSink::new();
        let mut b = binding(&[0], &NULLS, &mut sink, &flag);
        let mut exec = entry.start(None, &program, &mut derive, &mut b, lease(gravity_driver::Grant::of(8 << 20))).unwrap();
        let (ranges0, index0) = (table.bound_now.load(Ordering::Relaxed), stats.binds.get());
        let open = entry.open_section(&mut exec, &b, &mut derive, 0, WIDTH).unwrap();
        let (ranges, index) = (table.bound_now.load(Ordering::Relaxed) - ranges0, stats.binds.get() - index0);
        let want = if skip { (0, 0) } else { (WIDTH as i64, WIDTH as u64) };
        assert_eq!((ranges, index), want, "skip {skip}: the open's binds (range site, index site)");
        for o in 0..CLAIMED {
            assert_eq!(open.run_claim(o, MorselRange::new(o as u64 * 6, o as u64 * 6 + 6)), Ok(Claimed::Done), "skip {skip}: ordinal {o} claims");
        }
        let after = (table.bound_now.load(Ordering::Relaxed) - ranges0, stats.binds.get() - index0);
        let want = if skip { (CLAIMED as i64, 0) } else { (WIDTH as i64, WIDTH as u64) };
        assert_eq!(after, want, "skip {skip}: the claimed slots bind their range site alone");
        entry.close_section(open, &mut b, &NoMerge, true).unwrap();
        assert_eq!(table.bound_now.load(Ordering::Relaxed), ranges0, "skip {skip}: the close unbinds every bound slot");
        entry.end(exec, true);
    }
    gravity_driver::slots::set_serial_skip(true);
}

/// A kernel over site 0 that reads site 1: what no lowering makes.
unsafe extern "C-unwind" fn k_reads_site_1(ctx: *mut gravity_abi::Ctx) -> i64 {
    gravity_abi::site::next_row(gravity_abi::ctx::site_ptr(ctx, 1), 2)
}

/// `PGRUST_GRAVITY_UNREAD_CHECK` (a debug build's default): a worker's read of a site its slot leaves out is the statement's
/// error and names the site.
#[test]
fn a_read_of_a_site_left_out_is_an_error_naming_it() {
    let _one = pgsync::lock(&SWITCH);
    std::env::set_var("PGRUST_GRAVITY_UNREAD_CHECK", "1");
    gravity_driver::slots::set_serial_skip(true);
    let table = RangeTable::new(24, 10);
    let mut derive = FakeDerive::ranges(table);
    let program = Arc::new(program(true, k_reads_site_1));
    let (mut entry, mut sink, flag) = (Entry::new(2), LegSink::new(), AtomicU8::new(0));
    let mut b = binding(&[0], &NULLS, &mut sink, &flag);
    let mut exec = entry.start(None, &program, &mut derive, &mut b, lease(gravity_driver::Grant::of(8 << 20))).unwrap();
    let open = entry.open_section(&mut exec, &b, &mut derive, 0, WIDTH).unwrap();
    let e = open.run_claim(0, MorselRange::new(0, 6)).expect_err("the slot holds no source of site 1");
    assert!(format!("{e:?}").contains("read site 1 (relation 1008, index 1108)"), "{e:?}");
    let _ = entry.close_section(open, &mut b, &NoMerge, false);
    entry.end(exec, false);
}
