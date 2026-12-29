//! Statements shared by every backend of the process: a parsed and analyzed
//! source with one bound plan, published by the backend that built them and
//! copied by another instead of running the parser, the analyzer and the
//! planner. An entry is immutable; its trees live in its own root context.
//!
//! Validity follows l2cache's generations. An entry records the publisher's
//! view of every domain its trees depend on, taken while that view was the
//! process's current one and had not moved since before parse analysis. A
//! reader copies it only while its own view of each domain is the recorded
//! one, so both backends have processed the same invalidations. The copy then
//! lives in the reader's plan cache under the usual callbacks and lock checks.
//!
//! A statement of an SQL function's body is published the same way, under a
//! key that also names its function (`SharedFunctionProbe`), with the plan
//! bound to its call's arguments or the plan built without arguments. A
//! reader's source keeps its owner's hooks; wherever it would build a plan,
//! it first looks for the published one (`published_plan`). A statement or an
//! expression of a PL/pgSQL function is one more such statement: its
//! arguments never key a plan, so only its plan without them is published,
//! or, while custom plans run, its analysis alone (`ShareFunctionSource`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use gravity_deps::{Dep, Deps};
use l2cache::Domain;
use mcx::SendRoot;

use super::*;

const DEFAULT_BUDGET: usize = 512 << 20;
// The default's share of the memory limit past a server's own (as the program tiers', gravity_program cost runtime.rs).
const LIMIT_DIV: usize = 8;
const SERVER_BASE: usize = 256 << 20;
const SHARDS: usize = 16;
// Changing arguments of one statement must not flood the store.
const GROUP_MAX: usize = 2;
// The key of a plan built without arguments. No binding has this length.
const GENERIC: [u8; 1] = [0xff];
// The key of an entry with no plan at all: the analyzed statement alone.
const SOURCE: [u8; 1] = [0xfe];

// What an entry depends on besides its relations, whose relcache messages stand for their columns, rules, policies,
// triggers, constraints, indexes and extended statistics (`Domain::Rel`, any database's of the stripe).
//
// The syscaches the plancache callbacks listen to (InitPlanCache), then what else parse analysis and the planner read:
// casts, collations, a type's default ordering and its support, and what an immutable function folded into the plan
// reads (text search, the labels of enums). A session analyzes its first statement under those of now, whatever a
// published analysis was made under. The other catalogs reach a statement through these or through its relations.
//
// An entry whose analysis and planning were recorded (gravity_deps) depends on the catalogs of `BY_ROW` by what was read
// of them alone; any other entry, a function body's among them, on every change of each.
pub(super) const WATCHED: [i32; 18] = [
    // A function's row, or for a call by name every function of the database: a new overload may win the call.
    PROCOID,
    // A type's row. Its name, and a relation's, sequence's or view's, is read schema by schema along the search path up
    // to the one that has it: an earlier schema that gets the name moves the row that was found missing.
    TYPEOID,
    // A schema named, or whose USAGE was asked. What the search path resolves to is in the entry's key.
    NAMESPACEOID,
    // This and the next: a role read for a right. The user itself is in the key, a statement under row security
    // is never published, and who may read a relation is asked at each start.
    AUTHMEMROLEMEM,
    AUTHOID,
    // Not by row: the key names the database by its OID, which CREATE DATABASE may give again.
    DATABASEOID,
    // Not by row: an operator is found by name among all, families and classes are searched by type, and the planner
    // keeps answers of its own drawn from these (predtest's proofs, the operator lookup's memo).
    OPEROID,
    AMOPOPID,
    CLAOID,
    AMPROCNUM,
    CASTSOURCETARGET,
    // Not by row: read by caches of their own, which note nothing (a locale, the text search configurations, an enum's
    // order, a foreign table's options).
    COLLOID,
    TSCONFIGOID,
    TSCONFIGMAP,
    TSDICTOID,
    ENUMOID,
    FOREIGNSERVEROID,
    FOREIGNDATAWRAPPEROID,
];
// The first of `WATCHED`: every CREATE and DROP of a table, a temporary one too, moves some of them.
pub(super) const BY_ROW: usize = 5;

// Statistics make a plan good, not right: an ANALYZE that moves a relation's own row retires its plans, as PostgreSQL's
// do, a new pg_statistic row alone does not.
// The settings read, the user and the resolved search path, are in the key.
fn matters(d: Dep) -> bool {
    use cache_syscache::cacheinfo::{STATEXTDATASTXOID, STATRELATTINH};
    let statistics = |cache: i16| [STATRELATTINH, STATEXTDATASTXOID].contains(&i32::from(cache));
    !matches!(d, Dep::Stats(_) | Dep::Setting(_) | Dep::NotNull(_)) && !matches!(d, Dep::Cat { cache, .. } | Dep::CatList(cache) if statistics(cache))
}

// Recorded reads as an entry holds them. None: they may not be shared.
fn kept_reads(reads: &Deps) -> Option<Deps> {
    let mut kept = reads.shareable().then(|| reads.clone())?;
    kept.retain(matters);
    Some(kept)
}

const OWNER: memledger::Owner =
    memledger::Owner::Cache(memledger::Holder::Of(memledger::Consumer::CatalogL2));

// Entries are built by one backend and freed by any: their blocks are
// allocated and freed on the cache's account, never on a session's.
fn home() -> memledger::Home {
    memledger::Home::of(OWNER.acct())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum SharedEvent {
    /// A source was copied from the store.
    SourceHit,
    /// A bound plan was copied from the store.
    PlanHit,
    /// No entry for the statement.
    Miss,
    Published,
    /// The store or the shared catalog cache is off.
    Off,
    /// Own uncommitted DDL, a parallel worker or a historic snapshot.
    Private,
    /// The transaction has an XID.
    Transaction,
    /// The statement, its source or its plan is not of the shared kind.
    Ineligible,
    /// The publisher has not processed every invalidation of a dependency.
    Stale,
    /// The view moved while the source and the plan were built or copied.
    Moved,
    /// The user, the settings or the search path changed since Parse.
    Environment,
    Duplicate,
    TooLarge,
    /// An entry older than a dependency's current generation was removed.
    Dead,
    /// The reader's view of a dependency is not the recorded one.
    View,
    /// No candidate has the Bind's arguments.
    Binding,
    /// A copied source failed its lock and invalidation check.
    Lost,
    CopyFailed,
    /// A function body statement's source was copied from the store.
    FunctionSourceHit,
    /// A plan of a function body statement was copied from the store.
    FunctionPlanHit,
    FunctionPublished,
    /// A statement was published without a plan.
    SourcePublished,
    /// The planner put a user-made function's answer into a plan built here,
    /// which no other session takes.
    UserFold,
}

const EVENTS: usize = SharedEvent::UserFold as usize + 1;
const EVENT_NAMES: [&str; EVENTS] = [
    "source_hits",
    "plan_hits",
    "misses",
    "published",
    "off",
    "private",
    "transaction",
    "ineligible",
    "stale",
    "moved",
    "environment",
    "duplicate",
    "too_large",
    "dead",
    "view",
    "binding",
    "lost",
    "copy_failed",
    "function_source_hits",
    "function_plan_hits",
    "function_published",
    "source_published",
    "user_folds",
];

#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU64 = AtomicU64::new(0);
static COUNTS: [AtomicU64; EVENTS] = [ZERO; EVENTS];

thread_local! {
    static OWN_COUNTS: [core::cell::Cell<u64>; EVENTS] = const { [const { core::cell::Cell::new(0) }; EVENTS] };
}

// What this backend published, in bytes: the raw parse trees, the query
// lists, the plans, and the rest (arena slack, block headers, keys).
const SPLIT_NAMES: [&str; 4] = ["raw", "query", "plan", "other"];

thread_local! {
    static OWN_BYTES: [core::cell::Cell<u64>; 4] = const { [const { core::cell::Cell::new(0) }; 4] };
}

// Sources this backend adopted without copying their trees, and those of
// them it copied later.
thread_local! {
    static OWN_LAZY: [core::cell::Cell<u64>; 2] = const { [const { core::cell::Cell::new(0) }; 2] };
}

fn note_lazy(i: usize) {
    OWN_LAZY.with(|c| c[i].set(c[i].get() + 1));
}

fn note_bytes(split: [usize; 4]) {
    OWN_BYTES.with(|c| {
        for (cell, n) in c.iter().zip(split) {
            cell.set(cell.get() + n as u64);
        }
    });
}

pub fn NoteSharedStatement(event: SharedEvent) {
    COUNTS[event as usize].fetch_add(1, Ordering::Relaxed);
    OWN_COUNTS.with(|c| c[event as usize].set(c[event as usize].get() + 1));
}

use NoteSharedStatement as note;

/// What published statements take, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SharedStatementBytes {
    pub budget: usize,
    /// The entries of the store, and those of them sessions read now.
    pub stored: usize,
    pub read: usize,
    /// Let go by the store, still read.
    pub outlived: usize,
}

pub fn SharedStatementMemory() -> SharedStatementBytes {
    store().map_or(SharedStatementBytes::default(), Store::memory)
}

/// The store's bytes now, without a lock.
pub fn SharedStatementStored() -> usize {
    store().map_or(0, |s| s.bytes.load(Ordering::Relaxed))
}

/// The memory watchdog's trim: up to `want` bytes of entries no session reads, in `Store::evict`'s order. A shard another
/// thread holds is passed over.
pub fn TrimSharedStatements(want: usize) {
    if let Some(s) = store().filter(|_| want != 0) {
        s.evict_to(None, s.bytes.load(Ordering::Relaxed).saturating_sub(want), false);
    }
}

/// Process-wide counts since the server started, by event name.
pub fn SharedStatementStats() -> [(&'static str, u64); EVENTS] {
    core::array::from_fn(|i| (EVENT_NAMES[i], COUNTS[i].load(Ordering::Relaxed)))
}

/// This backend's counts. Printed once at its exit under PGRUST_SHARED_STATEMENTS_LOG.
pub(super) fn log_at_exit() {
    static LOG: OnceLock<bool> = OnceLock::new();
    let own: [u64; EVENTS] = OWN_COUNTS.with(|c| core::array::from_fn(|i| c[i].replace(0)));
    let split: [u64; 4] = OWN_BYTES.with(|c| core::array::from_fn(|i| c[i].replace(0)));
    if !*LOG.get_or_init(|| std::env::var_os("PGRUST_SHARED_STATEMENTS_LOG").is_some())
        || own.iter().all(|&n| n == 0)
    {
        return;
    }
    let mut line = String::from("LOG:  shared statements:");
    for (name, n) in EVENT_NAMES.iter().zip(own) {
        line.push_str(&format!(" {name}={n}"));
    }
    let lazy: [u64; 2] = OWN_LAZY.with(|c| core::array::from_fn(|i| c[i].replace(0)));
    line.push_str(&format!(" lazy_sources={} materialized={}", lazy[0], lazy[1]));
    line.push_str(" published_bytes");
    for (name, n) in SPLIT_NAMES.iter().zip(split) {
        line.push_str(&format!(" {name}={n}"));
    }
    if let Some(store) = store() {
        let m = store.memory();
        line.push_str(&format!(" store_bytes={} read_bytes={} outlived_bytes={}", m.stored, m.read, m.outlived));
    }
    // The journal and its replay count for the process, not for this backend.
    let warm = warm_statements::stats();
    if warm.iter().any(|&(_, n)| n != 0) {
        line.push_str(" warm");
        for (name, n) in warm {
            line.push_str(&format!(" {name}={n}"));
        }
    }
    // The error machinery may already be gone at backend exit.
    eprintln!("{line}");
}

pub(super) fn default_budget(limit: usize) -> usize {
    if limit == 0 { DEFAULT_BUDGET } else { (limit.saturating_sub(SERVER_BASE) / LIMIT_DIV).clamp(8 << 20, DEFAULT_BUDGET) }
}

fn configured_budget() -> usize {
    static BUDGET: OnceLock<usize> = OnceLock::new();
    *BUDGET.get_or_init(|| match std::env::var("PGRUST_SHARED_STATEMENTS") {
        Ok(v) => {
            let v = v.trim();
            if v.eq_ignore_ascii_case("off") {
                0
            } else {
                v.parse::<usize>().map_or_else(|_| default_budget(mcx::governor::limit()), |mib| mib.saturating_mul(1 << 20))
            }
        }
        Err(_) => default_budget(mcx::governor::limit()),
    })
}

fn store() -> Option<&'static Store> {
    static STORE: OnceLock<Option<Store>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            let budget = configured_budget();
            (budget > 0).then(|| {
                let _home = home().enter();
                Store::new(budget)
            })
        })
        .as_ref()
}

// Why this backend may neither read nor publish now, if it may not.
fn closed() -> Option<SharedEvent> {
    if store().is_none() || !(cfg!(test) || l2cache::enabled()) {
        return Some(SharedEvent::Off);
    }
    l2cache::private_build_mode().then_some(SharedEvent::Private)
}

/// Whether a statement to publish has its reads of the catalog recorded. Off (`PGRUST_SHARED_BY_ROW=off`), every entry
/// depends on every change of the catalogs it could have read.
pub fn SharedByRow() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var("PGRUST_SHARED_BY_ROW").is_ok_and(|v| v.trim().eq_ignore_ascii_case("off")))
}

// PGRUST_SHARED_FUNCTIONS=off keeps function bodies out of the store.
fn functions_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("PGRUST_SHARED_FUNCTIONS").is_ok_and(|v| v.trim().eq_ignore_ascii_case("off"))
    })
}

// A transaction with an XID may have changed what its own statements see.
fn has_xid() -> bool {
    xact_seams::get_top_transaction_id_if_any::is_installed()
        && xact_seams::get_top_transaction_id_if_any::call() != InvalidTransactionId
}

/// What a statement's meaning depends on besides its text and types.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Env {
    database: Oid,
    user: Oid,
    sec_context: i32,
    settings: u64,
    add_catalog: bool,
    schemas: Vec<Oid>,
    // Empty for a top-level statement. For a statement of a function body,
    // what its caller says the body's analysis depends on.
    scope: Box<[u8]>,
}

