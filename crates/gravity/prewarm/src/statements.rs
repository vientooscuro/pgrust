//! The statement replay: after the catalog pre-warm, one worker per journal of `warm_statements` (a database and a login
//! role) becomes that role's session, takes the settings the journal recorded, and prepares each recorded statement the
//! way a Parse message would, most used first. A prepared statement's analyzed source is published to the process-wide
//! statements, so the first connection that sends its text copies it instead of parsing; on request (`plans`) its plan
//! without arguments is built and dropped, which leaves what planning read in the process's caches. A statement
//! recorded with the arguments of its latest execution (`warm_statements::args_enabled`) is bound to them instead, as a
//! client's Bind binds them, in a portal dropped before any Execute: its plan for those arguments is published with the
//! source, and Gravity admits that plan (the process-wide front and program tiers and the code cache are filed), and the
//! statements of the SQL-language bodies it calls (sql_functions `warm`: planned without arguments, and with the ones the
//! plan holds, no user function run, admitted as a nested start, and published).
//! Every statement runs in its own read-only transaction under a time limit, and a text or a set of arguments that no
//! longer prepares leaves the journal.
//!
//! What runs: parse analysis (a literal's type input function, an extension's too), and for a bind, the parameter types'
//! input functions and the planner over the values (folding immutable functions, selectivity estimates). No SQL or
//! PL/pgSQL function of a user runs in any mode, and the planner calls no function but PostgreSQL's own
//! (`fmgr_core::UserCallsBarred`, held over the whole replay): a statement whose binding or planning could call some (a
//! user-made function, operator or operator family, type, or a partitioned table) is not bound, its source alone is
//! published; with `PGRUST_WARM_STATEMENTS_ARGS=all` it is planned without the answers (`warm_statements::args_all`).
//! Gravity only admits: no key expression is evaluated, no executor started, nothing of the statement executed.
//!
//! What a record holds is never more than an input: the text is parsed and analyzed, the argument bytes are read by
//! their types' input functions and the plan is built under the current catalog with the locks, invalidation checks
//! and publishing rules of any client's statement. A table dropped or reshaped, a function replaced or a column
//! retyped between two starts changes what the replay builds or makes it fail, never what a client is served. A
//! server crash inside a bind leaves the record's mark (`warm_statements::Replaying`): the next replay drops that
//! record's arguments, and a server started again after a crash binds no recorded arguments at all.
//!
//! The postmaster waits `WAIT_MS` for the chain; what is left goes on behind the first connections at half duty.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use pg_clock::MonoStamp;
use pgsync::Mutex;

use types_core::Oid;
use types_error::{PgResult, FATAL, LOG, WARNING};
use warm_statements::Warm;

const NAME: &str = "warm statement replay";
/// The postmaster's wait for the replay, in ms (`PGRUST_WARM_STATEMENTS_WAIT_MS`).
const WAIT_MS: u64 = 3_000;
/// One statement's parse, analysis and plan, lock waits included.
const STATEMENT_MS: i32 = 2_000;
/// The pause after a statement once connections are open is the statement's own time, up to this.
const PAUSE_MAX: Duration = Duration::from_millis(50);

pgsync::process_global! {
    static JOURNALS: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());
    static DATA_DIR: Mutex<String> = Mutex::new(String::new());
}
static DONE: AtomicBool = AtomicBool::new(true);
/// This start follows a crash of the server (`note_start`).
static AFTER_CRASH: AtomicBool = AtomicBool::new(false);
/// When the chain started, as ns on the process clock plus one (0 = not started).
static STARTED: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static OWED: std::cell::Cell<Option<(u64, bool)>> = const { std::cell::Cell::new(None) };
}

fn wait_budget() -> Duration {
    Duration::from_millis(gravity_driver::env::num::<u64>("PGRUST_WARM_STATEMENTS_WAIT_MS").unwrap_or(WAIT_MS))
}

/// `PGRUST_WARM_STATEMENTS_PLAN=on`: the replay also plans each statement without arguments and drops the plan. Off by
/// default: on the OzmaDB views it tripled the replay's time and took nothing off the first client's own planning.
fn plans() -> bool {
    static ON: pgsync::OnceLock<bool> = pgsync::OnceLock::new();
    *ON.get_or_init(|| gravity_driver::env::text("PGRUST_WARM_STATEMENTS_PLAN").is_some_and(|v| v.trim().eq_ignore_ascii_case("on")))
}

fn worker(arg: u64) -> bgworker::BackgroundWorker {
    bgworker::BackgroundWorker {
        bgw_name: NAME.to_string(), // alloc: Cold
        bgw_type: NAME.to_string(), // alloc: Cold
        bgw_flags: bgworker::BGWORKER_SHMEM_ACCESS | bgworker::BGWORKER_BACKEND_DATABASE_CONNECTION,
        bgw_start_time: bgworker::BgWorkerStartTime::RecoveryFinished,
        bgw_restart_time: bgworker::BGW_NEVER_RESTART,
        bgw_main,
        bgw_main_arg: arg,
        bgw_extra: [0; bgworker::BGW_EXTRALEN],
        bgw_notify_pid: 0,
    }
}

