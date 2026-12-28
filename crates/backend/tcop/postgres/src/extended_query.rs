// exec_parse/bind/execute/describe_message — the extended-query protocol
// (postgres.c). Binary-format params decode through the typreceive fc ABI
// (types_fmgr::wire).
use core::cell::Cell;
use std::ffi::CStr;

use ::elog::ereport;
use ::datum::Datum;
use ::mcx::{Mcx, MemoryContext, PgString, PgVec};
use ::plancache::CachedPlanSourceHandle;
use ::stringinfo::StringInfo;
use ::types_core::{Oid, OidIsValid};
use ::types_dest::CommandDest;
use ::types_error::{
    PgResult, ERRCODE_INDETERMINATE_DATATYPE, ERRCODE_INVALID_BINARY_REPRESENTATION,
    ERRCODE_INVALID_PARAMETER_VALUE, ERRCODE_IN_FAILED_SQL_TRANSACTION, ERRCODE_PROTOCOL_VIOLATION,
    ERRCODE_SYNTAX_ERROR, ERRCODE_UNDEFINED_CURSOR, ERRCODE_UNDEFINED_PSTATEMENT, DEBUG2, ERROR,
    LOG,
};
use ::types_nodes::nodes_enums::CmdType;
use ::types_nodes::parsenodes::Query;
use ::types_nodes::plannodes::PlannedStmt;
use ::types_nodes::rawnodes::RawStmt;
use ::types_nodes::NodeTag;
use ::types_portal::params::{ParamExternData, PARAM_FLAG_CONST};
use ::types_portal::{
    ParamListHandle, Portal, QueryCompletion, QueryEnvHandle, CMDTAG_UNKNOWN,
    CURSOR_OPT_PARALLEL_OK, FETCH_ALL,
};

use crate::simple_query::{
    check_log_duration, finish_xact_command, pg_parse_query,
    pg_rewrite_query, start_xact_command, IsTransactionExitStmt,
};
use crate::{check_for_interrupts, loc, ResetUsage, ShowUsage};

pub(crate) mod repeat;
mod shared;
pub use shared::{warm as warm_statement, warm_bound as warm_statement_bound, Bound, Warmed};

mod pqmsg {
    pub const PARSE_COMPLETE: u8 = b'1';
    pub const BIND_COMPLETE: u8 = b'2';
    pub const PORTAL_SUSPENDED: u8 = b's';
    pub const PARAMETER_DESCRIPTION: u8 = b't';
    pub const NO_DATA: u8 = b'n';
}

const UNKNOWNOID: Oid = 705;

thread_local! {
    static UNNAMED_STMT_PSRC: Cell<Option<CachedPlanSourceHandle>> = const { Cell::new(None) };
}

/// D4682: the handle points into the plan cache the last session's teardown dropped (see reset_session_statics).
pub(crate) fn forget_unnamed_stmt() {
    repeat::forget();
    shared::forget();
    UNNAMED_STMT_PSRC.with(|c| c.set(None));
}

/// Publish what the last Execute offered to the other backends (`shared::after_execute`). The reply is out: an error
/// here is no statement's, so it ends the publication and is only logged, never sent.
pub(crate) fn publish_offer() {
    if let Err(e) = crate::main_loop::statement_boundary(|| {
        shared::publish();
        Ok(())
    }) {
        eprintln!("LOG:  shared statements: publication abandoned: {}", e.message());
    }
}

pub(crate) fn trim_unnamed_plans() {
    repeat::trim();
}

fn replace_unnamed_stmt() {
    if let Some(source) = UNNAMED_STMT_PSRC.take() {
        if !repeat::keep(source) {
            plancache::DropCachedPlan(source);
        }
    }
}

/// A simple Query ends the unnamed statement as the protocol has it (no later Bind can name it), but its source is
/// parked like one a new Parse replaced, not destroyed with every parked source: a driver that wraps each request in
/// simple BEGIN / COMMIT messages (Npgsql) otherwise parsed and planned every unnamed statement anew, each time. A parked
/// source comes back only for a Parse of the same text and parameter types, under the same environment and after the
/// same lock and revalidation checks as before (`repeat::try_parse`).
pub fn park_unnamed_stmt() {
    replace_unnamed_stmt();
}

pub fn drop_unnamed_stmt() {
    repeat::clear();
    repeat::trim();
    // Cleared before the drop (C's dangling-pointer paranoia).
    if let Some(psrc) = UNNAMED_STMT_PSRC.take() {
        plancache::DropCachedPlan(psrc);
    }
}

fn log_statement_stats() -> bool {
    guc_tables::backing::log_statement_stats()
}

#[cold]
fn unnamed_stmt_missing() -> Box<types_error::PgError> {
    ereport(ERROR)
        .errcode(ERRCODE_UNDEFINED_PSTATEMENT)
        .errmsg("unnamed prepared statement does not exist")
        .into_error()
        .into()
}

fn lookup_plansource(stmt_name: &str) -> PgResult<CachedPlanSourceHandle> {
    if !stmt_name.is_empty() {
        let plansource = prepare_seams::fetch_prepared_statement_plansource::call(stmt_name, true)?
            .expect("throwError returned entry");
        Ok(plansource)
    } else {
        UNNAMED_STMT_PSRC.with(Cell::get).ok_or_else(unnamed_stmt_missing)
    }
}

// The aborted-transaction refusal every command-loop entry raises
// (postgres.c:1138/1495/1747/2252/2689/2766), with errdetail_abort's
// "Abort reason: recovery conflict" DETAIL when MyProc->recoveryConflictPending.
#[cold]
pub(crate) fn aborted_xact_error(funcname: &'static str) -> Box<types_error::PgError> {
    let mut rep = ereport(ERROR)
        .errcode(ERRCODE_IN_FAILED_SQL_TRANSACTION)
        .errmsg("current transaction is aborted, commands ignored until end of transaction block");
    if let Some(detail) = crate::errdetail_abort() {
        rep = rep.errdetail(detail);
    }
    rep.into_error().with_funcname(funcname).into()
}

// errdetail_params (postgres.c:2520): the "Parameters: ..." DETAIL line of
// statement logging — governed by log_parameter_max_length, not the
// on-error variant; BuildParamLogString (params.c:352) yields nothing under
// a param fetch hook or in an aborted transaction.
// ParamsErrorCallback on error_context_stack: non-ERROR reports emitted
// while it is installed carry the parameter context too (C's errfinish walks
// the stack for every elevel); the ERROR path attaches on propagation.
// D3639: C's callback returns at once when the portal has no parameters or
// bind stored no paramValuesStr (log_parameter_max_length_on_error = 0, the
// default), and bind stores it before either push. Such a frame can never add
// a line, so it is not registered. When it is, the callback is a closure in
// the caller's frame (elog::push_context_frame_borrowed, no allocation per
// message), popped on drop so a cancel raised as a panic (add_path's cancel
// point) unwinding through the span cannot leave the callback behind.
struct ParamsErrorCallback(Option<u64>);

impl ParamsErrorCallback {
    /// # Safety
    /// As `elog::push_context_frame_borrowed`: `frame` outlives the returned
    /// guard (declare the guard after the closure).
    unsafe fn push(params: ParamListHandle, frame: &mut (dyn FnMut(&mut types_error::PgError) + '_)) -> Self {
        if types_portal::params::param_values_str(params).is_none() {
            return ParamsErrorCallback(None);
        }
        // SAFETY: the caller's contract above.
        ParamsErrorCallback(Some(unsafe { elog::push_context_frame_borrowed(frame, true) }))
    }
}

impl Drop for ParamsErrorCallback {
    fn drop(&mut self) {
        if let Some(id) = self.0 {
            elog::pop_emit_context_callback(id);
        }
    }
}

fn errdetail_params(mcx: Mcx<'_>, params: ParamListHandle) -> PgResult<Option<String>> {
    let maxlen = guc_tables::backing::log_parameter_max_length();
    if types_portal::params::num_params(params) == 0
        || maxlen == 0
        || types_portal::params::is_fetch_hooked(params)
    {
        return Ok(None);
    }
    let s = types_portal::params::with(params, |slice| {
        nodes_params::build_param_log_string(mcx, slice, None, maxlen)
    })?;
    Ok(s
        .filter(|s| !s.as_str().is_empty())
        .map(|s| format!("Parameters: {}", s.as_str())))
}

pub fn pg_analyze_and_rewrite_varparams<'mcx>(
    mcx: Mcx<'mcx>,
    parsetree: &RawStmt<'mcx>,
    query_string: &str,
    param_types: &[Oid],
    query_env: QueryEnvHandle,
) -> PgResult<(PgVec<'mcx, Query<'mcx>>, PgVec<'mcx, Oid>)> {
    if guc_tables::backing::log_parser_stats() {
        ResetUsage();
    }

    let (query, resolved) = analyze_seams::parse_analyze_varparams::call(
        mcx,
        parsetree,
        query_string,
        param_types,
        query_env,
    )?;

    for (i, &ptype) in resolved.iter().enumerate() {
        if !OidIsValid(ptype) || ptype == UNKNOWNOID {
            return Err(ereport(ERROR)
                .errcode(ERRCODE_INDETERMINATE_DATATYPE)
                .errmsg(format!("could not determine data type of parameter ${}", i + 1))
                .into_error()
                .into());
        }
    }

    if guc_tables::backing::log_parser_stats() {
        ShowUsage("PARSE ANALYSIS STATISTICS")?;
    }

    Ok((pg_rewrite_query(mcx, query)?, resolved))
}