impl Env {
    fn of_function(&self) -> bool {
        !self.scope.is_empty()
    }
}

/// A backend's environment and its view count, taken before a lookup or
/// before parse analysis begins.
#[derive(Clone, Debug)]
pub struct SharedProbe {
    env: Env,
    path_generation: u64,
    moves: u64,
}

impl SharedProbe {
    pub fn moves(&self) -> u64 {
        self.moves
    }

    /// The settings fingerprint of the probe's session.
    pub fn settings(&self) -> u64 {
        self.env.settings
    }

    /// This backend's view has not moved since the probe was taken.
    pub fn current(&self) -> bool {
        l2cache::view_moves() == self.moves
    }
}

/// None when this backend may neither read nor publish now. `mcx` is scratch.
pub fn SharedStatementProbe(mcx: Mcx<'_>) -> PgResult<Option<SharedProbe>> {
    probe_in(mcx, &[])
}

/// The probe for one statement of a function's body. `scope` is not empty and
/// names everything the statement's analysis reads from its function: the
/// pg_proc row version, the statement's index, the parameters' collation and
/// the result type; for PL/pgSQL what its variables are at the moment.
pub fn SharedFunctionProbe(mcx: Mcx<'_>, scope: &[u8]) -> PgResult<Option<SharedProbe>> {
    debug_assert!(!scope.is_empty());
    if !functions_on() {
        note(SharedEvent::Off);
        return Ok(None);
    }
    // A copied statement prints none of the parser's or the planner's diagnostics.
    if guc_tables::vars::plan_cache_mode.read() != guc_tables::consts::PLAN_CACHE_MODE_AUTO
        || guc_tables::backing::log_parser_stats()
        || guc_tables::backing::log_planner_stats()
        || guc_tables::backing::Debug_print_parse()
        || guc_tables::backing::Debug_print_rewritten()
        || guc_tables::backing::Debug_print_plan()
    {
        note(SharedEvent::Ineligible);
        return Ok(None);
    }
    if has_xid() {
        note(SharedEvent::Transaction);
        return Ok(None);
    }
    probe_in(mcx, scope)
}

fn probe_in(mcx: Mcx<'_>, scope: &[u8]) -> PgResult<Option<SharedProbe>> {
    if let Some(why) = closed() {
        note(why);
        return Ok(None);
    }
    // A temporary schema is this session's alone, whatever its OID says.
    if catalog_namespace::my_temp_namespace() != InvalidOid {
        note(SharedEvent::Ineligible);
        return Ok(None);
    }
    let path = catalog_namespace::GetSearchPathMatcher(mcx)?;
    if path.addTemp {
        note(SharedEvent::Ineligible);
        return Ok(None);
    }
    let (user, sec_context) = miscinit::GetUserIdAndSecContext();
    let env = Env {
        database: init_small::globals::MyDatabaseId(),
        user,
        sec_context,
        settings: guc::store::plan_settings_fingerprint(),
        add_catalog: path.addCatalog,
        schemas: path.schemas.to_vec(),
        scope: scope.into(),
    };
    let path_generation = path.generation;
    drop(path);
    // The first read of a view adopts the current generations and counts as a move.
    l2cache::view_gen(Domain::Cat(PROCOID));
    Ok(Some(SharedProbe { env, path_generation, moves: l2cache::view_moves() }))
}

fn group_hash(env: &Env, sql: &str, declared: &[Oid]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    env.hash(&mut h);
    sql.hash(&mut h);
    declared.hash(&mut h);
    h.finish()
}

// The two sides of plancache.c's choice between custom and generic plans, summed over the backends that planned one
// statement of a function body under the same generations. A new session then chooses as one that has built its five
// custom plans does. Costs only: whatever is chosen is checked and locked as ever.
struct Costs {
    customs: AtomicU64,
    // The sum of their costs, as f64 bits.
    total: AtomicU64,
    // As f64 bits, NaN before a generic plan is built.
    generic: AtomicU64,
    // The generic plan costs less than making any custom one ready.
    cheap: AtomicBool,
    // It holds a constant of its own planning (`CachedPlan::own_constant`): PostgreSQL's first five calls each compute
    // that anew.
    private: AtomicBool,
    // A session ran the generic plan to its end, or the statement replay admitted it.
    ran: AtomicBool,
    // How many sessions met a call no program takes it for.
    refusals: AtomicU64,
}

// What a plan without arguments says for itself.
#[derive(Clone, Copy)]
pub(super) struct Generic {
    cost: f64,
    cheap: bool,
    private: bool,
    withheld: bool,
}

impl Generic {
    fn of_stmts(stmts: &[PlannedStmt<'_>], private: bool) -> Generic {
        let cost = cached_plan_cost(stmts, false);
        let planning = cached_plan_cost(stmts, true) - cost;
        Generic { cost, cheap: cost < READY_FACTOR * planning, private, withheld: false }
    }

    pub(super) fn of(plan: &CachedPlan) -> Generic {
        Generic { withheld: plan.withheld, ..Generic::of_stmts(plan.stmt_list, plan.own_constant) }
    }
}

// plancache.c charges a custom plan its planning only. Here it is also lowered to a program and compiled: a plan of 75
// relations took 11 ms to make ready (190 units by plancache.c) and ran, at 350 units, in half a millisecond. The price:
// a generic plan under this bound is taken uncompared, so the five custom plans that could show it up may never be
// built, where PostgreSQL would stay with clearly cheaper custom ones; and over a partitioned table it locks every
// partition a custom plan would have pruned at planning.
const READY_FACTOR: f64 = 10.0;

pub(super) struct Choice(core::mem::ManuallyDrop<Arc<Costs>>);

impl Choice {
    fn new() -> Choice {
        let _home = home().enter();
        Choice(core::mem::ManuallyDrop::new(Arc::new(Costs {
            customs: AtomicU64::new(0),
            total: AtomicU64::new(0f64.to_bits()),
            generic: AtomicU64::new(f64::NAN.to_bits()),
            cheap: AtomicBool::new(false),
            private: AtomicBool::new(false),
            ran: AtomicBool::new(false),
            refusals: AtomicU64::new(0),
        })))
    }

    fn note_customs(&self, n: u64, cost: f64) {
        let add = |bits| Some((f64::from_bits(bits) + cost).to_bits());
        let _ = self.0.total.fetch_update(Ordering::Relaxed, Ordering::Relaxed, add);
        self.0.customs.fetch_add(n, Ordering::Release);
    }

    fn note_generic(&self, generic: Generic) {
        self.0.generic.store(generic.cost.to_bits(), Ordering::Relaxed);
        self.0.cheap.store(generic.cheap, Ordering::Relaxed);
        self.0.private.store(generic.private, Ordering::Relaxed);
    }

    // None while the process has built too few custom plans to say, or when each session is to count its own. An
    // unknown generic cost is for the plan's builder to learn, as in plancache.c.
    fn prefers_generic(&self) -> Option<bool> {
        if self.0.private.load(Ordering::Relaxed) {
            return None;
        }
        if !self.0.ran.load(Ordering::Relaxed) && self.0.refusals.load(Ordering::Relaxed) >= 2 {
            return Some(false);
        }
        let n = self.0.customs.load(Ordering::Acquire);
        if n < CUSTOM_PLANS as u64 {
            return self.0.cheap.load(Ordering::Relaxed).then_some(true);
        }
        let generic = f64::from_bits(self.0.generic.load(Ordering::Relaxed));
        Some(generic.is_nan() || generic < f64::from_bits(self.0.total.load(Ordering::Relaxed)) / n as f64)
    }
}

impl Clone for Choice {
    fn clone(&self) -> Choice {
        Choice(core::mem::ManuallyDrop::new(Arc::clone(&self.0)))
    }
}

impl Drop for Choice {
    fn drop(&mut self) {
        let _home = home().enter();
        // SAFETY: dropped once, here.
        unsafe { core::mem::ManuallyDrop::drop(&mut self.0) };
    }
}

// Whether what this session plans for the source is what the statement's other sessions would: SET, SET ROLE and a
// security context leave a source valid, and a refused write's plans are built under switches of its own (`ladder`).
// Elsewhere the session's own counts decide, and nothing is told.
fn at_home(src: &CachedPlanSource) -> bool {
    src.rung.is_none() && src.share.as_deref().is_some_and(|env| {
        (env.user, env.sec_context) == miscinit::GetUserIdAndSecContext()
            && env.settings == guc::store::plan_settings_fingerprint()
    })
}

/// A custom plan of the source was built, at this cost with its planning.
pub(super) fn tell_custom(src: &mut CachedPlanSource, cost: f64) {
    if !at_home(src) {
        return;
    }
    match &src.choice {
        Some(choice) => choice.note_customs(1, cost),
        None => src.untold = (src.untold.0 + 1, src.untold.1 + cost),
    }
}

/// The source's plan without arguments was built.
pub(super) fn tell_generic(src: &CachedPlanSource, generic: Generic) {
    if let Some(choice) = src.choice.as_ref().filter(|_| !generic.withheld && at_home(src)) {
        choice.note_generic(generic);
    }
}

/// The session's first refusal of that plan (`RefuseGenericPlan`).
pub(super) fn tell_refusal(src: &CachedPlanSource) {
    if let Some(choice) = src.choice.as_ref().filter(|_| at_home(src)) {
        choice.0.refusals.fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) fn process_prefers_generic(src: &CachedPlanSource) -> Option<bool> {
    src.choice.as_ref().filter(|_| at_home(src))?.prefers_generic()
}

// The source of the entry's statement counts with the process from here on, what it planned so far included.
fn join(h: CachedPlanSourceHandle, e: &Entry) {
    with_source(h, |src| {
        let choice = &e.source.choice;
        if *e.binding == GENERIC {
            choice.note_generic(Generic::of_stmts(e.stmts, false));
            // What is published was run or admitted.
            choice.0.ran.store(true, Ordering::Relaxed);
        }
        if src.choice.is_none() {
            let (n, cost) = core::mem::take(&mut src.untold);
            if n > 0 {
                choice.note_customs(n, cost);
            }
            src.choice = Some(choice.clone());
        }
    });
}

// The parsed and analyzed statement. Entries of one statement that differ
// only in their arguments hold it together.
struct SourcePart {
    head: Arc<Head>,
    command_tag: CommandTag,
    cursor_options: i32,
    fixed_result: bool,
    requires_snapshot: bool,
    is_xact_exit_stmt: bool,
    relation_oids: Box<[Oid]>,
    inval_items: Box<[(i32, u32)]>,
    // The lock requests a walk of the query list makes, in its order.
    locks: Box<[(Oid, i32)]>,
    // The publisher's own word about the source, handed to whoever copies it.
    word: u32,
    // Size of the copy a reader makes of the query list.
    query_bytes: usize,
    bytes: usize,
    // A reader has told the journal of the statement's use (`SharedStatement::first_use`).
    used: AtomicBool,
    // Used for a function body's statement only.
    choice: Choice,
    raw: &'static RawStmt<'static>,
    queries: &'static [Query<'static>],
    result_desc: Option<&'static TupleDescData<'static>>,
    // Holds the trees and the descriptor above. Taken only by the drop.
    root: Option<SendRoot>,
}

// The part a session's source reads for as long as it lives, past the entry:
// a portal keeps the text by reference while its statement is analyzed anew.
struct Head {
    sql: Box<str>,
    param_types: Box<[Oid]>,
    // What the analysis read of the catalog. None: not recorded, the entry depends on every catalog of `WATCHED`.
    reads: Option<Deps>,
}

/// A source's hold on its text and parameter types.
pub(super) struct HeadPin(core::mem::ManuallyDrop<Arc<Head>>);

impl HeadPin {
    fn of(e: &Entry) -> HeadPin {
        HeadPin(core::mem::ManuallyDrop::new(e.source.head.clone()))
    }

    // Both for the source that keeps this pin beside the reference.
    fn sql(&self) -> &'static str {
        // SAFETY: the box is never replaced, and the pin holds it.
        unsafe { &*(&*self.0.sql as *const str) }
    }

    fn param_types(&self) -> &'static [Oid] {
        // SAFETY: as `sql`.
        unsafe { &*(&*self.0.param_types as *const [Oid]) }
    }

    fn reads(&self) -> Option<&Deps> {
        self.0.reads.as_ref()
    }
}

impl Drop for HeadPin {
    fn drop(&mut self) {
        let _home = home().enter();
        // SAFETY: dropped once, here.
        unsafe { core::mem::ManuallyDrop::drop(&mut self.0) };
    }
}

/// What the executor's side worked out about a published plan, kept with the
/// plan for the next backend that reads it in place.
#[derive(Default)]
pub struct PlanNotes(OnceLock<Box<Mutex<Vec<PlanNote>>>>);

pub type PlanNote = Arc<dyn core::any::Any + Send + Sync>;

// One per way sessions of one environment admit a plan, and a few made anew
// after a catalog change the entry outlives.
const PLAN_NOTES: usize = 4;

/// A reader's hold on a note, which may be replaced meanwhile. What it says of
/// the plan's nodes is good while the reader's reference to the plan is.
pub struct KeptNote(core::mem::ManuallyDrop<PlanNote>);

impl KeptNote {
    pub fn get<T: core::any::Any>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }
}

impl Drop for KeptNote {
    fn drop(&mut self) {
        // the last hold on a replaced note frees it: on the store's account
        let _home = home().enter();
        // SAFETY: dropped once, here.
        unsafe { core::mem::ManuallyDrop::drop(&mut self.0) };
    }
}

impl PlanNotes {
    /// The notes kept now, the oldest first.
    pub fn all(&self) -> [Option<KeptNote>; PLAN_NOTES] {
        let Some(kept) = self.0.get() else { return Default::default() };
        let kept = lock(kept);
        core::array::from_fn(|i| kept.get(i).map(|n| KeptNote(core::mem::ManuallyDrop::new(n.clone()))))
    }

