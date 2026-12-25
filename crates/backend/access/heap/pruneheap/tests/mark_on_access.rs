//! `heap_page_prune_opt` marking a page all visible: over one fake heap page and one fake map page, whose rows' xids answer
//! by number (`COMMITTED`.. below).
mod proc_boot;

use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, Once};

use types_core::{Buffer, ForkNumber, BLCKSZ, INVALID_PROC_NUMBER};
use types_rel::{RelationData, RELKIND_RELATION, RELKIND_TOASTVALUE};
use types_storage::bufpage::{ItemIdData, PageMut, PageRef, LP_DEAD, PAI_IS_HEAP, PRUNE_ALL_LIVE};
use types_tuple::{HEAP_XMAX_INVALID, HEAP_XMAX_KEYSHR_LOCK, HEAP_XMAX_LOCK_ONLY, HEAP_XMIN_COMMITTED, HEAP_XMIN_FROZEN, HEAP_XMIN_INVALID};
use visibilitymap::{visibilitymap_get_status, VmBuffer, VISIBILITYMAP_ALL_VISIBLE};

const OLD: u32 = 100;
const NEW: u32 = 110;
const RUNNING: u32 = 120;
const NEXT: u32 = 200;
const HEAP: Buffer = 1;
const MAP: Buffer = 2;

#[repr(align(8))]
struct Page([u8; BLCKSZ]);

static PAGES: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
/// Every xid before it is removable.
static HORIZON: AtomicU32 = AtomicU32::new(NEXT);
static LOCKED: AtomicBool = AtomicBool::new(false);
static FLUSHED: AtomicBool = AtomicBool::new(true);
static CHECKSUMS: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);
static NEEDS_BACKUP: AtomicBool = AtomicBool::new(false);
static CATALOG: AtomicBool = AtomicBool::new(false);
static FSM_RECORDS: AtomicU32 = AtomicU32::new(0);
static PINS: AtomicU32 = AtomicU32::new(0);
static CLEANUPS: AtomicU32 = AtomicU32::new(0);
static HINT_WRITES: AtomicU32 = AtomicU32::new(0);
/// The snapshot conflict horizons of the map's records.
static MARKS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

fn page_of(buf: Buffer) -> NonNull<u8> {
    NonNull::new(PAGES[buf as usize - 1].load(SeqCst) as *mut u8).unwrap()
}