pub fn exec_parse_message<'mcx>(
    _mcx: Mcx<'mcx>,
    query_string: &str,
    stmt_name: &str,
    param_types: &[Oid],
) -> PgResult<()> {
    let save_log_statement_stats = log_statement_stats();

    // Finish successful messages without retaining SQL. On error the
    // guard's drop keeps the statement text until the tcop catch reports it.
    let debug_query = elog::debug_query_string_scope(query_string);

    backend_status_seams::pgstat_report_activity::call(
        backend_status_seams::BackendState::STATE_RUNNING,
        Some(query_string),
    );
    ps_status_seams::set_ps_display::call("PARSE");

    if save_log_statement_stats {
        ResetUsage();
    }

    // postgres.c:1417 (C's ereport evaluates its message only past errstart: the string is built only when DEBUG2 is output)
    if ::elog::message_level_is_interesting(DEBUG2) {
        ereport(DEBUG2)
            .errmsg_internal(format!(
                "parse {}: {query_string}",
                if stmt_name.is_empty() { "<unnamed>" } else { stmt_name }
            ))
            .finish(loc(1417, "exec_parse_message"))?;
    }

    start_xact_command()?;

    /*
     * C's named/unnamed context strategy (MessageContext + copy vs
     * unnamed_stmt_context reparenting) collapses onto the plancache's
     * per-source query arena: the re-parse goes straight into it for both
     * (prepare.c port precedent), so nothing is copied at CompleteCachedPlan.
     */
    let is_named = !stmt_name.is_empty();
    // A text whose parse is skipped below still sees what parsing it would: relation_openrv reads the messages for every
    // table named, under a lock already held too (GRANT, VALIDATE CONSTRAINT and CREATE OR REPLACE wait for no reader).
    if !xact::IsAbortedTransactionBlockState() {
        inval_seams::accept_invalidation_messages::call()?;
    }
    if !is_named {
        let reused = repeat::try_parse(query_string, param_types).and_then(|hit| {
            if hit {
                check_for_interrupts()?;
            }
            Ok(hit)
        });
        if matches!(reused, Ok(true)) {
            crate::stmt_trace::probe("p.reuse");
            return finish_parse_message(stmt_name, query_string, save_log_statement_stats, debug_query);
        }
        if let Err(e) = reused {
            drop_unnamed_stmt();
            return Err(e);
        }
        replace_unnamed_stmt();
    }

    // Another backend of this process may have parsed, analyzed and planned
    // this text already: copy its source instead of building one.
    let shared_probe = shared::probe(_mcx)?;
    let adopted = match &shared_probe {
        Some(probe) => shared::adopt(probe, query_string, param_types)?,
        None => None,
    };
    let (psrc, candidates, shared_probe) = if let Some((psrc, candidates)) = adopted {
        crate::stmt_trace::probe("p.shared");
        (psrc, candidates, shared_probe)
    } else {
        let shared_probe = match shared_probe {
            Some(probe) => shared::refresh(probe, _mcx)?,
            None => None,
        };
        let psrc = match shared_probe {
            Some(_) => parse_recorded(query_string, param_types)?,
            None => parse_plansource(query_string, param_types)?,
        };
        (psrc, Vec::new(), shared_probe)
    };

    check_for_interrupts()?;

    if is_named {
        if let Err(e) = prepare_seams::store_prepared_statement::call(stmt_name, psrc, false) {
            plancache::DropCachedPlan(psrc);
            return Err(e);
        }
    } else {
        plancache::SaveCachedPlan(psrc)?;
        if let Err(err) = repeat::remember(psrc, param_types) {
            plancache::DropCachedPlan(psrc);
            return Err(err);
        }
        UNNAMED_STMT_PSRC.with(|c| c.set(Some(psrc)));
    }
    if let Some(probe) = shared_probe {
        shared::track(psrc, probe, param_types, candidates);
    }

    finish_parse_message(stmt_name, query_string, save_log_statement_stats, debug_query)
}

// A source to publish, with what its analysis reads of the catalog.
fn parse_recorded(query_string: &str, param_types: &[Oid]) -> PgResult<CachedPlanSourceHandle> {
    if !plancache::SharedByRow() {
        return parse_plansource(query_string, param_types);
    }
    let reading = gravity_deps::Recording::start();
    let psrc = parse_plansource(query_string, param_types)?;
    plancache::KeepCachedPlanReads(psrc, reading.finish());
    Ok(psrc)
}

fn parse_plansource(query_string: &str, param_types: &[Oid]) -> PgResult<CachedPlanSourceHandle> {
    plancache::ParseCachedPlan(
        query_string,
        |mcx| {
            let parsetree_list = pg_parse_query(mcx, query_string)?;

            if parsetree_list.len() > 1 {
                return Err(ereport(ERROR)
                    .errcode(ERRCODE_SYNTAX_ERROR)
                    .errmsg("cannot insert multiple commands into a prepared statement")
                    .into_error()
                    .with_error_location(loc(1475, "exec_parse_message"))
                    .into());
            }

            if let Some(raw) = parsetree_list.first() {
                let stmt = raw.stmt.expect("RawStmt has a stmt");
                if xact::IsAbortedTransactionBlockState() && !IsTransactionExitStmt(Some(stmt)) {
                    return Err(aborted_xact_error("exec_parse_message"));
                }

                let tag = utility_seams::create_command_tag::call(stmt);
                Ok((Some(*raw), tag))
            } else {
                Ok((None, CMDTAG_UNKNOWN))
            }
        },
        |psrc, raw| match raw {
            Some(raw) => fill_parse_plansource(psrc, raw, query_string, param_types),
            None => plancache::CompleteCachedPlan(
                psrc,
                PgVec::new_in(plancache::SourceQueryMcx(psrc)),
                param_types,
                CURSOR_OPT_PARALLEL_OK,
                true,
            ),
        },
    )
}

fn finish_parse_message(
    stmt_name: &str,
    query_string: &str,
    save_log_statement_stats: bool,
    debug_query: elog::DebugQueryStringScope<'_>,
) -> PgResult<()> {
    let is_named = !stmt_name.is_empty();
    xact::CommandCounterIncrement()?;

    if elog::config::where_to_send_output() == CommandDest::Remote {
        pqformat::pq_putemptymessage(pqmsg::PARSE_COMPLETE)?;
    }

    match check_log_duration(false) {
        (1, msec_str) => {
            ereport(LOG)
                .errmsg(format!("duration: {msec_str} ms"))
                .errhidestmt(true)
                .finish(loc(1596, "exec_parse_message"))?;
        }
        (2, msec_str) => {
            let name = if is_named { stmt_name } else { "<unnamed>" };
            ereport(LOG)
                .errmsg(format!("duration: {msec_str} ms  parse {name}: {query_string}"))
                .errhidestmt(true)
                .finish(loc(1601, "exec_parse_message"))?;
        }
        _ => {}
    }

    if save_log_statement_stats {
        ShowUsage("PARSE MESSAGE STATISTICS")?;
    }

    debug_query.finish();
    Ok(())
}

fn fill_parse_plansource(
    psrc: CachedPlanSourceHandle,
    raw: &RawStmt<'static>,
    query_string: &str,
    param_types: &[Oid],
) -> PgResult<()> {
    let mut snapshot_set = false;
    if analyze_seams::analyze_requires_snapshot::call(raw) {
        let snap = snapmgr::GetTransactionSnapshot()?;
        snapmgr::PushActiveSnapshot(&snap)?;
        snapshot_set = true;
    }

    let outcome = (|| -> PgResult<()> {
        let qmcx = plancache::SourceQueryMcx(psrc);
        let (query_list, resolved) = pg_analyze_and_rewrite_varparams(
            qmcx,
            raw,
            query_string,
            param_types,
            QueryEnvHandle::NULL,
        )?;

        plancache::CompleteCachedPlan(
            psrc,
            query_list,
            &resolved,
            CURSOR_OPT_PARALLEL_OK,
            true,
        )
    })();

    if snapshot_set {
        snapmgr::PopActiveSnapshot()?;
    }
    outcome
}

fn copy_param_datum<'mcx>(
    mcx: Mcx<'mcx>,
    value: Datum,
    is_null: bool,
    ptype: Oid,
) -> PgResult<Datum> {
    if is_null {
        return Ok(value);
    }
    let (typlen, typbyval) = lsyscache::typ::get_typlenbyval(ptype)?;
    if typbyval {
        return Ok(value);
    }
    datum_copy_in(mcx, value, typlen)
}