    /// Keep the note `make` builds, on the store's account: in the place of
    /// `spent`, a note that serves nobody any more, else, when there is no
    /// free one, of the oldest. Whether it took another's.
    pub fn keep(&self, spent: Option<&KeptNote>, make: impl FnOnce() -> PlanNote) -> bool {
        let _home = home().enter();
        let note = make();
        let mut kept = lock(self.0.get_or_init(Default::default));
        let gone = spent.and_then(|s| kept.iter().position(|n| Arc::ptr_eq(n, &s.0))).or((kept.len() >= PLAN_NOTES).then_some(0));
        let gone = gone.map(|i| kept.remove(i));
        kept.push(note);
        drop(kept);
        gone.is_some()
    }
}

fn lock(kept: &Mutex<Vec<PlanNote>>) -> std::sync::MutexGuard<'_, Vec<PlanNote>> {
    kept.lock().unwrap_or_else(|e| e.into_inner())
}

struct Entry {
    hash: u64,
    env: Env,
    declared: Box<[Oid]>,
    binding: Box<[u8]>,
    source: Arc<SourcePart>,
    unnest_mode: i32,
    // Size of the copy a reader makes of the plan.
    plan_bytes: usize,
    // The publisher's view of each dependency, the current one at publication.
    deps: Box<[(Domain, u64)]>,
    // `deps` leaves out the catalogs of `BY_ROW`: what was read of them is in the source's head and here.
    by_row: bool,
    // What the planner read of the catalog.
    reads: Option<Deps>,
    // `l2cache::catalog_moves` when its generations were last found standing, plus one: no session looks again before
    // the count moves.
    stood: AtomicU64,
    // Without the source part, which the store charges once per statement.
    bytes: usize,
    last_use: AtomicU64,
    // Copied by some backend at least once: evicted after those never copied.
    adopted: AtomicBool,
    stmts: &'static [PlannedStmt<'static>],
    notes: PlanNotes,
    // Its share of `OUTLIVED` once the store let it go.
    outlived: AtomicUsize,
    // Holds the plan. Taken only by the drop.
    root: Option<SendRoot>,
}

// The bytes of entries the store let go while sessions still read them (a
// lazy source or a plan read in place holds its entry): no more in the store's
// count, and nobody's to evict.
static OUTLIVED: AtomicUsize = AtomicUsize::new(0);

// SAFETY: the trees are plain nodes allocated in `root` and reachable only
// through this value. Nothing writes to them or allocates in the root after
// it is built (readers copy out of it with copyfuncs, which only reads), and
// the root is a parentless SendRoot that any thread may free.
unsafe impl Send for SourcePart {}
// SAFETY: as `Send`: shared references only read.
unsafe impl Sync for SourcePart {}
// SAFETY: as `SourcePart`, for the plan and its root; the notes are Send and Sync.
unsafe impl Send for Entry {}
// SAFETY: as `Send`: shared references only read.
unsafe impl Sync for Entry {}

impl Drop for SourcePart {
    fn drop(&mut self) {
        if let Some(root) = self.root.take() {
            // SAFETY: the trees are unreachable once the last entry is gone.
            unsafe { root.free_arena() };
        }
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        OUTLIVED.fetch_sub(*self.outlived.get_mut(), Ordering::Relaxed);
        if let Some(root) = self.root.take() {
            // SAFETY: the plan is unreachable once the entry is gone.
            unsafe { root.free_arena() };
        }
    }
}

enum Standing {
    Current,
    // The reader has processed more or fewer invalidations than the publisher.
    OtherView,
    Dead,
}

impl Entry {
    fn standing(&self) -> Standing {
        if !self.stands() {
            return Standing::Dead;
        }
        // A session that lags behind nothing sees the generations that stand.
        let reads = || self.reads.iter().chain(&self.source.head.reads);
        let level = l2cache::views_level();
        if level && reads().all(Deps::current_when_level)
            || !level && self.deps.iter().all(|&(d, recorded)| l2cache::view_gen(d) == recorded) && reads().all(Deps::current)
        {
            Standing::Current
        } else {
            Standing::OtherView
        }
    }

    // The committed generations are those it was made under, whatever this session has taken in.
    fn stands(&self) -> bool {
        // Before the look: a change made meanwhile is counted past it.
        let at = l2cache::catalog_moves() + 1;
        if self.stood.load(Ordering::Acquire) == at {
            return true;
        }
        let stands = self.deps.iter().all(|&(d, recorded)| l2cache::current_gen(d) == recorded)
            // The rows of its own database: a session of another may ask, to make room.
            && !self.reads.iter().chain(&self.source.head.reads).any(|r| r.superseded_in(self.env.database));
        if stands {
            self.stood.store(at, Ordering::Release);
        }
        stands
    }

    fn sql(&self) -> &str {
        &self.source.head.sql
    }

    fn same_statement(&self, env: &Env, sql: &str, declared: &[Oid]) -> bool {
        *self.sql() == *sql && *self.declared == *declared && self.env == *env
    }

    // Never copied entries go first, then the least recently used.
    fn eviction_rank(&self) -> (bool, u64) {
        (self.adopted.load(Ordering::Relaxed), self.last_use.load(Ordering::Relaxed))
    }

    // What the store holds for this entry beside `group`: its source part
    // counts once, with the last entry of the group that holds it.
    fn charge(&self, group: &[SharedStatement]) -> usize {
        let shared = group.iter().any(|e| Arc::ptr_eq(&e.0.source, &self.source));
        self.bytes + if shared { 0 } else { self.source.bytes }
    }
}

/// A reference to a published statement.
pub struct SharedStatement(core::mem::ManuallyDrop<Arc<Entry>>);

impl SharedStatement {
    fn new(entry: Entry) -> SharedStatement {
        SharedStatement(core::mem::ManuallyDrop::new(Arc::new(entry)))
    }

    /// The published query list, for as long as this reference is held.
    pub(super) fn queries(&self) -> &'static [Query<'static>] {
        self.0.source.queries
    }

    pub(super) fn query_bytes(&self) -> usize {
        self.0.source.query_bytes
    }

    pub(super) fn source_bytes(&self) -> usize {
        self.0.source.bytes
    }

    /// What its plan takes, which a plan reading it in place keeps alive.
    pub(super) fn plan_bytes(&self) -> usize {
        self.0.plan_bytes
    }

    /// The plan a source that reads the trees alone keeps alive beside them: the store's until it lets the entry go.
    pub(super) fn idle_plan_bytes(&self) -> usize {
        if self.0.outlived.load(Ordering::Relaxed) != 0 { self.0.plan_bytes } else { 0 }
    }

    pub(super) fn address(&self) -> *const () {
        Arc::as_ptr(&self.0).cast()
    }

    #[cfg(test)]
    pub(super) fn own_bytes(&self) -> usize {
        self.0.bytes
    }

    /// The next session to ask finds it standing without a look at its generations.
    #[cfg(test)]
    pub(super) fn looked_at(&self) -> bool {
        self.0.stood.load(Ordering::Relaxed) == l2cache::catalog_moves() + 1
    }

    /// True once per published statement: for the first backend that copies it and asks.
    pub fn first_use(&self) -> bool {
        !self.0.source.used.swap(true, Ordering::Relaxed)
    }

    /// The word its publisher gave `ShareFunctionPlan`.
    pub fn word(&self) -> u32 {
        self.0.source.word
    }
}

/// The source's query list for a read that keeps nothing of it: the
/// published one while the source has not copied its own.
pub(super) fn peek(src: &CachedPlanSource) -> &'static [Query<'static>] {
    src.lazy.as_ref().map_or(src.query_list, |shared| shared.0.source.queries)
}

/// The entry a valid source reads, for a read that must not lose it. The source is as good as one that took its own trees
/// at the adoption: the invalidations since then came to it, the entry's standing is for those who have yet to adopt.
/// None too for an entry the store let go when sessions keep too much of those: the source is to take its own and let go.
pub(super) fn hold_valid(h: CachedPlanSourceHandle) -> Option<SharedStatement> {
    let held = with_source(h, |src| src.lazy.clone().filter(|_| src.is_valid))?;
    (held.0.outlived.load(Ordering::Relaxed) == 0 || !past_outlived()).then_some(held)
}

/// The source still reads its trees from a published entry. Its publisher
/// checked that exact query list: one read-only SELECT without row security,
/// modifying CTEs, row marks or literals whose input depends on the session.
pub fn CachedPlanSharedSelect(h: CachedPlanSourceHandle) -> bool {
    with_source(h, |src| src.lazy.is_some())
}

// The publisher's source reads what it published, as an adopted one does, and
// its query arena goes. Its plan stays: the planner worked on a copy of the
// query list. Once only: a source that had to copy its trees back would
// again.
fn read_entry(h: CachedPlanSourceHandle, held: SharedStatement) {
    if held.0.outlived.load(Ordering::Relaxed) != 0 || past_outlived() {
        return;
    }
    let matcher = with_source(h, |src| {
        let may = src.lazy.is_none() && !src.left_entry && src.is_saved && src.is_valid && !src.dead
            && src.raw_parse_tree.is_some() && !src.query_ctx.is_null() && src.pending_query_ctxs.is_empty();
        if may { src.search_path.take() } else { None }
    });
    let Some(matcher) = matcher else { return };
    let copy = catalog_namespace::CopySearchPathMatcher(lazy_mcx(), &matcher);
    let Ok(copy) = copy else {
        with_source(h, |src| src.search_path = Some(matcher));
        return;
    };
    let lists = Lists::of(&held);
    let arena = with_source(h, |src| {
        src.search_path = Some(copy);
        src.query_list = &[];
        src.planner_locks = Some(lists.planner_locks);
        src.relation_oids = lists.relation_oids;
        src.inval_items = lists.inval_items;
        src.sized_query_ctx = true;
        src.lazy = Some(held);
        core::mem::replace(&mut src.query_ctx, core::ptr::null_mut())
    });
    drop(matcher);
    reclaim_ctx(arena);
}

/// Give the source its own raw parse tree, query list and lists of what they
/// depend on, and let the entry go. The single place a lazy source stops
/// reading its entry; a no-op for every other source and on every later call.
/// A source that is invalid by now, or whose entry is no longer current for
/// this backend, gets the raw tree only and is left invalid: its next use
/// analyzes the statement again through the usual revalidation.
pub(super) fn materialize(h: CachedPlanSourceHandle) -> PgResult<()> {
    let lazy = with_source(h, |src| {
        debug_assert!(src.lazy.is_none() || src.query_ctx.is_null());
        src.lazy.clone().map(|shared| (shared, src.source_ctx, src.is_valid, src.raw_parse_tree.is_some()))
    });
    let Some((shared, mut source_ctx, valid, has_raw)) = lazy else { return Ok(()) };
    let e: &Entry = &shared.0;
    if source_ctx.is_null() {
        source_ctx = leak_ctx("CachedPlanSource");
        ctx_ref(source_ctx).set_ident(Some(ident_prefix(e.sql())));
        with_source(h, |src| src.source_ctx = source_ctx);
    }
    if !has_raw {
        // Kept across a failure below: the next call copies only what is missing.
        let raw = copy_raw_stmt_in(ctx_mcx(source_ctx), e.source.raw)?;
        with_source(h, |src| src.raw_parse_tree = Some(raw));
    }
    let released = if valid && matches!(e.standing(), Standing::Current) {
        let query_ctx = copy_context("CachedPlanQuery", e.source.query_bytes);
        let own = match copy_lists(e, ctx_mcx(query_ctx)) {
            Ok(own) => own,
            Err(err) => {
                reclaim_ctx(query_ctx);
                return Err(err);
            }
        };
        with_source(h, |src| {
            src.query_ctx = query_ctx;
            src.query_list = own.queries;
            src.planner_locks = Some(own.lists.planner_locks);
            src.relation_oids = own.lists.relation_oids;
            src.inval_items = own.lists.inval_items;
            src.lazy.take()
        })
    } else {
        with_cache(|pc| {
            let src = source_mut(pc, h);
            src.planner_locks = None;
            src.relation_oids = &[];
            src.inval_items = &[];
            let released = src.lazy.take();
            if let Some(gplan) = invalidate_source_entry(src) {
                plan_mut(pc, gplan).is_valid = false;
            }
            released
        })
    };
    with_source(h, |src| src.left_entry = true);
    // Outside the cache borrow: the last reference frees the entry.
    drop(released);
    note_lazy(1);
    Ok(())
}

impl Clone for SharedStatement {
    fn clone(&self) -> SharedStatement {
        SharedStatement(core::mem::ManuallyDrop::new(Arc::clone(&self.0)))
    }
}

impl Drop for SharedStatement {
    fn drop(&mut self) {
        // The last reference frees the entry, on whichever thread holds it.
        let _home = home().enter();
        // SAFETY: dropped once, here.
        unsafe { core::mem::ManuallyDrop::drop(&mut self.0) };
    }
}

#[derive(Default)]
struct Shard {
    groups: HashMap<u64, Vec<SharedStatement>>,
}

struct Store {
    shards: [Mutex<Shard>; SHARDS],
    bytes: AtomicUsize,
    budget: usize,
    clock: AtomicU64,
}

impl Store {
    fn new(budget: usize) -> Store {
        Store {
            shards: core::array::from_fn(|_| Mutex::new(Shard::default())),
            bytes: AtomicUsize::new(0),
            budget,
            clock: AtomicU64::new(0),
        }
    }