/// The postmaster at every start, before any connection or replay: whether it follows a crash, and the journals'
/// argument values scrubbed when they are not to be kept (`warm_statements::scrub`).
pub(crate) fn note_start(after_crash: bool) {
    AFTER_CRASH.store(after_crash, Ordering::Release);
    if let Some(data_dir) = data_dir() {
        warm_statements::scrub(&data_dir);
    }
}

/// The catalog pre-warm's last worker, before it reports the chain done: start the replay's chain, if there is anything
/// to replay.
pub(crate) fn start() {
    if !warm_statements::enabled() {
        return;
    }
    let Some(data_dir) = data_dir() else { return };
    let journals = warm_statements::journals(&data_dir);
    if journals.is_empty() {
        return;
    }
    *pgsync::lock(&DATA_DIR) = data_dir;
    *pgsync::lock(&JOURNALS) = journals;
    STARTED.store(MonoStamp::now().as_ns().saturating_add(1), Ordering::Release);
    DONE.store(false, Ordering::Release);
    if !matches!(bgworker::RegisterDynamicBackgroundWorker(worker(0)), Ok(Some(_))) {
        DONE.store(true, Ordering::Release);
    }
}

fn data_dir() -> Option<String> {
    init_small::globals::DataDir().map(str::to_string).or_else(|| gravity_driver::env::guc_text("data_directory")) // alloc: Cold
}

fn since_start() -> Duration {
    match STARTED.load(Ordering::Acquire) {
        0 => Duration::ZERO,
        at => Duration::from_nanos(MonoStamp::now().as_ns().saturating_sub(at - 1)),
    }
}

/// The postmaster, after the catalog pre-warm's wait: the replay's first statements, the most used ones, before the
/// first connection. Returns when the chain is done or its budget is spent; the chain goes on by itself.
pub(crate) fn wait(tick: &dyn Fn()) {
    let budget = wait_budget();
    // bounded("other: at most `wait_budget`, before the first connection")
    while !DONE.load(Ordering::Acquire) && since_start() < budget {
        if pmsignal::CheckPostmasterSignal(pmsignal::PMSignalReason::PMSIGNAL_BACKGROUND_WORKER_CHANGE) {
            bgworker::BackgroundWorkerStateChange(true);
        }
        tick();
        waiter::sleep(Duration::from_millis(2));
    }
}

fn bgw_main(arg: u64) -> PgResult<()> {
    bgworker::BackgroundWorkerUnblockSignals();
    let Some((db, role)) = pgsync::lock(&JOURNALS).get(arg as usize).copied() else {
        DONE.store(true, Ordering::Release);
        return Ok(());
    };
    OWED.with(|o| o.set(Some((arg, false))));
    ipc::before_shmem_exit(owed_at_exit, datum::Datum::null())?;
    let data_dir = pgsync::lock(&DATA_DIR).clone(); // alloc: Cold
    let t0 = MonoStamp::now();
    let lines = gravity_exec::phases::replay_lines();
    let r = replay(&data_dir, db, role, arg);
    drop(lines);
    match &r {
        Ok(c) => {
            let _ = elog::elog(LOG, format!("warm statements: database {db} role {role}: {} recorded, {} published, {} present, {} ineligible, {} failed, {} of other settings, {} planned, {} bound to arguments, {} plans published, {} admitted, {} nested admitted, {} front entries filed, {} us", c.recorded, c.published, c.present, c.ineligible, c.failed, c.mismatch, c.planned, c.bound, c.plans, c.admitted, c.nested, c.front, t0.elapsed_ns() / 1_000)); // alloc: Cold
        }
        Err(e) => {
            // Not the message: it may quote a recorded argument.
            let _ = elog::elog(WARNING, format!("warm statements: database {db} role {role}: stopped {:?}", e.sqlstate())); // alloc: Cold
        }
    }
    pass_on();
    Ok(())
}

/// A worker that exits before passing the chain on still does. One that never became its session (the database or the
/// role is gone, or may not connect) has a journal nobody can replay: it goes.
fn owed_at_exit(_code: i32, _arg: datum::Datum) -> PgResult<()> {
    if let Some((arg, connected)) = OWED.with(|o| o.get()) {
        if !connected {
            if let Some((db, role)) = pgsync::lock(&JOURNALS).get(arg as usize).copied() {
                let dir = std::path::Path::new(&*pgsync::lock(&DATA_DIR)).join(warm_statements::DIR);
                let _ = std::fs::remove_file(dir.join(warm_statements::file_name(db, role)));
                warm_statements::note(Warm::Corrupt);
            }
        }
        pass_on();
    }
    Ok(())
}