// datumCopy (datum.c) scoped to bind parameters; by-ref sources are
// input/receive-function results (canonical 4B today), but the -1 arm is
// C's VARSIZE_ANY so a future short/toast source copies, never misreads.
fn datum_copy_in<'mcx>(mcx: Mcx<'mcx>, value: Datum, typlen: i16) -> PgResult<Datum> {
    let p = value.as_usize() as *const u8;
    if p.is_null() {
        return Ok(Datum::null());
    }
    let size = match typlen {
        -1 => {
            // SAFETY: non-null by-ref varlena datum, readable for its
            // header-declared (VARSIZE_ANY) size.
            unsafe {
                let b0 = *p;
                if b0 == 0x01 {
                    2 + match *p.add(1) {
                        18 => 16,
                        1 => 8,
                        2 | 3 => panic!(
                            "datum_copy_in: expanded-object flatten (EOH_flatten_into) unported"
                        ),
                        tag => panic!("datum_copy_in: unknown vartag {tag}"),
                    }
                } else if b0 & 0x01 != 0 {
                    (b0 as usize >> 1) & 0x7F
                } else {
                    ::datum::VarlenaRef::from_ptr(p).varsize()
                }
            }
        }
        -2 => {
            let mut n = 0usize;
            // SAFETY: non-null NUL-terminated cstring datum.
            while unsafe { *p.add(n) } != 0 {
                n += 1;
            }
            n + 1
        }
        l => {
            debug_assert!(l > 0);
            l as usize
        }
    };
    // SAFETY: `size` bytes readable per the arms above.
    let src = unsafe { core::slice::from_raw_parts(p, size) };
    let out = mcx::slice_in(mcx, src)?;
    Ok(Datum::from_usize(out.leak().as_ptr() as usize))
}


// bind_param_error_callback (postgres.c): CONTEXT for an error thrown while
// processing one bind parameter; the value is quoted and clipped to
// log_parameter_max_length_on_error bytes (<0 = unclipped), C's
// appendStringInfoStringQuoted shape (quote doubling, in-quote "..." when
// clipped, clip backed off to a character boundary).
#[cold]
#[inline(never)]
fn bind_param_error_context(
    mut err: Box<types_error::PgError>,
    portal_name: &str,
    paramno: usize,
    value: Option<&str>,
) -> Box<types_error::PgError> {
    err.add_context_line(bind_param_context_line(portal_name, paramno, value));
    err
}

fn bind_param_context_line(portal_name: &str, paramno: usize, value: Option<&str>) -> String {
    match value {
        Some(s) => {
            let maxlen = guc_tables::backing::log_parameter_max_length_on_error();
            let (clip, ellipsis) = if maxlen < 0 || maxlen as usize >= s.len() {
                (s, false)
            } else {
                let mut end = maxlen as usize;
                while end > 0 && !s.is_char_boundary(end) {
                    end -= 1;
                }
                (&s[..end], true)
            };
            let mut quoted = String::new();
            let _ = quoted.try_reserve(clip.len() + 8);
            quoted.push('\'');
            for c in clip.chars() {
                if c == '\'' {
                    quoted.push('\'');
                }
                quoted.push(c);
            }
            if ellipsis {
                quoted.push_str("...");
            }
            quoted.push('\'');
            if portal_name.is_empty() {
                format!("unnamed portal parameter ${} = {}", paramno + 1, quoted)
            } else {
                format!("portal \"{}\" parameter ${} = {}", portal_name, paramno + 1, quoted)
            }
        }
        None if portal_name.is_empty() => {
            format!("unnamed portal parameter ${}", paramno + 1)
        }
        None => format!("portal \"{}\" parameter ${}", portal_name, paramno + 1),
    }
}

// The per-parameter bind_param_error_callback frame (postgres.c:1801-1810):
// non-ERROR reports raised while a parameter is converted, and
// GetErrorContextStack, see its CONTEXT line; ERRORs attach it through
// bind_param_error_context. `value` is set only around the text input call.
struct BindParamFrame<'a> {
    portal_name: &'a str,
    paramno: usize,
    value: core::cell::Cell<Option<(*const u8, usize)>>,
}

impl BindParamFrame<'_> {
    fn add_context(&self, e: &mut types_error::PgError) {
        // SAFETY: `value` is set only around the text input call, to bytes
        // that outlive it, and cleared right after.
        let value = self.value.get().map(|(p, n)| {
            String::from_utf8_lossy(unsafe { core::slice::from_raw_parts(p, n) })
        });
        e.add_context_line(bind_param_context_line(self.portal_name, self.paramno, value.as_deref()));
    }
}

struct BindParamFrameGuard(u64);

impl Drop for BindParamFrameGuard {
    fn drop(&mut self) {
        elog::pop_emit_context_callback(self.0);
    }
}

// The name the Bind / Execute context lines show: the portal's stored name
// (postgres.c:1804), i.e. the message's name clipped to NAMEDATALEN - 1 bytes
// at a character boundary (portalmem's key), so a prefix of the message's
// name. Borrowed from the message, not copied per message (D3639); `spill`
// holds a copy only if the stored name is not that prefix.
fn stored_portal_name<'a>(
    portal: &Portal<'static>,
    wire: &'a str,
    spill: &'a mut String,
) -> &'a str {
    let p = portal.borrow();
    let stored = p.name.as_str();
    match wire.get(..stored.len()) {
        Some(prefix) if prefix == stored => prefix,
        _ => {
            spill.push_str(stored);
            spill.as_str()
        }
    }
}

fn portal_mcx(portal: &Portal<'static>) -> Mcx<'static> {
    // SAFETY: portalContext is PgBox'd for address stability and outlives
    // every use of this Mcx (freed only in PortalDrop, which first frees the
    // params registry handle whose datums live here); the Ref is released
    // before use (pquery precedent).
    let ctx: &'static MemoryContext = unsafe {
        let p = portal.borrow();
        &*(&**p.portalContext.as_ref().expect("portal has portalContext")
            as *const MemoryContext)
    };
    ctx.mcx()
}

/// With `admit_only` (the statement replay) Gravity's admission alone, and the executor is never started.
fn bind_plan(
    portal: &Portal<'static>,
    plan: types_portal::CachedPlanHandle,
    params: ParamListHandle,
    admit_only: bool,
) -> PgResult<gravity_entry_seams::BindOutcome> {
    use gravity_entry_seams::BindOutcome;
    // a utility statement is none of Gravity's
    if matches!(plancache::CachedPlanStmtList(plan), [s] if s.commandType == CmdType::CMD_UTILITY) {
        return Ok(BindOutcome::Bound(false));
    }
    if admit_only {
        return match gravity_entry_seams::admit::is_installed() {
            true => gravity_entry_seams::admit::call(portal, plan, params),
            false => Ok(BindOutcome::Bound(false)),
        };
    }
    match gravity_entry_seams::bind::call(portal, plan, params)? {
        BindOutcome::Bound(false) if matches!(plancache::CachedPlanStmtList(plan), [s] if plancache::plain_read(s)) => {
            pquery::PortalStartBound(portal, params)
        }
        other => Ok(other),
    }
}

/// A plan out of its portal, and its statement list there.
struct HeldPlan(types_portal::StmtListHandle, types_portal::CachedPlanHandle);

impl Drop for HeldPlan {
    fn drop(&mut self) {
        pquery::stmt_list::free(self.0);
        plancache::ReleaseCachedPlan(self.1);
    }
}

/// A SELECT can have several equivalent physical plans. If Gravity cannot
/// lower a particular shape, plan the original rewritten query again with
/// the offending method disabled, or specialize an unknown LIMIT.
/// No candidate may have started its executor or sent rows. `false`: none was admitted, and the portal holds the refused
/// plan again for its start to look further (pquery `start_other_plan`).
#[cold]
fn bind_alternative(
    portal: &Portal<'static>,
    source: CachedPlanSourceHandle,
    params: ParamListHandle,
    mut strategy: gravity_entry_seams::Replan,
    original: Box<types_error::PgError>,
    admit_only: bool,
) -> PgResult<bool> {
    use gravity_entry_seams::{BindOutcome, Replan};
    let initial = portal.borrow().cplan;
    let mut generic = plancache::CachedPlanIsSourceGeneric(initial).then_some(initial);
    let mut disabled = Vec::new();
    // the refused plan, out of the portal while another is tried there
    let mut kept = None;
    // One change normally suffices. A different join can itself expose
    // an unsupported shape, but never enumerate method combinations.
    for _ in 0..2 {
        match strategy {
            Replan::BindParameters => {
                if generic.take().is_none() || params == ParamListHandle::NULL {
                    break;
                }
            }
            Replan::Avoid(methods) => {
                let before = disabled.len();
                for &name in methods {
                    if !disabled.contains(&name) {
                        disabled.push(name);
                    }
                }
                if disabled.len() == before {
                    break;
                }
            }
        }
        check_for_interrupts()?;
        let refused = portal.borrow().cplan;
        let Some(candidate) = plancache::GetAlternativePlan(source, refused, params, generic, &disabled)? else { break };
        let plan = candidate.handle;
        let list = plancache::CachedPlanStmtList(plan);
        if !matches!(list, [s] if plancache::plain_read(s)) {
            plancache::ReleaseCachedPlan(plan);
            break;
        }
        // SAFETY: the new plan is pinned until this portal releases it.
        // Replace both handles before releasing the old plan. The original
        // Bind stopped before taking execution resources or setting a token.
        let stmts = unsafe { pquery::stmt_list::register(list) };
        let (old_stmts, old_plan) = {
            let mut p = portal.borrow_mut();
            let old = (p.stmts, p.cplan);
            (p.stmts, p.cplan) = (stmts, plan);
            old
        };
        if old_plan == initial {
            kept = Some(HeldPlan(old_stmts, old_plan));
        } else {
            pquery::stmt_list::free(old_stmts);
            plancache::ReleaseCachedPlan(old_plan);
        }
        let bound = bind_plan(portal, plan, params, admit_only);
        if !matches!(bound, Ok(BindOutcome::Alternative { .. })) {
            kept = None;
        }
        match bound? {
            BindOutcome::Bound(served) => {
                candidate.admitted();
                backend_status_seams::pgstat_report_plan_id::call(list[0].planId, false);
                if gravity_entry_seams::note_replanned::is_installed() {
                    let reason = if disabled.is_empty() { "custom plan" } else { &disabled.join(" ") };
                    gravity_entry_seams::note_replanned::call(reason);
                }
                return Ok(served);
            }
            BindOutcome::Alternative { strategy: next, .. } => strategy = next,
        }
    }
    if let Some(mut refused) = kept {
        // what was tried last goes with `refused`
        let mut p = portal.borrow_mut();
        std::mem::swap(&mut p.stmts, &mut refused.0);
        std::mem::swap(&mut p.cplan, &mut refused.1);
    }
    if admit_only { Err(original) } else { Ok(false) }
}