    fn shard(&self, hash: u64) -> std::sync::MutexGuard<'_, Shard> {
        // A panic under the lock leaves the map whole: no step here unwinds midway.
        self.shards[(hash >> 48) as usize % SHARDS].lock().unwrap_or_else(|e| e.into_inner())
    }

    // `gone` is out of `group`: its bytes go from the store's count to
    // `OUTLIVED` until the last session that reads it is done, which may be
    // this reference's drop.
    fn let_go(&self, gone: &SharedStatement, group: &[SharedStatement]) {
        let bytes = gone.0.charge(group);
        gone.0.outlived.store(bytes, Ordering::Relaxed);
        OUTLIVED.fetch_add(bytes, Ordering::Relaxed);
        self.bytes.fetch_sub(bytes, Ordering::Relaxed);
    }

    fn tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn holds(&self, hash: u64, env: &Env, sql: &str, declared: &[Oid], binding: &[u8]) -> bool {
        self.shard(hash).groups.get(&hash).is_some_and(|group| {
            group.iter().any(|e| e.0.same_statement(env, sql, declared) && *e.0.binding == *binding)
        })
    }

    // The source part of a statement already published under the generations
    // that are current now: analysis under them yields the same trees.
    fn source_for(&self, hash: u64, env: &Env, sql: &str, declared: &[Oid]) -> Option<Arc<SourcePart>> {
        self.shard(hash).groups.get(&hash).and_then(|group| {
            group
                .iter()
                .find(|e| e.0.same_statement(env, sql, declared) && matches!(e.0.standing(), Standing::Current))
                .map(|e| e.0.source.clone())
        })
    }

    /// The entries of a statement this backend may copy now. Dead ones go.
    fn candidates(&self, env: &Env, sql: &str, declared: &[Oid]) -> Vec<SharedStatement> {
        let hash = group_hash(env, sql, declared);
        let mut found = Vec::new();
        let mut dead = Vec::new();
        {
            let mut shard = self.shard(hash);
            let Some(group) = shard.groups.get_mut(&hash) else { return found };
            let mut i = 0;
            while i < group.len() {
                if !group[i].0.same_statement(env, sql, declared) {
                    i += 1;
                    continue;
                }
                match group[i].0.standing() {
                    Standing::Current => {
                        group[i].0.last_use.store(self.tick(), Ordering::Relaxed);
                        found.push(group[i].clone());
                    }
                    Standing::OtherView => note(SharedEvent::View),
                    Standing::Dead => {
                        let gone = group.swap_remove(i);
                        self.let_go(&gone, group);
                        dead.push(gone);
                        note(SharedEvent::Dead);
                        continue;
                    }
                }
                i += 1;
            }
            if group.is_empty() {
                let _home = home().enter();
                shard.groups.remove(&hash);
            }
        }
        // Freed outside the lock.
        drop(dead);
        found
    }

    fn memory(&self) -> SharedStatementBytes {
        let mut read = 0;
        for shard in &self.shards {
            let shard = shard.lock().unwrap_or_else(|e| e.into_inner());
            for group in shard.groups.values() {
                read += group.iter().filter(|e| Arc::strong_count(&e.0) > 1).map(|e| e.0.bytes + e.0.source.bytes).sum::<usize>();
            }
        }
        SharedStatementBytes {
            budget: self.budget,
            stored: self.bytes.load(Ordering::Relaxed),
            read,
            outlived: OUTLIVED.load(Ordering::Relaxed),
        }
    }

    fn insert(&self, entry: Entry) -> SharedEvent {
        self.insert_held(entry).map_or_else(|why| why, |_| SharedEvent::Published)
    }

    fn insert_held(&self, mut entry: Entry) -> Result<SharedStatement, SharedEvent> {
        if entry.bytes + entry.source.bytes > self.budget / 4 {
            let _home = home().enter();
            drop(entry);
            return Err(SharedEvent::TooLarge);
        }
        let hash = entry.hash;
        entry.last_use.store(self.tick(), Ordering::Relaxed);
        let mut displaced = Vec::new();
        // Freed outside the lock, as the displaced entries.
        let mut unkept = None;
        let outcome = {
            let _home = home().enter();
            let mut shard = self.shard(hash);
            let group = shard.groups.entry(hash).or_default();
            let twin = group.iter().any(|e| {
                e.0.same_statement(&entry.env, entry.sql(), &entry.declared) && e.0.binding == entry.binding
            });
            if twin {
                drop(entry);
                Err(SharedEvent::Duplicate)
            } else {
                // Another session's first publication of the statement got in since `snapshot` looked for its part.
                // An entry by row needs a part that says what its analysis read.
                let same_part = |e: &&SharedStatement| {
                    e.0.same_statement(&entry.env, entry.sql(), &entry.declared) && matches!(e.0.standing(), Standing::Current)
                        && (!entry.by_row || e.0.source.head.reads.is_some())
                };
                if let Some(part) = group.iter().find(same_part).map(|e| e.0.source.clone()) {
                    unkept = Some(core::mem::replace(&mut entry.source, part));
                }
                // The plan without arguments and the statement without a plan
                // are one per statement, beside its bindings.
                let generic = entry.binding.len() == 1;
                let same: Vec<usize> = (0..group.len())
                    .filter(|&i| {
                        group[i].0.binding.len() != 1
                            && group[i].0.same_statement(&entry.env, entry.sql(), &entry.declared)
                    })
                    .collect();
                // The new entry may hold a displaced one's source part: charge it first.
                self.bytes.fetch_add(entry.charge(group), Ordering::Relaxed);
                let entry = SharedStatement::new(entry);
                let held = entry.clone();
                if !generic && same.len() >= GROUP_MAX {
                    let oldest = same
                        .into_iter()
                        .min_by_key(|&i| group[i].0.eviction_rank())
                        .expect("a full group");
                    let gone = group.swap_remove(oldest);
                    group.push(entry);
                    self.let_go(&gone, group);
                    displaced.push(gone);
                } else {
                    group.push(entry);
                }
                Ok(held)
            }
        };
        drop(displaced);
        if unkept.is_some() {
            let _home = home().enter();
            drop(unkept);
        }
        if self.bytes.load(Ordering::Relaxed) > self.budget {
            self.evict(outcome.as_ref().ok());
        }
        outcome
    }

    // `insert` whose publisher reads the entry from then on.
    fn insert_read(&self, h: CachedPlanSourceHandle, entry: Entry) -> SharedEvent {
        match self.insert_held(entry) {
            Ok(held) => {
                read_entry(h, held);
                SharedEvent::Published
            }
            Err(why) => why,
        }
    }

    // `insert` for a function body's statement, whose source then counts with the process.
    fn insert_function(&self, h: CachedPlanSourceHandle, entry: Entry) -> SharedEvent {
        match self.insert_held(entry) {
            Ok(held) => {
                join(h, &held.0);
                SharedEvent::Published
            }
            Err(why) => why,
        }
    }

    // DROP DATABASE: no lookup finds the entries of `db` again.
    fn forget_database(&self, db: Oid) {
        for shard in &self.shards {
            let mut gone = Vec::new();
            {
                let _home = home().enter();
                let mut shard = shard.lock().unwrap_or_else(|e| e.into_inner());
                shard.groups.retain(|_, group| {
                    while let Some(i) = group.iter().position(|e| e.0.env.database == db) {
                        let entry = group.swap_remove(i);
                        self.let_go(&entry, group);
                        gone.push(entry);
                    }
                    !group.is_empty()
                });
            }
            // Freed outside the lock.
            drop(gone);
        }
    }

    // Until the store fits its budget again: the entries no backend ever
    // copied go first, so a sweep of statements used once does not push out
    // the ones every new connection takes. Least recently used first in each.
    // One a session reads stays: its going would free nothing. With nothing
    // else left the entry just made goes, `held` its publisher's reference.
    // Dead entries all go before any, read or not: no lookup finds them again,
    // and what their readers keep is `OUTLIVED`'s to bound.
    fn evict(&self, held: Option<&SharedStatement>) {
        self.evict_to(held, self.budget, true);
    }

    fn evict_to(&self, held: Option<&SharedStatement>, keep: usize, wait: bool) {
        let lock = |s: usize| {
            if wait { Some(self.shards[s].lock().unwrap_or_else(|e| e.into_inner())) } else { self.shards[s].try_lock().ok() }
        };
        let read = |e: &SharedStatement| {
            Arc::strong_count(&e.0) > 1 + usize::from(held.is_some_and(|h| Arc::ptr_eq(&h.0, &e.0)))
        };
        let dead = |e: &SharedStatement| matches!(e.0.standing(), Standing::Dead);
        let mut ages: Vec<((bool, (bool, u64)), usize, u64, *const Entry)> = Vec::new();
        for s in 0..self.shards.len() {
            let Some(shard) = lock(s) else { continue };
            for (&hash, group) in &shard.groups {
                for e in group {
                    let dead = dead(e);
                    if dead || !read(e) {
                        ages.push(((!dead, e.0.eviction_rank()), s, hash, Arc::as_ptr(&e.0)));
                    }
                }
            }
        }
        ages.sort_unstable_by_key(|a| a.0);
        for ((alive, _), s, hash, ptr) in ages {
            if alive && self.bytes.load(Ordering::Relaxed) <= keep {
                break;
            }
            let gone = {
                let _home = home().enter();
                let Some(mut shard) = lock(s) else { continue };
                let Some(group) = shard.groups.get_mut(&hash) else { continue };
                // Compared by address only: the entry may be gone already.
                let Some(i) = group.iter().position(|e| Arc::as_ptr(&e.0) == ptr && (!alive || !read(e))) else { continue };
                let gone = group.swap_remove(i);
                self.let_go(&gone, group);
                if group.is_empty() {
                    shard.groups.remove(&hash);
                }
                gone
            };
            drop(gone);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|s| s.lock().unwrap().groups.values().map(Vec::len).sum::<usize>())
            .sum()
    }
}

pub(super) fn source_opt(pc: &mut PlanCache, h: CachedPlanSourceHandle) -> Option<&mut CachedPlanSource> {
    if h.0 as u32 == 0 {
        return None;
    }
    let (idx, generation) = decode(h.0);
    pc.sources.get_mut(idx).and_then(Option::as_mut).filter(|s| s.handle_gen == generation)
}

pub(super) fn plan_opt(pc: &mut PlanCache, h: CachedPlanHandle) -> Option<&mut CachedPlan> {
    if h.0 as u32 == 0 {
        return None;
    }
    let (idx, generation) = decode(h.0);
    pc.plans.get_mut(idx).and_then(Option::as_mut).filter(|p| p.handle_gen == generation)
}

/// Whether the handle still names a plan. Every other reader of a plan's
/// handle asserts it.
pub fn CachedPlanLives(h: CachedPlanHandle) -> bool {
    with_cache(|pc| plan_opt(pc, h).is_some())
}

/// The notes kept with the plan when it is a published one this backend reads
/// in place. As the plan's statements, they are good while the caller's
/// reference to the plan is.
pub fn CachedPlanNotes(h: CachedPlanHandle) -> Option<&'static PlanNotes> {
    with_cache(|pc| {
        let notes: *const PlanNotes = &plan_opt(pc, h)?.shared.as_ref()?.0.notes;
        // SAFETY: the plan holds its entry until its last reference is gone, and an entry never moves in its Arc.
        Some(unsafe { &*notes })
    })
}

/// The generation of the bound plan in the source's slot. None for a source
/// that is gone or holds no such plan. The handle may be stale.
pub fn CachedPlanBoundGeneration(h: CachedPlanSourceHandle) -> Option<i32> {
    with_cache(|pc| {
        let src = source_opt(pc, h)?;
        if src.dead || src.binding.is_none() {
            return None;
        }
        let gplan = src.gplan?;
        plan_opt(pc, gplan).map(|p| p.generation)
    })
}

/// The source is there and valid. The handle may be stale.
pub fn CachedPlanStands(h: CachedPlanSourceHandle) -> bool {
    with_cache(|pc| source_opt(pc, h).is_some_and(|src| !src.dead && src.is_valid))
}

fn dependencies(relation_oids: &[Oid], stmts: &[PlannedStmt<'_>], recorded: bool) -> Vec<Domain> {
    let mut domains: Vec<Domain> = WATCHED[if recorded { BY_ROW } else { 0 }..].iter().map(|&id| Domain::Cat(id)).collect();
    let mut stripes: Vec<usize> = Vec::new();
    let plan_oids = stmts.iter().flat_map(|s| s.relationOids.iter());
    for relid in relation_oids.iter().copied().chain(plan_oids) {
        // One generation serves every relation of a stripe.
        let stripe = l2cache::rel_stripe_of(relid);
        if !stripes.contains(&stripe) {
            stripes.push(stripe);
            domains.push(Domain::Rel(relid));
        }
    }
    domains
}

// The user types of a query's expressions. The rows it handles by value alone (`(v).field`, `row(...)::t`) are of
// relations no range table entry names, and ALTER TYPE or ALTER TABLE of one changes what the query means.
struct RowTypes(Vec<Oid>);

impl<'a> nodes_core::NodeWalker<'a> for RowTypes {
    fn visit(&mut self, node: types_nodes::Node<'a>) -> PgResult<bool> {
        if let Some(q) = node.as_query() {
            return self.visit_query_ref(q);
        }
        if let Some(t) = nodes_core::node_funcs::expr_type_opt(node) {
            if t >= types_core::catalog::FirstNormalObjectId && !self.0.contains(&t) {
                self.0.push(t);
            }
        }
        nodes_core::expression_tree_walker(node, self)
    }

    fn visit_query_ref(&mut self, q: &'a Query<'a>) -> PgResult<bool> {
        nodes_core::query_tree_walker(q, self, 0)
    }
}

fn row_type_relations(queries: &[Query<'static>], inlined: Vec<Oid>) -> PgResult<Vec<Oid>> {
    let mut types = RowTypes(inlined);
    for q in queries {
        nodes_core::query_tree_walker(q, &mut types, 0)?;
    }
    let mut relations = Vec::new();
    for t in types.0 {
        let base = lsyscache::typ::getBaseType(t)?;
        let element = lsyscache::typ::get_element_type(base)?;
        let row = if element == InvalidOid { base } else { lsyscache::typ::getBaseType(element)? };
        let relid = lsyscache::typ::get_typ_typrelid(row)?;
        if relid != InvalidOid && !relations.contains(&relid) {
            relations.push(relid);
        }
    }
    Ok(relations)
}

struct Picked {
    sql: &'static str,
    command_tag: CommandTag,
    param_types: &'static [Oid],
    result_desc: Option<Rc<TupleDescData<'static>>>,
    cursor_options: i32,
    fixed_result: bool,
    requires_snapshot: bool,
    is_xact_exit_stmt: bool,
    raw: &'static RawStmt<'static>,
    queries: &'static [Query<'static>],
    relation_oids: &'static [Oid],
    inval_items: &'static [(i32, u32)],
    binding: Vec<u8>,
    stmts: &'static [PlannedStmt<'static>],
    unnest_mode: i32,
    // The types its plan was built from by inlining, and for a plan copied from an entry that entry's relations.
    inlined_types: Vec<Oid>,
    copied_relations: Vec<Oid>,
    // What the analysis read, and the planner when there is a plan and its reads were recorded.
    reads: Option<(Deps, Option<Deps>)>,
    // The entry `raw` and `queries` are of, for a source that has none of its own.
    held: Option<SharedStatement>,
}