fn install() {
    pruneheap::init_seams();
    heapam_visibility::init_seams();
    bufmgr_seams::buffer_get_page::set(page_of);
    bufmgr_seams::buffer_get_block_number::set(|_| 0);
    bufmgr_seams::read_buffer_extended::set(|_, fork, block, _, _| {
        assert_eq!((fork, block), (ForkNumber::VISIBILITYMAP_FORKNUM, 0));
        PINS.fetch_add(1, SeqCst);
        Ok(MAP)
    });
    bufmgr_seams::release_buffer::set(|_| {
        PINS.fetch_sub(1, SeqCst);
        Ok(())
    });
    bufmgr_seams::relation_smgr_locator::set(|_| types_storage::RelFileLocatorBackend { locator: types_storage::RelFileLocator::new(1663, 5, 1000), backend: INVALID_PROC_NUMBER });
    smgr_seams::smgr_cached_nblocks::set(|_, _| 1);
    bufmgr_seams::lock_buffer::set(|_, _| Ok(()));
    bufmgr_seams::conditional_lock_buffer_for_cleanup::set(|_| {
        CLEANUPS.fetch_add(1, SeqCst);
        Ok(true)
    });
    bufmgr_seams::mark_buffer_dirty::set(|_| Ok(()));
    bufmgr_seams::mark_buffer_dirty_hint::set(|_, _| {
        HINT_WRITES.fetch_add(1, SeqCst);
        Ok(())
    });
    bufmgr_seams::buffer_is_permanent::set(|_| true);
    bufmgr_seams::buffer_is_dirty::set(|_| DIRTY.load(SeqCst));
    bufmgr_seams::buffer_get_lsn_atomic::set(|_| 0);
    transam_xlog_seams::recovery_in_progress::set(|| false);
    transam_xlog_seams::wal_usage_fpi::set(|| 0);
    transam_xlog_seams::xlog_standby_info_active::set(|| true);
    transam_xlog_seams::xlog_logical_info_active::set(|| false);
    transam_xlog_seams::xlog_needs_flush::set(|_| !FLUSHED.load(SeqCst));
    transam_xlog_seams::data_checksums_enabled::set(|| CHECKSUMS.load(SeqCst));
    xlogutils_seams::in_recovery::set(|| false);
    xloginsert_seams::xlog_check_buffer_needs_backup::set(|_| NEEDS_BACKUP.load(SeqCst));
    xloginsert_seams::xlog_insert_record::set(|_, info, _, main, _| {
        if info == 0x40 {
            MARKS.lock().unwrap().push(u32::from_ne_bytes(main[0][..4].try_into().unwrap()));
        }
        Ok(77)
    });
    xact_seams::transaction_id_is_current_transaction_id::set(|_| false);
    procarray_seams::global_vis_test_for::set(|_| types_core::GlobalVisStateHandle::new(0));
    procarray_seams::global_vis_test_is_removable_xid::set(|_, xid| Ok(xid < HORIZON.load(SeqCst)));
    transam_seams::transaction_id_did_commit::set(|xid| Ok(xid == OLD || xid == NEW));
    transam_seams::transaction_id_get_commit_lsn::set(|_| Ok(50));
    lock_seams::lock_held_by_me::set(|_, _, _| LOCKED.load(SeqCst));
    catalog_seams::is_catalog_relation::set(|_| CATALOG.load(SeqCst));
    freespace_seams::record_page_with_free_space::set(|_, _, _| {
        FSM_RECORDS.fetch_add(1, SeqCst);
        Ok(())
    });
    guc_tables::init_seams();
    guc_tables::vars::wal_log_hints.install(guc_tables::GucVarAccessors { get: || false, set: |_| {} });
    proc_boot::install_seams();
    shmem::init_seams();
    fd::InitFileAccess();
    // past the last xid known over, `RUNNING` is in progress
    proc_boot::create_shmem(RUNNING);
}

struct Stand {
    _one: MutexGuard<'static, ()>,
    _pages: [Box<Page>; 2],
    relkind: u8,
}

/// `(xmin, xmax, infomask)` of each row on a page marked full, its hint the oldest xmin, everything else at rest.
fn stand(rows: &[(u32, u32, u16)]) -> Stand {
    static INSTALL: Once = Once::new();
    static ONE: Mutex<()> = Mutex::new(());
    let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    INSTALL.call_once(install);
    if lmgr_proc::MyProc().is_none() {
        lmgr_proc::InitProcess(types_core::BackendType::Backend).unwrap();
    }
    let mut pages = [Box::new(Page([0; BLCKSZ])), Box::new(Page([0; BLCKSZ]))];
    for (p, at) in pages.iter_mut().zip(&PAGES) {
        at.store(p.0.as_mut_ptr() as usize, SeqCst);
    }
    // SAFETY: the boxed pages, alive with the stand.
    let (mut heap, mut map) = unsafe { (PageMut::from_raw(page_of(HEAP)), PageMut::from_raw(page_of(MAP))) };
    heap.init(0);
    map.init(0);
    for (i, &(xmin, xmax, infomask)) in rows.iter().enumerate() {
        let mut t = [0u8; 28];
        t[0..4].copy_from_slice(&xmin.to_ne_bytes());
        t[4..8].copy_from_slice(&xmax.to_ne_bytes());
        t[16..18].copy_from_slice(&(i as u16 + 1).to_ne_bytes());
        t[18..20].copy_from_slice(&1u16.to_ne_bytes());
        t[20..22].copy_from_slice(&infomask.to_ne_bytes());
        t[22] = 24;
        heap.add_item(&t, 0, PAI_IS_HEAP).unwrap();
    }
    heap.set_full();
    heap.set_prune_xid(OLD);
    HORIZON.store(NEXT, SeqCst);
    for (flag, on) in [(&LOCKED, false), (&FLUSHED, true), (&CHECKSUMS, false), (&DIRTY, false), (&NEEDS_BACKUP, false), (&CATALOG, false)] {
        flag.store(on, SeqCst);
    }
    FSM_RECORDS.store(0, SeqCst);
    MARKS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    Stand { _one: one, _pages: pages, relkind: RELKIND_RELATION }
}