fn pass_on() {
    let Some((arg, _)) = OWED.with(|o| o.take()) else { return };
    if arg as usize + 1 >= pgsync::lock(&JOURNALS).len()
        || !matches!(bgworker::RegisterDynamicBackgroundWorker(worker(arg + 1)), Ok(Some(_)))
    {
        DONE.store(true, Ordering::Release);
    }
}

#[derive(Default)]
struct Counts {
    recorded: usize,
    published: u64,
    present: u64,
    ineligible: u64,
    failed: u64,
    mismatch: u64,
    planned: u64,
    /// Statements bound to their recorded arguments, the plans of those published, the ones Gravity admitted, the
    /// statements of the SQL-language bodies they call it admitted, and the front tier variants all these filed.
    bound: u64,
    plans: u64,
    admitted: u64,
    nested: u64,
    front: u64,
}

/// Give this session the recorded settings it does not have. Only what the role may set itself; who the session is
/// stays what the connection made it. Whether it worked is the fingerprint's to say.
fn apply_settings(settings: &[(String, String)]) -> PgResult<()> {
    let context = if superuser::superuser()? { types_guc::PGC_SUSET } else { types_guc::PGC_USERSET };
    for (name, value) in settings {
        if matches!(name.as_str(), "session_authorization" | "role" | "is_superuser") {
            continue;
        }
        if guc::GetConfigOption(name, true, false)?.as_deref() == Some(value.as_str()) {
            continue;
        }
        guc::SetConfigOption(name, Some(value), context, types_guc::PGC_S_SESSION)?;
    }
    Ok(())
}

fn in_transaction<T>(f: impl FnOnce() -> PgResult<T>) -> PgResult<PgResult<T>> {
    xact::StartTransactionCommand()?;
    match f() {
        Ok(v) => {
            xact::CommitTransactionCommand()?;
            Ok(Ok(v))
        }
        Err(e) => {
            postgres::main_loop::statement_error_recovery(&e)?;
            Ok(Err(e))
        }
    }
}

/// What one statement's replay did: its source, whether a plan without arguments was built, and its bind to recorded
/// arguments if one was made.
type Prepared = (postgres::extended_query::Warmed, bool, Option<postgres::extended_query::Bound>);

fn prepare(sql: &str, declared: &[Oid], args: Option<&[u8]>) -> PgResult<Prepared> {
    let scratch = gravity_exec::Root::new("WarmStatement");
    xact::SetXactReadOnly(true);
    timeout_seams::enable_timeout_after::call(timeout_seams::STATEMENT_TIMEOUT, STATEMENT_MS)?;
    let r = postgres::main_loop::statement_boundary(|| -> PgResult<Prepared> {
        // A Bind takes and leaves its own snapshots, as a client's does.
        if let Some(args) = args {
            let (warmed, bound) = postgres::extended_query::warm_statement_bound(scratch.mcx(), sql, declared, args)?;
            return Ok((warmed, false, bound));
        }
        let snap = snapmgr::GetTransactionSnapshot()?;
        snapmgr::PushActiveSnapshot(&snap)?;
        let (warmed, planned) = postgres::extended_query::warm_statement(scratch.mcx(), sql, declared, plans())?;
        snapmgr::PopActiveSnapshot()?;
        Ok((warmed, planned, None))
    });
    timeout_seams::disable_timeout::call(timeout_seams::STATEMENT_TIMEOUT, false)?;
    r
}