// The source and the plan in its slot, if both are of the shared kind. A
// function's source has its owner's hooks, which stay with the owner: a
// reader's owner installs its own.
fn pick(
    h: CachedPlanSourceHandle,
    // None: the source alone, whatever is in its slot.
    cplan: Option<CachedPlanHandle>,
    probe: &SharedProbe,
    function: bool,
) -> Result<Picked, SharedEvent> {
    use SharedEvent::{Environment, Ineligible};
    if function != probe.env.of_function() {
        return Err(Ineligible);
    }
    with_cache(|pc| {
        let src = source_opt(pc, h).ok_or(Ineligible)?;
        if src.dead || !src.is_complete || !src.is_saved || !src.is_valid || src.is_oneshot
            || !src.requires_reval || src.depends_on_rls
            || (!function && (src.reanalyze.is_some() || src.post_rewrite.is_some()))
            || src.analyzed_parse_tree.is_some()
            || (src.query_ctx.is_null() && src.lazy.is_none()) || !src.pending_query_ctxs.is_empty()
            || cplan.is_some_and(|cplan| src.gplan != Some(cplan))
            // Its statement was published, and by itself is not published again.
            || (cplan.is_none() && src.lazy.is_some())
        {
            return Err(Ineligible);
        }
        let queries = peek(src);
        let [q] = queries else { return Err(Ineligible) };
        if q.commandType != CmdType::CMD_SELECT || !q.canSetTag || q.utilityStmt.is_some()
            || q.hasModifyingCTE || q.hasForUpdate || !q.rowMarks.is_nil() || q.hasRowSecurity
        {
            return Err(Ineligible);
        }
        let Some(raw) = src.lazy.as_ref().map(|e| e.0.source.raw).or(src.raw_parse_tree) else { return Err(Ineligible) };
        let binding = match src.binding.clone() {
            _ if cplan.is_none() => SOURCE.to_vec(),
            Some(binding) => binding,
            None if function => GENERIC.to_vec(),
            None => return Err(Ineligible),
        };
        let generic = binding[..] == GENERIC;
        // The source must have been analyzed under the probe's search path,
        // and that path must still be the active one.
        let path_stands = src.search_path.as_ref().is_some_and(|m| {
            !m.addTemp && m.generation == probe.path_generation && m.addCatalog == probe.env.add_catalog
                && m.schemas[..] == probe.env.schemas[..]
        });
        if !path_stands || src.rewrite_role_id != probe.env.user {
            return Err(Environment);
        }
        let mut picked = Picked {
            sql: src.query_string,
            command_tag: src.commandTag,
            param_types: src.param_types,
            result_desc: src.result_desc.clone(),
            cursor_options: src.cursor_options,
            fixed_result: src.fixed_result,
            requires_snapshot: src.requires_snapshot,
            is_xact_exit_stmt: src.is_xact_exit_stmt,
            raw,
            queries,
            relation_oids: src.relation_oids,
            inval_items: src.inval_items,
            binding,
            stmts: &[],
            unnest_mode: 0,
            inlined_types: Vec::new(),
            copied_relations: Vec::new(),
            reads: None,
            held: src.lazy.clone(),
        };
        let published = || src.head.as_ref().and_then(HeadPin::reads).or_else(|| src.lazy.as_ref()?.0.source.head.reads.as_ref());
        let analysis = src.records.then(|| src.reads.as_deref().or_else(published)).flatten().and_then(kept_reads);
        if cplan.is_none() {
            picked.reads = analysis.map(|a| (a, None));
            return Ok(picked);
        }
        let Some(cplan) = cplan else { return Ok(picked) };
        let plan = plan_opt(pc, cplan).ok_or(Ineligible)?;
        // A function's plan may have been built while a statement that calls
        // it was planned for an admission, under that planning's settings:
        // a plan of this statement, but not the one this environment runs.
        if !plan.is_valid || !plan.is_saved || plan.depends_on_role
            || (!generic && plan.function_lookup)
            || (function && plan.settings != probe.env.settings) || plan.own_constant || plan.withheld
            || plan.admitting_for.is_some() || TransactionIdIsValid(plan.saved_xmin)
            || plan.plan_role_id != probe.env.user || (plan.plan_ctx.is_null() && plan.shared.is_none())
            // Nothing here is this backend's.
            || (picked.held.is_some() && plan.shared.is_some())
            || plan.unnest_mode != guc_tables::backing::pgrust_gravity_unnest()
            || !matches!(plan.stmt_list, [s] if plain_read(s) && !s.transientPlan && !s.dependsOnRole)
        {
            return Err(Ineligible);
        }
        // The analysis' reads are the statement's whatever its plan has: a later entry stands by row on them.
        picked.reads = analysis.map(|a| (a, plan.reads.as_deref().and_then(kept_reads)));
        picked.stmts = plan.stmt_list;
        picked.unnest_mode = plan.unnest_mode;
        picked.inlined_types.clone_from(&plan.inlined_types);
        if let Some(pin) = &plan.shared {
            let relation = |&(domain, _): &(Domain, u64)| if let Domain::Rel(relid) = domain { Some(relid) } else { None };
            picked.copied_relations.extend(pin.0.deps.iter().filter_map(relation));
        }
        Ok(picked)
    })
}

fn static_mcx(root: &mut SendRoot) -> Mcx<'static> {
    // SAFETY: what is allocated through it lives in the root's context, which
    // its holder keeps until its own drop, and nothing reads it past the holder.
    unsafe { core::mem::transmute::<Mcx<'_>, Mcx<'static>>(root.mcx()) }
}

fn ctx_used(ctx: &MemoryContext) -> usize {
    let st = ctx.stats();
    st.arena_footprint.saturating_sub(st.free_bytes)
}

fn root_used(root: &mut SendRoot) -> usize {
    ctx_used(root.mcx().context())
}

// A root holding what `copy` leaves in it, with the bytes that takes. An
// arena grows by doubling blocks, so a copy that leaves slack is made again
// into a root of one block sized to it.
fn fitted_root<T>(
    copy: impl Fn(Mcx<'static>) -> PgResult<T>,
) -> PgResult<(SendRoot, T, usize)> {
    let mut root = SendRoot::new_owned_unpooled("SharedStatement", OWNER);
    let first = match copy(static_mcx(&mut root)) {
        Ok(first) => first,
        Err(err) => {
            // SAFETY: the partial copy is unreachable.
            unsafe { root.free_arena() };
            return Err(err);
        }
    };
    let used = root_used(&mut root);
    let fit = used + used / 32 + 1024;
    if root.allocated() <= fit {
        return Ok((root, first, used));
    }
    let mut sized = SendRoot::new_owned_unpooled_sized("SharedStatement", OWNER, fit);
    let second = copy(static_mcx(&mut sized));
    drop(first);
    // SAFETY: the first copy was dropped above.
    unsafe { root.free_arena() };
    match second {
        Ok(second) => {
            let used = root_used(&mut sized);
            Ok((sized, second, used))
        }
        Err(err) => {
            // SAFETY: the partial copy is unreachable.
            unsafe { sized.free_arena() };
            Err(err)
        }
    }
}

type SourceCopy = (&'static RawStmt<'static>, &'static [Query<'static>], Option<&'static TupleDescData<'static>>, usize);

// The raw tree, the query list and its row, and the bytes the raw tree took.
fn copy_source_trees(m: Mcx<'static>, p: &Picked) -> PgResult<SourceCopy> {
    let before = ctx_used(m.context());
    let raw = copy_raw_stmt_in(m, p.raw)?;
    let raw_bytes = ctx_used(m.context()).saturating_sub(before);
    let mut queries: PgVec<'static, Query<'static>> = PgVec::new_in(m);
    queries.try_reserve_exact(p.queries.len()).map_err(|_| m.oom(p.queries.len()))?;
    for q in p.queries {
        queries.push(copyfuncs::copy_query(m, q)?);
    }
    let result_desc = match &p.result_desc {
        Some(desc) => {
            let mut held: PgVec<'static, TupleDescData<'static>> = PgVec::new_in(m);
            held.try_reserve_exact(1).map_err(|_| m.oom(1))?;
            let mut desc = tupdesc::CreateTupleDescCopy(m, desc)?;
            desc.tdtypmod = -1; // a record type's number is the publisher's own
            held.push(desc);
            Some(&held.leak()[0])
        }
        None => None,
    };
    Ok((raw, mcx::vec_borrow_in(m, queries)?, result_desc, raw_bytes))
}

fn copy_plan(m: Mcx<'static>, stmts: &[PlannedStmt<'static>]) -> PgResult<&'static [PlannedStmt<'static>]> {
    let mut copied: PgVec<'static, PlannedStmt<'static>> = PgVec::new_in(m);
    copied.try_reserve_exact(stmts.len()).map_err(|_| m.oom(stmts.len()))?;
    for s in stmts {
        copied.push(copyfuncs::copy_planned_stmt(m, s)?);
    }
    mcx::vec_borrow_in(m, copied)
}

fn new_source_part(p: &Picked, word: u32, reads: Option<Deps>) -> PgResult<(SourcePart, [usize; 2])> {
    let mut locks = Vec::new();
    for q in p.queries {
        visit_query_locks(q, &mut |rte| {
            locks.push((rte.relid, rte.rellockmode));
            Ok(())
        })?;
    }
    let (root, (raw, queries, result_desc, raw_bytes), used) = fitted_root(|m| copy_source_trees(m, p))?;
    let bytes = root.allocated()
        + SendRoot::HEADER_BYTES as usize
        + core::mem::size_of::<SourcePart>()
        + core::mem::size_of::<Costs>()
        + core::mem::size_of::<Head>()
        + p.sql.len()
        + core::mem::size_of_val(p.param_types)
        + core::mem::size_of_val(p.relation_oids)
        + core::mem::size_of_val(p.inval_items)
        + core::mem::size_of_val(&locks[..])
        + reads.as_ref().map_or(0, |r| r.heap_bytes() as usize);
    let part = SourcePart {
        head: Arc::new(Head { sql: p.sql.into(), param_types: p.param_types.into(), reads }),
        word,
        command_tag: p.command_tag,
        cursor_options: p.cursor_options,
        fixed_result: p.fixed_result,
        requires_snapshot: p.requires_snapshot,
        is_xact_exit_stmt: p.is_xact_exit_stmt,
        relation_oids: p.relation_oids.into(),
        inval_items: p.inval_items.into(),
        locks: locks.into_boxed_slice(),
        query_bytes: used.saturating_sub(raw_bytes),
        bytes,
        used: AtomicBool::new(false),
        choice: Choice::new(),
        raw,
        queries,
        result_desc,
        root: Some(root),
    };
    Ok((part, [raw_bytes, used.saturating_sub(raw_bytes)]))
}

