//! What this backend remembers of its sources between Parse, Bind and
//! Execute for the process-wide statements (plancache `shared`): the probe
//! taken before a source was built, and the entries another backend
//! published for the same text. Handles here are compared, never followed.

use core::cell::RefCell;

use plancache::{CachedPlanSourceHandle, SharedEvent, SharedProbe, SharedStatement};
use types_core::xact::InvalidTransactionId;
use types_core::Oid;
use types_error::PgResult;
use types_portal::{CachedPlanHandle, ParamListHandle};

struct Tracked {
    source: CachedPlanSourceHandle,
    probe: SharedProbe,
    declared: Vec<Oid>,
    candidates: Vec<SharedStatement>,
    // The bound plan last copied in or offered for publication.
    settled: Option<i32>,
}

const TRACKED_MAX: usize = 64;

thread_local! {
    static TRACKED: RefCell<Vec<Tracked>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn forget() {
    drop(TRACKED.with(RefCell::take));
}

// A transaction with an XID may have changed what its own statements see.
fn transaction_shares() -> bool {
    if xact::IsAbortedTransactionBlockState() {
        return false;
    }
    if xact::GetTopTransactionIdIfAny() != InvalidTransactionId {
        plancache::NoteSharedStatement(SharedEvent::Transaction);
        return false;
    }
    true
}

/// Taken before a statement is looked up or parsed. `mcx` is scratch.
pub(super) fn probe(mcx: mcx::Mcx<'_>) -> PgResult<Option<SharedProbe>> {
    if !super::repeat::enabled() || !transaction_shares() {
        return Ok(None);
    }
    plancache::SharedStatementProbe(mcx)
}

/// After a copy was refused: a probe whose view count is behind can no
/// longer vouch for what is built next.
pub(super) fn refresh(taken: SharedProbe, mcx: mcx::Mcx<'_>) -> PgResult<Option<SharedProbe>> {
    if l2cache::view_moves() == taken.moves() {
        return Ok(Some(taken));
    }
    probe(mcx)
}

/// A complete unsaved source copied from another backend's, with every
/// entry published for the statement, or None: parse as usual.
pub(super) fn adopt(
    probe: &SharedProbe,
    sql: &str,
    declared: &[Oid],
) -> PgResult<Option<(CachedPlanSourceHandle, Vec<SharedStatement>)>> {
    let candidates = plancache::SharedStatementCandidates(probe, sql, declared);
    let Some(first) = candidates.first() else { return Ok(None) };
    Ok(plancache::AdoptCachedPlan(first, probe.moves())?.map(|source| (source, candidates)))
}

pub(super) fn track(
    source: CachedPlanSourceHandle,
    probe: SharedProbe,
    declared: &[Oid],
    candidates: Vec<SharedStatement>,
) {
    let entry = Tracked { source, probe, declared: declared.to_vec(), candidates, settled: None };
    let displaced = TRACKED.with(|t| {
        let mut t = t.borrow_mut();
        let old = if t.len() >= TRACKED_MAX { Some(t.remove(0)) } else { None };
        t.push(entry);
        old
    });
    drop(displaced);
}

/// Before a Bind takes the source's bound plan: copy in the plan another
/// backend built for these arguments, if one was published.
pub(super) fn before_bind(source: CachedPlanSourceHandle, params: ParamListHandle) -> PgResult<()> {
    let candidates = TRACKED.with(|t| {
        t.borrow().iter().find(|e| e.source == source).map(|e| e.candidates.clone())
    });
    let Some(candidates) = candidates.filter(|c| !c.is_empty()) else { return Ok(()) };
    if !transaction_shares() || !plancache::AdoptBoundPlan(source, &candidates, params)? {
        return Ok(());
    }
    let settled = plancache::CachedPlanBoundGeneration(source);
    TRACKED.with(|t| {
        if let Some(e) = t.borrow_mut().iter_mut().find(|e| e.source == source) {
            e.settled = settled;
        }
    });
    Ok(())
}

/// After an Execute ran `plan` of `source` to completion: offer the pair to
/// the other backends, once per bound plan. Both handles may be stale.
pub(super) fn after_execute(source: CachedPlanSourceHandle, plan: CachedPlanHandle) {
    let Some(generation) = plancache::CachedPlanBoundGeneration(source) else { return };
    let pending = TRACKED.with(|t| {
        t.borrow()
            .iter()
            .find(|e| e.source == source && e.settled != Some(generation))
            .map(|e| (e.probe.clone(), e.declared.clone()))
    });
    let Some((probe, declared)) = pending else { return };
    if !transaction_shares() {
        return;
    }
    if super::repeat::shareable(source) {
        plancache::ShareCachedPlan(source, plan, &probe, &declared);
    } else {
        plancache::NoteSharedStatement(SharedEvent::Ineligible);
    }
    TRACKED.with(|t| {
        if let Some(e) = t.borrow_mut().iter_mut().find(|e| e.source == source) {
            e.settled = Some(generation);
        }
    });
}