/// A Bind message's parameter format codes and parameter count.
fn read_param_formats<'mcx>(
    mcx: Mcx<'mcx>,
    input_message: &mut StringInfo<'_>,
) -> PgResult<(PgVec<'mcx, i16>, usize)> {
    let num_pformats = pqformat::pq_getmsgint(input_message, 2)? as usize;
    let mut pformats: PgVec<'mcx, i16> = PgVec::new_in(mcx);
    pformats.try_reserve_exact(num_pformats).map_err(|_| mcx.oom(num_pformats))?;
    for _ in 0..num_pformats {
        pformats.push(pqformat::pq_getmsgint(input_message, 2)? as i16);
    }

    let num_params = pqformat::pq_getmsgint(input_message, 2)? as usize;

    if num_pformats > 1 && num_pformats != num_params {
        return Err(ereport(ERROR)
            .errcode(ERRCODE_PROTOCOL_VIOLATION)
            .errmsg(format!(
                "bind message has {num_pformats} parameter formats but {num_params} parameters"
            ))
            .into_error()
            .into());
    }
    Ok((pformats, num_params))
}

/// The parameter values of a Bind message as the portal's parameter list:
/// each read in its format by its type's input or receive function, in the
/// portal's context. A client's Bind and the replay of recorded arguments
/// (`bind_recorded`) both build their list here.
fn bind_params(
    input_message: &mut StringInfo<'_>,
    psrc: CachedPlanSourceHandle,
    pformats: &[i16],
    num_params: usize,
    portal: &Portal<'static>,
    ctx_name: &str,
) -> PgResult<ParamListHandle> {
    let pmcx = portal_mcx(portal);
    let num_pformats = pformats.len();
    let params = if num_params > 0 {
        let param_types = plancache::CachedPlanParamTypes(psrc);
        let mut params: PgVec<'static, ParamExternData> = PgVec::new_in(pmcx);
        params.try_reserve_exact(num_params).map_err(|_| pmcx.oom(num_params))?;
        // C: char **knownTextValues = NULL (allocate on first use).
        let mut known_text_values: Option<Vec<Option<String>>> = None;

        let mut short_text = [0u8; 64];
        for paramno in 0..num_params {
            let frame = BindParamFrame {
                portal_name: ctx_name,
                paramno,
                value: core::cell::Cell::new(None),
            };
            let mut frame_cb = |e: &mut types_error::PgError| frame.add_context(e);
            // SAFETY: the guard is declared after `frame` and `frame_cb`, so it
            // pops the entry before either goes away (unwinding included).
            let _frame_guard = BindParamFrameGuard(unsafe {
                elog::push_context_frame_borrowed(&mut frame_cb, true)
            });
            // bind_param_error_callback (postgres.c): every error thrown while
            // processing this parameter carries a CONTEXT line; the textual
            // value rides only on the input-function call.
            let pctx = |e: Box<types_error::PgError>| {
                bind_param_error_context(e, ctx_name, paramno, None)
            };
            let ptype = param_types[paramno];
            let plength =
                pqformat::pq_getmsgint(input_message, 4).map_err(pctx)? as i32;
            let is_null = plength == -1;

            // postgres.c:1841: the parameter bytes are consumed BEFORE the
            // format code is consulted, so a short message is 08P01 even
            // under an unsupported format code.
            let raw: Option<&[u8]> = if is_null {
                None
            } else {
                Some(pqformat::pq_getmsgbytes(input_message, plength as usize).map_err(pctx)?)
            };

            let pformat: i16 = if num_pformats > 1 {
                pformats[paramno]
            } else if num_pformats > 0 {
                pformats[0]
            } else {
                0 /* default = text */
            };

            let pval = match pformat {
                0 => {
                    let (typinput, typioparam) =
                        lsyscache::typ::getTypeInputInfo(ptype).map_err(pctx)?;
                    let pstring = match raw {
                        None => None,
                        Some(raw) => Some(client_to_server_cstring(pmcx, raw, &mut short_text).map_err(pctx)?),
                    };
                    let cstr = pstring.as_ref().map(|v| {
                        CStr::from_bytes_with_nul(v.as_bytes())
                            .expect("client_to_server_cstring NUL-terminates")
                    });
                    let mut finfo = fmgr_seams::fmgr_info::call(typinput).map_err(pctx)?;
                    frame.value.set(cstr.map(|c| (c.as_ptr().cast::<u8>(), c.to_bytes().len())));
                    let v = types_fmgr::input_function_call(&mut finfo, cstr, typioparam, -1, pmcx);
                    frame.value.set(None);
                    let v = v.map_err(|e| {
                            let val = cstr.map(|c| String::from_utf8_lossy(c.to_bytes()).into_owned());
                            bind_param_error_context(
                                e,
                                ctx_name,
                                paramno,
                                val.as_deref(),
                            )
                        })?;
                    // If we might need to log parameters later, save a copy
                    // of the converted string (postgres.c:1879: decided
                    // AFTER the input call, which may itself have changed
                    // the GUC). C trims
                    // to maxlen + 2*MAX_MULTIBYTE_CHAR_LEN so
                    // BuildParamLogString can still include the ellipsis.
                    let maxlen = guc_tables::backing::log_parameter_max_length_on_error();
                    if maxlen != 0 {
                        if let Some(v) = cstr {
                            let s = String::from_utf8_lossy(v.to_bytes());
                            let kept = if maxlen < 0 {
                                s.into_owned()
                            } else {
                                let cap = maxlen as usize + 2 * 4; /* MAX_MULTIBYTE_CHAR_LEN */
                                let mut end = s.len().min(cap);
                                while end > 0 && !s.is_char_boundary(end) {
                                    end -= 1;
                                }
                                s[..end].to_string()
                            };
                            if known_text_values.is_none() {
                                known_text_values = Some(::mcx::std_vec_from_elem("MessageContext", None, num_params)?);
                            }
                            known_text_values.as_mut().expect("just set")[paramno] = Some(kept);
                        }
                    }
                    // The result may alias finfo's scratch (fc_textin's
                    // OutBuf), which dies with this arm — datumCopy into the
                    // portal context (C pallocs there directly).
                    copy_param_datum(pmcx, v, is_null, ptype).map_err(pctx)?
                }
                1 => {
                    let (typreceive, typioparam) =
                        lsyscache::typ::getTypeBinaryInputInfo(ptype).map_err(pctx)?;
                    let mut finfo = fmgr_seams::fmgr_info::call(typreceive).map_err(pctx)?;
                    match raw {
                        None => {
                            let v = types_fmgr::receive_function_call(
                                &mut finfo, None, typioparam, -1, pmcx,
                            )
                            .map_err(pctx)?;
                            copy_param_datum(pmcx, v, is_null, ptype).map_err(pctx)?
                        }
                        Some(raw) => {
                            // C's initReadOnlyStringInfo aliases the message buffer;
                            // no read-only StringInfo here, so copy the param bytes.
                            let mut pbuf =
                                StringInfo::with_capacity_in(pmcx, plength as usize + 1)?;
                            pbuf.append_bytes(raw)?;
                            let pval = types_fmgr::receive_function_call(
                                &mut finfo,
                                Some(&mut pbuf),
                                typioparam,
                                -1,
                                pmcx,
                            )
                            .map_err(pctx)?;
                            if pbuf.cursor != pbuf.len() {
                                return Err(pctx(Box::new(
                                    ereport(ERROR)
                                        .errcode(ERRCODE_INVALID_BINARY_REPRESENTATION)
                                        .errmsg(format!(
                                            "incorrect binary data format in bind parameter {}",
                                            paramno + 1
                                        ))
                                        .into_error()
                                        .with_funcname("exec_bind_message"),
                                ))
                                .into());
                            }
                            copy_param_datum(pmcx, pval, is_null, ptype).map_err(pctx)?
                        }
                    }
                }
                other => {
                    return Err(pctx(Box::new(
                        ereport(ERROR)
                            .errcode(ERRCODE_INVALID_PARAMETER_VALUE)
                            .errmsg(format!("unsupported format code: {other}"))
                            .into_error(),
                    ))
                    .into());
                }
            };

            // PARAM_FLAG_CONST so custom plans use the value (C).
            params.push(ParamExternData {
                value: pval,
                isnull: is_null,
                pflags: PARAM_FLAG_CONST,
                ptype,
            });
        }

        // Once all parameters have been received, prepare for printing them
        // in future errors, if configured to do so. (This is saved in the
        // portal, so that they'll appear when the query is executed later.)
        let param_values_str =
            if guc_tables::backing::log_parameter_max_length_on_error() != 0 {
                let known_refs: Vec<Option<&str>> = match &known_text_values {
                    Some(k) => k.iter().map(|o| o.as_deref()).collect(),
                    None => ::mcx::std_vec_from_elem("MessageContext", None, num_params)?,
                };
                nodes_params::build_param_log_string(
                    pmcx,
                    &params,
                    Some(&known_refs),
                    guc_tables::backing::log_parameter_max_length_on_error(),
                )?
            } else {
                None
            };

        let slice: &'static [ParamExternData] = params.leak();
        // SAFETY: the datums and the slice live in the portal context;
        // PortalDrop frees the handle before that context dies.
        let h = unsafe { types_portal::params::register(slice) };
        if let Some(s) = param_values_str {
            types_portal::params::set_param_values_str(h, std::rc::Rc::from(s.as_str()));
        }
        // Stored now so an error below reaches PortalDrop's registry cleanup.
        portal.borrow_mut().portalParams = h;
        h
    } else {
        ParamListHandle::NULL
    };
    Ok(params)
}