// The source and the plan in its slot as an entry, if they may be published.
// Without a plan: the source alone, for a statement that has no entry yet.
fn snapshot(
    store: &Store,
    h: CachedPlanSourceHandle,
    cplan: Option<CachedPlanHandle>,
    probe: &SharedProbe,
    declared: &[Oid],
    // A function body statement, with its owner's word about the source.
    function: Option<u32>,
) -> Result<Entry, SharedEvent> {
    if let Some(why) = closed() {
        return Err(why);
    }
    if function.is_some() && has_xid() {
        return Err(SharedEvent::Transaction);
    }
    // Everything the entry will own is allocated on the cache's account.
    let _home = home().enter();
    let (user, sec_context) = miscinit::GetUserIdAndSecContext();
    if user != probe.env.user || sec_context != probe.env.sec_context
        || init_small::globals::MyDatabaseId() != probe.env.database
        || guc::store::plan_settings_fingerprint() != probe.env.settings
        || catalog_namespace::my_temp_namespace() != InvalidOid
    {
        return Err(SharedEvent::Environment);
    }
    let mut picked = pick(h, cplan, probe, function.is_some())?;
    // A function's statement is declared with its resolved argument types.
    let declared = if function.is_some() { picked.param_types } else { declared };
    let hash = group_hash(&probe.env, picked.sql, declared);
    if store.holds(hash, &probe.env, picked.sql, declared, &picked.binding) {
        return Err(SharedEvent::Duplicate);
    }
    if function.is_some() && picked.queries.iter().any(|q| body_reads_session(picked.raw, q)) {
        return Err(SharedEvent::Ineligible);
    }
    let inlined = core::mem::take(&mut picked.inlined_types);
    let mut relations = row_type_relations(picked.queries, inlined).map_err(|_| SharedEvent::CopyFailed)?;
    relations.extend_from_slice(picked.relation_oids);
    relations.append(&mut picked.copied_relations);
    // No catalog access and no lock from here on: the views checked below
    // are the ones the copies are made under.
    let published = store.source_for(hash, &probe.env, picked.sql, declared);
    if published.is_some() && cplan.is_none() {
        return Err(SharedEvent::Duplicate);
    }
    let (analysis, planning) = picked.reads.take().map_or((None, None), |(a, p)| (Some(a), p));
    let by_row = published.as_ref().map_or(analysis.is_some(), |part| part.head.reads.is_some())
        && (cplan.is_none() || planning.is_some());
    let domains = dependencies(&relations, picked.stmts, by_row);
    let mut deps = Vec::with_capacity(domains.len());
    for domain in domains {
        let view = l2cache::view_gen(domain);
        if view != l2cache::current_gen(domain) {
            return Err(SharedEvent::Stale);
        }
        deps.push((domain, view));
    }
    if l2cache::view_moves() != probe.moves {
        return Err(SharedEvent::Moved);
    }
    // A view can be ahead of what this backend has processed: the statement may then be of an older row than it says.
    if !l2cache::settled() {
        return Err(SharedEvent::Stale);
    }

    let mut split = [0usize; 4];
    let source = match published {
        // Another binding of this statement is published: hold its source part.
        Some(source) => source,
        None => {
            let (part, [raw, query]) = new_source_part(&picked, function.unwrap_or(0), analysis).map_err(|_| SharedEvent::CopyFailed)?;
            (split[0], split[1], split[3]) = (raw, query, part.bytes.saturating_sub(raw + query));
            Arc::new(part)
        }
    };
    let (root, stmts, plan_bytes) = match cplan {
        Some(_) => {
            let (root, stmts, used) =
                fitted_root(|m| copy_plan(m, picked.stmts)).map_err(|_| SharedEvent::CopyFailed)?;
            (Some(root), stmts, used)
        }
        None => (None, &[][..], 0),
    };
    let bytes = root.as_ref().map_or(0, |root| root.allocated() + SendRoot::HEADER_BYTES as usize)
        + picked.binding.len()
        + core::mem::size_of::<Entry>()
        + core::mem::size_of_val(&deps[..])
        + core::mem::size_of_val(declared)
        + planning.as_ref().map_or(0, |r| r.heap_bytes() as usize);
    split[2] = plan_bytes;
    split[3] += bytes.saturating_sub(plan_bytes);
    note_bytes(split);
    Ok(Entry {
        hash,
        env: probe.env.clone(),
        declared: declared.into(),
        binding: picked.binding.into_boxed_slice(),
        source,
        unnest_mode: picked.unnest_mode,
        plan_bytes,
        deps: deps.into_boxed_slice(),
        by_row,
        reads: planning,
        stood: AtomicU64::new(0),
        bytes,
        last_use: AtomicU64::new(0),
        adopted: AtomicBool::new(false),
        stmts,
        notes: PlanNotes::default(),
        outlived: AtomicUsize::new(0),
        root,
    })
}

/// The database is dropped: its statements go.
pub fn ForgetSharedDatabase(db: Oid) {
    if let Some(store) = store() {
        store.forget_database(db);
    }
}

/// Publish a saved source with the bound plan `cplan` in its slot. `probe`
/// was taken before the source's parse analysis began, `declared` are the
/// Parse message's parameter types. The caller has checked the transaction
/// (no XID) and the statement's kind. Both handles may be stale.
pub fn ShareCachedPlan(
    h: CachedPlanSourceHandle,
    cplan: CachedPlanHandle,
    probe: &SharedProbe,
    declared: &[Oid],
) -> bool {
    let Some(store) = store() else {
        note(SharedEvent::Off);
        return false;
    };
    let outcome = match snapshot(store, h, Some(cplan), probe, declared, None) {
        Ok(entry) => store.insert_read(h, entry),
        Err(why) => why,
    };
    note(outcome);
    outcome == SharedEvent::Published
}

/// Publish a saved source without a plan, for a statement that has no entry:
/// another backend then copies it instead of parsing and analyzing, whatever
/// its arguments, and plans for itself. `probe` and `declared` as for
/// `ShareCachedPlan`, and the caller has made the same checks.
/// `SourcePublished`, or why not: `Duplicate` when the statement has an entry.
pub fn ShareCachedSource(h: CachedPlanSourceHandle, probe: &SharedProbe, declared: &[Oid]) -> SharedEvent {
    let Some(store) = store() else {
        note(SharedEvent::Off);
        return SharedEvent::Off;
    };
    let outcome = match snapshot(store, h, None, probe, declared, None) {
        Ok(entry) => store.insert_read(h, entry),
        Err(why) => why,
    };
    let outcome = if outcome == SharedEvent::Published { SharedEvent::SourcePublished } else { outcome };
    note(outcome);
    outcome
}

/// Whether `cplan` is the plan in the source's slot, and if so whether it is
/// bound to arguments. Both handles may be stale.
pub fn CachedPlanSlotBound(h: CachedPlanSourceHandle, cplan: CachedPlanHandle) -> Option<bool> {
    with_cache(|pc| {
        let src = source_opt(pc, h)?;
        (!src.dead && src.gplan == Some(cplan)).then(|| src.binding.is_some())
    })
}

/// The plan without arguments in the source's slot, if the source has run one.
pub fn CachedPlanSlotGeneric(h: CachedPlanSourceHandle) -> Option<CachedPlanHandle> {
    with_cache(|pc| {
        let src = source_opt(pc, h)?;
        src.gplan.filter(|_| !src.dead && src.is_valid && src.binding.is_none() && src.num_generic_plans > 0)
    })
}

/// Publish one statement of an SQL function's body with the plan `cplan` in
/// its source's slot: the plan bound to its arguments, or the plan built
/// without them. `probe` is the `SharedFunctionProbe` taken before the
/// source's parse analysis began, `word` comes back from `SharedStatement::word`.
/// `FunctionPublished`, or why not: `Duplicate` for a plan that is published.
pub fn ShareFunctionPlan(
    h: CachedPlanSourceHandle,
    cplan: CachedPlanHandle,
    probe: &SharedProbe,
    word: u32,
) -> SharedEvent {
    let Some(store) = store() else {
        note(SharedEvent::Off);
        return SharedEvent::Off;
    };
    let outcome = match snapshot(store, h, Some(cplan), probe, &[], Some(word)) {
        Ok(entry) => store.insert_function(h, entry),
        Err(why) => why,
    };
    let outcome = if outcome == SharedEvent::Published { SharedEvent::FunctionPublished } else { outcome };
    note(outcome);
    outcome
}

/// `ShareFunctionPlan` for a statement that ran a plan of its own arguments
/// which no key names: the analysis alone, once per statement.
/// `SourcePublished`, or why not: `Duplicate` when the statement has an entry.
pub fn ShareFunctionSource(h: CachedPlanSourceHandle, probe: &SharedProbe, word: u32) -> SharedEvent {
    let Some(store) = store() else {
        note(SharedEvent::Off);
        return SharedEvent::Off;
    };
    let outcome = match snapshot(store, h, None, probe, &[], Some(word)) {
        Ok(entry) => store.insert_function(h, entry),
        Err(why) => why,
    };
    let outcome = if outcome == SharedEvent::Published { SharedEvent::SourcePublished } else { outcome };
    note(outcome);
    outcome
}

/// The source is one statement of the function body `probe` names: when it
/// needs a plan, it may copy the published one instead of building it, and
/// when it must be analyzed anew, the published analysis (`readopt`). `word`
/// as for `ShareFunctionPlan`.
pub fn LinkSharedFunction(h: CachedPlanSourceHandle, probe: &SharedProbe, word: u32) {
    link(h, probe, word, true);
}

/// `LinkSharedFunction` for a source whose scope holds what may change between
/// two analyses (the types of PL/pgSQL records): only its owner can say
/// whether the published analysis is still the one it needs.
pub fn LinkSharedExpression(h: CachedPlanSourceHandle, probe: &SharedProbe) {
    link(h, probe, 0, false);
}

fn link(h: CachedPlanSourceHandle, probe: &SharedProbe, word: u32, readopts: bool) {
    debug_assert!(probe.env.of_function());
    let link = Box::new(probe.env.clone());
    drop(with_source(h, |src| {
        src.share_word = word;
        src.share_readopts = readopts;
        src.share.replace(link)
    }));
}

/// The source was analyzed anew under other variables than its link names: it
/// is this backend's own from here on.
pub fn UnlinkSharedFunction(h: CachedPlanSourceHandle) {
    drop(with_source(h, |src| (src.share.take(), src.choice.take())));
}

// A new Parse must re-evaluate input functions such as 'now'::timestamp
// or 'name'::regclass. Only admit constants with context-free input.
struct SessionLiteral {
    // A statement of a function body: an untyped literal stays what it is.
    body: bool,
    // No literal of the statement reads the clock: the input of a date or a
    // timestamp then reads only settings, which the statement's key holds.
    clock_free: bool,
}

impl<'a> nodes_core::NodeWalker<'a> for SessionLiteral {
    fn visit(&mut self, node: types_nodes::Node<'a>) -> PgResult<bool> {
        use types_core::catalog::{TEXTARRAYOID, UNKNOWNOID};
        use types_core::{
            BOOLOID, BPCHAROID, BYTEAOID, CHAROID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID,
            INTERVALOID, JSONBOID, JSONOID, NUMERICOID, OIDOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID,
            VARCHAROID,
        };
        if let Some(q) = node.as_query() {
            return self.visit_query_ref(q);
        }
        if let Some(c) = node.as_const() {
            let fixed = match c.consttype {
                BOOLOID | BYTEAOID | CHAROID | INT2OID | INT4OID | INT8OID | OIDOID | FLOAT4OID | FLOAT8OID
                | NUMERICOID | TEXTOID | BPCHAROID | VARCHAROID | JSONOID | JSONBOID | UUIDOID | INTERVALOID => true,
                // An array's input is its elements' input.
                UNKNOWNOID | TEXTARRAYOID => self.body,
                // Not a time of day: its zone is found with today's date.
                DATEOID | TIMESTAMPOID | TIMESTAMPTZOID => self.body && self.clock_free,
                _ => self.body && !c.constisnull && is_empty_array(c)?,
            };
            return Ok(!c.constisnull && !fixed);
        }
        nodes_core::expression_tree_walker(node, self)
    }

    fn visit_query_ref(&mut self, q: &'a Query<'a>) -> PgResult<bool> {
        nodes_core::query_tree_walker(q, self, 0)
    }
}

// '{}' of any array type: its input called no element's input.
fn is_empty_array(c: &types_nodes::primnodes::Const) -> PgResult<bool> {
    let ptr = c.constvalue.as_usize() as *const u8;
    if c.constbyval || c.constlen != -1 || ptr.is_null() || !cfg!(target_endian = "little") {
        return Ok(false);
    }
    // SAFETY: a non-null varlena constant of a live tree; only an ordinary 4B-U image is read past its first byte.
    let empty = unsafe {
        *ptr & 3 == 0 && matches!(datum::VarlenaRef::from_ptr(ptr).as_bytes(), image if image.len() == 16 && image[4..8] == [0; 4])
    };
    Ok(empty && lsyscache::typ::get_element_type(c.consttype)? != InvalidOid)
}

/// The query holds a constant whose input may read the session.
pub fn QueryHasSessionLiteral<'a>(q: &'a Query<'a>) -> PgResult<bool> {
    nodes_core::query_tree_walker(q, &mut SessionLiteral { body: false, clock_free: false }, 0)
}

// The words a date or a timestamp literal reads the clock with (datetime.c's
// DTK_NOW, DTK_TODAY, DTK_TOMORROW and DTK_YESTERDAY), in any string literal
// of the raw statement. Every typed constant of an analyzed statement that is
// not its views' comes from one of those literals.
struct ClockLiteral;

fn clock_word(literal: &str) -> bool {
    let lower = literal.to_ascii_lowercase();
    ["now", "today", "tomorrow", "yesterday"].iter().any(|word| lower.contains(word))
}

impl<'a> nodes_core::NodeWalker<'a> for ClockLiteral {
    fn visit(&mut self, node: types_nodes::Node<'a>) -> PgResult<bool> {
        if let Some(c) = node.as_a_const() {
            return Ok(matches!(&c.val, Some(types_nodes::rawnodes::ValUnion::String(s)) if clock_word(s.sval)));
        }
        nodes_core::raw_expression_tree_walker(node, self)
    }
}

// True also for a statement the walk does not know all of.
fn names_the_clock(raw: &RawStmt<'_>) -> bool {
    raw.stmt.is_some_and(|stmt| !matches!(nodes_core::NodeWalker::visit(&mut ClockLiteral, stmt), Ok(false)))
}

// The body rule for one analyzed query of a statement with this raw tree. The
// raw tree is walked only for a query that holds a date or a timestamp.
fn body_reads_session(raw: &RawStmt<'_>, q: &Query<'_>) -> bool {
    // SAFETY: the walk only reads the query, during this call.
    let q: &Query<'_> = unsafe { core::mem::transmute(q) };
    let walk = |clock_free| {
        !matches!(nodes_core::query_tree_walker(q, &mut SessionLiteral { body: true, clock_free }, 0), Ok(false))
    };
    walk(false) && (names_the_clock(raw) || walk(true))
}

// What the plan being built took from the function bodies inlined into it.
pub(super) struct Inlined {
    // A constant that reads the session.
    pub(super) literal: bool,
    pub(super) types: Vec<Oid>,
    // From a user-made function the planner ran, inlined body or not. Kept by
    // `fmgr_core` meanwhile.
    pub(super) folded: bool,
}

thread_local! {
    static INLINED: core::cell::RefCell<Inlined> =
        const { core::cell::RefCell::new(Inlined { literal: false, types: Vec::new(), folded: false }) };
}

fn literal_noted() -> bool {
    INLINED.with(|i| i.borrow().literal)
}

/// The planner parsed and analyzed the body of an SQL function to put it into
/// the plan it is building: its literals become constants of that plan, which
/// no check of the statement's own query sees. A plan with a constant whose
/// input may read the session is this backend's alone.
pub fn NoteInlinedFunctionBody(raw: &RawStmt<'_>, q: &Query<'_>) {
    NoteInlinedSessionLiteral(InlinedBodyReadsSession(raw, q));
}

