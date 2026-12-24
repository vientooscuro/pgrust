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
    // The parameter section of the last Bind whose arguments the journal has not seen.
    static ARGS: RefCell<Option<(CachedPlanSourceHandle, Vec<u8>)>> = const { RefCell::new(None) };
    // The last Execute's, until it is published.
    static OFFER: RefCell<Option<Offer>> = const { RefCell::new(None) };
}

pub(super) fn forget() {
    drop(TRACKED.with(RefCell::take));
    drop(ARGS.with(RefCell::take));
    drop(OFFER.with(RefCell::take));
    // Keyed by a fingerprint alone: the next session on this thread reads its own overrides.
    drop(OVERRIDES.with(RefCell::take));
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
        journal(&probe, source, declared, None, true);
    }
    let entry = Tracked { source, probe, declared: declared.to_vec(), candidates, settled: None, source_settled: adopted };
    let displaced = TRACKED.with(|t| {
        let mut t = t.borrow_mut();
        let old = if t.len() >= TRACKED_MAX { Some(t.remove(0)) } else { None };
        t.push(entry);
        old
    });
    if let Some(displaced) = displaced {
        plancache::StopCachedPlanReads(displaced.source);
    }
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

/// After a Bind took its plan: keep `args`, the Bind message's parameter
/// section, when the journal records arguments and this execution has
/// something to tell it (a statement it has not seen, or a plan built for
/// arguments this backend had not bound). Text values are kept only as the
/// server reads them: under a client encoding that is the database's.
pub(super) fn keep_args(source: CachedPlanSourceHandle, args: &[u8]) {
    if !warm_statements::args_enabled() {
        return;
    }
    let due = args.len() <= warm_statements::MAX_ARGS
        && mbutils::pg_get_client_encoding() == mbutils::GetDatabaseEncoding()
        && TRACKED.with(|t| {
            t.borrow().iter().find(|e| e.source == source).is_some_and(|e| {
                !e.source_settled || plancache::CachedPlanBoundGeneration(source).is_some_and(|g| e.settled != Some(g))
            })
        });
    ARGS.with(|a| {
        let mut a = a.borrow_mut();
        match (&mut *a, due) {
            (Some((of, kept)), true) => {
                *of = source;
                kept.clear();
                kept.extend_from_slice(args);
            }
            (None, true) => *a = Some((source, args.to_vec())),
            (Some((of, _)), false) if *of == source => *a = None,
            _ => {}
        }
    });
}

fn kept_args(source: CachedPlanSourceHandle) -> Option<std::sync::Arc<[u8]>> {
    ARGS.with(|a| {
        let mut a = a.borrow_mut();
        let (of, args) = a.as_ref()?;
        if *of != source {
            return None;
        }
        let args = std::sync::Arc::from(&args[..]);
        *a = None;
        Some(args)
    })
}

/// What an Execute has to tell the other backends, kept until its reply is
/// out: the copies are not the client's to wait for.
struct Offer {
    source: CachedPlanSourceHandle,
    plan: CachedPlanHandle,
    // The generation of `plan`, when it is what is offered.
    plan_due: Option<i32>,
    source_due: bool,
    probe: SharedProbe,
    declared: Vec<Oid>,
    args: Option<std::sync::Arc<[u8]>>,
}

/// After an Execute ran `plan` of `source` to its end: offer the pair to the
/// other backends, once per bound plan, or the source alone when its plan is
/// not one to share. `publish` makes the copies, once the reply is out. Both
/// handles may be stale.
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
        plancache::DropCachedPlanReads(source);
        return;
    }
    let offer = Offer { source, plan, plan_due, source_due, probe, declared, args: kept_args(source) };
    OFFER.with(|o| *o.borrow_mut() = Some(offer));
}

/// Publish what the last Execute offered: after its ReadyForQuery, or before
/// the next message that may replace its plan or drop its source. Reads no
/// catalog and needs no transaction: the source, its plan and the catalog
/// views they were built under are checked where the copies are made, so what
/// moved since the Execute is refused there. An aborted block's rollback
/// changes none of them.
pub(super) fn publish() {
    let Some(offer) = OFFER.with(RefCell::take) else { return };
    let Offer { source, plan, plan_due, source_due, probe, declared, args } = offer;
    if !plancache::CachedPlanStands(source) {
        return;
    }
    // An XID since the Execute: the transaction may see its own catalog changes.
    if xact::GetTopTransactionIdIfAny() != InvalidTransactionId {
        plancache::NoteSharedStatement(SharedEvent::Transaction);
        plancache::DropCachedPlanReads(source);
        return;
    }
    // Offered once, whatever comes of it.
    TRACKED.with(|t| {
        if let Some(e) = t.borrow_mut().iter_mut().find(|e| e.source == source) {
            if plan_due.is_some() {
                e.settled = plan_due;
            }
            e.source_settled = true;
        }
    });
    #[cfg(test)]
    crate::session_tests::note_publication(plancache::CachedPlanQueryString(source));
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
        journal(&probe, source, &declared, args, true);
    } else if plan_due.is_some() && shareable && args.is_some() {
        // A plan for other arguments: the journal's are the latest execution's.
        journal(&probe, source, &declared, args, false);
    }
    plancache::DropCachedPlanReads(source);
}

thread_local! {
    // The settings list of the fingerprint it was read under.
    static OVERRIDES: RefCell<Option<(u64, warm_statements::Settings)>> = const { RefCell::new(None) };
}

