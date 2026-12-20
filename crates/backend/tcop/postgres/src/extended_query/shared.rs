//! What this backend remembers of its sources between Parse, Bind and
//! Execute for the process-wide statements (plancache `shared`): the probe
//! taken before a source was built, and the entries another backend
//! published for the same text. Handles here are compared, never followed.

use core::cell::RefCell;

use plancache::{CachedPlanSourceHandle, SharedEvent, SharedProbe, SharedStatement};
use types_core::xact::InvalidTransactionId;
use types_core::Oid;
use types_error::PgResult;
use types_portal::{CachedPlanHandle, ParamListHandle, QueryEnvHandle};

struct Tracked {
    source: CachedPlanSourceHandle,
    probe: SharedProbe,
    declared: Vec<Oid>,
    candidates: Vec<SharedStatement>,
    // The bound plan last copied in or offered for publication.
    settled: Option<i32>,
    // The source came from the store or was offered to it and to the journal.
    source_settled: bool,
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
    // An adopted source is in the store already: only its use is left to note, by the first backend that copies it.
    let adopted = !candidates.is_empty();
    if candidates.first().is_some_and(SharedStatement::first_use) {
        journal(&probe, source, declared);
    }
    let entry = Tracked { source, probe, declared: declared.to_vec(), candidates, settled: None, source_settled: adopted };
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
/// the other backends, once per bound plan, or the source alone when its plan
/// is not one to share. Both handles may be stale.
pub(super) fn after_execute(source: CachedPlanSourceHandle, plan: CachedPlanHandle) {
    let generation = plancache::CachedPlanBoundGeneration(source);
    let pending = TRACKED.with(|t| {
        let t = t.borrow();
        let e = t.iter().find(|e| e.source == source)?;
        let plan_due = generation.filter(|&g| e.settled != Some(g));
        let source_due = !e.source_settled;
        (plan_due.is_some() || source_due).then(|| (plan_due, source_due, e.probe.clone(), e.declared.clone()))
    });
    let Some((plan_due, source_due, probe, declared)) = pending else { return };
    if !transaction_shares() {
        return;
    }
    let shareable = super::repeat::shareable(source);
    let mut published = false;
    if plan_due.is_some() {
        if shareable {
            published = plancache::ShareCachedPlan(source, plan, &probe, &declared);
        } else {
            plancache::NoteSharedStatement(SharedEvent::Ineligible);
        }
    }
    if source_due && shareable {
        if !published {
            plancache::ShareCachedSource(source, &probe, &declared);
        }
        journal(&probe, source, &declared);
    }
    TRACKED.with(|t| {
        if let Some(e) = t.borrow_mut().iter_mut().find(|e| e.source == source) {
            if plan_due.is_some() {
                e.settled = plan_due;
            }
            e.source_settled = true;
        }
    });
}

thread_local! {
    // The settings list of the fingerprint it was read under.
    static OVERRIDES: RefCell<Option<(u64, warm_statements::Settings)>> = const { RefCell::new(None) };
}

// Tell the journal that this session ran the statement, so the next server
// start can prepare it (`warm_statements`). Only the session a worker can
// become again: its login role, nothing switched.
fn journal(probe: &SharedProbe, source: CachedPlanSourceHandle, declared: &[Oid]) {
    if !warm_statements::enabled() || declared.len() > warm_statements::MAX_DECLARED {
        return;
    }
    let Some(data_dir) = init_small::globals::DataDir() else { return };
    let (user, sec_context) = miscinit::GetUserIdAndSecContext();
    if sec_context != 0 || user != miscinit::GetSessionUserId() || user != miscinit::GetAuthenticatedUserId() {
        return;
    }
    let fingerprint = guc::store::plan_settings_fingerprint();
    if fingerprint != probe.settings() {
        return;
    }
    let settings = OVERRIDES.with(|o| {
        let mut o = o.borrow_mut();
        match &*o {
            Some((at, settings)) if *at == fingerprint => settings.clone(),
            _ => {
                if std::env::var_os("PGRUST_WARM_STATEMENTS_LOG").is_some() {
                    eprintln!("LOG:  warm statements: session {fingerprint:x} settings {:?}", guc::store::plan_settings_values());
                }
                let settings: warm_statements::Settings = guc::store::plan_settings_overrides().into();
                *o = Some((fingerprint, settings.clone()));
                settings
            }
        }
    });
    let statement = warm_statements::Statement {
        fingerprint,
        settings,
        declared: declared.to_vec(),
        sql: plancache::CachedPlanQueryString(source).to_owned(),
        uses: 1,
    };
    warm_statements::used(data_dir, init_small::globals::MyDatabaseId(), user, statement);
}

/// What `warm` did with a statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Warmed {
    /// Its source is published now.
    Published,
    /// Another backend published it first.
    Present,
    /// Not a statement to share in this session, or not now.
    Ineligible,
}

/// Prepare a statement some session ran before the server restarted: parse,
/// analyze and rewrite it as a Parse message would and publish the source for
/// the backends to come, then with `plan` build its plan without arguments
/// and drop it, which leaves what planning read in the process's caches.
/// Nothing is executed. The caller is inside a transaction without an XID; an
/// error is the statement's (a dropped table) and the caller aborts. The
/// second value: a plan was built.
pub fn warm(mcx: mcx::Mcx<'_>, sql: &str, declared: &[Oid], plan: bool) -> PgResult<(Warmed, bool)> {
    // Once more when the first analysis in this backend moved its view.
    for _ in 0..2 {
        let Some(taken) = probe(mcx)? else { break };
        if !plancache::SharedStatementCandidates(&taken, sql, declared).is_empty() {
            return Ok((Warmed::Present, false));
        }
        let Some(taken) = refresh(taken, mcx)? else { break };
        let source = super::parse_plansource(sql, declared)?;
        let outcome = (|| -> PgResult<Option<(Warmed, bool)>> {
            plancache::SaveCachedPlan(source)?;
            if !super::repeat::shareable(source) || !transaction_shares() {
                return Ok(Some((Warmed::Ineligible, false)));
            }
            let warmed = match plancache::ShareCachedSource(source, &taken, declared) {
                SharedEvent::SourcePublished => Warmed::Published,
                SharedEvent::Duplicate => Warmed::Present,
                SharedEvent::Moved | SharedEvent::Stale => return Ok(None),
                _ => return Ok(Some((Warmed::Ineligible, false))),
            };
            if plan {
                let built = plancache::GetCachedPlan(source, ParamListHandle::NULL, None, QueryEnvHandle::NULL)?;
                plancache::ReleaseCachedPlan(built);
            }
            Ok(Some((warmed, plan)))
        })();
        plancache::DropCachedPlan(source);
        if let Some(done) = outcome? {
            return Ok(done);
        }
    }
    Ok((Warmed::Ineligible, false))
}