/// `NoteInlinedFunctionBody` in two steps, for an inliner that analyzes a body
/// before it knows whether the body goes into the plan at all: whether the
/// analyzed body holds such a literal (false when one is already noted) ...
pub fn InlinedBodyReadsSession(raw: &RawStmt<'_>, q: &Query<'_>) -> bool {
    !literal_noted() && body_reads_session(raw, q)
}

/// ... and, once the body went into the plan, that verdict.
pub fn NoteInlinedSessionLiteral(reads: bool) {
    if reads {
        INLINED.with(|i| i.borrow_mut().literal = true);
    }
}

/// This body of an SQL function went into the plan being built: whoever copies the plan depends on the types of its
/// expressions, which simplification may leave no trace of (`(row(1, 2)::t).a`).
pub fn NoteInlinedRowTypes(q: &Query<'_>) -> PgResult<()> {
    // SAFETY: the walk only reads the query, during this call.
    let q: &Query<'_> = unsafe { core::mem::transmute(q) };
    let mut types = RowTypes(INLINED.with(|i| core::mem::take(&mut i.borrow_mut().types)));
    let walked = nodes_core::query_tree_walker(q, &mut types, 0);
    INLINED.with(|i| i.borrow_mut().types = types.0);
    walked.map(|_| ())
}

// Around one plan's planning: a function run by the planner plans its own
// statements in between.
pub(super) fn begin_plan() -> Inlined {
    swap_plan(Inlined { literal: false, types: Vec::new(), folded: false })
}

pub(super) fn end_plan(outer: Inlined) -> Inlined {
    let own = swap_plan(outer);
    if own.folded {
        note(SharedEvent::UserFold);
    }
    own
}

fn swap_plan(next: Inlined) -> Inlined {
    let folded = fmgr_core::replace_user_fold(next.folded);
    Inlined { folded, ..INLINED.with(|i| i.replace(next)) }
}

/// Read the source's query list without keeping any of it: a source that
/// still reads a published entry's list does not copy it for this.
pub fn WithCachedPlanQueryList<R>(
    h: CachedPlanSourceHandle,
    f: impl FnOnce(&'static [Query<'static>]) -> R,
) -> R {
    // The reference keeps the entry's trees while `f` runs.
    let (queries, held) = with_source(h, |src| (peek(src), src.lazy.clone()));
    let out = f(queries);
    drop(held);
    out
}

/// The published statements of this text and these declared types that this
/// backend may copy now: its view of every dependency is the recorded one.
pub fn SharedStatementCandidates(
    probe: &SharedProbe,
    sql: &str,
    declared: &[Oid],
) -> Vec<SharedStatement> {
    let Some(store) = store() else { return Vec::new() };
    let found = store.candidates(&probe.env, sql, declared);
    if found.is_empty() {
        note(SharedEvent::Miss);
    }
    found
}

// What goes with one analysis beside its trees: the entry's own while the
// source is lazy, the source's in its query arena after.
struct Lists {
    planner_locks: &'static [(Oid, i32)],
    relation_oids: &'static [Oid],
    inval_items: &'static [(i32, u32)],
}

impl Lists {
    // For a source that holds `shared` in `lazy` while it holds these:
    // `materialize` and `readopt` replace both together, and nothing reads
    // them past the source.
    fn of(shared: &SharedStatement) -> Lists {
        // SAFETY: the boxes live in the entry's source part, never replaced,
        // which the source's reference keeps.
        let part: &'static SourcePart = unsafe { &*Arc::as_ptr(&shared.0.source) };
        Lists { planner_locks: &part.locks, relation_oids: &part.relation_oids, inval_items: &part.inval_items }
    }
}

struct OwnLists {
    queries: &'static [Query<'static>],
    lists: Lists,
}

fn copy_lists(e: &Entry, m: Mcx<'static>) -> PgResult<OwnLists> {
    let mut queries: PgVec<'static, Query<'static>> = PgVec::new_in(m);
    queries.try_reserve_exact(e.source.queries.len()).map_err(|_| m.oom(e.source.queries.len()))?;
    for q in e.source.queries {
        queries.push(copyfuncs::copy_query(m, q)?);
    }
    Ok(OwnLists {
        queries: mcx::vec_borrow_in(m, queries)?,
        lists: Lists {
            planner_locks: mcx::slice_borrow_in(m, &e.source.locks)?,
            relation_oids: mcx::slice_borrow_in(m, &e.source.relation_oids)?,
            inval_items: mcx::slice_borrow_in(m, &e.source.inval_items)?,
        },
    })
}

// This backend's own matcher: its generation is thread-local. None when the
// path it names is not the one the entry was analyzed under.
fn matcher_of(e: &Entry) -> PgResult<Option<SearchPathMatcher<'static>>> {
    let search_path = catalog_namespace::GetSearchPathMatcher(lazy_mcx())?;
    if search_path.addTemp || search_path.addCatalog != e.env.add_catalog
        || search_path.schemas[..] != e.env.schemas[..]
    {
        return Ok(None);
    }
    Ok(Some(search_path))
}

// The invalidation callbacks walk the saved list only.
fn watch(h: CachedPlanSourceHandle) {
    with_cache(|pc| {
        let pos = pc.saved_plan_list.len();
        let src = source_mut(pc, h);
        src.is_saved = true;
        src.saved_pos = pos;
        pc.saved_plan_list.push(h);
    });
}

fn unwatch(h: CachedPlanSourceHandle) {
    with_cache(|pc| {
        let src = source_mut(pc, h);
        src.is_saved = false;
        let pos = src.saved_pos;
        pc.saved_plan_list.swap_remove(pos);
        if let Some(&moved) = pc.saved_plan_list.get(pos) {
            source_mut(pc, moved).saved_pos = pos;
        }
    });
}

// What parse analysis would have left behind: the relations locked for the
// transaction, and every invalidation those locks delivered processed.
fn verify(h: CachedPlanSourceHandle, moves: u64) -> PgResult<bool> {
    watch(h);
    let locked = lock_adopted(h);
    let valid = with_source(h, |src| src.is_valid);
    unwatch(h);
    Ok(locked? && valid && l2cache::view_moves() == moves)
}

fn lock_adopted(h: CachedPlanSourceHandle) -> PgResult<bool> {
    let mut snapshot_set = false;
    if !snapmgr::ActiveSnapshotSet() {
        let snap: snapmgr::Snapshot = snapmgr::GetTransactionSnapshot()?;
        snapmgr::PushActiveSnapshot(&snap)?;
        snapshot_set = true;
    }
    let locked = TryLockCachedQuery(h);
    if snapshot_set {
        snapmgr::PopActiveSnapshot()?;
    }
    locked
}

/// An invalid source of a function body's statement (DISCARD ALL, a changed
/// catalog, another search path) takes the published analysis of that
/// statement, if there is one this backend's view and environment allow, in
/// place of analyzing it anew: what the function's first call on a new
/// connection does. A statement with a literal that reads the session is
/// never published (`body_reads_session`), so it is always analyzed. False
/// leaves the source invalid.
pub(super) fn readopt(h: CachedPlanSourceHandle) -> PgResult<bool> {
    let linked = with_source(h, |src| {
        let env = src.share.as_deref()?;
        (src.share_readopts && src.is_saved && !src.dead && !src.is_oneshot && !src.fixed_result).then(|| {
            (env.scope.clone(), src.query_string, src.param_types, src.cursor_options, src.share_word, src.result_desc.clone())
        })
    });
    let Some((scope, sql, declared, cursor_options, word, old_desc)) = linked else { return Ok(false) };
    let scratch = leak_ctx("SharedStatement probe");
    let fits = (|| -> PgResult<Option<(SharedProbe, SharedStatement)>> {
        let Some(probe) = SharedFunctionProbe(ctx_mcx(scratch), &scope)? else { return Ok(None) };
        let Some(first) = SharedStatementCandidates(&probe, sql, declared).into_iter().next() else { return Ok(None) };
        let e: &Entry = &first.0;
        // The row the owner built its result from: a change is for the usual reanalysis to judge.
        let desc = plan_cache_compute_result_desc(ctx_mcx(scratch), e.source.queries)?;
        let same_row = match (&old_desc, &desc) {
            (None, None) => true,
            (Some(o), Some(n)) => tupdesc::equalRowTypes(o, n),
            _ => false,
        };
        Ok((same_row && e.source.word == word && e.source.cursor_options == cursor_options).then_some((probe, first)))
    })();
    reclaim_ctx(scratch);
    let Some((probe, first)) = fits? else { return Ok(false) };
    let e: &Entry = &first.0;

    let Some(search_path) = matcher_of(e)? else { return Ok(false) };
    ReleaseGenericPlan(h);
    let (old_ctx, old_lazy) = with_source(h, |src| {
        let mut old_ctx = core::mem::replace(&mut src.query_ctx, core::ptr::null_mut());
        // Dropped before its arena is.
        src.search_path = Some(search_path);
        src.rewrites += 1;
        src.query_list = &[];
        let lists = Lists::of(&first);
        src.planner_locks = Some(lists.planner_locks);
        src.relation_oids = lists.relation_oids;
        src.inval_items = lists.inval_items;
        src.depends_on_rls = false;
        src.rewrite_role_id = miscinit::GetUserId();
        src.rewrite_row_security = guc_tables::backing::row_security();
        src.share = Some(Box::new(probe.env.clone()));
        src.choice = Some(e.source.choice.clone());
        src.untold = (0, 0.0);
        src.is_valid = true;
        if !old_ctx.is_null() && src.live_plans > 0 {
            src.pending_query_ctxs.push((src.generation, core::mem::replace(&mut old_ctx, core::ptr::null_mut())));
        }
        (old_ctx, src.lazy.replace(first.clone()))
    });
    drop(old_lazy);
    reclaim_ctx(old_ctx);
    let locked = lock_adopted(h);
    if matches!(locked, Ok(true)) && l2cache::view_moves() == probe.moves {
        e.adopted.store(true, Ordering::Relaxed);
        note(SharedEvent::FunctionSourceHit);
        note_lazy(0);
        return Ok(true);
    }
    invalidate_source(h);
    note(SharedEvent::Lost);
    locked.map(|_| false)
}

// Sessions keep more of what the store let go than the store may hold (a
// change of the catalog under many idle connections): this one stops adding.
fn past_outlived() -> bool {
    let kept = OUTLIVED.load(Ordering::Relaxed);
    kept != 0 && store().is_some_and(|s| kept > s.budget)
}

// `h` and the session's sources whose entries are of no more use take what
// they need of them, and let them go.
#[cold]
fn own_sources(h: CachedPlanSourceHandle) -> PgResult<()> {
    let stale = with_cache(|pc| {
        let saved = pc.saved_plan_list.clone();
        saved.into_iter().filter(|&s| {
            source_opt(pc, s).is_some_and(|src| !src.is_valid && src.lazy.is_some())
        }).collect::<Vec<_>>()
    });
    for s in stale {
        materialize(s)?;
    }
    materialize(h)
}

/// Build in this backend the complete, valid, unsaved source that Parse
/// would have built for the statement (CreateCachedPlan + CompleteCachedPlan)
/// without parsing or analyzing it. `moves` is the probe's view count from
/// before the lookup. None when the entry no longer holds for this backend:
/// the caller parses as usual.
pub fn AdoptCachedPlan(
    shared: &SharedStatement,
    moves: u64,
) -> PgResult<Option<CachedPlanSourceHandle>> {
    let e: &Entry = &shared.0;
    if closed().is_some() || !matches!(e.standing(), Standing::Current) {
        note(SharedEvent::View);
        return Ok(None);
    }
    rearm_after_exit_teardown();
    let Some(search_path) = matcher_of(e)? else {
        note(SharedEvent::Environment);
        return Ok(None);
    };
    let result_desc = match e.source.result_desc {
        Some(desc) => Some(Rc::new(tupdesc::CreateTupleDescCopy(lazy_mcx(), desc)?)),
        None => None,
    };
    // The entry's own text, types and lists: the source has no arena until it
    // needs trees of its own (`materialize`).
    let head = HeadPin::of(e);
    let lists = Lists::of(shared);
    let h = register_source(CachedPlanSource {
        rung: None,
        handle_gen: 0,
        query_string: head.sql(),
        commandTag: e.source.command_tag,
        param_types: head.param_types(),
        cursor_options: e.source.cursor_options,
        fixed_result: e.source.fixed_result,
        requires_reval: true,
        requires_snapshot: e.source.requires_snapshot,
        is_xact_exit_stmt: e.source.is_xact_exit_stmt,
        raw_parse_tree: None,
        analyzed_parse_tree: None,
        reanalyze: None,
        post_rewrite: None,
        query_list: &[],
        planner_locks: Some(lists.planner_locks),
        relation_oids: lists.relation_oids,
        inval_items: lists.inval_items,
        search_path: Some(search_path),
        result_desc,
        gplan: None,
        binding: None,
        depends_on_rls: false,
        reparsed: false,
        rewrite_role_id: miscinit::GetUserId(),
        rewrite_row_security: guc_tables::backing::row_security(),
        is_complete: true,
        is_saved: false,
        is_valid: true,
        is_oneshot: false,
        dead: false,
        sized_query_ctx: true,
        lazy: Some(shared.clone()),
        head: Some(head),
        left_entry: false,
        records: !e.env.of_function(),
        reads: None,
        share: None,
        share_word: 0,
        share_readopts: false,
        own_constant: false,
        lookup_refused: false,
        choice: e.env.of_function().then(|| e.source.choice.clone()),
        untold: (0, 0.0),
        rewrites: 0,
        generation: 0,
        live_plans: 0,
        saved_pos: 0,
        generic_cost: -1.0,
        total_custom_cost: 0.0,
        num_generic_plans: 0,
        generic_refusals: 0,
        num_custom_plans: 0,
        source_ctx: core::ptr::null_mut(),
        query_ctx: core::ptr::null_mut(),
        pending_query_ctxs: Vec::new(),
    });
    match verify(h, moves) {
        Ok(true) => {
            e.adopted.store(true, Ordering::Relaxed);
            if past_outlived() {
                own_sources(h).inspect_err(|_| DropCachedPlan(h))?;
            }
            note(if e.env.of_function() { SharedEvent::FunctionSourceHit } else { SharedEvent::SourceHit });
            note_lazy(0);
            Ok(Some(h))
        }
        Ok(false) => {
            DropCachedPlan(h);
            note(SharedEvent::Lost);
            Ok(None)
        }
        Err(err) => {
            DropCachedPlan(h);
            Err(err)
        }
    }
}