// Tell the journal that this session ran the statement, so the next server
// start can prepare it (`warm_statements`). Only the session a worker can
// become again: its login role, nothing switched. `first` false: the
// statement is journaled, only its arguments are news.
fn journal(
    probe: &SharedProbe,
    source: CachedPlanSourceHandle,
    declared: &[Oid],
    args: Option<std::sync::Arc<[u8]>>,
    first: bool,
) {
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
        args,
    };
    let db = init_small::globals::MyDatabaseId();
    match first {
        true => warm_statements::used(data_dir, db, user, statement),
        false => warm_statements::rebound(data_dir, db, user, statement),
    }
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
        let dropping = Dropping(super::parse_recorded(sql, declared)?);
        let source = dropping.0;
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
        if let Some(done) = outcome? {
            return Ok(done);
        }
    }
    Ok((Warmed::Ineligible, false))
}

/// What `warm_bound` did past the statement's source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bound {
    /// The plan built for the recorded arguments is published.
    pub plan_published: bool,
    /// Gravity admitted the plan (lowered and filed it; nothing of it ran).
    pub admitted: bool,
    /// The statements of SQL-language bodies the plan calls that Gravity admitted (`warm_bodies`).
    pub nested: u32,
}

/// A source built for the replay, dropped however its scope ends: an error unwound past it leaves none behind.
struct Dropping(CachedPlanSourceHandle);

impl Drop for Dropping {
    fn drop(&mut self) {
        plancache::DropCachedPlan(self.0);
    }
}

/// Binding `source`'s parameters could call user code: one is of a user-made type (its input function, a domain's
/// checks), and there is no value without it.
fn binds_user_types(source: CachedPlanSourceHandle) -> bool {
    plancache::CachedPlanParamTypes(source).iter().any(|&t| t >= types_core::catalog::FirstNormalObjectId)
}

/// Binding `source`'s parameters or planning the statement for bound values could call user code
/// (`binds_user_types`, `references_user_code`).
pub(super) fn runs_user_code(source: CachedPlanSourceHandle) -> PgResult<bool> {
    if binds_user_types(source) {
        return Ok(true);
    }
    for q in plancache::CachedPlanQueryList(source)? {
        if crate::simple_query::references_user_code(q)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `warm` for a statement recorded with the arguments of its latest
/// execution (`args`: that Bind message's parameter section): after the
/// source is built, bind it to them as a client's Bind would, in a portal
/// that is dropped before any Execute, and publish the bound plan with the
/// source as a completed Execute would. The first connection that binds
/// these arguments then copies the plan and finds Gravity's admission filed.
/// The recorded bytes are only ever an input: the values are read by the
/// parameter types' own input functions, the plan is built against the
/// current catalog under the locks and checks of any Bind, and what is
/// published passes `ShareCachedPlan`'s checks. What runs on the values:
/// built-in type input functions and the planner (folding immutable
/// built-in functions, built-in selectivity estimates). Gravity only admits
/// the plan: no key expression is evaluated, no executor started. A statement
/// whose binding or planning could call user code (`runs_user_code`) gets
/// its source alone. Asked for (`args_all`), it is bound too, unless the
/// binding itself needs user code; the planner does without any
/// (`fmgr_core::UserCallsBarred`, the caller's), and a plan that lacks an
/// answer for it is not published. `None` for the second value: no bind was
/// made.
pub fn warm_bound(mcx: mcx::Mcx<'_>, sql: &str, declared: &[Oid], args: &[u8]) -> PgResult<(Warmed, Option<Bound>)> {
    // Recorded text values are in the database's encoding (`keep_args`).
    if mbutils::pg_get_client_encoding() != mbutils::GetDatabaseEncoding() {
        return warm(mcx, sql, declared, false).map(|(warmed, _)| (warmed, None));
    }
    for _ in 0..2 {
        let Some(taken) = probe(mcx)? else { break };
        if !plancache::SharedStatementCandidates(&taken, sql, declared).is_empty() {
            return Ok((Warmed::Present, None));
        }
        let Some(taken) = refresh(taken, mcx)? else { break };
        let dropping = Dropping(super::parse_recorded(sql, declared)?);
        let source = dropping.0;
        let outcome = (|| -> PgResult<Option<(Warmed, Option<Bound>)>> {
            plancache::SaveCachedPlan(source)?;
            if !super::repeat::shareable(source) || !transaction_shares() {
                return Ok(Some((Warmed::Ineligible, None)));
            }
            let alone = if warm_statements::args_all() { binds_user_types(source) } else { runs_user_code(source)? };
            let bound = match alone {
                true => {
                    warm_statements::note(warm_statements::Warm::UserCode);
                    None
                }
                false => {
                    let (plan, admitted, nested) = super::bind_recorded(mcx, source, args)?;
                    // A plan that is not the one in the source's slot (an inlined
                    // session literal, a replanned alternative) is refused there.
                    let plan_published = plancache::CachedPlanBoundGeneration(source).is_some()
                        && transaction_shares()
                        && plancache::ShareCachedPlan(source, plan, &taken, declared);
                    if plan_published {
                        return Ok(Some((Warmed::Published, Some(Bound { plan_published, admitted, nested }))));
                    }
                    Some(Bound { plan_published, admitted, nested })
                }
            };
            Ok(match plancache::ShareCachedSource(source, &taken, declared) {
                SharedEvent::SourcePublished => Some((Warmed::Published, bound)),
                SharedEvent::Duplicate => Some((Warmed::Present, bound)),
                SharedEvent::Moved | SharedEvent::Stale => None,
                _ => Some((Warmed::Ineligible, bound)),
            })
        })();
        if let Some(done) = outcome? {
            return Ok(done);
        }
    }
    Ok((Warmed::Ineligible, None))
}