impl Stand {
    fn page(&self) -> PageRef<'_> {
        // SAFETY: the stand's own page.
        unsafe { PageRef::from_raw(page_of(HEAP)) }
    }

    /// The page's next full state, as an insert that found no room leaves it.
    fn refill(&self) {
        // SAFETY: the stand's own page.
        unsafe { PageMut::from_raw(page_of(HEAP)) }.set_full();
    }

    fn visit(&self, query: bool) {
        let owner = mcx::MemoryContext::new("mark_on_access");
        pruneheap::heap_page_prune_opt(&relation(owner.mcx(), self.relkind), HEAP, query).unwrap();
        assert_eq!(PINS.load(SeqCst), 0, "the map's page stays pinned");
    }

    /// `(PD_ALL_VISIBLE, the map's bit, pd_prune_xid)`.
    fn state(&self) -> (bool, bool, u32) {
        let owner = mcx::MemoryContext::new("mark_on_access");
        let mut vm = VmBuffer::new();
        let bits = visibilitymap_get_status(&relation(owner.mcx(), self.relkind), 0, &mut vm).unwrap();
        vm.release();
        (self.page().is_all_visible(), bits & VISIBILITYMAP_ALL_VISIBLE != 0, self.page().prune_xid())
    }

    fn marks(&self) -> Vec<u32> {
        MARKS.lock().unwrap().clone()
    }
}

fn relation<'m>(mcx: mcx::Mcx<'m>, relkind: u8) -> RelationData<'m> {
    use std::cell::Cell;
    use types_rel::{FormData_pg_class, LockInfoData, LockRelId};
    let mut relname = types_tuple::NameData::default();
    relname.namestrcpy("t");
    let rd_att = std::rc::Rc::new(types_tuple::TupleDescData {
        natts: 0,
        tdtypeid: 0,
        tdtypmod: -1,
        tdrefcount: -1,
        constr: None,
        compact_attrs: mcx::PgVec::new_in(mcx),
        attrs: mcx::PgVec::new_in(mcx),
    });
    RelationData {
        rd_locator: Default::default(),
        rd_smgr: Default::default(),
        rd_id: 1000,
        rd_backend: INVALID_PROC_NUMBER,
        rd_islocaltemp: false,
        rd_isvalid: Cell::new(true),
        rd_createSubid: Cell::new(0),
        rd_newRelfilelocatorSubid: Cell::new(0),
        rd_firstRelfilelocatorSubid: Cell::new(0),
        rd_droppedSubid: Cell::new(0),
        rd_lockInfo: LockInfoData { lockRelId: LockRelId { relId: 1000, dbId: 5 } },
        rd_rel: FormData_pg_class {
            relname,
            relnamespace: 2200,
            reltype: 0,
            relowner: 10,
            relam: 2,
            relfilenode: 1000,
            reltablespace: 0,
            relpages: 0,
            reltuples: -1.0,
            relallvisible: 0,
            reltoastrelid: 0,
            relhasindex: false,
            relisshared: false,
            relpersistence: types_core::RELPERSISTENCE_PERMANENT,
            relkind,
            relhassubclass: false,
            relrowsecurity: false,
            relispopulated: true,
            relreplident: b'd',
            relispartition: false,
            relfrozenxid: 3,
            relminmxid: 1,
        },
        rd_att,
        rd_index: None,
        rd_opcintype: mcx::PgVec::new_in(mcx),
        rd_opfamily: mcx::PgVec::new_in(mcx),
        rd_indoption: mcx::PgVec::new_in(mcx),
        rd_indcollation: mcx::PgVec::new_in(mcx),
        rd_options: None,
        pgstat_enabled: Cell::new(false),
        pgstat_link: Cell::new((0, core::ptr::null_mut())),
        rd_amcache: Default::default(),
        rd_amcache_hash: Default::default(),
        rd_amcache_gin: Default::default(),
        rd_amcache_spgist: Default::default(),
        rd_amcache_bloom: Default::default(),
        rd_support: mcx::PgVec::new_in(mcx),
        rd_supportinfo: Default::default(),
        rd_opcoptions: Default::default(),
        rd_indexlist: Default::default(),
        rd_trigdesc: Default::default(),
        rd_hastriggers: false,
        rd_hasrules: false,
    }
}