/// Put the plan of the candidate bound to exactly these arguments into the
/// source's slot, as GetBoundPlan would after planning. The caller then calls
/// GetBoundPlan, which revalidates the source, checks the plan and takes its
/// locks as for any plan it finds there. False when nothing was installed.
pub fn AdoptBoundPlan(
    h: CachedPlanSourceHandle,
    candidates: &[SharedStatement],
    params: ParamListHandle,
) -> PgResult<bool> {
    if candidates.is_empty() || closed().is_some() {
        return Ok(false);
    }
    let Some(key) = unnamed::binding(params) else { return Ok(false) };
    let Some(found) = candidates.iter().find(|c| *c.0.binding == key[..]) else {
        note(SharedEvent::Binding);
        return Ok(false);
    };
    let e: &Entry = &found.0;
    // A named statement can be bound long after its Parse: the plan holds
    // only under the environment its entry was built in.
    let (user, sec_context) = miscinit::GetUserIdAndSecContext();
    if user != e.env.user || sec_context != e.env.sec_context
        || init_small::globals::MyDatabaseId() != e.env.database
        || guc::store::plan_settings_fingerprint() != e.env.settings
        || catalog_namespace::my_temp_namespace() != InvalidOid
    {
        note(SharedEvent::Environment);
        return Ok(false);
    }
    let active_path = catalog_namespace::ActiveSearchPathGeneration()?;
    let fits = with_source(h, |src| {
        src.is_saved && src.is_valid && !src.dead && !src.is_oneshot && src.gplan.is_none()
            && src.binding.is_none() && !src.depends_on_rls && src.pending_query_ctxs.is_empty()
            && (core::ptr::eq(src.query_string, e.sql()) || *src.query_string == *e.sql())
            && *src.param_types == *e.source.head.param_types
            && src.cursor_options == e.source.cursor_options && src.rewrite_role_id == user
            && src.search_path.as_ref().is_some_and(|m| {
                m.generation == active_path && !m.addTemp && m.addCatalog == e.env.add_catalog
                    && m.schemas[..] == e.env.schemas[..]
            })
    });
    if !fits || e.unnest_mode != guc_tables::backing::pgrust_gravity_unnest() {
        note(SharedEvent::Ineligible);
        return Ok(false);
    }
    if !matches!(e.standing(), Standing::Current) {
        note(SharedEvent::View);
        return Ok(false);
    }
    // Nothing below reads a catalog or takes a lock, so the views checked
    // above still stand when the plan enters the source's slot.
    let stmt_list = e.stmts;
    let plan = register_plan(h, found.clone(), stmt_list);
    with_cache(|pc| {
        let cost = cached_plan_cost(stmt_list, true);
        let p = plan_mut(pc, plan);
        // The source's pin. GetBoundPlan adds the portal's.
        p.refcount = 1;
        p.is_saved = true;
        let src = source_mut(pc, h);
        src.total_custom_cost += cost;
        src.num_custom_plans += 1;
        src.binding = Some(key);
        src.gplan = Some(plan);
    });
    e.adopted.store(true, Ordering::Relaxed);
    note(SharedEvent::PlanHit);
    Ok(true)
}

// The entry's plan as BuildCachedPlan leaves a plan it built: a new generation
// of the source, unreferenced and not in its slot. Its tree is the entry's,
// read in place: nothing writes a plan tree after planning (the executor keeps
// its state apart, the lock targets go to a context of the plan's own), and the
// plan pins the entry, so an eviction frees nothing this backend still reads.
fn register_plan(
    h: CachedPlanSourceHandle,
    pin: SharedStatement,
    stmt_list: &'static [PlannedStmt<'static>],
) -> CachedPlanHandle {
    let plan_role_id = miscinit::GetUserId();
    let unnest_mode = pin.0.unnest_mode;
    with_cache(|pc| {
        pc.handle_gen = pc.handle_gen.wrapping_add(1);
        let handle_gen = pc.handle_gen;
        let src = source_mut(pc, h);
        src.generation += 1;
        src.live_plans += 1;
        let plan = CachedPlan {
            rewrites: src.rewrites,
            handle_gen,
            source: h,
            admitting_for: None,
            function_lookup: false,
            settings: guc::store::plan_settings_fingerprint(),
            own_constant: false,
            // The entry's relations are read off the entry (`pick`).
            inlined_types: Vec::new(),
            withheld: false,
            stmt_list,
            executor_locks: None,
            plan_role_id,
            depends_on_role: false,
            unnest_mode,
            saved_xmin: InvalidTransactionId,
            refcount: 0,
            generation: src.generation,
            is_saved: false,
            is_valid: true,
            reads: None,
            start_checked: None,
            plan_ctx: core::ptr::null_mut(),
            shared: Some(pin),
        };
        let idx = match pc.plan_free.pop() {
            Some(i) => {
                pc.plans[i as usize] = Some(plan);
                i
            }
            None => {
                pc.plans.push(Some(plan));
                (pc.plans.len() - 1) as u32
            }
        };
        CachedPlanHandle(encode(idx, handle_gen))
    })
}

/// The plan `BuildCachedPlan` would build for the source, copied from the
/// entry another backend published for the same statement of the same
/// function body: the plan bound to the arguments of `key`
/// (`unnamed::binding`), or with no key the plan without arguments. As a built
/// plan it is unreferenced and in no slot; its relations are locked as the
/// planner and the executor's lock pass would leave them. None: the caller
/// builds the plan.
pub(super) fn published_plan(
    h: CachedPlanSourceHandle,
    key: Option<&[u8]>,
) -> PgResult<Option<CachedPlanHandle>> {
    let key = key.unwrap_or(&GENERIC);
    if with_source(h, |src| src.share.is_none()) || closed().is_some() || has_xid() {
        return Ok(None);
    }
    let Some(store) = store() else { return Ok(None) };
    if catalog_namespace::my_temp_namespace() != InvalidOid {
        return Ok(None);
    }
    let (user, sec_context) = miscinit::GetUserIdAndSecContext();
    let database = init_small::globals::MyDatabaseId();
    let settings = guc::store::plan_settings_fingerprint();
    let active_path = catalog_namespace::ActiveSearchPathGeneration()?;
    // The statement the source was linked as, while everything it was
    // analyzed under is still this backend's environment.
    let statement = with_source(h, |src| {
        let env = src.share.as_deref()?;
        let fits = src.is_saved && src.is_valid && !src.dead && !src.is_oneshot && !src.depends_on_rls
            && src.pending_query_ctxs.is_empty() && src.rewrite_role_id == user
            && env.user == user && env.sec_context == sec_context && env.database == database
            && env.settings == settings
            && src.search_path.as_ref().is_some_and(|m| {
                m.generation == active_path && !m.addTemp && m.addCatalog == env.add_catalog
                    && m.schemas[..] == env.schemas[..]
            });
        fits.then(|| (env.clone(), src.query_string, src.param_types, src.cursor_options))
    });
    let Some((env, sql, declared, cursor_options)) = statement else { return Ok(None) };
    let found = store.candidates(&env, sql, declared);
    let Some(pin) = found.iter().find(|c| *c.0.binding == *key) else { return Ok(None) };
    let e: &Entry = &pin.0;
    if e.unnest_mode != guc_tables::backing::pgrust_gravity_unnest()
        || e.source.cursor_options != cursor_options
    {
        return Ok(None);
    }
    let moves = l2cache::view_moves();
    let stmt_list = e.stmts;
    // The planner locks what it expands a relation into; here the plan says what that was.
    AcquireExecutorLocks(stmt_list, None, true)?;
    // A lock can deliver an invalidation: the entry was current for the view before it.
    if l2cache::view_moves() != moves || !with_source(h, |src| src.is_valid) {
        AcquireExecutorLocks(stmt_list, None, false)?;
        note(SharedEvent::Moved);
        return Ok(None);
    }
    let plan = register_plan(h, pin.clone(), stmt_list);
    join(h, e);
    e.adopted.store(true, Ordering::Relaxed);
    note(SharedEvent::FunctionPlanHit);
    Ok(Some(plan))
}

#[cfg(test)]
pub(super) mod test_support {
    use super::*;

    pub(crate) static SERIAL: Mutex<()> = Mutex::new(());

    /// A private store of `budget` bytes, and the size of one entry in it.
    pub(crate) struct TestStore(Store);

    impl TestStore {
        pub(crate) fn new(budget: usize) -> TestStore {
            TestStore(Store::new(budget))
        }

        pub(crate) fn publish(
            &self,
            h: CachedPlanSourceHandle,
            cplan: CachedPlanHandle,
            probe: &SharedProbe,
            declared: &[Oid],
        ) -> SharedEvent {
            match snapshot(&self.0, h, Some(cplan), probe, declared, None) {
                Ok(entry) => self.0.insert(entry),
                Err(why) => why,
            }
        }

        pub(crate) fn trim_to(&self, keep: usize) {
            self.0.evict_to(None, keep, false);
        }

        pub(crate) fn memory(&self) -> SharedStatementBytes {
            self.0.memory()
        }

        pub(crate) fn publish_source(
            &self,
            h: CachedPlanSourceHandle,
            probe: &SharedProbe,
            declared: &[Oid],
        ) -> SharedEvent {
            match snapshot(&self.0, h, None, probe, declared, None) {
                Ok(entry) => self.0.insert(entry),
                Err(why) => why,
            }
        }

        /// Two sessions that each found no entry for their statement publish their plans, one after the other. Whether the
        /// two entries hold one source part, whose costs both sessions then count in.
        pub(crate) fn publish_race(&self, both: [(CachedPlanSourceHandle, CachedPlanHandle); 2], probe: &SharedProbe) -> bool {
            let entries = both.map(|(h, plan)| snapshot(&self.0, h, Some(plan), probe, &[], Some(0)).unwrap_or_else(|why| panic!("{why:?}")));
            let (sql, declared) = (Box::<str>::from(entries[0].sql()), entries[0].declared.clone());
            for (entry, (h, _)) in entries.into_iter().zip(both) {
                assert_eq!(self.0.insert_function(h, entry), SharedEvent::Published);
            }
            let found = self.0.candidates(&probe.env, &sql, &declared);
            let choice = |h| with_source(h, |src| Arc::as_ptr(&src.choice.as_ref().expect("joined").0));
            found.len() == 2 && Arc::ptr_eq(&found[0].0.source, &found[1].0.source)
                && both.iter().all(|&(h, _)| choice(h) == Arc::as_ptr(&found[0].0.source.choice.0))
        }

        pub(crate) fn candidates(&self, probe: &SharedProbe, sql: &str, declared: &[Oid]) -> Vec<SharedStatement> {
            self.0.candidates(&probe.env, sql, declared)
        }

        pub(crate) fn len(&self) -> usize {
            self.0.len()
        }

        pub(crate) fn forget_database(&self, db: Oid) {
            self.0.forget_database(db);
        }

        pub(crate) fn bytes(&self) -> usize {
            self.0.bytes.load(Ordering::Relaxed)
        }
    }

    pub(crate) fn raw_names_the_clock(raw: &RawStmt<'_>) -> bool {
        names_the_clock(raw)
    }

    /// Whether a constant of this type keeps a statement of a function body
    /// from the store, given what its raw statement says of the clock.
    pub(crate) fn body_literal_is_sessions(raw: &RawStmt<'_>, q: &Query<'_>) -> bool {
        body_reads_session(raw, q)
    }

    pub(crate) fn entry_bytes(shared: &SharedStatement) -> usize {
        shared.0.bytes + shared.0.source.bytes
    }

    /// The entry's plan tree, and how many references hold the entry.
    pub(crate) fn entry_plan(shared: &SharedStatement) -> (&'static [PlannedStmt<'static>], usize) {
        (shared.0.stmts, Arc::strong_count(&shared.0))
    }

    /// `f` while sessions keep more of what the store let go than it may hold.
    pub(crate) fn past_outlived_during<R>(f: impl FnOnce() -> R) -> R {
        let crowd = store().expect("the store is on").budget + 1;
        OUTLIVED.fetch_add(crowd, Ordering::Relaxed);
        let out = f();
        OUTLIVED.fetch_sub(crowd, Ordering::Relaxed);
        out
    }

    /// This thread's sources adopted without a copy, and those copied later.
    pub(crate) fn lazy_counts() -> (u64, u64) {
        OWN_LAZY.with(|c| (c[0].get(), c[1].get()))
    }

    /// This thread's published bytes so far: raw, query, plan, other.
    pub(crate) fn published_split() -> [u64; 4] {
        OWN_BYTES.with(|c| core::array::from_fn(|i| c[i].get()))
    }

    /// What the entry took when its three trees shared one root grown by doubling.
    pub(crate) fn one_root_bytes(h: CachedPlanSourceHandle, cplan: CachedPlanHandle, probe: &SharedProbe) -> usize {
        let picked = pick(h, Some(cplan), probe, false).ok().expect("a shareable pair");
        let mut root = SendRoot::new_owned_unpooled("SharedStatement", OWNER);
        let m = static_mcx(&mut root);
        copy_source_trees(m, &picked).unwrap();
        copy_plan(m, picked.stmts).unwrap();
        let bytes = root.allocated();
        // SAFETY: nothing kept of the copies.
        unsafe { root.free_arena() };
        bytes
    }
}