/// A Bind of the saved source `psrc` to recorded arguments (`args`: a Bind
/// message from its parameter format count to its last value), as
/// `exec_bind_message` binds a client's, in an unnamed portal dropped before
/// any Execute: the plan for the arguments is in the source's slot and
/// Gravity's admission of it is filed where a client's Bind files it. What
/// runs: the parameter types' input or receive functions and the planner (its
/// folding and selectivity estimates over the values). Not the statement's
/// key expressions nor ExecutorStart: Gravity only admits (`bind_plan`'s
/// `admit_only`). The portal's plan, and whether Gravity admitted it. The
/// caller is inside a transaction; an error leaves the portal to its abort.
fn bind_recorded(
    mcx: Mcx<'_>,
    psrc: CachedPlanSourceHandle,
    args: &[u8],
) -> PgResult<(types_portal::CachedPlanHandle, bool, u32)> {
    let mut msg = StringInfo::with_capacity_in(mcx, args.len() + 1)?;
    msg.append_bytes(args)?;
    let (pformats, num_params) = read_param_formats(mcx, &mut msg)?;
    if num_params != plancache::CachedPlanNumParams(psrc) {
        return Err(ereport(ERROR)
            .errcode(ERRCODE_PROTOCOL_VIOLATION)
            .errmsg(format!(
                "recorded arguments supply {} parameters, but the statement requires {}",
                num_params,
                plancache::CachedPlanNumParams(psrc)
            ))
            .into_error()
            .into());
    }
    // Never given its source: a portal without one is not parked at its drop.
    let portal = portalmem::CreatePortal("", true, true)?;
    let snap = snapmgr::GetTransactionSnapshot()?;
    snapmgr::PushActiveSnapshot(&snap)?;
    let params = bind_params(&mut msg, psrc, &pformats, num_params, &portal, "")?;
    pqformat::pq_getmsgend(&mut msg)?;
    let cplan = if params.is_null() {
        plancache::GetCachedPlan(psrc, params, None, QueryEnvHandle::NULL)?
    } else {
        plancache::GetBoundPlan(psrc, params)?.0
    };
    let stmt_slice = plancache::CachedPlanStmtList(cplan);
    // SAFETY: as in exec_bind_message: the plan's pin is the portal's until its drop.
    let stmts = if stmt_slice.is_empty() {
        types_portal::StmtListHandle::NULL
    } else {
        unsafe { pquery::stmt_list::register(stmt_slice) }
    };
    portalmem::PortalDefineQuery(
        &portal,
        None,
        plancache::CachedPlanQueryString(psrc),
        plancache::CachedPlanCommandTag(psrc),
        stmts,
        cplan,
    )?;
    snapmgr::PopActiveSnapshot()?;
    let served = if matches!(stmt_slice, [s] if plancache::plain_read(s)) {
        match bind_plan(&portal, cplan, params, true)? {
            gravity_entry_seams::BindOutcome::Bound(served) => served,
            gravity_entry_seams::BindOutcome::Alternative { strategy, error } => {
                bind_alternative(&portal, psrc, params, strategy, error, true)?
            }
        }
    } else {
        false
    };
    let nested = match stmt_slice {
        [s] if plancache::plain_read(s) => warm_bodies(s, params)?,
        _ => 0,
    };
    let plan = portal.borrow().cplan;
    portalmem::PortalDrop(&portal, false)?;
    Ok((plan, served, nested))
}

/// The SQL-language bodies `stmt` calls, planned and admitted ahead of their first call (`sql_functions_seams::warm_calls`).
/// The statements admitted.
fn warm_bodies<'s>(stmt: &'s PlannedStmt<'s>, params: ParamListHandle) -> PgResult<u32> {
    if !sql_functions_seams::warm_calls::is_installed() {
        return Ok(0);
    }
    sql_functions_seams::warm_calls::call(stmt, params)
}