fn replay(data_dir: &str, db: u32, role: u32, arg: u64) -> PgResult<Counts> {
    let _barred = fmgr_core::UserCallsBarred::enter();
    bgworker::BackgroundWorkerInitializeConnectionByOid(db, role, 0)?;
    OWED.with(|o| o.set(Some((arg, true))));
    let records = warm_statements::load(data_dir, db, role);
    let mut c = Counts { recorded: records.len(), ..Counts::default() };
    // One session has one set of settings: the one most statements were recorded under.
    let Some((fingerprint, settings)) = warm_statements::leading_settings(&records) else { return Ok(c) };
    let applied = in_transaction(|| apply_settings(&settings))?;
    if applied.is_err() || guc::store::plan_settings_fingerprint() != fingerprint {
        c.mismatch = records.len() as u64;
        for _ in &records {
            warm_statements::note(Warm::Mismatch);
        }
        if gravity_driver::env::text("PGRUST_WARM_STATEMENTS_LOG").is_some() {
            let _ = elog::elog(LOG, format!("warm statements: database {db} role {role}: recorded {fingerprint:x} {:?} replay {:x} settings {:?}", settings, guc::store::plan_settings_fingerprint(), guc::store::plan_settings_values())); // alloc: Cold
        }
        // Settings no session has any more would lead the journal for ever: their statements go, and the ones clients
        // run under today's settings are recorded anew.
        let stale = records.iter().filter(|st| st.fingerprint == fingerprint && st.settings == settings).map(|st| st.key()).collect(); // alloc: Cold
        warm_statements::forget(data_dir, db, role, stale);
        return Ok(c);
    }
    let budget = wait_budget();
    let (mut mark, with_args) = marked(data_dir, db, role);
    let mut gone: Vec<u64> = Vec::new(); // alloc: Cold
    for st in &records {
        if st.fingerprint != fingerprint || st.settings != settings {
            c.mismatch += 1;
            warm_statements::note(Warm::Mismatch);
            continue;
        }
        postgres::check_for_interrupts()?;
        let t = MonoStamp::now();
        let args = match (st.args.as_deref(), mark.as_mut()) {
            (Some(args), Some(m)) if with_args => m.mark(st.key()).then_some(args),
            _ => None,
        };
        let filed = gravity_exec::admit::front_tier::filed();
        let refused = fmgr_core::refused_user_calls();
        let mut prepared = in_transaction(|| prepare(&st.sql, &st.declared, args))?;
        if let (Some(_), Some(m)) = (args, mark.as_mut()) {
            m.clear();
        }
        // The planner had no way around the user code (an operator class's own support function): the source alone.
        if args.is_some() && prepared.is_err() && fmgr_core::refused_user_calls() != refused {
            prepared = in_transaction(|| prepare(&st.sql, &st.declared, None))?;
        }
        let filed = gravity_exec::admit::front_tier::filed() - filed;
        c.front += filed;
        warm_statements::note_n(Warm::FrontFiled, filed);
        match prepared {
            Ok((warmed, planned, bound)) => {
                let (count, event) = match warmed {
                    postgres::extended_query::Warmed::Published => (&mut c.published, Warm::Replayed),
                    postgres::extended_query::Warmed::Present => (&mut c.present, Warm::Present),
                    postgres::extended_query::Warmed::Ineligible => (&mut c.ineligible, Warm::Ineligible),
                };
                *count += 1;
                warm_statements::note(event);
                if planned {
                    c.planned += 1;
                    warm_statements::note(Warm::Planned);
                }
                if let Some(bound) = bound {
                    c.bound += 1;
                    warm_statements::note(Warm::ArgsReplayed);
                    c.admitted += bound.admitted as u64;
                    c.nested += u64::from(bound.nested);
                    if bound.plan_published {
                        c.plans += 1;
                        warm_statements::note(Warm::PlanPublished);
                    }
                }
            }
            Err(e) => {
                if e.level() >= FATAL {
                    return Err(e);
                }
                c.failed += 1;
                warm_statements::note(Warm::Failed);
                if args.is_some() {
                    warm_statements::note(Warm::ArgsFailed);
                }
                if gravity_driver::env::text("PGRUST_WARM_STATEMENTS_LOG").is_some() {
                    // Not the message: it may quote a recorded argument.
                    let _ = elog::elog(LOG, format!("warm statements: database {db} role {role}: failed {:?}", e.sqlstate())); // alloc: Cold
                }
                // A cancel, the time limit or a user function not run here says nothing about the statement.
                if e.sqlstate() != types_error::ERRCODE_QUERY_CANCELED && fmgr_core::refused_user_calls() == refused {
                    gone.push(st.key()); // alloc: Cold
                }
            }
        }
        if since_start() >= budget {
            waiter::sleep(Duration::from_nanos(t.elapsed_ns()).min(PAUSE_MAX));
        }
    }
    warm_statements::forget(data_dir, db, role, gone);
    if let Some(m) = mark {
        m.finish();
    }
    Ok(c)
}

/// (`db`, `role`)'s replay mark, and whether recorded arguments are bound this time. A record a previous replay left
/// marked (the server crashed binding it) loses its arguments first; if that cannot be written, the mark stays as it
/// was and nothing is bound.
fn marked(data_dir: &str, db: u32, role: u32) -> (Option<warm_statements::Replaying>, bool) {
    if !warm_statements::args_enabled() {
        return (None, false);
    }
    let (mut mark, left) = warm_statements::Replaying::open(data_dir, db, role);
    if let Some(key) = left {
        let _ = elog::elog(LOG, format!("warm statements: database {db} role {role}: a statement's recorded arguments are dropped after a crash binding them")); // alloc: Cold
        if !warm_statements::strip_args(data_dir, db, role, vec![key]) {
            if let Some(m) = mark.as_mut() {
                m.mark(key);
            }
            return (None, false);
        }
    }
    let with_args = mark.is_some() && !AFTER_CRASH.load(Ordering::Acquire);
    (mark, with_args)
}