const LIVE: u16 = HEAP_XMAX_INVALID;

#[test]
fn a_query_marks_the_page_and_the_map_together() {
    let s = stand(&[(OLD, 0, LIVE), (NEW, 0, LIVE), (7, 0, LIVE | HEAP_XMIN_FROZEN)]);
    s.visit(true);
    assert_eq!(s.state(), (true, true, 0));
    // the record's conflict horizon is the newest row's inserter
    assert_eq!(s.marks(), [NEW]);
    assert_eq!(FSM_RECORDS.load(SeqCst), 1);
    s.visit(true);
    assert_eq!(s.marks(), [NEW], "a marked page is not looked at again");
}

/// A row locked for key share is still one every snapshot sees.
#[test]
fn a_locked_row_does_not_hold_the_mark() {
    let s = stand(&[(OLD, RUNNING, HEAP_XMAX_LOCK_ONLY | HEAP_XMAX_KEYSHR_LOCK)]);
    s.visit(true);
    assert_eq!(s.state(), (true, true, 0));
}

#[test]
fn the_newest_xmin_at_the_horizon_refuses_and_becomes_the_hint() {
    let s = stand(&[(NEW, 0, LIVE), (OLD, 0, LIVE)]);
    HORIZON.store(NEW, SeqCst);
    s.visit(true);
    assert_eq!(s.state(), (false, false, NEW));
    // the hint itself holds the page back while the horizon stands
    let looks = CLEANUPS.load(SeqCst);
    s.refill();
    s.visit(true);
    assert_eq!(CLEANUPS.load(SeqCst), looks);
    HORIZON.store(NEW + 1, SeqCst);
    s.visit(true);
    assert_eq!(s.state(), (true, true, 0));
}

/// A commit not flushed yet leaves no hint bit on the row, and a page is never marked over one.
#[test]
fn an_unhinted_xmin_refuses_until_its_commit_is_flushed() {
    let s = stand(&[(OLD, 0, LIVE), (NEW, 0, LIVE)]);
    FLUSHED.store(false, SeqCst);
    s.visit(true);
    assert_eq!(s.state(), (false, false, NEW));
    assert!(s.marks().is_empty());
    FLUSHED.store(true, SeqCst);
    s.refill();
    s.visit(true);
    assert_eq!(s.state(), (true, true, 0));
}

#[test]
fn a_dead_line_pointer_refuses() {
    let s = stand(&[(OLD, 0, LIVE | HEAP_XMIN_COMMITTED), (OLD, 0, LIVE | HEAP_XMIN_COMMITTED)]);
    let mut dead = ItemIdData::default();
    dead.set_dead();
    // SAFETY: the stand's own page.
    unsafe { PageMut::from_raw(page_of(HEAP)) }.set_item_id(2, dead);
    s.visit(true);
    assert_eq!(s.state(), (false, false, 0));
    assert_eq!(s.page().item_id(2).lp_flags(), LP_DEAD);
}

/// An aborted insert's row becomes a dead line pointer, which an index may still name.
#[test]
fn an_aborted_insert_refuses() {
    let s = stand(&[(OLD, 0, LIVE), (OLD + 1, 0, LIVE | HEAP_XMIN_INVALID)]);
    s.visit(true);
    assert_eq!(s.state(), (false, false, 0));
    assert_eq!(s.page().item_id(2).lp_flags(), LP_DEAD);
}