pub fn exec_bind_message<'mcx>(
    mcx: Mcx<'mcx>,
    input_message: &mut StringInfo<'mcx>,
) -> PgResult<()> {
    let portal_name = owned_msg_string(mcx, input_message)?;
    let stmt_name = owned_msg_string(mcx, input_message)?;

    // postgres.c:1652 (built only when DEBUG2 is output, as C's ereport evaluates its message past errstart; H16 (a))
    if ::elog::message_level_is_interesting(DEBUG2) {
        ereport(DEBUG2)
            .errmsg_internal(format!(
                "bind {} to {}",
                if portal_name.is_empty() { "<unnamed>" } else { portal_name.as_str() },
                if stmt_name.is_empty() { "<unnamed>" } else { stmt_name.as_str() }
            ))
            .finish(loc(1652, "exec_bind_message"))?;
    }

    let psrc = lookup_plansource(stmt_name.as_str())?;
    let query_string = plancache::CachedPlanQueryString(psrc);
    let save_log_statement_stats = log_statement_stats();

    // C: `debug_query_string = psrc->query_string;` (exec_bind_message).
    let debug_query = elog::debug_query_string_scope(query_string);

    backend_status_seams::pgstat_report_activity::call(
        backend_status_seams::BackendState::STATE_RUNNING,
        Some(query_string),
    );
    let query_id = plancache::CachedPlanQueryId(psrc);
    if query_id != 0 {
        backend_status_seams::pgstat_report_query_id::call(query_id, false);
    }
    ps_status_seams::set_ps_display::call("BIND");

    if save_log_statement_stats {
        ResetUsage();
    }

    start_xact_command()?;
    crate::stmt_trace::probe("b.xact");

    // Where the parameter section starts, for the statement journal.
    let args_from = input_message.cursor;
    let (pformats, num_params) = read_param_formats(mcx, input_message)?;

    if num_params != plancache::CachedPlanNumParams(psrc) {
        return Err(ereport(ERROR)
            .errcode(ERRCODE_PROTOCOL_VIOLATION)
            .errmsg(format!(
                "bind message supplies {} parameters, but prepared statement \"{}\" requires {}",
                num_params,
                stmt_name.as_str(),
                plancache::CachedPlanNumParams(psrc)
            ))
            .into_error()
            .with_funcname("exec_bind_message")
            .into());
    }

    if xact::IsAbortedTransactionBlockState()
        && (!plancache::CachedPlanIsTransactionExitStmt(psrc) || num_params != 0)
    {
        return Err(aborted_xact_error("exec_bind_message"));
    }

    let mut reused = false;
    let portal = if portal_name.is_empty() {
        // Portal retention: drop the previous unnamed portal first (it may
        // itself park), then take this statement's parked shell if one
        // exists. The retained execution is only reused after GetCachedPlan
        // below returns the shell's own still-valid plan.
        if let Some(existing) = portalmem::GetPortalByName(Some("")) {
            portalmem::PortalDrop(&existing, false)?;
        }
        match portalmem::TakeParkedPortal(types_portal::PlanSourceHandle(psrc.0))? {
            Some(shell) => {
                reused = true;
                shell
            }
            None => portalmem::CreatePortal("", true, true)?,
        }
    } else {
        portalmem::CreatePortal(portal_name.as_str(), false, false)?
    };

    let mut name_spill = String::new();
    let ctx_name: &str = stored_portal_name(&portal, portal_name.as_str(), &mut name_spill);

    let mut snapshot_set = false;
    if num_params > 0 || plancache::CachedPlanRequiresSnapshot(psrc) {
        let snap = snapmgr::GetTransactionSnapshot()?;
        snapmgr::PushActiveSnapshot(&snap)?;
        snapshot_set = true;
    }

    let params = bind_params(input_message, psrc, &pformats, num_params, &portal, ctx_name)?;
    let args = args_from..input_message.cursor;

    // Set up another error callback so that all the parameters are logged if
    // we get an error during the rest of the BIND processing (C pushes
    // ParamsErrorCallback here and pops it after PortalSetResultFormat; the
    // propagation-pattern equivalent wraps the same span).
    let mut bind_tail = || -> PgResult<()> {
        let num_rformats = pqformat::pq_getmsgint(input_message, 2)? as usize;
        let mut rformats: PgVec<'mcx, i16> = PgVec::new_in(mcx);
        rformats.try_reserve_exact(num_rformats).map_err(|_| mcx.oom(num_rformats))?;
        for _ in 0..num_rformats {
            rformats.push(pqformat::pq_getmsgint(input_message, 2)? as i16);
        }

        pqformat::pq_getmsgend(input_message)?;
        crate::stmt_trace::probe("b.params");

        let kept = if stmt_name.is_empty() { repeat::current(psrc) } else { repeat::bindable(psrc) };
        let bound = !params.is_null() && kept;
        if bound {
            shared::before_bind(psrc, params)?;
        }
        let cplan = if bound {
            let (plan, hit) = plancache::GetBoundPlan(psrc, params)?;
            if hit {
                crate::stmt_trace::probe("b.reuse");
            }
            plan
        } else {
            plancache::GetCachedPlan(psrc, params, None, QueryEnvHandle::NULL)?
        };
        if kept {
            shared::keep_args(psrc, &input_message.as_bytes()[args.clone()]);
        }
        crate::stmt_trace::probe("b.plan");

        // Retained execution engages only against the shell's own plan:
        // any RevalidateCachedQuery invalidation (DDL, search_path, RLS
        // environment) replans into a fresh CachedPlan and misses this check.
        let retained = reused && portal.borrow().cplan == cplan;
        if retained {
            crate::stmt_trace::probe("b.retained");
            // The shell already pins this plan; drop the refcount just taken.
            plancache::ReleaseCachedPlan(cplan);
        } else {
            if reused {
                portalmem::ShedRetainedExecution(&portal);
            }
            let stmt_slice = plancache::CachedPlanStmtList(cplan);
            // SAFETY: the cplan refcount taken by GetCachedPlan pins stmt_slice until
            // PortalDrop releases it (which also frees this handle). NIL stays the
            // null handle (empty query string).
            let stmts = if stmt_slice.is_empty() {
                types_portal::StmtListHandle::NULL
            } else {
                unsafe { pquery::stmt_list::register(stmt_slice) }
            };
            // No fallible call between GetCachedPlan and PortalDefineQuery (C's
            // refcount-leak rule; the Copy stores in DefineQuery land first).
            portalmem::PortalDefineQuery(
                &portal,
                (!stmt_name.is_empty()).then(|| stmt_name.as_str()),
                query_string,
                plancache::CachedPlanCommandTag(psrc),
                stmts,
                cplan,
            )?;
            portal.borrow_mut().plansource = types_portal::PlanSourceHandle(psrc.0);
        }

        for stmt in plancache::CachedPlanStmtList(portal.borrow().cplan) {
            if stmt.planId != 0 {
                backend_status_seams::pgstat_report_plan_id::call(stmt.planId, false);
                break;
            }
        }

        if snapshot_set {
            snapmgr::PopActiveSnapshot()?;
        }

        // Gravity: if it takes the statement over it records a token on the
        // portal and a result descriptor (so PortalSetResultFormat still
        // populates portal.formats), and the incumbent PortalStart is skipped.
        if retained {
            // The retained executor holds its admission outside the memo.
            // Binding again would rebuild it before the guarded rearm.
            pquery::PortalStartParked(&portal, params)?;
        } else {
            let served = match bind_plan(&portal, cplan, params, false)? {
                gravity_entry_seams::BindOutcome::Bound(served) => served,
                gravity_entry_seams::BindOutcome::Alternative { strategy, error } => match plancache::CachedPlanStmtList(cplan) {
                    [s] if plancache::plain_read(s) => bind_alternative(&portal, psrc, params, strategy, error, false)?,
                    // the portal refuses it again and plans it anew: a read or a lock at its start, a write at its run (pquery
                    // `start_other_plan`, `run_replanned`)
                    [s] if plancache::replannable(s) => false,
                    _ => return Err(error),
                },
            };
            if !served {
                pquery::PortalStart(&portal, params, 0, None)?;
            }
        }
        crate::stmt_trace::probe("b.portalstart");

        pquery::PortalSetResultFormat(&portal, &rformats)?;
        Ok(())
    };
    let mut params_frame =
        move |e: &mut types_error::PgError| nodes_params::params_error_callback(e, ctx_name, params);
    // SAFETY: params_cb is dropped below, before params_frame goes out of
    // scope; on an unwind it drops first (declared after it).
    let params_cb = unsafe { ParamsErrorCallback::push(params, &mut params_frame) };
    let bound = bind_tail();
    drop(params_cb);
    bound.map_err(|e| nodes_params::params_error_context(e, ctx_name, params))?;

    if elog::config::where_to_send_output() == CommandDest::Remote {
        pqformat::pq_putemptymessage(pqmsg::BIND_COMPLETE)?;
    }
    crate::stmt_trace::probe("b.done");

    match check_log_duration(false) {
        (1, msec_str) => {
            ereport(LOG)
                .errmsg(format!("duration: {msec_str} ms"))
                .errhidestmt(true)
                .finish(loc(2065, "exec_bind_message"))?;
        }
        (2, msec_str) => {
            let name = if stmt_name.is_empty() { "<unnamed>" } else { stmt_name.as_str() };
            let sep = if portal_name.is_empty() { "" } else { "/" };
            let mut rep = ereport(LOG)
                .errmsg(format!(
                    "duration: {msec_str} ms  bind {name}{sep}{}: {query_string}",
                    portal_name.as_str()
                ))
                .errhidestmt(true);
            if let Some(detail) = errdetail_params(mcx, params)? {
                rep = rep.errdetail(detail);
            }
            rep.finish(loc(2070, "exec_bind_message"))?;
        }
        _ => {}
    }

    if save_log_statement_stats {
        ShowUsage("BIND MESSAGE STATISTICS")?;
    }

    debug_query.finish();
    Ok(())
}

pub(crate) fn owned_msg_string<'mcx>(
    mcx: Mcx<'mcx>,
    msg: &mut StringInfo<'_>,
) -> PgResult<PgString<'mcx>> {
    // Empty names in the extended protocol need no encoding conversion.
    // Require the terminator inside the message, never StringInfo's sentinel.
    if msg.as_bytes().get(msg.cursor) == Some(&0) {
        msg.cursor += 1;
        return Ok(PgString::new_in(mcx));
    }
    let s = pqformat::pq_getmsgstring(mcx, msg)?;
    // Non-UTF8 here means the string is in a non-UTF8 database encoding the
    // UTF-8 engine cannot honor (see non_utf8_query_error); C would carry
    // these bytes, so the honest report is 0A000, not a protocol violation.
    let text =
        core::str::from_utf8(s.as_bytes()).map_err(|_| crate::non_utf8_query_error())?;
    PgString::from_str_in(text, mcx).map_err(Into::into)
}

// Keep the terminated input private to this parameter. A later error
// context copies any text it needs before the next conversion.
fn client_to_server_cstring<'a, 'mcx>(
    mcx: Mcx<'mcx>,
    raw: &[u8],
    scratch: &'a mut [u8],
) -> PgResult<pqformat::PqString<'a, 'mcx>> {
    let mut v = match mbutils::pg_client_to_server(mcx, raw)? {
        Some(converted) => converted,
        None if raw.len() < scratch.len() => {
            scratch[..raw.len()].copy_from_slice(raw);
            scratch[raw.len()] = 0;
            return Ok(pqformat::PqString::Borrowed(&scratch[..=raw.len()]));
        }
        None => {
            let mut v: PgVec<'mcx, u8> = PgVec::new_in(mcx);
            v.try_reserve_exact(raw.len() + 1).map_err(|_| mcx.oom(raw.len() + 1))?;
            mcx::vec_append_bytes(&mut v, raw)?;
            v
        }
    };
    v.try_reserve_exact(1).map_err(|_| mcx.oom(1))?;
    v.push(0);
    Ok(pqformat::PqString::Converted(v))
}

