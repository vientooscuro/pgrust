use std::cell::Cell;
use std::marker::PhantomData;

use types_core::TransactionId;
use types_error::PgResult;
use types_rel::RelationData;
use types_snapshot::SnapshotData;
use types_tuple::ItemPointerData;

seam_core::seam!(
    pub fn predicate_lock_relation<'a, 'mcx>(
        rel: &'a RelationData<'mcx>,
        snapshot: &'a SnapshotData<'mcx>,
    ) -> PgResult<()>
);

seam_core::seam!(
    pub fn predicate_lock_page<'a, 'mcx>(
        rel: &'a RelationData<'mcx>,
        blkno: types_core::BlockNumber,
        snapshot: &'a SnapshotData<'mcx>,
    ) -> PgResult<()>
);

seam_core::seam!(
    pub fn predicate_lock_page_split<'a, 'mcx>(
        rel: &'a RelationData<'mcx>,
        oldblkno: types_core::BlockNumber,
        newblkno: types_core::BlockNumber,
    ) -> PgResult<()>
);

seam_core::seam!(
    pub fn predicate_lock_page_combine<'a, 'mcx>(
        rel: &'a RelationData<'mcx>,
        oldblkno: types_core::BlockNumber,
        newblkno: types_core::BlockNumber,
    ) -> PgResult<()>
);

seam_core::seam!(
    pub fn predicate_lock_tid<'a, 'mcx>(
        rel: &'a RelationData<'mcx>,
        tid: ItemPointerData,
        snapshot: &'a SnapshotData<'mcx>,
        tuple_xid: TransactionId,
    ) -> PgResult<()>
);

seam_core::seam!(
    pub fn check_for_serializable_conflict_out_needed<'a, 'mcx>(
        rel: &'a RelationData<'mcx>,
        snapshot: &'a SnapshotData<'mcx>,
    ) -> PgResult<bool>
);

seam_core::seam!(
    pub fn check_for_serializable_conflict_out<'a, 'mcx>(
        rel: &'a RelationData<'mcx>,
        xid: TransactionId,
        snapshot: &'a SnapshotData<'mcx>,
    ) -> PgResult<()>
);

seam_core::seam!(
    pub fn pre_commit_check_for_serialization_failure() -> PgResult<()>
);

seam_core::seam!(
    pub fn register_predicate_locking_xid(xid: TransactionId) -> PgResult<()>
);

seam_core::seam!(
    pub fn at_prepare_predicate_locks() -> PgResult<()>
);

seam_core::seam!(
    pub fn post_prepare_predicate_locks(xid: TransactionId) -> PgResult<()>
);

seam_core::seam!(
    pub fn check_point_predicate() -> PgResult<()>
);

seam_core::seam!(
    pub fn check_for_serializable_conflict_in<'a, 'mcx>(
        rel: &'a RelationData<'mcx>,
        tid: Option<&'a ItemPointerData>,
        blkno: types_core::BlockNumber,
    ) -> PgResult<()>
);

seam_core::seam!(
    pub fn get_serializable_transaction_snapshot<'a>(
        snapshot: &'a mut SnapshotData<'static>,
        mcx: mcx::Mcx<'static>,
    ) -> PgResult<()>
);

seam_core::seam!(
    pub fn release_predicate_locks(is_commit: bool, is_read_only_safe: bool) -> PgResult<()>
);

seam_core::seam!(
    pub fn check_table_for_serializable_conflict_in<'a, 'mcx>(
        rel: &'a RelationData<'mcx>,
    ) -> PgResult<()>
);

seam_core::seam!(
    // C gates inside on PredXact->SxactGlobalXmin, not caller isolation — call unconditionally.
    pub fn transfer_predicate_locks_to_heap_relation<'a, 'mcx>(
        rel: &'a RelationData<'mcx>,
    ) -> PgResult<()>
);

seam_core::seam!(
    // ShareSerializableXact (predicate.c): C's SerializableXactHandle is a
    // SERIALIZABLEXACT* into shared memory; threads share the address space,
    // so it crosses to workers as a usize (0 = InvalidSerializableXact).
    pub fn share_serializable_xact() -> usize
);

/// What a pool claim's conflict-out checks read of its leader's serializable
/// transaction: the SERIALIZABLEXACT (0 = none) and its transaction snapshot,
/// both in place until the leader's transaction ends. An sxact without a
/// snapshot is withheld: a read SSI should know of raises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedRead {
    pub sxact: usize,
    pub snapshot: usize,
}

impl SharedRead {
    /// For work that may outlive the leader's transaction.
    pub fn withheld(self) -> SharedRead {
        SharedRead { snapshot: 0, ..self }
    }
}

thread_local! {
    static SXACT_HOLDS: Cell<u32> = const { Cell::new(0) };
}

/// Held by the leader of a section from before it shares its sxact until its
/// last claim ended: noticing RO_SAFE meanwhile must not free the sxact.
pub struct SxactHold(PhantomData<*const ()>);

impl SxactHold {
    #[allow(clippy::new_without_default)]
    pub fn new() -> SxactHold {
        SXACT_HOLDS.with(|c| c.set(c.get() + 1));
        SxactHold(PhantomData)
    }
}

impl Drop for SxactHold {
    fn drop(&mut self) {
        SXACT_HOLDS.with(|c| c.set(c.get() - 1));
    }
}

pub fn sxact_held() -> bool {
    SXACT_HOLDS.with(|c| c.get()) != 0
}

seam_core::seam!(
    // Withheld unless the caller has an SxactHold.
    pub fn share_serializable_read() -> SharedRead
);

seam_core::seam!(
    // A read on this thread concerns SSI: its transaction's or its claim's
    // leader's.
    pub fn serializable_read_active() -> bool
);

seam_core::seam!(
    // The page and tuple predicate locks one transaction may hold on a relation
    // before they are promoted to a lock on the relation.
    pub fn predicate_locks_per_relation() -> i32
);

seam_core::seam!(
    // Makes `shared` this thread's (None: no claim); returns what it replaced.
    pub fn enter_shared_read(shared: Option<SharedRead>) -> Option<SharedRead>
);

seam_core::seam!(
    // check_for_serializable_conflict_out_needed for a claim, whose leader's
    // bind found the relation in need of the checks.
    pub fn shared_conflict_out_needed() -> PgResult<bool>
);

seam_core::seam!(
    pub fn shared_conflict_out(xid: TransactionId) -> PgResult<()>
);

seam_core::seam!(
    pub fn attach_serializable_xact(handle: usize) -> PgResult<()>
);

seam_core::seam!(
    // SetSerializableTransactionSnapshot (predicate.c:1722): use an imported
    // snapshot (identified by its xmin) for the current serializable
    // transaction. `source` is C's (sourcevxid, sourcepid); None renders the
    // NULL sourcevxid of the parallel-restore lane, which only parallel
    // workers reach (a no-op there).
    pub fn set_serializable_transaction_snapshot(
        snapshot_xmin: TransactionId,
        source: Option<(types_core::VirtualTransactionId, i32)>,
    ) -> PgResult<()>
);