#[test]
fn an_insert_or_a_delete_in_progress_refuses_and_is_the_hint() {
    let s = stand(&[(OLD, 0, LIVE), (RUNNING, 0, LIVE)]);
    s.visit(true);
    assert_eq!(s.state(), (false, false, RUNNING));
    drop(s);
    let s = stand(&[(OLD, 0, LIVE), (OLD, RUNNING, 0)]);
    s.visit(true);
    assert_eq!(s.state(), (false, false, RUNNING));
}

/// A committed delete some snapshot may not see yet.
#[test]
fn a_recent_delete_refuses() {
    let s = stand(&[(OLD, 0, LIVE), (OLD, NEW, 0)]);
    HORIZON.store(NEW, SeqCst);
    s.visit(true);
    assert_eq!(s.state(), (false, false, NEW));
}

#[test]
fn a_dirty_page_that_needs_an_image_waits_under_checksums() {
    let s = stand(&[(OLD, 0, LIVE), (NEW, 0, LIVE)]);
    for flag in [&CHECKSUMS, &DIRTY, &NEEDS_BACKUP] {
        flag.store(true, SeqCst);
    }
    s.visit(true);
    assert_eq!(s.state(), (false, false, PRUNE_ALL_LIVE));
    let looks = CLEANUPS.load(SeqCst);
    s.refill();
    s.visit(true);
    assert_eq!(CLEANUPS.load(SeqCst), looks, "the page is not walked while it waits");
    DIRTY.store(false, SeqCst);
    s.visit(true);
    assert_eq!(s.state(), (true, true, 0));
}

/// The table's writer, or an internal read, marks nothing: it looks at the page once, however often it comes back and
/// however far the horizon goes, and leaves it to a query.
#[test]
fn a_visit_that_may_not_mark_leaves_the_page_to_one_that_may() {
    for (query, locked) in [(true, true), (false, false)] {
        let s = stand(&[(OLD, 0, LIVE | HEAP_XMIN_COMMITTED), (NEW, 0, LIVE | HEAP_XMIN_COMMITTED)]);
        LOCKED.store(locked, SeqCst);
        HORIZON.store(NEW + 1, SeqCst);
        s.visit(query);
        assert_eq!(s.state(), (false, false, PRUNE_ALL_LIVE));
        let (looks, writes) = (CLEANUPS.load(SeqCst), HINT_WRITES.load(SeqCst));
        for horizon in [NEW + 1, NEXT, NEXT + 50] {
            HORIZON.store(horizon, SeqCst);
            s.refill();
            s.visit(query);
        }
        assert_eq!((CLEANUPS.load(SeqCst), HINT_WRITES.load(SeqCst)), (looks, writes), "neither walked nor written again");
        LOCKED.store(false, SeqCst);
        s.visit(true);
        assert_eq!(s.state(), (true, true, 0));
        assert_eq!(s.marks(), [NEW]);
    }
}

/// A later writer's hint takes the place of the reserved one: its dead rows are pruned as on any page.
#[test]
fn a_writers_hint_replaces_the_reserved_one() {
    let s = stand(&[(OLD, 0, LIVE), (OLD, NEW, 0)]);
    // SAFETY: the stand's own page.
    let mut page = unsafe { PageMut::from_raw(page_of(HEAP)) };
    page.set_prune_xid(PRUNE_ALL_LIVE);
    page.set_prunable(NEW);
    assert_eq!(page.as_ref().prune_xid(), NEW);
    page.set_prunable(RUNNING);
    assert_eq!(page.as_ref().prune_xid(), NEW, "the oldest stays");
    page.set_prunable(OLD);
    assert_eq!(page.as_ref().prune_xid(), OLD);
    s.visit(false);
    assert_eq!(s.page().item_id(2).lp_flags(), LP_DEAD);
}

#[test]
fn a_catalog_and_a_toast_table_keep_no_hint() {
    let s = stand(&[(OLD, 0, LIVE)]);
    CATALOG.store(true, SeqCst);
    s.visit(false);
    assert_eq!(s.state(), (false, false, 0));
    drop(s);
    let mut s = stand(&[(OLD, 0, LIVE)]);
    s.relkind = RELKIND_TOASTVALUE;
    s.visit(false);
    assert_eq!(s.state(), (false, false, 0));
}