pub fn exec_execute_message<'mcx>(
    mcx: Mcx<'mcx>,
    portal_name: &str,
    max_rows: i64,
) -> PgResult<()> {
    let mut dest = elog::config::where_to_send_output();
    if dest == CommandDest::Remote {
        dest = CommandDest::RemoteExecute;
    }

    let Some(portal) = portalmem::GetPortalByName(Some(portal_name)) else {
        return Err(ereport(ERROR)
            .errcode(ERRCODE_UNDEFINED_CURSOR)
            .errmsg(format!("portal \"{portal_name}\" does not exist"))
            .into_error()
            .into());
    };

    if portal.borrow().commandTag == CMDTAG_UNKNOWN {
        debug_assert!(portal.borrow().stmts.is_null());
        return tcop_dest::NullCommand(dest);
    }

    // sourceText/prepStmtName copied into MessageContext: the portal may be
    // destroyed during finish_xact_command (C's pstrdup pair).
    let (shared_source, shared_plan) = {
        let p = portal.borrow();
        (CachedPlanSourceHandle(p.plansource.0), p.cplan)
    };
    let (is_xact_command, source_text, prep_stmt_name) = {
        let p = portal.borrow();
        let stmts = p.stmts;
        let is_xact = !stmts.is_null()
            && pquery::stmt_list::with(stmts, IsTransactionStmtList);
        let src = PgString::from_str_in(
            p.sourceText.unwrap_or(""),
            mcx,
        )?;
        let prep = PgString::from_str_in(
            p.prepStmtName.as_ref().map(|s| s.as_str()).unwrap_or("<unnamed>"),
            mcx,
        )?;
        (is_xact, src, prep)
    };
    let source_text = source_text.as_str();
    let prep_stmt_name = prep_stmt_name.as_str();

    // C: `debug_query_string = sourceText;` (exec_execute_message) — the
    // MessageContext copy above outlives this frame, as C's pstrdup does.
    let debug_query = elog::debug_query_string_scope(source_text);

    backend_status_seams::pgstat_report_activity::call(
        backend_status_seams::BackendState::STATE_RUNNING,
        Some(source_text),
    );

    // D1 max_active_queries gate (docs/design/connection-scaling.md §D1):
    // the extended-protocol execution entry, gated exactly like
    // exec_simple_query — after activity reporting (waiters visible in
    // pg_stat_activity as active on MaxActiveQueries), before the
    // transaction/snapshot/locks (everything above is session-local portal
    // bookkeeping); the guard's drop releases on every exit path.
    let _admission = crate::admission::acquire_for_statement(|| {
        crate::admission::finishes_prepared(portal.borrow().commandTag)
    })?;

    {
        let stmts = portal.borrow().stmts;
        if !stmts.is_null() {
            pquery::stmt_list::with(stmts, |stmts| {
                if let Some(stmt) = stmts.iter().find(|s| unsafe { s.queryId.get() } != 0) {
                    backend_status_seams::pgstat_report_query_id::call(unsafe { stmt.queryId.get() }, false);
                }
                if let Some(stmt) = stmts.iter().find(|s| s.planId != 0) {
                    backend_status_seams::pgstat_report_plan_id::call(stmt.planId, false);
                }
            });
        }
    }

    let command_tag = portal.borrow().commandTag;
    let (cmdtagname, _len) = cmdtag::GetCommandTagNameAndLen(command_tag);
    ps_status_seams::set_ps_display::call(cmdtagname);

    let save_log_statement_stats = log_statement_stats();
    if save_log_statement_stats {
        ResetUsage();
    }

    tcop_dest::BeginCommand(command_tag, dest);

    let mut receiver = tcop_dest::CreateDestReceiver(dest);
    if dest == CommandDest::RemoteExecute {
        tcop_dest::SetRemoteDestReceiverParams(&mut receiver, portal.clone());
    }

    start_xact_command()?;
    crate::stmt_trace::probe("e.xact");

    let execute_is_fetch = !portal.borrow().atStart;

    let mut portal_params = portal.borrow().portalParams;
    let mut name_spill = String::new();
    let ctx_name: &str = stored_portal_name(&portal, portal_name, &mut name_spill);

    let mut was_logged = false;
    if check_log_statement_planned(&portal)? {
        let verb = if execute_is_fetch { "execute fetch from" } else { "execute" };
        let sep = if portal_name.is_empty() { "" } else { "/" };
        let mut rep = ereport(LOG)
            .errmsg(format!("{verb} {prep_stmt_name}{sep}{portal_name}: {source_text}"))
            .errhidestmt(true);
        if let Some(detail) = errdetail_params(mcx, portal_params)? {
            rep = rep.errdetail(detail);
        }
        rep.finish(loc(2231, "exec_execute_message"))?;
        was_logged = true;
    }

    if xact::IsAbortedTransactionBlockState() {
        let stmts = portal.borrow().stmts;
        let exit_ok = match stmts.is_null() {
            // the failed portal a simple transaction statement leaves has no list: its tag tells an exit
            true => matches!(cmdtag::GetCommandTagNameAndLen(command_tag).0, "COMMIT" | "ROLLBACK" | "PREPARE TRANSACTION"),
            false => pquery::stmt_list::with(stmts, IsTransactionExitStmtList),
        };
        if !exit_ok {
            return Err(aborted_xact_error("exec_execute_message"));
        }
    }

    check_for_interrupts()?;

    let max_rows = if max_rows <= 0 { FETCH_ALL } else { max_rows };

    let mut qc = QueryCompletion::default();
    // Okay to run the portal. Set the error callback so that parameters are
    // logged; they must have been saved during the bind phase (C pushes
    // ParamsErrorCallback around PortalRun).
    let run_params = portal_params;
    let mut params_frame = move |e: &mut types_error::PgError| {
        nodes_params::params_error_callback(e, ctx_name, run_params)
    };
    // SAFETY: params_cb is dropped below, before params_frame goes out of
    // scope; on an unwind it drops first (declared after it).
    let params_cb = unsafe { ParamsErrorCallback::push(run_params, &mut params_frame) };
    // Gravity: a served portal runs here (to completion, or to `max_rows` and
    // suspends holding its execution on the portal); else the incumbent runs.
    let completed = match gravity_entry_seams::execute::call(&portal, max_rows, &mut receiver) {
        Err(e) => Err(e),
        Ok(Some(Some(gqc))) => {
            qc = gqc;
            Ok(true)
        }
        Ok(Some(None)) => Ok(false),
        Ok(None) => pquery::PortalRun(
            &portal,
            max_rows,
            true, /* always top level */
            &mut receiver,
            None, /* altdest aliases dest, as in C */
            Some(&mut qc),
        ),
    };
    drop(params_cb);
    if completed.as_ref().is_err_and(|e| rejects_data(e)) {
        shared::after_execute(shared_source, shared_plan);
    }
    let completed = completed
        .map_err(|e| nodes_params::params_error_context(e, ctx_name, portal_params))?;
    crate::stmt_trace::probe("e.run");

    receiver.destroy();

    if completed {
        // Before the transaction can end under the portal.
        shared::after_execute(shared_source, shared_plan);
        if is_xact_command
            || (xact::MyXactFlags() & types_core::xact::XACT_FLAGS_NEEDIMMEDIATECOMMIT) != 0
        {
            finish_xact_command()?;

            // postgres.c:2304: the portal's storage went away with the
            // commit, so pretend there were no parameters.
            portal_params = types_portal::ParamListHandle::NULL;
        } else {
            xact::CommandCounterIncrement()?;

            xact::OrMyXactFlags(types_core::xact::XACT_FLAGS_PIPELINING);

            crate::simple_query::disable_statement_timeout()?;
        }

        crate::stmt_trace::probe("e.commit");
        tcop_dest::EndCommand(&qc, dest, false)?;
    } else {
        if elog::config::where_to_send_output() == CommandDest::Remote {
            pqformat::pq_putemptymessage(pqmsg::PORTAL_SUSPENDED)?;
        }
        xact::OrMyXactFlags(types_core::xact::XACT_FLAGS_PIPELINING);
    }

    match check_log_duration(was_logged) {
        (1, msec_str) => {
            ereport(LOG)
                .errmsg(format!("duration: {msec_str} ms"))
                .errhidestmt(true)
                .finish(loc(2343, "exec_execute_message"))?;
        }
        (2, msec_str) => {
            let verb = if execute_is_fetch { "execute fetch from" } else { "execute" };
            let sep = if portal_name.is_empty() { "" } else { "/" };
            let mut rep = ereport(LOG)
                .errmsg(format!(
                    "duration: {msec_str} ms  {verb} {prep_stmt_name}{sep}{portal_name}: {source_text}"
                ))
                .errhidestmt(true);
            if let Some(detail) = errdetail_params(mcx, portal_params)? {
                rep = rep.errdetail(detail);
            }
            rep.finish(loc(2348, "exec_execute_message"))?;
        }
        _ => {}
    }

    if save_log_statement_stats {
        ShowUsage("EXECUTE MESSAGE STATISTICS")?;
    }

    debug_query.finish();
    Ok(())
}

// An error of the values the statement met while it ran: its source and plan
// are as good as a completed execution's, and the next one meets it again.
pub(crate) fn rejects_data(e: &types_error::PgError) -> bool {
    use types_error::{errcode_to_category, ERRCODE_CARDINALITY_VIOLATION, ERRCODE_DATA_EXCEPTION};
    e.level() == ERROR
        && [ERRCODE_DATA_EXCEPTION, ERRCODE_CARDINALITY_VIOLATION].contains(&errcode_to_category(e.sqlstate()))
}

// check_log_statement (postgres.c), PlannedStmt-list flavor; the per-stmt
// probe is GetCommandLogLevel's T_PlannedStmt arm inlined (no Node wrapper
// exists for a bare PlannedStmt).
fn check_log_statement_planned(portal: &Portal<'static>) -> PgResult<bool> {
    use guc_tables::consts::{LOGSTMT_ALL, LOGSTMT_NONE};
    let log_statement = guc_tables::backing::log_statement();

    if log_statement == LOGSTMT_NONE {
        return Ok(false);
    }
    if log_statement == LOGSTMT_ALL {
        return Ok(true);
    }

    let stmts = portal.borrow().stmts;
    if stmts.is_null() {
        return Ok(false);
    }
    pquery::stmt_list::with(stmts, |stmts| {
        for stmt in stmts.iter() {
            if planned_stmt_log_level(stmt)? <= log_statement {
                return Ok(true);
            }
        }
        Ok(false)
    })
}

fn planned_stmt_log_level(stmt: &PlannedStmt<'_>) -> PgResult<i32> {
    use guc_tables::consts::{LOGSTMT_ALL, LOGSTMT_MOD};
    match stmt.commandType {
        CmdType::CMD_SELECT => Ok(LOGSTMT_ALL),
        CmdType::CMD_INSERT | CmdType::CMD_UPDATE | CmdType::CMD_DELETE | CmdType::CMD_MERGE => {
            Ok(LOGSTMT_MOD)
        }
        CmdType::CMD_UTILITY => utility_seams::get_command_log_level::call(
            stmt.utilityStmt.expect("CMD_UTILITY stmt has utilityStmt"),
        ),
        _ => Ok(LOGSTMT_ALL),
    }
}

fn IsTransactionStmtList(pstmts: &[PlannedStmt<'_>]) -> bool {
    if pstmts.len() == 1 {
        let pstmt = &pstmts[0];
        return pstmt.commandType == CmdType::CMD_UTILITY
            && pstmt.utilityStmt.map(|u| u.node_tag()) == Some(NodeTag::T_TransactionStmt);
    }
    false
}

fn IsTransactionExitStmtList(pstmts: &[PlannedStmt<'_>]) -> bool {
    if pstmts.len() == 1 {
        let pstmt = &pstmts[0];
        return pstmt.commandType == CmdType::CMD_UTILITY
            && IsTransactionExitStmt(pstmt.utilityStmt);
    }
    false
}

pub fn exec_describe_statement_message<'mcx>(mcx: Mcx<'mcx>, stmt_name: &str) -> PgResult<()> {
    start_xact_command()?;

    let psrc = lookup_plansource(stmt_name)?;

    debug_assert!(plancache::CachedPlanFixedResult(psrc));

    let result_desc = plancache::CachedPlanResultDesc(psrc);

    if xact::IsAbortedTransactionBlockState() && result_desc.is_some() {
        return Err(aborted_xact_error("exec_describe_statement_message"));
    }

    if elog::config::where_to_send_output() != CommandDest::Remote {
        return Ok(()); /* can't actually do anything... */
    }

    let param_types = plancache::CachedPlanParamTypes(psrc);
    let mut buf = pqformat::pq_beginmessage(mcx, pqmsg::PARAMETER_DESCRIPTION)?;
    pqformat::pq_sendint16(&mut buf, param_types.len() as u16)?;
    for &ptype in param_types {
        pqformat::pq_sendint32(&mut buf, ptype)?;
    }
    pqformat::pq_endmessage(buf)?;

    match result_desc {
        Some(desc) => {
            let tlist = plancache::CachedPlanGetTargetList(mcx, psrc, QueryEnvHandle::NULL)?;
            let mut rbuf = StringInfo::new_in(mcx)?;
            printtup::SendRowDescriptionMessage(&mut rbuf, &desc, &tlist, None)
        }
        None => pqformat::pq_putemptymessage(pqmsg::NO_DATA),
    }
}

pub fn exec_describe_portal_message<'mcx>(mcx: Mcx<'mcx>, portal_name: &str) -> PgResult<()> {
    start_xact_command()?;

    let Some(portal) = portalmem::GetPortalByName(Some(portal_name)) else {
        return Err(ereport(ERROR)
            .errcode(ERRCODE_UNDEFINED_CURSOR)
            .errmsg(format!("portal \"{portal_name}\" does not exist"))
            .into_error()
            .with_funcname("exec_describe_portal_message")
            .into());
    };

    if xact::IsAbortedTransactionBlockState() && portal.borrow().tupDesc.is_some() {
        return Err(aborted_xact_error("exec_describe_portal_message"));
    }

    if elog::config::where_to_send_output() != CommandDest::Remote {
        return Ok(()); /* can't actually do anything... */
    }

    // Gravity: a served SELECT portal answers RowDescription from the program's
    // output columns (gravity_wire); a served write portal has no tupDesc and
    // falls through to the NoData arm below.
    if gravity_entry_seams::describe::call(&portal)? {
        return Ok(());
    }

    let tup_desc = portal.borrow().tupDesc.clone();
    match tup_desc {
        Some(desc) => {
            let p = portal.borrow();
            let tlist = pquery::FetchPortalTargetList(mcx, &p)?;
            let formats = (!p.formats.is_empty()).then_some(&p.formats[..]);
            let mut rbuf = StringInfo::new_in(mcx)?;
            printtup::SendRowDescriptionMessage(&mut rbuf, &desc, &tlist, formats)
        }
        None => pqformat::pq_putemptymessage(pqmsg::NO_DATA),
    }
}

/// `bind_recorded` for the statement of a name, for tests.
#[cfg(test)]
pub(crate) fn bind_recorded_named(mcx: Mcx<'_>, stmt_name: &str, args: &[u8]) -> PgResult<bool> {
    bind_recorded(mcx, lookup_plansource(stmt_name)?, args).map(|(_, served, _)| served)
}

/// The plan-cache probe used by tests: (num_generic_plans, num_custom_plans)
/// of the named or unnamed source.
pub fn plan_cache_counts(stmt_name: &str) -> PgResult<(i64, i64)> {
    Ok(plancache::CachedPlanCounts(lookup_plansource(stmt_name)?))
}

#[cfg(test)]
mod bind_string_tests {
    use super::*;

    #[test]
    fn empty_name_requires_a_terminator_inside_the_message() {
        let context = MemoryContext::new("portal name");
        let m = context.mcx();
        let mut msg = StringInfo::from_vec(mcx::slice_in(m, b"\0name\0\0").unwrap()).unwrap();
        for (name, pos) in [("", 1), ("name", 6), ("", 7)] {
            assert_eq!(owned_msg_string(m, &mut msg).unwrap().as_str(), name);
            assert_eq!(msg.cursor, pos);
        }
        let error = owned_msg_string(m, &mut msg).err().unwrap();
        assert_eq!(error.sqlstate(), types_error::ERRCODE_PROTOCOL_VIOLATION);
        assert_eq!(msg.cursor, 7);
    }

    #[test]
    fn short_text_is_private_and_reterminated_after_a_longer_parameter() {
        mbutils::SetDatabaseEncoding(mbutils::pg_char_to_encoding("utf8")).unwrap();
        let context = MemoryContext::new("bind text");
        let m = context.mcx();
        let mut scratch = [0x7fu8; 64];
        for bytes in [&[b'x'; 63][..], b"7", b"", "Текст".as_bytes(), &[b'x'; 64], &[b'x'; 8195]] {
            let text = client_to_server_cstring(m, bytes, &mut scratch).unwrap();
            assert_eq!(matches!(text, pqformat::PqString::Borrowed(_)), bytes.len() < 64);
            assert_ne!(text.as_bytes().as_ptr(), bytes.as_ptr());
            assert_eq!(CStr::from_bytes_with_nul(text.as_bytes()).unwrap().to_bytes(), bytes);
        }
        for bytes in [b"a\xff", b"b\0"] {
            let error = client_to_server_cstring(m, bytes, &mut scratch).unwrap_err();
            assert_eq!(error.sqlstate(), types_error::ERRCODE_CHARACTER_NOT_IN_REPERTOIRE);
        }
    }
}

#[cfg(test)]
mod short_varlena_tests {
    use super::*;

    #[test]
    fn datum_copy_in_reads_any_header_form() {
        let ctx = mcx::MemoryContext::new("copy-any-test");
        let mcx = ctx.mcx();
        let short: [u8; 4] = [(4u8 << 1) | 0x01, b'a', b'b', b'c'];
        let out = datum_copy_in(mcx, Datum::from_usize(short.as_ptr() as usize), -1).unwrap();
        let p = out.as_usize() as *const u8;
        assert_eq!(unsafe { core::slice::from_raw_parts(p, 4) }, &short[..]);

        let mut long = ((4u32 + 3) << 2).to_ne_bytes().to_vec();
        long.extend_from_slice(b"abc");
        let out = datum_copy_in(mcx, Datum::from_usize(long.as_ptr() as usize), -1).unwrap();
        let p = out.as_usize() as *const u8;
        assert_eq!(unsafe { core::slice::from_raw_parts(p, 7) }, &long[..]);

        let mut ondisk = vec![0x01u8, 18];
        ondisk.extend_from_slice(&[0u8; 16]);
        let out = datum_copy_in(mcx, Datum::from_usize(ondisk.as_ptr() as usize), -1).unwrap();
        let p = out.as_usize() as *const u8;
        assert_eq!(unsafe { core::slice::from_raw_parts(p, 18) }, &ondisk[..]);
    }
}
