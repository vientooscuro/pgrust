// Byte-level extended-query sessions driven through the real message loop
// (SocketBackend -> dispatch -> exec_parse/bind/execute/describe) against the
// frozen live-PG 18.3 trace in fixtures/extended_query_trace.txt (captured by
// scripts/capture_extended_query_trace.py). Catalog access is faked at the
// syscache/fmgr boundary (int4 only); everything else is the shipped code.
use std::cell::{Cell, RefCell};
use std::sync::Once;

use mcx::MemoryContext;
use types_dest::CommandDest;
use types_fmgr::FmgrInfo;

use crate::main_loop::{error_recovery, run_one_iteration, LoopState};

const INT4OID: u32 = 23;
const INT4IN: u32 = 42;
const INT4OUT: u32 = 43;

thread_local! {
    static WIRE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static INPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static INPUT_POS: Cell<usize> = const { Cell::new(0) };
    // the query ids an analysis handed to the hook that takes them
    static QUERY_IDS: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
    // param_text_is_kept_when_the_input_function_enables_logging: int4in
    // flips log_parameter_max_length_on_error, int4out errors.
    static PARAM_LOG_PROBE: Cell<bool> = const { Cell::new(false) };
    static CURRENT_RESOWNER: Cell<types_resowner::ResourceOwner> =
        const { Cell::new(types_resowner::ResourceOwner::NULL) };
    static SNAPSHOT_REFS: RefCell<Vec<(types_resowner::ResourceOwner, usize)>> =
        const { RefCell::new(Vec::new()) };
    // High-water of MessageContext.used() over the session, sampled before
    // each reset: what one message left charged to the arena.
    static PEAK_MESSAGE_USED: Cell<usize> = const { Cell::new(0) };
}

// The process-wide stub set shared by every test module in this crate (the
// seam slots are set-once per process; tests.rs and switches.rs route here).
pub(crate) static LOCK_TIMEOUT_INDICATOR: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub(crate) static STMT_TIMEOUT_INDICATOR: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// Timer-thread stand-in for ProcessTimeoutInterrupt: armed, the first drain
// "posts" (the SIGALRM edge lands right after it); the next drain fires the
// pended StatementTimeoutHandler.
pub(crate) static TIMER_POST_ON_DRAIN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub(crate) static TIMER_POSTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
// The arming test's thread: the flags are process-global, the drains per
// session thread.
pub(crate) static TIMER_ARMED_THREAD: std::sync::Mutex<Option<std::thread::ThreadId>> =
    std::sync::Mutex::new(None);
// D380: the thread whose next drain delivers a late fire (cancel + the abort
// byte raised after ProcessInterrupts' top clear); the same set-once seam, so
// one stub serves both tests.
pub(crate) static LATE_FIRE: std::sync::Mutex<Option<std::thread::ThreadId>> =
    std::sync::Mutex::new(None);

pub(crate) fn install_timeout_drain_stub() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| timeout_seams::process_timeout_interrupt::set(timeout_drain_stub));
}

fn timeout_drain_stub() {
    use std::sync::atomic::Ordering::SeqCst;
    {
        let mut late = LATE_FIRE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *late == Some(std::thread::current().id()) {
            *late = None;
            // the fire as the drain sees it: its handler's cancel, and the byte raised after the top clear
            init_small::globals::SetQueryCancelPending(true);
            init_small::globals::SetAbortPending(true);
            return;
        }
    }
    if *TIMER_ARMED_THREAD.lock().unwrap() != Some(std::thread::current().id()) {
        return;
    }
    if TIMER_POSTED.swap(false, SeqCst) {
        STMT_TIMEOUT_INDICATOR.store(true, SeqCst);
        init_small::globals::SetQueryCancelPending(true);
        init_small::globals::SetInterruptPending(true);
    } else if TIMER_POST_ON_DRAIN.swap(false, SeqCst) {
        TIMER_POSTED.store(true, SeqCst);
        init_small::globals::SetInterruptPending(true);
    }
}

pub(crate) fn install_shared_stubs() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        use std::sync::atomic::Ordering;
        pg_sema_seams::pg_semaphore_create::set(|_| {});
        pg_sema_seams::pg_semaphore_reset::set(|_| {});
        pg_sema_seams::pg_semaphore_lock::set(|_| {});
        pg_sema_seams::pg_semaphore_unlock::set(|_| {});
        s_lock_seams::perform_spin_delay::set(|_| std::thread::yield_now());
        s_lock_seams::finish_spin_delay::set(|_| {});
        s_lock_seams::set_spins_per_delay::set(|_| {});
        s_lock_seams::update_spins_per_delay::set(|v| v);
        latch_seams::own_latch::set(|_| {});
        latch_seams::disown_latch::set(|_| {});
        latch_seams::set_latch::set(|_| {});
        latch_seams::set_latch_my_latch::set(|| {});
        latch_seams::wait_latch_my_latch::set(|_, _, _| 0);
        latch_seams::reset_latch_my_latch::set(|| {});
        waitevent_seams::pgstat_set_wait_event_storage::set(|_| {});
        waitevent_seams::pgstat_report_wait_start::set(|_| {});
        waitevent_seams::pgstat_report_wait_end::set(|| {});
        waitevent_seams::pgstat_reset_wait_event_storage::set(|| {});
        ipc_seams::on_shmem_exit::set(|_, _| {});
        // D2933: the stub exits as the real proc_exit does (an exit unwind);
        // a plain panic here would be C's abort() at the statement boundary
        ipc_seams::proc_exit::set(|code, _pid| {
            std::panic::panic_any(ipc::ProcExitThread { code })
        });
        deadlock_seams::init_dead_lock_checking::set(|| Ok(()));
        pmsignal_seams::register_postmaster_child_active::set(|| {});
        syncrep_seams::sync_rep_cleanup_at_proc_exit::set(|| {});
        condition_variable_seams::condition_variable_cancel_sleep::set(|| false);
        autovacuum_seams::wake_autovacuum_launcher::set(|| {});
        lock_seams::abort_strong_lock_acquire::set(|| {});
        lock_seams::get_awaited_lock_hashcode::set(|| None);
        lock_seams::lock_release_all::set(|_, _| lock::VirtualXactLockTableCleanup());
        lock_seams::lock_acquire_extended::set(|_, _, _, _, _, _| {
            Ok(types_storage::lock::LOCKACQUIRE_OK)
        });
        lock_seams::lock_release::set(|_, _, _| Ok(true));
        lock_seams::mark_lock_clear::set(|_, _| {});
        // No-op arm (lock/predicate test precedent): the ready path arms the
        // D3.4 idle-passivation one-shot whenever idle_passivate_timeout > 0
        // (default 60s), so session tests need the seam present.
        timeout_seams::enable_timeout_after::set(|_, _| Ok(()));
        timeout_seams::disable_timeouts::set(|_| {});
        timeout_seams::disable_all_timeouts::set(|_| Ok(()));
        timeout_seams::get_timeout_active::set(|_| false);
        timeout_seams::disable_timeout::set(|_, _| Ok(()));
        timeout_seams::get_timeout_indicator::set(|id, reset| {
            let slot = match id {
                timeout_seams::LOCK_TIMEOUT => &LOCK_TIMEOUT_INDICATOR,
                timeout_seams::STATEMENT_TIMEOUT => &STMT_TIMEOUT_INDICATOR,
                _ => return false,
            };
            if reset {
                slot.swap(false, Ordering::Relaxed)
            } else {
                slot.load(Ordering::Relaxed)
            }
        });
        timeout_seams::get_timeout_finish_time::set(|_| 0);
        shmem_seams::add_size::set(|a, b| Ok(a.checked_add(b).expect("size overflow")));
        shmem_seams::mul_size::set(|a, b| Ok(a.checked_mul(b).expect("size overflow")));
        shmem_seams::shmem_alloc::set(|size| {
            Ok(Box::leak(vec![0u8; size].into_boxed_slice()).as_mut_ptr())
        });
        transam_xlog_seams::recovery_in_progress::set(|| false);
        subtrans_seams::sub_trans_get_topmost_transaction::set(Ok);
        syscache_seams::relation_invalidates_snapshots_only::set(|_| false);
        syscache_seams::relation_has_sys_cache::set(|_| true);
        sinval_seams::receive_shared_invalid_messages::set(|_, _| Ok(()));
        xloginsert_seams::xlog_reset_insertion::set(|| {});
        twophase_seams::at_abort_twophase::set(|| {});
        transam_xlog_seams::set_xact_last_rec_end::set(|_| {});
        transam_xlog_seams::xlog_logical_info_active::set(|| false);
        transam_xlog_seams::xlog_standby_info_active::set(|| false);
        transam_xlog_seams::xact_last_rec_end::set(|| 0);
        inval_seams::accept_invalidation_messages::set(|| Ok(()));
        pgstat_seams::pgstat_set_session_end_cause_fatal::set(|| {});
        miscinit::init_seams();
        init_small::init_seams();
        // tcop's Bind / Describe / Execute / simple-query paths call the four gravity entry seams unguarded
        // (gravity_entry_seams): installed here as the server's startup installs them (seams_init ->
        // gravity_exec::init_seams), not stubbed, so these sessions run the entry the server runs.
        gravity_exec::init_seams();
    });
}

pub(crate) fn install_shared_proc_fixture() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        use init_small::globals as g;
        g::SetMaxConnections(64);
        g::set_max_worker_processes(2);
        g::SetMaxBackends(64 + 3 + 2 + 2 + 2);
        g::SetMyProcPid(778);
        g::SetMyDatabaseId(5);

        lwlock::CreateLWLocks(false).unwrap();
        lmgr_proc::init_seams();
        lmgr_proc::InitProcGlobal(&lmgr_proc::ProcGlobalConfig {
            autovacuum_worker_slots: 3,
            max_wal_senders: 2,
            max_prepared_xacts: 2,
            fastpath_lock_groups_per_backend: 1,
        });
        procsignal::ProcSignalShmemInit();
        procarray::init_seams();
        varsup::VarsupShmemInit();
        procarray::ProcArrayShmemInit();
        snapmgr::init_seams();
    });
}

fn install_proc_fixture() {
    install_shared_stubs();
    install_shared_proc_fixture();
    if !guc_tables::vars::plan_cache_mode.installed() {
        thread_local! {
            static PLAN_CACHE_MODE: Cell<i32> = const { Cell::new(0) };
        }
        guc_tables::vars::plan_cache_mode.install(guc_tables::GucVarAccessors {
            get: || PLAN_CACHE_MODE.with(Cell::get),
            set: |v| PLAN_CACHE_MODE.with(|c| c.set(v)),
        });
    }
}

fn install_xact_periphery_seams() {
    timestamp_seams::get_current_timestamp::set(|| 777_000_000);
    trigger_seams::after_trigger_begin_xact::set(|| Ok(()));
    trigger_seams::after_trigger_end_xact::set(|_| Ok(()));
    trigger_seams::after_trigger_fire_deferred::set(|| Ok(()));
    async_seams::pre_commit_notify::set(|| Ok(()));
    async_seams::at_commit_notify::set(|| Ok(()));
    async_seams::at_abort_notify::set(|| {});
    tablecmds_seams::pre_commit_on_commit_actions::set(|| Ok(()));
    tablecmds_seams::at_eoxact_on_commit_actions::set(|_| {});
    spi_seams::at_eoxact_spi::set(|_| Ok(()));
    spi_seams::spi_inside_nonatomic_context::set(|| false);
    be_fsstubs_seams::at_eoxact_large_object::set(|_| Ok(()));
    namespace_seams::at_eoxact_namespace::set(|_, _| {});
    catalog_index_seams::reset_reindex_state::set(|_| {});
    catalog_storage_seams::smgr_get_pending_deletes::set(|mcx, _for_commit| {
        Ok(mcx::PgVec::new_in(mcx))
    });
    catalog_storage_seams::smgr_do_pending_deletes::set(|_| Ok(()));
    catalog_storage_seams::smgr_do_pending_syncs::set(|_, _| Ok(()));
    combocid_seams::at_eoxact_combocid::set(|| {});
    multixact_seams::at_eoxact_multixact::set(|| {});
    pg_enum_seams::at_eoxact_enum::set(|| {});
    relcache_seams::at_eoxact_relation_cache::set(|_| Ok(()));
    typcache_seams::at_eoxact_type_cache::set(|| {});
    logical_seams::reset_logical_streaming_state::set(|| {});
    snapbuild_seams::snap_build_reset_exported_snapshot_state::set(|| {});
    parallel_seams::is_parallel_worker::set(|| false);
    parallel_seams::at_eoxact_parallel::set(|_| Ok(()));
    origin_seams::replorigin_session_origin::set(|| types_core::InvalidRepOriginId);
    origin_seams::replorigin_session_origin_lsn::set(|| 0);
    origin_seams::replorigin_session_origin_timestamp::set(|| 0);
    origin_seams::set_replorigin_session_origin_timestamp::set(|_| {});
    backend_status_seams::pgstat_report_xact_timestamp::set(|_| {});
    backend_status_seams::pgstat_report_query_id::set(|_, _| {});
    backend_status_seams::pgstat_report_plan_id::set(|_, _| {});
    backend_status_seams::pgstat_clear_backend_status_snapshot::set(|| {});
    if !guc_tables::vars::cpu_operator_cost.installed() {
        guc_tables::vars::cpu_operator_cost
            .install(guc_tables::GucVarAccessors { get: || 0.0025, set: |_| {} });
    }
    backend_status_seams::pgstat_report_activity::set(|_, _| {});
    backend_progress_seams::pgstat_progress_end_command::set(|| {});
    predicate_seams::pre_commit_check_for_serialization_failure::set(|| Ok(()));
    predicate_seams::check_table_for_serializable_conflict_in::set(|_rel| Ok(()));
    predicate_seams::transfer_predicate_locks_to_heap_relation::set(|_rel| Ok(()));
    predicate_seams::release_predicate_locks::set(|_, _| Ok(()));
    predicate_seams::register_predicate_locking_xid::set(|_| Ok(()));
    aio_seams::at_eoxact_aio::set(|_| {});
    aio_seams::pgaio_error_cleanup::set(|| {});
    logical_worker_seams::at_eoxact_logical_rep_workers::set(|_| {});
    ps_status_seams::set_ps_display::set(|_| {});
}

fn int4_type_shape() -> types_tuple::PgTypeShape {
    types_tuple::PgTypeShape {
        typlen: 4,
        typbyval: true,
        typalign: types_tuple::TYPALIGN_INT,
        typstorage: types_tuple::TYPSTORAGE_PLAIN,
        typcollation: 0,
    }
}

const INT8OID: u32 = 20;

const USER_FN: u32 = 16_400;

fn install_catalog_fixture() {
    syscache_seams::lookup_pg_type_shape::set(|typid| {
        Ok(match typid {
            INT4OID => Some(int4_type_shape()),
            INT8OID => Some(types_tuple::PgTypeShape {
                typlen: 8,
                typbyval: true,
                typalign: b'd' as i8,
                typstorage: types_tuple::TYPSTORAGE_PLAIN,
                typcollation: 0,
            }),
            25 => Some(types_tuple::PgTypeShape {
                typlen: -1,
                typbyval: false,
                typalign: b'i' as i8,
                typstorage: b'x' as i8,
                typcollation: 100,
            }),
            // date, for the SQLValueFunction EXPLAIN-shape test (no I/O
            // shape needed: EXPLAIN never renders a date value).
            1082 => Some(types_tuple::PgTypeShape {
                typlen: 4,
                typbyval: true,
                typalign: b'i' as i8,
                typstorage: types_tuple::TYPSTORAGE_PLAIN,
                typcollation: 0,
            }),
            _ => None,
        })
    });
    syscache_seams::pg_type_base_shape::set(|typid| {
        Ok(Some(syscache_seams::PgTypeBaseShape {
            typtype: if typid == 705 { b'p' as i8 } else { b'b' as i8 },
            typbasetype: 0,
            typtypmod: -1,
            typelem: 0,
            typsubscript: 0,
        }))
    });
    syscache_seams::pg_type_io_shape::set(|typid| {
        Ok(match typid {
            INT4OID => Some(syscache_seams::PgTypeIoShape {
                oid: INT4OID,
                typinput: INT4IN,
                typoutput: INT4OUT,
                typreceive: 2406,
                typsend: 2407,
                typmodin: 0,
                typmodout: 0,
                typelem: 0,
                typlen: 4,
                typbyval: true,
                typalign: b'i' as i8,
                typdelim: b',' as i8,
                typisdefined: true,
            }),
            INT8OID => Some(syscache_seams::PgTypeIoShape {
                oid: INT8OID,
                typinput: 460,
                typoutput: 461,
                typreceive: 2408,
                typsend: 2409,
                typmodin: 0,
                typmodout: 0,
                typelem: 0,
                typlen: 8,
                typbyval: true,
                typalign: b'd' as i8,
                typdelim: b',' as i8,
                typisdefined: true,
            }),
            25 => Some(syscache_seams::PgTypeIoShape {
                oid: 25,
                typinput: 46,
                typoutput: 47,
                typreceive: 2414,
                typsend: 2415,
                typmodin: 0,
                typmodout: 0,
                typelem: 0,
                typlen: -1,
                typbyval: false,
                typalign: b'i' as i8,
                typdelim: b',' as i8,
                typisdefined: true,
            }),
            _ => None,
        })
    });
    // Pre-SRF stubs kept verbatim (the trace fixture pins their exact cost
    // accounting); everything else resolves off the real builtin table.
    fmgr_seams::fmgr_info::set(|oid| match oid {
        INT4IN if PARAM_LOG_PROBE.get() => {
            Ok(FmgrInfo::new(int4in_enabling_param_logging, INT4IN, 1, true, false))
        }
        INT4OUT if PARAM_LOG_PROBE.get() => {
            Ok(FmgrInfo::new(int4out_failing, INT4OUT, 1, true, false))
        }
        INT4IN => Ok(FmgrInfo::new(adt_int::builtins::fc_int4in, INT4IN, 1, true, false)),
        INT4OUT => Ok(FmgrInfo::new(adt_int::builtins::fc_int4out, INT4OUT, 1, true, false)),
        2406 => Ok(FmgrInfo::new(adt_int::builtins::fc_int4recv, 2406, 1, true, false)),
        2407 => Ok(FmgrInfo::new(adt_int::builtins::fc_int4send, 2407, 1, true, false)),
        other => fmgr_core::fmgr_info(other),
    });
    syscache_seams::lookup_pg_proc_name_candidates::set(|mcx, proname| {
        let mut v = mcx::PgVec::new_in(mcx);
        match proname {
            "generate_series" => {
                let mut two = mcx::vec_with_capacity_in(mcx, 2)?;
                two.extend([INT4OID, INT4OID]);
                v.push(syscache_seams::PgProcCandidate {
                    oid: 1067,
                    pronamespace: 11,
                    pronargs: 2,
                    pronargdefaults: 0,
                    provariadic: 0,
                    proargtypes: two,
                });
                let mut three = mcx::vec_with_capacity_in(mcx, 3)?;
                three.extend([INT4OID, INT4OID, INT4OID]);
                v.push(syscache_seams::PgProcCandidate {
                    oid: 1066,
                    pronamespace: 11,
                    pronargs: 3,
                    pronargdefaults: 0,
                    provariadic: 0,
                    proargtypes: three,
                });
            }
            "count" => {
                v.push(syscache_seams::PgProcCandidate {
                    oid: 2803,
                    pronamespace: 11,
                    pronargs: 0,
                    pronargdefaults: 0,
                    provariadic: 0,
                    proargtypes: mcx::PgVec::new_in(mcx),
                });
            }
            "sum" => {
                let mut one = mcx::vec_with_capacity_in(mcx, 1)?;
                one.extend([INT4OID]);
                v.push(syscache_seams::PgProcCandidate {
                    oid: 2108,
                    pronamespace: 11,
                    pronargs: 1,
                    pronargdefaults: 0,
                    provariadic: 0,
                    proargtypes: one,
                });
            }
            // A user-made function (an OID past FirstNormalObjectId), never called: for the replay's user-code gate.
            "user_fn" => {
                let mut one = mcx::vec_with_capacity_in(mcx, 1)?;
                one.extend([INT4OID]);
                v.push(syscache_seams::PgProcCandidate {
                    oid: USER_FN,
                    pronamespace: 11,
                    pronargs: 1,
                    pronargdefaults: 0,
                    provariadic: 0,
                    proargtypes: one,
                });
            }
            _ => {}
        }
        Ok(v)
    });
    syscache_seams::pg_proc_proname::set(|funcid| {
        let name = match funcid {
            1066 | 1067 => "generate_series",
            2803 => "count",
            2108 => "sum",
            USER_FN => "user_fn",
            _ => return Ok(None),
        };
        let mut n = types_tuple::NameData::default();
        n.namestrcpy(name);
        Ok(Some(n))
    });
    syscache_seams::lookup_pg_proc_shape::set(|funcid| {
        Ok(match funcid {
            1066 | 1067 => Some(syscache_seams::PgProcShape {
                prolang: 12,
                prosecdef: false,
                proconfig_isnull: true,
                pronamespace: 11,
                prorettype: INT4OID,
                provariadic: 0,
                prosupport: 3994,
                pronargs: if funcid == 1066 { 3 } else { 2 },
                prokind: b'f' as i8,
                provolatile: b'i' as i8,
                proparallel: b's' as i8,
                proretset: true,
                proisstrict: true,
                proleakproof: false,
            }),
            2803 | 2108 => Some(syscache_seams::PgProcShape {
                prolang: 12,
                prosecdef: false,
                proconfig_isnull: true,
                pronamespace: 11,
                prorettype: INT8OID,
                provariadic: 0,
                prosupport: 0,
                pronargs: if funcid == 2108 { 1 } else { 0 },
                prokind: b'a' as i8,
                provolatile: b'i' as i8,
                proparallel: b's' as i8,
                proretset: false,
                proisstrict: false,
                proleakproof: false,
            }),
            USER_FN => Some(syscache_seams::PgProcShape {
                prolang: 14,
                prosecdef: false,
                proconfig_isnull: true,
                pronamespace: 11,
                prorettype: INT4OID,
                provariadic: 0,
                prosupport: 0,
                pronargs: 1,
                prokind: b'f' as i8,
                provolatile: b'i' as i8,
                proparallel: b's' as i8,
                proretset: false,
                proisstrict: true,
                proleakproof: false,
            }),
            _ => None,
        })
    });
    syscache_seams::pg_proc_cost_shape::set(|funcid| {
        Ok(Some(syscache_seams::PgProcCostShape {
            procost: 1.0,
            prorows: if funcid == 1066 || funcid == 1067 { 1000.0 } else { 0.0 },
            prosupport: if funcid == 1066 || funcid == 1067 { 3994 } else { 0 },
        }))
    });
    syscache_seams::pg_type_typtype::set(|_| Ok(Some(b'b' as i8)));
    aclchk_seams::object_aclcheck::set(|_, _, _, _| Ok(0));
    // ExecInitAgg's component-fn ACL checks look up the aggregate owner;
    // the owner value is inert here since object_aclcheck is stubbed OK.
    syscache_seams::lookup_pg_proc_secdef::set(|_| {
        Ok(Some(syscache_seams::PgProcSecdefShape {
            proowner: 10, // BOOTSTRAP_SUPERUSERID
            prosecdef: false,
            proconfig: None,
        }))
    });
    syscache_seams::pg_aggregate_agginitval::set(|mcx, aggfnoid| {
        Ok(match aggfnoid {
            2803 => Some(Some(mcx::PgString::from_str_in("0", mcx)?)),
            2108 => Some(None),
            _ => None,
        })
    });
    syscache_seams::pg_proc_result_arrays::set(|_, _| {
        Ok(Some(syscache_seams::PgProcResultArraysShape {
            proallargtypes: None,
            proargmodes: None,
            proargnames: None,
        }))
    });
    syscache_seams::lookup_pg_aggregate_shape::set(|aggfnoid| {
        Ok(matches!(aggfnoid, 2803 | 2108).then_some(syscache_seams::PgAggregateShape {
            aggkind: b'n' as i8,
            aggnumdirectargs: 0,
            aggtransfn: if aggfnoid == 2108 { 1841 } else { 1219 },
            aggfinalfn: 0,
            aggcombinefn: 463,
            aggserialfn: 0,
            aggdeserialfn: 0,
            aggfinalextra: false,
            aggfinalmodify: b'r' as i8,
            aggsortop: 0,
            aggtranstype: INT8OID,
            aggmtransfn: 0,
            aggminvtransfn: 0,
            aggmfinalfn: 0,
            aggmfinalextra: false,
            aggmfinalmodify: b'r' as i8,
            aggmtranstype: 0,
            aggtransspace: 0,
        }))
    });
    // Gravity binds every call it lowers, aggregates included (fmgr_info on aggfnoid): the
    // pg_proc rows of count(*) / sum(int4), prosrc aggregate_dummy (pg_proc.dat 2803 / 2108).
    syscache_seams::lookup_pg_proc_fmgr::set(|funcid| {
        Ok(matches!(funcid, 2803 | 2108).then_some(syscache_seams::PgProcFmgrShape {
            prolang: 12,
            prorettype: INT8OID,
            pronargs: if funcid == 2108 { 1 } else { 0 },
            proisstrict: false,
            proretset: false,
            prosecdef: false,
            proconfig_isnull: true,
            xmin: 0,
            tid: Default::default(),
        }))
    });
    syscache_seams::lookup_pg_proc_prosrc::set(|cx, funcid| {
        Ok(match funcid {
            2803 | 2108 => Some(mcx::PgString::from_str_in("aggregate_dummy", cx)?),
            _ => None,
        })
    });
    mbutils_seams::server_to_client_conversion_needed::set(|| false);
    mbutils_seams::pg_server_to_client::set(|_, _| Ok(None));
}

pub(crate) fn install_fixtures() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        std::env::set_var("PGRUST_TZDIR", "/usr/share/zoneinfo");
        install_proc_fixture();
        install_xact_periphery_seams();
        install_catalog_fixture();

        crate::init_seams();
        pqcomm::init_seams();
        scan_fgram::init_seams();
        parser_seams::raw_parser::set(|mcx, q, mode| {
            let list = gram_core::raw_parser(mcx, q, mode)?;
            let mut v = mcx::PgVec::new_in(mcx);
            v.try_reserve_exact(list.len()).map_err(|_| mcx.oom(list.len()))?;
            for n in list.iter() {
                let rs = n.as_raw_stmt().expect("raw_parser yields RawStmt");
                v.push(types_nodes::rawnodes::RawStmt {
                    stmt: rs.stmt,
                    stmt_location: rs.stmt_location,
                    stmt_len: rs.stmt_len,
                });
            }
            Ok(v)
        });
        parse_expr::init_seams();
        parser_analyze::init_seams();
        rewrite_handler::init_seams();
        planner::init_seams();
        // generate_series row estimates ride clauses_seams::estimate_expression_value
        clauses::init_seams();
        execmain::init_seams();
        // The row executor is deleted: the query descs are the Gravity entry's (seams_init's order: execmain's support
        // answers first, then the entry, which keeps them as its Prev).
        gravity_exec::admit::entry::init_seams();
        xact::init_seams();
        elog::init_seams();
        utility::init_seams();
        prepare::init_seams();
        plancache::init_seams();
        pquery::init_seams();
        lsyscache::init_seams();
        tuplestore::init_seams();
        guc_tables::init_seams();
        guc_tables::option_sets::archive_mode_options.install(&[]);
        guc_tables::option_sets::dynamic_shared_memory_options.install(&[]);
        guc_tables::option_sets::io_method_options.install(&[]);
        guc_tables::option_sets::wal_sync_method_options.install(&[]);
        guc::init_seams();
        variable::init_seams();
        pgtz::init_seams();
        scalar_seams::parse_bool::set(|value| match value.to_ascii_lowercase().as_str() {
            "on" | "true" | "yes" | "1" => Some(true),
            "off" | "false" | "no" | "0" => Some(false),
            _ => None,
        });
        aclchk_seams::pg_parameter_aclcheck_set::set(|_, _| Ok(true));
        mbutils_seams::get_database_encoding::set(|| 6 /* UTF8 */);
        // Stateful stand-ins: remember/forget must pair on the same owner, as
        // the real resowner enforces (pins the PortalRun owner-switch fix).
        resowner_seams::current_resource_owner::set(|| CURRENT_RESOWNER.with(|c| c.get()));
        resowner_seams::set_current_resource_owner::set(|owner| {
            CURRENT_RESOWNER.with(|c| c.set(owner))
        });
        resowner_seams::top_transaction_resource_owner::set(|| {
            types_resowner::ResourceOwner::from_parts(7, 7)
        });
        resowner_seams::resource_owner_enlarge::set(|_| Ok(()));
        resowner_seams::resource_owner_remember_snapshot::set(|owner, snapshot| {
            SNAPSHOT_REFS.with(|v| v.borrow_mut().push((owner, std::rc::Rc::as_ptr(&snapshot) as usize)));
        });
        resowner_seams::resource_owner_forget_snapshot::set(|owner, snapshot| {
            let key = (owner, std::rc::Rc::as_ptr(&snapshot) as usize);
            SNAPSHOT_REFS.with(|v| {
                let mut v = v.borrow_mut();
                let i = v
                    .iter()
                    .rposition(|&e| e == key)
                    .unwrap_or_else(|| panic!("snapshot not owned by {owner:?}"));
                v.remove(i);
            });
        });
        resowner_portal_seams::resource_owner_create_portal::set(|| {
            types_resowner::ResourceOwner::from_parts(1, 1)
        });
        resowner_portal_seams::resource_owner_release::set(|_, _, _, _| {});
        resowner_portal_seams::resource_owner_delete::set(|_| {});
        // C PortalCleanup (portalcmds.c), executor half: shut the query down so
        // its registered snapshot is released (the portalcmds unit owns the
        // real hook).
        portalcmds_seams::portal_cleanup::set(|portal| {
            let (qd, failed) = {
                let mut p = portal.borrow_mut();
                (
                    core::mem::replace(&mut p.queryDesc, types_portal::QueryDescHandle::NULL),
                    p.status == types_portal::PortalStatus::PORTAL_FAILED,
                )
            };
            if !qd.is_null() {
                if !failed {
                    let save = CURRENT_RESOWNER.with(|c| c.get());
                    let owner = portal.borrow().resowner;
                    if !owner.is_null() {
                        CURRENT_RESOWNER.with(|c| c.set(owner));
                    }
                    let r = (|| -> types_error::PgResult<()> {
                        execmain_seams::executor_finish::call(qd)?;
                        execmain_seams::executor_end::call(qd)?;
                        execmain_seams::free_query_desc::call(qd);
                        Ok(())
                    })();
                    CURRENT_RESOWNER.with(|c| c.set(save));
                    r?;
                } else {
                    execmain_seams::release_query_desc::call(qd);
                }
            }
            Ok(())
        });

        be_secure_seams::secure_read::set(|buf| {
            INPUT.with(|q| {
                let q = q.borrow();
                let pos = INPUT_POS.with(Cell::get);
                let n = (q.len() - pos).min(buf.len());
                buf[..n].copy_from_slice(&q[pos..pos + n]);
                INPUT_POS.with(|c| c.set(pos + n));
                Ok(Ok(n))
            })
        });
        be_secure_seams::secure_write::set(|buf| {
            WIRE.with(|w| w.borrow_mut().extend_from_slice(buf));
            Ok(Ok(buf.len()))
        });
        be_secure_seams::set_port_noblock::set(|_| true);
    });

    thread_local! {
        static THREAD_UP: Cell<bool> = const { Cell::new(false) };
    }
    if !THREAD_UP.get() {
        init_small::globals::SetMyProcPid(778);
        miscinit::InitProcessLocalLatch().expect("local latch");
        lmgr_proc::InitProcess(types_core::BackendType::Backend).expect("InitProcess");
        procarray::ProcArrayAdd(lmgr_proc::MyProc().unwrap()).expect("ProcArrayAdd");
        portalmem::EnablePortalManager();
        miscinit::SetUserIdAndSecContext(types_core::BOOTSTRAP_SUPERUSERID, 0);
        guc::initialize_guc_options().unwrap();
        pqcomm::pq_init_buffers().unwrap();
        elog::config::set_where_to_send_output(CommandDest::Remote);
        THREAD_UP.set(true);
    }
}

// PostgresMain's for(;;) body (postgres_main_inner), test rendering: same
// dispatch + error-recovery discipline, terminated by the EOF proc_exit.
fn run_session(input: Vec<u8>) -> Vec<u8> {
    WIRE.with(|w| w.borrow_mut().clear());
    INPUT.with(|q| *q.borrow_mut() = input);
    INPUT_POS.with(|c| c.set(0));
    PEAK_MESSAGE_USED.with(|c| c.set(0));
    elog::config::set_where_to_send_output(CommandDest::Remote);

    let mut message_context = MemoryContext::new_bump("MessageContext-test");
    let mut state = LoopState {
        send_ready_for_query: true,
        idle_in_transaction_timeout_enabled: false,
        idle_session_timeout_enabled: false,
        idle_passivate_timeout_enabled: false,
        log_defer_before: None,
    };

    for _ in 0..200 {
        PEAK_MESSAGE_USED.with(|c| c.set(c.get().max(message_context.used())));
        message_context.reset();
        let mcx = message_context.mcx();
        let step = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_one_iteration(mcx, &mut state)
        }));
        let step = match step {
            Ok(step) => step,
            // D2933: the EOF proc_exit(0) leaves the statement boundary as
            // its exit unwind; anything else goes on
            Err(payload) => {
                if payload
                    .downcast_ref::<ipc::ProcExitThread>()
                    .is_some_and(|e| e.code == 0)
                {
                    break;
                }
                std::panic::resume_unwind(payload);
            }
        };
        match step {
            Ok(()) => {}
            Err(err) => {
                if err.message.contains("proc_exit(0)") {
                    break;
                }
                assert!(
                    err.level() < types_error::FATAL,
                    "session died: {}",
                    err.message
                );
                error_recovery(&err, &mut state, true).expect("error recovery settles");
                if !crate::ignore_till_sync() {
                    state.send_ready_for_query = true;
                }
            }
        }
    }

    WIRE.with(|w| w.borrow().clone())
}

fn msg(t: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![t];
    v.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
    v.extend_from_slice(body);
    v
}

fn cstr(s: &str) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.push(0);
    v
}

fn parse_msg(name: &str, query: &str, oids: &[u32]) -> Vec<u8> {
    let mut b = cstr(name);
    b.extend(cstr(query));
    b.extend((oids.len() as u16).to_be_bytes());
    for o in oids {
        b.extend(o.to_be_bytes());
    }
    msg(b'P', &b)
}

fn bind_msg(portal: &str, stmt: &str, params: &[&[u8]]) -> Vec<u8> {
    let mut b = cstr(portal);
    b.extend(cstr(stmt));
    b.extend(0u16.to_be_bytes()); /* all-text param formats */
    b.extend((params.len() as u16).to_be_bytes());
    for p in params {
        b.extend((p.len() as i32).to_be_bytes());
        b.extend(*p);
    }
    b.extend(0u16.to_be_bytes()); /* all-text result formats */
    msg(b'B', &b)
}

// Bind with one binary (format=1) param format and one binary result format,
// broadcast to all params/columns (protocol's single-format-code shorthand).
fn bind_msg_binary(portal: &str, stmt: &str, params: &[&[u8]]) -> Vec<u8> {
    let mut b = cstr(portal);
    b.extend(cstr(stmt));
    b.extend(1u16.to_be_bytes()); /* 1 param format code ... */
    b.extend(1i16.to_be_bytes()); /* ... = binary */
    b.extend((params.len() as u16).to_be_bytes());
    for p in params {
        b.extend((p.len() as i32).to_be_bytes());
        b.extend(*p);
    }
    b.extend(1u16.to_be_bytes()); /* 1 result format code = binary */
    b.extend(1i16.to_be_bytes());
    msg(b'B', &b)
}

fn execute_msg(portal: &str, max_rows: i32) -> Vec<u8> {
    let mut b = cstr(portal);
    b.extend(max_rows.to_be_bytes());
    msg(b'E', &b)
}

fn describe_msg(kind: u8, name: &str) -> Vec<u8> {
    let mut b = vec![kind];
    b.extend(cstr(name));
    msg(b'D', &b)
}

fn sync_msg() -> Vec<u8> {
    msg(b'S', &[])
}

// Splits a server byte stream into (msgtype, body) frames.
fn frames(wire: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < wire.len() {
        let t = wire[i];
        let len = u32::from_be_bytes(wire[i + 1..i + 5].try_into().unwrap()) as usize;
        out.push((t, wire[i + 5..i + 1 + len].to_vec()));
        i += 1 + len;
    }
    out
}

// Batches replayed against fixtures/extended_query_trace.txt; MUST stay in
// lockstep with scripts/capture_extended_query_trace.py.
fn scripted_batches() -> Vec<(&'static str, Vec<u8>)> {
    let cat = |parts: &[Vec<u8>]| parts.concat();
    vec![
        (
            "unnamed_param_select",
            cat(&[
                parse_msg("", "SELECT $1", &[INT4OID]),
                bind_msg("", "", &[b"42"]),
                execute_msg("", 0),
                sync_msg(),
            ]),
        ),
        (
            "named_parse_describe",
            cat(&[
                parse_msg("s1", "SELECT $1", &[INT4OID]),
                describe_msg(b'S', "s1"),
                sync_msg(),
            ]),
        ),
        (
            "named_bind_exec_1",
            cat(&[bind_msg("", "s1", &[b"42"]), execute_msg("", 0), sync_msg()]),
        ),
        (
            "named_bind_exec_2",
            cat(&[bind_msg("", "s1", &[b"7"]), execute_msg("", 0), sync_msg()]),
        ),
        (
            "empty_query",
            cat(&[parse_msg("", "", &[]), bind_msg("", "", &[]), execute_msg("", 0), sync_msg()]),
        ),
        (
            "row_count_suspension",
            cat(&[
                parse_msg("", "SELECT $1", &[INT4OID]),
                bind_msg("", "", &[b"42"]),
                execute_msg("", 1),
                execute_msg("", 1),
                sync_msg(),
            ]),
        ),
        (
            "describe_portal",
            cat(&[
                parse_msg("", "SELECT $1", &[INT4OID]),
                bind_msg("", "", &[b"42"]),
                describe_msg(b'P', ""),
                execute_msg("", 0),
                sync_msg(),
            ]),
        ),
        (
            "bind_missing_stmt_skip_till_sync",
            cat(&[bind_msg("", "nope", &[b"1"]), execute_msg("", 0), sync_msg()]),
        ),
        (
            "binary_param_and_result",
            cat(&[
                parse_msg("", "SELECT $1", &[INT4OID]),
                bind_msg_binary("", "", &[&42i32.to_be_bytes()]),
                execute_msg("", 0),
                sync_msg(),
            ]),
        ),
    ]
}

fn fixture_replies() -> Vec<(String, Vec<u8>)> {
    include_str!("../fixtures/extended_query_trace.txt")
        .lines()
        .map(|line| {
            let (name, hex) = line.split_once('\t').expect("name<TAB>hex");
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect();
            (name.to_string(), bytes)
        })
        .collect()
}

// One field of a v3 ErrorResponse body.
fn error_field(body: &[u8], code: u8) -> Option<String> {
    let mut i = 0;
    while i < body.len() && body[i] != 0 {
        let f = body[i];
        let end = body[i + 1..].iter().position(|&b| b == 0).unwrap() + i + 1;
        if f == code {
            return Some(String::from_utf8_lossy(&body[i + 1..end]).into_owned());
        }
        i = end + 1;
    }
    None
}

#[test]
fn unnamed_select_reuses_only_the_matching_custom_plan() {
    install_fixtures();
    let mut input = Vec::new();
    for value in [b"42", b"42", b"43", b"43"] {
        input.extend(parse_msg("", "select $1", &[INT4OID]));
        input.extend(bind_msg("", "", &[value]));
        input.extend(execute_msg("", 0));
        input.extend(sync_msg());
    }
    let all = frames(&run_session(input));
    let rows: Vec<_> = all.iter().filter(|(t, _)| *t == b'D')
        .map(|(_, body)| &body[6..]).collect();
    assert_eq!(rows, [b"42", b"42", b"43", b"43"]);
    assert_eq!(crate::extended_query::plan_cache_counts("").unwrap(), (0, 2));
}

// A simple Query ends the unnamed statement for the protocol (a Bind of it is 26000, as in C), but its source is parked:
// the same text parsed again takes it back with its plan (a driver's BEGIN / ROLLBACK around every request).
#[test]
fn unnamed_select_is_parked_over_a_simple_query() {
    install_fixtures();
    let mut input = Vec::new();
    for _ in 0..3 {
        input.extend(simple_query_msg("SET pgrust.point_path = off"));
        input.extend(parse_msg("", "select $1", &[INT4OID]));
        input.extend(bind_msg("", "", &[b"42"]));
        input.extend(execute_msg("", 0));
        input.extend(sync_msg());
    }
    let all = frames(&run_session(input));
    assert_eq!(all.iter().filter(|(t, _)| *t == b'D').count(), 3);
    assert!(all.iter().all(|(t, _)| *t != b'E'));
    assert_eq!(crate::extended_query::plan_cache_counts("").unwrap(), (0, 1));
}

fn unnamed_over_discard_all(sql: &str) -> i64 {
    install_fixtures();
    lock::InitLockManagerAccess(); // LockReleaseAll's table
    let mut input = simple_query_msg("DISCARD ALL");
    // a new value last: a source taken back holds two custom plans, a fresh one only its own
    for arg in [b"42", b"42", b"43"] {
        input.extend(parse_msg("s1", "select $1", &[INT4OID]));
        input.extend(sync_msg());
        input.extend([parse_msg("", sql, &[INT4OID]), bind_msg("", "", &[arg]), execute_msg("", 0), sync_msg()].concat());
        if arg != b"43" {
            input.extend(simple_query_msg("DISCARD ALL"));
            input.extend([bind_msg("", "s1", &[b"42"]), sync_msg()].concat());
        }
    }
    let all = frames(&run_session(input));
    let codes: Vec<_> = all.iter().filter(|(t, _)| *t == b'E').map(|(_, b)| error_field(b, b'C').unwrap()).collect();
    assert_eq!(codes, ["26000", "26000"], "the named statement is gone after each");
    assert_eq!(all.iter().filter(|(t, _)| *t == b'D').count(), 3);
    crate::extended_query::plan_cache_counts("").unwrap().1
}

#[test]
fn discard_all_drops_named_statements_and_keeps_the_parked_plan() {
    assert_eq!(unnamed_over_discard_all("select $1"), 2);
}

#[test]
fn discard_all_keeps_no_statement_with_a_session_literal() {
    // a bit string's input is not among those known to read nothing (`QueryHasSessionLiteral`), as a date's is not
    assert_eq!(unnamed_over_discard_all("select $1 where B'1' is not null"), 1);
}

// A statement that fails while it runs inside a block (a driver's BEGIN / ROLLBACK around every request) is parked by
// the ROLLBACK like a successful one: the same text parsed again takes its plan back and fails the same way.
#[test]
fn unnamed_select_failing_in_a_block_is_parked_over_the_rollback() {
    install_generate_series_fixture();
    let mut input = Vec::new();
    for i in 0..3 {
        if i > 0 {
            input.extend(simple_query_msg("ROLLBACK"));
        }
        input.extend(simple_query_msg("BEGIN"));
        input.extend(parse_msg("", "SELECT * FROM generate_series(1, $1, 0)", &[INT4OID]));
        // a new value last: a source taken back holds two custom plans, a fresh one only its own
        input.extend(bind_msg("", "", &[if i < 2 { b"1" } else { b"2" }]));
        input.extend(execute_msg("", 0));
        input.extend(sync_msg());
    }
    let all = frames(&run_session(input));
    let errs: Vec<_> = all.iter().filter(|(t, _)| *t == b'E').collect();
    assert_eq!(errs.len(), 3, "frame types: {:?}", all.iter().map(|f| f.0 as char).collect::<Vec<_>>());
    assert!(errs.iter().all(|(_, body)| error_field(body, b'C').as_deref() == Some("22023")));
    assert_eq!(crate::extended_query::plan_cache_counts("").unwrap(), (0, 2));
}

thread_local! {
    // Each statement offered to the other backends, with the replies sent before its copies were made.
    static PUBLICATIONS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn note_publication(sql: &str) {
    let sent = WIRE.with(|w| frames(&w.borrow()).iter().map(|f| f.0 as char).collect());
    PUBLICATIONS.with(|p| p.borrow_mut().push((sql.to_owned(), sent)));
    if sql.ends_with("-- unpublishable") {
        std::panic::panic_any(types_error::PgError::error("raised past the reply"));
    }
}

fn unnamed_execute(sql: &str, value: &[u8]) -> Vec<u8> {
    [parse_msg("", sql, &[INT4OID]), bind_msg("", "", &[value]), execute_msg("", 0)].concat()
}

// The copies for the other backends are made once the reply is out, or before a pipelined message that could drop the
// statement.
#[test]
fn an_execute_is_published_after_its_reply() {
    install_fixtures();
    // Texts of its own: what another test of the process published first is not offered again.
    let (sql, other) = ("select $1 as published", "select $1 as published_too");
    let pair = [unnamed_execute(sql, b"43"), unnamed_execute(other, b"44")].concat();
    run_session([unnamed_execute(sql, b"42"), sync_msg(), pair, sync_msg()].concat());
    let made = PUBLICATIONS.with(RefCell::take);
    let of = |sql: &str, sent: &str| (sql.to_owned(), sent.to_owned());
    // the pipeline's first reply waits in the send buffer for the Sync
    assert_eq!(made, [of(sql, "Z12DCZ"), of(sql, "Z12DCZ"), of(other, "Z12DCZ12DC12DCZ")]);
}

// An error raised while the copies are made, after the ReadyForQuery, is no reply of the server's: the next statement's
// frames follow as if nothing happened, and the session does not try the statement again.
#[test]
fn an_error_of_the_publication_never_reaches_the_client() {
    install_fixtures();
    let sql = "select $1 -- unpublishable";
    let twice = [unnamed_execute(sql, b"42"), sync_msg(), bind_msg("", "", &[b"42"]), execute_msg("", 0), sync_msg()].concat();
    let sent: String = frames(&run_session(twice)).iter().map(|f| f.0 as char).collect();
    assert_eq!(sent, "Z12DCZ2DCZ");
    assert_eq!(PUBLICATIONS.with(RefCell::take).len(), 1);
}

thread_local! {
    static PLANNER_RAISES: Cell<u32> = const { Cell::new(0) };
}

fn raise_in_planner(_query_id: i64) {
    if let Some(left) = PLANNER_RAISES.get().checked_sub(1) {
        PLANNER_RAISES.set(left);
        types_error::raise_elog!("failed to build any {}-way joins", 4);
    }
}

fn install_planner_tap() {
    static TAP: Once = Once::new();
    install_fixtures();
    TAP.call_once(|| planner::tap_planner_enter::install(raise_in_planner));
}

// C's elog(ERROR) in the planner, raised where no PgResult is returned: the statement's error (XX000), and neither its
// session nor another one ends.
#[test]
fn an_elog_of_the_planner_ends_its_statement_alone() {
    install_planner_tap();
    let run = |sql: &str| run_session([unnamed_execute(sql, b"42"), sync_msg(), unnamed_execute(sql, b"43"), sync_msg()].concat());
    let types = |wire: &[u8]| frames(wire).iter().map(|f| f.0 as char).collect::<String>();
    let (failed, go) = std::sync::mpsc::channel::<()>();
    let other = std::thread::spawn(move || {
        install_fixtures();
        go.recv().unwrap();
        run_session([unnamed_execute("select $1 as beside", b"42"), sync_msg()].concat())
    });
    PLANNER_RAISES.set(1);
    let wire = run("select $1 as raised");
    failed.send(()).unwrap();
    assert_eq!(types(&wire), "Z1EZ12DCZ");
    let error = frames(&wire).into_iter().find(|(t, _)| *t == b'E').unwrap().1;
    assert_eq!((error_field(&error, b'S').as_deref(), error_field(&error, b'C').as_deref()), (Some("ERROR"), Some("XX000")));
    assert_eq!(error_field(&error, b'M').as_deref(), Some("failed to build any 4-way joins"));
    assert_eq!(types(&other.join().unwrap()), "Z12DCZ");
}

// Twice in a session, through one prepared statement: each time an error of that execution.
#[test]
fn an_elog_of_the_planner_leaves_a_prepared_statement_usable() {
    install_planner_tap();
    PLANNER_RAISES.set(2);
    let execute = |value: &[u8]| [bind_msg("", "s", &[value]), execute_msg("", 0), sync_msg()].concat();
    let wire = run_session([parse_msg("s", "select $1 as twice", &[INT4OID]), sync_msg(), execute(b"42"), execute(b"43"), execute(b"44")].concat());
    assert_eq!(frames(&wire).iter().map(|f| f.0 as char).collect::<String>(), "Z1ZEZEZ2DCZ");
}

// An execution that met a value it rejects is published like a completed one, after its error is out.
#[test]
fn an_execute_that_rejects_a_value_is_published_too() {
    install_generate_series_fixture();
    let sql = "SELECT * FROM generate_series(1, $1, 0) AS rejected";
    let all = frames(&run_session([unnamed_execute(sql, b"1"), sync_msg()].concat()));
    let err = all.iter().find(|(t, _)| *t == b'E').expect("a zero step is an error");
    assert_eq!(error_field(&err.1, b'C').as_deref(), Some("22023"));
    assert_eq!(PUBLICATIONS.with(RefCell::take), [(sql.to_owned(), "Z12EZ".to_owned())]);
}

#[test]
fn only_a_values_own_error_leaves_a_plan_worth_sharing() {
    use types_error::*;
    let rejects = |level, code| {
        crate::extended_query::rejects_data(&PgError::new(level, "").with_sqlstate(code))
    };
    assert!(rejects(ERROR, ERRCODE_INVALID_DATETIME_FORMAT) && rejects(ERROR, ERRCODE_DIVISION_BY_ZERO));
    assert!(rejects(ERROR, ERRCODE_CARDINALITY_VIOLATION));
    assert!(!rejects(FATAL, ERRCODE_DIVISION_BY_ZERO));
    for code in [ERRCODE_QUERY_CANCELED, ERRCODE_OUT_OF_MEMORY, ERRCODE_T_R_SERIALIZATION_FAILURE, ERRCODE_LOCK_NOT_AVAILABLE, ERRCODE_INTERNAL_ERROR] {
        assert!(!rejects(ERROR, code), "{code:?}");
    }
}

#[test]
fn a_bind_of_the_unnamed_statement_after_a_simple_query_is_an_error() {
    install_fixtures();
    let input: Vec<u8> = [
        parse_msg("", "select $1", &[INT4OID]),
        bind_msg("", "", &[b"42"]),
        execute_msg("", 0),
        sync_msg(),
        simple_query_msg("SET pgrust.point_path = off"),
        bind_msg("", "", &[b"42"]),
        sync_msg(),
    ]
    .concat();
    let all = frames(&run_session(input));
    let errs: Vec<_> = all.iter().filter(|(t, _)| *t == b'E').collect();
    assert_eq!(errs.len(), 1);
    assert_eq!(error_field(&errs[0].1, b'C').as_deref(), Some("26000"));
}

fn unnamed_switch(width: usize, padding: usize, expected_custom: i64) {
    install_fixtures();
    let mut input = Vec::new();
    for idx in (0..width).chain([0]) {
        let mut sql = format!("select $1 as v{idx}");
        if padding > 0 {
            sql.push_str(&format!(" /*{}*/", "x".repeat(padding)));
        }
        let arg = if input.is_empty() { b"42" } else { b"43" };
        input.extend(parse_msg("", &sql, &[INT4OID]));
        input.extend(bind_msg("", "", &[arg]));
        input.extend(execute_msg("", 0));
        input.extend(sync_msg());
    }
    let wire = frames(&run_session(input));
    let rows: Vec<_> = wire.iter().filter(|(t, _)| *t == b'D')
        .map(|(_, body)| &body[6..]).collect();
    assert_eq!(rows.len(), width + 1);
    assert_eq!(rows[0], b"42");
    assert!(rows[1..].iter().all(|&r| r == b"43"));
    assert_eq!(crate::extended_query::plan_cache_counts("").unwrap(), (0, expected_custom));
}

#[test]
fn unnamed_select_recovers_a_source_after_an_intervening_parse() {
    unnamed_switch(2, 0, 2);
}

#[test]
fn unnamed_select_recovers_the_oldest_resident_source() {
    unnamed_switch(32, 0, 2);
}

#[test]
fn unnamed_select_evicts_when_the_slot_limit_is_reached() {
    unnamed_switch(33, 0, 1);
}

#[test]
fn unnamed_select_keeps_sources_within_the_shared_budget() {
    unnamed_switch(7, 96 * 1024, 2);
}

#[test]
fn unnamed_select_evicts_when_the_shared_budget_is_full() {
    // eleven parked sources (the twelfth is the active one), each under the per-source cap, together over the shared budget
    unnamed_switch(12, crate::extended_query::repeat::TOTAL_BYTES / 10, 1);
}

#[test]
fn unnamed_select_discards_oversized_sources_on_replacement() {
    unnamed_switch(2, crate::extended_query::repeat::PLAN_BYTES, 1);
}

#[test]
fn unnamed_select_recharges_only_inactive_plans_on_reuse() {
    install_fixtures();
    let mut input = Vec::new();
    for k in 0..28 {
        let sql = format!("select $1 as v{} /*{}*/", k % 7, "x".repeat(96 * 1024));
        let arg = if k < 21 { b"42" } else { b"43" };
        input.extend(parse_msg("", &sql, &[INT4OID]));
        input.extend(bind_msg("", "", &[arg]));
        input.extend(execute_msg("", 0));
        input.extend(sync_msg());
    }
    let rows = frames(&run_session(input)).into_iter().filter(|(t, _)| *t == b'D').count();
    assert_eq!(rows, 28);
    assert_eq!(crate::extended_query::plan_cache_counts("").unwrap(), (0, 2));
}

// The replay's bind of recorded arguments (`bind_recorded`) reads the bytes a client's Bind sent: the plan it leaves in
// the source's slot is the one a client's Bind of the same value takes, in either format, and no portal is left.
#[test]
fn recorded_arguments_bind_as_a_clients_bind_does() {
    install_fixtures();
    run_session([parse_msg("", "select $1", &[INT4OID]), sync_msg(), msg(b'X', &[])].concat());
    let ctx = MemoryContext::new_bump("recorded-bind-test");
    let bind = |args: &[u8]| {
        crate::simple_query::start_xact_command().expect("transaction");
        let served = crate::extended_query::bind_recorded_named(ctx.mcx(), "", args);
        crate::simple_query::finish_xact_command().expect("commit");
        served
    };
    let text = |v: &[u8]| [&0u16.to_be_bytes()[..], &1u16.to_be_bytes(), &(v.len() as i32).to_be_bytes(), v].concat();
    bind(&text(b"42")).expect("binds");
    assert!(portalmem::GetPortalByName(Some("")).is_none(), "the portal is dropped");
    assert_eq!(crate::extended_query::plan_cache_counts("").unwrap(), (0, 1));

    let wire = frames(&run_session([bind_msg("", "", &[b"42"]), execute_msg("", 0), sync_msg(), msg(b'X', &[])].concat()));
    let rows: Vec<_> = wire.iter().filter(|(t, _)| *t == b'D').map(|(_, body)| &body[6..]).collect();
    assert_eq!(rows, [b"42"]);
    assert_eq!(crate::extended_query::plan_cache_counts("").unwrap(), (0, 1), "the client took the replay's plan");

    let binary = [&1u16.to_be_bytes()[..], &1i16.to_be_bytes(), &1u16.to_be_bytes(), &4i32.to_be_bytes(), &42i32.to_be_bytes()].concat();
    bind(&binary).expect("binds");
    assert_eq!(crate::extended_query::plan_cache_counts("").unwrap(), (0, 1), "the same value in the other format");
    bind(&text(b"43")).expect("binds");
    assert_eq!(crate::extended_query::plan_cache_counts("").unwrap(), (0, 2));

    // A set for another parameter count, or one with bytes past its last value, is refused.
    assert!(bind(&[0, 0, 0, 0]).is_err());
    assert_eq!(crate::extended_query::plan_cache_counts("").unwrap(), (0, 2));
}

// The replay binds recorded arguments only to a statement whose binding and planning call no user code
// (`shared::runs_user_code`): a call of a user-made function anywhere in its analyzed queries leaves it its source alone.
// (A source over a user-made function cannot be saved here: its plan dependency needs the catalog cache.)
#[test]
fn a_statement_calling_user_code_is_replayed_without_its_arguments() {
    install_fixtures();
    let ctx = MemoryContext::new_bump("user-code-test");
    let user_code = |sql: &str| {
        crate::simple_query::start_xact_command().expect("transaction");
        let found = (|| {
            let mcx = ctx.mcx();
            let raw = crate::simple_query::pg_parse_query(mcx, sql)?;
            let (queries, _) =
                crate::extended_query::pg_analyze_and_rewrite_varparams(mcx, &raw[0], sql, &[INT4OID], types_portal::QueryEnvHandle::NULL)?;
            // The walker borrows the queries as long as their context lives.
            let queries = Box::leak(Box::new(queries));
            let mut found = false;
            for q in queries.iter() {
                found |= crate::simple_query::references_user_code(q)?;
            }
            Ok::<_, Box<types_error::PgError>>(found)
        })();
        crate::simple_query::finish_xact_command().expect("commit");
        found.expect("analyzed")
    };
    assert!(user_code("select user_fn($1)"));
    assert!(user_code("select * from (select user_fn($1)) s"));
    assert!(user_code("select (select user_fn($1))"));
    assert!(!user_code("select $1"));
    assert!(!user_code("select count(*) from generate_series(1, $1)"));
}

// The replay's statement boundary: an error unwound as a panic comes back as the statement's error, the rest as is.
#[test]
fn an_unwound_error_is_the_statements_at_the_replay_boundary() {
    let raised = crate::main_loop::statement_boundary(|| -> types_error::PgResult<()> {
        let e = elog::ereport(types_error::ERROR)
            .errcode(types_error::ERRCODE_QUERY_CANCELED)
            .errmsg("canceled deep inside")
            .into_error();
        std::panic::resume_unwind(Box::new(e))
    });
    assert_eq!(raised.expect_err("the unwound error").sqlstate(), types_error::ERRCODE_QUERY_CANCELED);
    assert_eq!(crate::main_loop::statement_boundary(|| Ok(7)).unwrap(), 7);
    let returned = crate::main_loop::statement_boundary(|| -> types_error::PgResult<()> {
        Err(elog::ereport(types_error::ERROR).errcode(types_error::ERRCODE_UNDEFINED_TABLE).errmsg("gone").into_error().into())
    });
    assert_eq!(returned.expect_err("the returned error").sqlstate(), types_error::ERRCODE_UNDEFINED_TABLE);
}

#[test]
fn unnamed_select_costs_a_generic_plan_after_five_different_binds() {
    install_fixtures();
    let mut input = Vec::new();
    for arg in b'1'..=b'8' {
        input.extend(parse_msg("", "select $1", &[INT4OID]));
        input.extend(bind_msg("", "", &[&[arg]]));
        input.extend(execute_msg("", 0));
        input.extend(sync_msg());
    }
    let wire = frames(&run_session(input));
    let rows: Vec<_> = wire.iter().filter(|(t, _)| *t == b'D')
        .map(|(_, body)| body[6]).collect();
    assert_eq!(rows, b"12345678");
    assert_eq!(crate::extended_query::plan_cache_counts("").unwrap(), (3, 5));
}

#[test]
fn extended_query_session_matches_live_pg_trace() {
    install_fixtures();

    let batches = scripted_batches();
    let input: Vec<u8> = batches.iter().flat_map(|(_, b)| b.iter().copied()).collect();
    let wire = run_session(input);

    // Split the reply stream at each ReadyForQuery ('Z') into per-batch chunks.
    let all = frames(&wire);
    let mut chunks: Vec<Vec<(u8, Vec<u8>)>> = Vec::new();
    let mut cur = Vec::new();
    for f in all {
        let is_z = f.0 == b'Z';
        cur.push(f);
        if is_z {
            chunks.push(core::mem::take(&mut cur));
        }
    }

    // The startup ReadyForQuery (sent before any client message; the fixture
    // capture consumed it with the greeting).
    let startup = chunks.remove(0);
    assert_eq!(startup, vec![(b'Z', b"I".to_vec())], "initial ReadyForQuery");

    let expected = fixture_replies();
    assert_eq!(chunks.len(), expected.len(), "one reply chunk per batch");

    for ((name, exp_bytes), got) in expected.iter().zip(&chunks) {
        let exp = frames(exp_bytes);
        if name == "bind_missing_stmt_skip_till_sync" {
            // Error text carries file/line provenance; compare the protocol
            // shape and the C-parity fields instead of raw bytes.
            let types: Vec<u8> = got.iter().map(|(t, _)| *t).collect();
            assert_eq!(types, vec![b'E', b'Z'], "{name}: reply shape");
            let (_, body) = &got[0];
            assert_eq!(error_field(body, b'S').as_deref(), Some("ERROR"), "{name}");
            assert_eq!(error_field(body, b'C').as_deref(), Some("26000"), "{name}");
            assert_eq!(
                error_field(body, b'M').as_deref(),
                Some("prepared statement \"nope\" does not exist"),
                "{name}"
            );
            assert_eq!(got.last().unwrap().1, exp.last().unwrap().1, "{name}: Z status");
            continue;
        }
        let got_flat: Vec<u8> = got
            .iter()
            .flat_map(|(t, b)| {
                let mut v = vec![*t];
                v.extend_from_slice(&(b.len() as u32 + 4).to_be_bytes());
                v.extend_from_slice(b);
                v
            })
            .collect();
        assert_eq!(
            got_flat,
            *exp_bytes,
            "{name}: wire bytes differ\n got: {}\n exp: {}",
            hex(&got_flat),
            hex(exp_bytes)
        );
    }

    // Named-statement reuse hit the plan cache: one CachedPlanSource served
    // both Executes as custom plans (bound params fold to Consts).
    let (generic, custom) = crate::extended_query::plan_cache_counts("s1").unwrap();
    assert_eq!((generic, custom), (0, 2), "s1 plan-cache probe");
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// The extended-query lane's recorded loud: a GENERIC cached plan keeps
// T_Param(PARAM_EXTERN) in the plan tree, so the executor must read the
// portal's params registry (no Const folding).
#[test]
fn generic_plan_reads_param_extern_from_bind() {
    install_fixtures();
    guc_tables::vars::plan_cache_mode
        .write(guc_tables::consts::PLAN_CACHE_MODE_FORCE_GENERIC_PLAN);

    let input: Vec<u8> = [
        parse_msg("g1", "SELECT $1", &[INT4OID]),
        bind_msg("", "g1", &[b"42"]),
        execute_msg("", 0),
        sync_msg(),
    ]
    .concat();
    let wire = run_session(input);
    let all = frames(&wire);

    let types: Vec<u8> = all.iter().map(|(t, _)| *t).collect();
    assert_eq!(types, vec![b'Z', b'1', b'2', b'D', b'C', b'Z'], "reply shape");
    let datarow = &all[3].1;
    let mut exp = Vec::new();
    exp.extend(1u16.to_be_bytes());
    exp.extend(2i32.to_be_bytes());
    exp.extend(b"42");
    assert_eq!(datarow, &exp, "Bind(42) -> DataRow(42) through the generic plan");
    assert_eq!(all[4].1, b"SELECT 1\0", "CommandComplete tag");

    let (generic, custom) = crate::extended_query::plan_cache_counts("g1").unwrap();
    assert_eq!((generic, custom), (1, 0), "plan cache chose the generic plan");
}

fn int4in_enabling_param_logging(
    flinfo: Option<&mut FmgrInfo>,
    fcinfo: &mut types_fmgr::FunctionCallInfoBaseData,
) -> types_error::PgResult<datum::Datum> {
    guc_tables::backing::set_log_parameter_max_length_on_error(-1);
    adt_int::builtins::fc_int4in(flinfo, fcinfo)
}

fn int4out_failing(
    _flinfo: Option<&mut FmgrInfo>,
    _fcinfo: &mut types_fmgr::FunctionCallInfoBaseData,
) -> types_error::PgResult<datum::Datum> {
    elog::ereport(types_error::ERROR)
        .errcode(types_error::ERRCODE_INTERNAL_ERROR)
        .errmsg("int4out fixture refuses")
        .finish(types_error::ErrorLocation::new("int.c", 1, "int4out"))?;
    unreachable!()
}

// postgres.c:1879: the "save the parameter text for later logging" decision
// follows the input call, so an input function that itself enables
// log_parameter_max_length_on_error still gets the original spelling logged.
#[test]
fn param_text_is_kept_when_the_input_function_enables_logging() {
    install_fixtures();
    PARAM_LOG_PROBE.set(true);
    guc_tables::backing::set_log_parameter_max_length_on_error(0);

    // The error this test reads is the fixture int4out's, which only an fmgr call of int4out reaches. pgrust.point_path's
    // portal (S0b) writes an int4 column's text with no fmgr call (gravity_wire's fast kinds: int4out's bytes), so the
    // session runs with the path off, the road the test was written on.
    let input: Vec<u8> = [
        simple_query_msg("SET pgrust.point_path = off"),
        // nor with a bound plan (extended_query `repeat::bindable`), which Gravity serves the same way
        simple_query_msg("SET plan_cache_mode = force_custom_plan"),
        parse_msg("k1", "SELECT $1", &[INT4OID]),
        bind_msg("", "k1", &[b"007"]),
        execute_msg("", 0),
        sync_msg(),
    ]
    .concat();
    let wire = run_session(input);
    PARAM_LOG_PROBE.set(false);
    guc_tables::backing::set_log_parameter_max_length_on_error(0);
    let all = frames(&wire);
    let err = all.iter().find(|(t, _)| *t == b'E').expect("int4out fixture error");
    assert_eq!(error_field(&err.1, b'M').as_deref(), Some("int4out fixture refuses"));
    assert_eq!(
        error_field(&err.1, b'W').as_deref(),
        Some("unnamed portal with parameters: $1 = '007'"),
        "C keeps the client's spelling once the input call has run"
    );
}

fn install_generate_series_fixture() {
    install_fixtures();
}

fn simple_query_msg(sql: &str) -> Vec<u8> {
    msg(b'Q', &cstr(sql))
}

#[test]
fn simple_query_generate_series_returns_10_rows() {
    install_generate_series_fixture();

    let input: Vec<u8> =
        [simple_query_msg("SELECT * FROM generate_series(1, 10)"), msg(b'X', &[])].concat();
    let wire = run_session(input);
    let all = frames(&wire);

    let datarows: Vec<&Vec<u8>> = all.iter().filter(|(t, _)| *t == b'D').map(|(_, b)| b).collect();
    assert_eq!(datarows.len(), 10, "frame types: {:?}", all.iter().map(|f| f.0 as char).collect::<Vec<_>>());
    for (i, row) in datarows.iter().enumerate() {
        let text = &row[6..];
        assert_eq!(
            core::str::from_utf8(text).unwrap(),
            format!("{}", i + 1),
            "row {i}"
        );
    }
    let complete = all.iter().find(|(t, _)| *t == b'C').expect("CommandComplete");
    assert_eq!(complete.1, b"SELECT 10\0");
}

#[test]
fn simple_query_count_over_generate_series() {
    install_generate_series_fixture();

    let input: Vec<u8> = [
        simple_query_msg("SELECT count(*) FROM generate_series(1, 1000)"),
        msg(b'X', &[]),
    ]
    .concat();
    let wire = run_session(input);
    let all = frames(&wire);

    let datarows: Vec<&Vec<u8>> = all.iter().filter(|(t, _)| *t == b'D').map(|(_, b)| b).collect();
    assert_eq!(datarows.len(), 1, "frame types: {:?}", all.iter().map(|f| f.0 as char).collect::<Vec<_>>());
    assert_eq!(core::str::from_utf8(&datarows[0][6..]).unwrap(), "1000");
}

fn datarow_cols(body: &[u8]) -> Vec<String> {
    let ncols = u16::from_be_bytes([body[0], body[1]]) as usize;
    let mut cols = Vec::with_capacity(ncols);
    let mut off = 2;
    for _ in 0..ncols {
        let len = i32::from_be_bytes(body[off..off + 4].try_into().unwrap());
        off += 4;
        assert!(len >= 0);
        cols.push(String::from_utf8(body[off..off + len as usize].to_vec()).unwrap());
        off += len as usize;
    }
    cols
}

#[test]
fn simple_query_count_sum_over_generate_series() {
    install_generate_series_fixture();

    let input: Vec<u8> = [
        simple_query_msg("SELECT count(*), sum(g) FROM generate_series(1, 100) g"),
        msg(b'X', &[]),
    ]
    .concat();
    let wire = run_session(input);
    let all = frames(&wire);

    let datarows: Vec<&Vec<u8>> = all.iter().filter(|(t, _)| *t == b'D').map(|(_, b)| b).collect();
    assert_eq!(datarows.len(), 1, "frame types: {:?}", all.iter().map(|f| f.0 as char).collect::<Vec<_>>());
    assert_eq!(datarow_cols(datarows[0]), ["100", "5050"]);
}

#[test]
fn simple_query_prepare_execute_deallocate_round_trip() {
    install_generate_series_fixture();

    let input: Vec<u8> = [
        simple_query_msg("PREPARE s AS SELECT 1; EXECUTE s; DEALLOCATE s"),
        simple_query_msg("EXECUTE s"),
        msg(b'X', &[]),
    ]
    .concat();
    let wire = run_session(input);
    let all = frames(&wire);

    let tags: Vec<&[u8]> =
        all.iter().filter(|(t, _)| *t == b'C').map(|(_, b)| b.as_slice()).collect();
    assert_eq!(
        tags,
        [b"PREPARE\0".as_slice(), b"SELECT 1\0", b"DEALLOCATE\0"],
        "frame types: {:?}",
        all.iter().map(|f| f.0 as char).collect::<Vec<_>>()
    );
    let datarows: Vec<&Vec<u8>> = all.iter().filter(|(t, _)| *t == b'D').map(|(_, b)| b).collect();
    assert_eq!(datarows.len(), 1);
    assert_eq!(core::str::from_utf8(&datarows[0][6..]).unwrap(), "1");

    // EXECUTE after DEALLOCATE: C's 26000 through the same wire path.
    let errs: Vec<&Vec<u8>> = all.iter().filter(|(t, _)| *t == b'E').map(|(_, b)| b).collect();
    assert_eq!(errs.len(), 1);
    assert_eq!(error_field(errs[0], b'C').as_deref(), Some("26000"));
    assert_eq!(
        error_field(errs[0], b'M').as_deref(),
        Some("prepared statement \"s\" does not exist")
    );
}

// debug_print_parse / debug_print_rewritten / debug_print_plan are consulted
// at C's sites (pg_rewrite_query: the analyzed Query, then the rewritten
// list; pg_plan_query: the PlannedStmt) and emit print.c elog_node_display's
// LOG "<title>:" + DETAIL <dump> pair, pretty-printed under
// debug_pretty_print (the default) and 78-column wrapped without it. The
// switches are flipped in-band by SET/RESET inside one simple-query message
// (the harness's per-thread setup re-initializes every GUC inside the first
// run_session, and a terminated session is not reusable), so the expected
// sequence follows C statement by statement: a SET takes effect at its own
// execution, after its own parse/rewrite dumps; utility statements are never
// planned.
#[test]
fn simple_query_debug_print_gucs_emit_log_detail_pairs() {
    use std::sync::Mutex;
    install_generate_series_fixture();

    static SEEN: Mutex<Vec<(String, Option<String>)>> = Mutex::new(Vec::new());
    fn capture(e: &types_error::PgError, _output_to_server: &mut bool) {
        if e.level == types_error::LOG {
            SEEN.lock().unwrap().push((e.message.clone(), e.detail.clone()));
        }
    }
    // The capture opens after this thread served a Gravity statement once: the
    // process's first serve arms the grant pool and logs it on the serving
    // thread (exec's arm_grant_pool, once per process), so when this test is
    // the first of the parallel session tests to serve, that line would land
    // inside the capture.
    let warm = "SELECT count(*) FROM generate_series(1, 1000)";
    run_session([simple_query_msg(warm), msg(b'X', &[])].concat());
    SEEN.lock().unwrap().clear();
    let prev_hook = elog::sink::set_emit_log_hook(Some(capture));
    let sql = "SET debug_print_parse = on; \
               SET debug_print_rewritten = on; \
               SET debug_print_plan = on; \
               SELECT count(*) FROM generate_series(1, 1000); \
               SET debug_pretty_print = off; \
               SELECT 1; \
               RESET debug_pretty_print; \
               RESET debug_print_plan; \
               RESET debug_print_rewritten; \
               RESET debug_print_parse; \
               SELECT 2";
    let wire = run_session([simple_query_msg(sql), msg(b'X', &[])].concat());
    elog::sink::set_emit_log_hook(prev_hook);
    let seen = std::mem::take(&mut *SEEN.lock().unwrap());
    let all = frames(&wire);

    // Every statement still completes with the dumps on.
    let tags: Vec<&[u8]> =
        all.iter().filter(|(t, _)| *t == b'C').map(|(_, b)| b.as_slice()).collect();
    assert_eq!(tags.len(), 11, "tags: {tags:?}");
    assert_eq!(tags[3], b"SELECT 1\0");
    let datarows: Vec<String> = all
        .iter()
        .filter(|(t, _)| *t == b'D')
        .map(|(_, b)| core::str::from_utf8(&b[6..]).unwrap().to_owned())
        .collect();
    assert_eq!(datarows, ["1000", "1", "2"]);

    const P: &str = "parse tree:";
    const R: &str = "rewritten parse tree:";
    const L: &str = "plan:";
    let titles: Vec<&str> = seen.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(
        titles,
        [
            P, //          SET debug_print_rewritten
            P, R, //       SET debug_print_plan
            P, R, L, //    SELECT count(*)
            P, R, //       SET debug_pretty_print = off
            P, R, L, //    SELECT 1 (flat)
            P, R, //       RESET debug_pretty_print (flat)
            P, R, //       RESET debug_print_plan
            P, R, //       RESET debug_print_rewritten
            P, //          RESET debug_print_parse
                   //      SELECT 2: silence
        ]
    );
    for (i, (title, detail)) in seen.iter().enumerate() {
        let d = detail.as_deref().unwrap_or_else(|| panic!("{i} {title} carries a DETAIL"));
        assert!(!d.contains("not yet ported"), "{i} {title}: {d}");
        let head = match title.as_str() {
            "parse tree:" => "{QUERY",
            "rewritten parse tree:" => "(",
            _ => "{PLANNEDSTMT",
        };
        assert!(d.trim_start().starts_with(head), "{i} {title} first line: {d:?}");
        if (8..=12).contains(&i) {
            // debug_pretty_print off: format_node_dump's 78-column wrap, no indent.
            assert!(d.starts_with(head), "{i} {title} flat first char: {d:?}");
            assert!(d.lines().all(|l| l.len() <= 78), "{i} {title} flat wrap: {d:?}");
        } else {
            assert!(d.lines().count() > 1, "{i} {title}: pretty dump spans lines: {d:?}");
        }
    }
    // The SELECT count(*) trees carry the statement's operators.
    assert!(seen[4].1.as_deref().unwrap().contains(":hasAggs true"));
    let plan = seen[5].1.as_deref().unwrap();
    assert!(plan.contains("{AGG") && plan.contains("{FUNCTIONSCAN"), "{plan}");
}

// Rows + completion tags pinned against live PG 18.3 (Homebrew) running the
// identical script in one transaction. The FunctionScan cursor takes the
// auto-SCROLL heuristic leg (ExecSupportsBackwardScan(FunctionScan) is true),
// so FETCH BACKWARD works without SCROLL, exactly as C.
#[test]
fn simple_query_cursor_fetch_move_close_round_trip() {
    install_generate_series_fixture();

    let input: Vec<u8> = [
        simple_query_msg("BEGIN"),
        simple_query_msg("DECLARE c CURSOR FOR SELECT g FROM generate_series(1,10) g"),
        simple_query_msg("FETCH 3 c"),
        simple_query_msg("FETCH BACKWARD 2 c"),
        simple_query_msg("MOVE 2 c"),
        simple_query_msg("FETCH ALL c"),
        simple_query_msg("CLOSE c"),
        simple_query_msg("COMMIT"),
        simple_query_msg("FETCH 1 c"),
        msg(b'X', &[]),
    ]
    .concat();
    let wire = run_session(input);
    let all = frames(&wire);

    let tags: Vec<&[u8]> =
        all.iter().filter(|(t, _)| *t == b'C').map(|(_, b)| b.as_slice()).collect();
    assert_eq!(
        tags,
        [
            b"BEGIN\0".as_slice(),
            b"DECLARE CURSOR\0",
            b"FETCH 3\0",
            b"FETCH 2\0",
            b"MOVE 2\0",
            b"FETCH 7\0",
            b"CLOSE CURSOR\0",
            b"COMMIT\0",
        ],
        "frame types: {:?}",
        all.iter().map(|f| f.0 as char).collect::<Vec<_>>()
    );

    let rows: Vec<String> = all
        .iter()
        .filter(|(t, _)| *t == b'D')
        .map(|(_, b)| datarow_cols(b).join(","))
        .collect();
    assert_eq!(rows, ["1", "2", "3", "2", "1", "4", "5", "6", "7", "8", "9", "10"]);

    // FETCH after CLOSE+COMMIT: C's 34000 through the same wire path.
    let errs: Vec<&Vec<u8>> = all.iter().filter(|(t, _)| *t == b'E').map(|(_, b)| b).collect();
    assert_eq!(errs.len(), 1);
    assert_eq!(error_field(errs[0], b'C').as_deref(), Some("34000"));
    assert_eq!(
        error_field(errs[0], b'M').as_deref(),
        Some("cursor \"c\" does not exist")
    );
}

// postgres.c:2263/2304: ParamsErrorCallback is on the stack during
// PortalRun (the 25P01 WARNING carries the parameter context), and the
// portal's params are forgotten once the commit destroyed their storage.
#[test]
fn execute_commit_with_bound_param_logs_context_and_survives_commit() {
    install_generate_series_fixture();
    guc_tables::backing::set_log_parameter_max_length_on_error(-1);
    guc_tables::backing::set_log_min_duration_statement(0);

    let input: Vec<u8> = [
        parse_msg("", "COMMIT", &[INT4OID]),
        bind_msg("", "", &[b"42"]),
        execute_msg("", 0),
        sync_msg(),
        msg(b'X', &[]),
    ]
    .concat();
    let wire = run_session(input);
    guc_tables::backing::set_log_parameter_max_length_on_error(0);
    guc_tables::backing::set_log_min_duration_statement(-1);
    let all = frames(&wire);

    let types: Vec<u8> = all.iter().map(|f| f.0).collect();
    assert_eq!(types, vec![b'Z', b'1', b'2', b'N', b'C', b'Z'], "frame types: {types:?}");
    let notice = &all[3].1;
    assert_eq!(error_field(notice, b'C').as_deref(), Some("25P01"));
    assert_eq!(
        error_field(notice, b'W').as_deref(),
        Some("unnamed portal with parameters: $1 = '42'")
    );
}

// D3639: at the default log_parameter_max_length_on_error = 0 bind stores no
// paramValuesStr, so ParamsErrorCallback adds nothing (params.c:407's early
// return) and the frame is not registered at all: the same 25P01 WARNING
// carries no portal context.
#[test]
fn execute_without_param_logging_adds_no_portal_context() {
    install_generate_series_fixture();
    guc_tables::backing::set_log_parameter_max_length_on_error(0);

    let input: Vec<u8> = [
        parse_msg("", "COMMIT", &[INT4OID]),
        bind_msg("", "", &[b"42"]),
        execute_msg("", 0),
        sync_msg(),
        msg(b'X', &[]),
    ]
    .concat();
    let wire = run_session(input);
    let all = frames(&wire);

    let types: Vec<u8> = all.iter().map(|f| f.0).collect();
    assert_eq!(types, vec![b'Z', b'1', b'2', b'N', b'C', b'Z'], "frame types: {types:?}");
    let notice = &all[3].1;
    assert_eq!(error_field(notice, b'C').as_deref(), Some("25P01"));
    assert_eq!(error_field(notice, b'W'), None, "no parameters were logged at bind");
}

// postgres.c:1804: the Bind context callback names the portal by its stored
// (63-byte) name, not the wire name.
#[test]
fn bind_context_uses_stored_portal_name() {
    install_generate_series_fixture();
    guc_tables::backing::set_log_parameter_max_length_on_error(-1);
    let long = "p".repeat(70);
    let input: Vec<u8> = [
        parse_msg("", "SELECT $1", &[INT4OID]),
        bind_msg(&long, "", &[b"abc"]),
        sync_msg(),
        msg(b'X', &[]),
    ]
    .concat();
    let wire = run_session(input);
    guc_tables::backing::set_log_parameter_max_length_on_error(0);
    let all = frames(&wire);

    let errs: Vec<&Vec<u8>> = all.iter().filter(|(t, _)| *t == b'E').map(|(_, b)| b).collect();
    assert_eq!(errs.len(), 1, "frame types: {:?}", all.iter().map(|f| f.0 as char).collect::<Vec<_>>());
    let stored = "p".repeat(63);
    assert_eq!(error_field(errs[0], b'C').as_deref(), Some("22P02"));
    assert_eq!(
        error_field(errs[0], b'W').as_deref(),
        Some(format!("portal \"{stored}\" parameter $1 = 'abc'").as_str())
    );
}

// exec_execute_message's params_errcxt (postgres.c) names the portal by its stored
// (63-byte) name too, not the wire name GetPortalByName was given.
#[test]
fn execute_context_uses_stored_portal_name() {
    install_fixtures();
    PARAM_LOG_PROBE.set(true);
    guc_tables::backing::set_log_parameter_max_length_on_error(0);
    let long = "q".repeat(70);
    let input: Vec<u8> = [
        // the fixture int4out's error needs an fmgr call: a bound plan's row is written without one
        simple_query_msg("SET plan_cache_mode = force_custom_plan"),
        parse_msg("k2", "SELECT $1", &[INT4OID]),
        bind_msg(&long, "k2", &[b"7"]),
        execute_msg(&long, 0),
        sync_msg(),
    ]
    .concat();
    let wire = run_session(input);
    PARAM_LOG_PROBE.set(false);
    guc_tables::backing::set_log_parameter_max_length_on_error(0);
    let all = frames(&wire);
    let err = all.iter().find(|(t, _)| *t == b'E').expect("int4out fixture error");
    assert_eq!(error_field(&err.1, b'M').as_deref(), Some("int4out fixture refuses"));
    let stored = "q".repeat(63);
    assert_eq!(
        error_field(&err.1, b'W').as_deref(),
        Some(format!("portal \"{stored}\" with parameters: $1 = '7'").as_str())
    );
}

// postgres.c:1475: the multi-command Parse error carries C's source location.
#[test]
fn parse_multiple_commands_error_carries_c_location() {
    install_generate_series_fixture();
    let input: Vec<u8> =
        [parse_msg("", "SELECT 1; SELECT 2", &[]), sync_msg(), msg(b'X', &[])].concat();
    let wire = run_session(input);
    let all = frames(&wire);
    let errs: Vec<&Vec<u8>> = all.iter().filter(|(t, _)| *t == b'E').map(|(_, b)| b).collect();
    assert_eq!(errs.len(), 1);
    assert_eq!(error_field(errs[0], b'C').as_deref(), Some("42601"));
    assert_eq!(error_field(errs[0], b'F').as_deref(), Some("postgres.c"));
    assert_eq!(error_field(errs[0], b'L').as_deref(), Some("1475"));
    assert_eq!(error_field(errs[0], b'R').as_deref(), Some("exec_parse_message"));
}

#[test]
fn explain_generate_series_matches_live_pg_shape() {
    install_generate_series_fixture();

    let input: Vec<u8> = [
        simple_query_msg("EXPLAIN SELECT * FROM generate_series(1, 10)"),
        msg(b'X', &[]),
    ]
    .concat();
    let wire = run_session(input);
    let all = frames(&wire);

    let datarows: Vec<&Vec<u8>> = all.iter().filter(|(t, _)| *t == b'D').map(|(_, b)| b).collect();
    let errs: Vec<String> = all
        .iter()
        .filter(|(t, _)| *t == b'E')
        .filter_map(|(_, b)| error_field(b, b'M'))
        .collect();
    assert_eq!(datarows.len(), 1, "errors: {errs:?}");
    let line = core::str::from_utf8(&datarows[0][6..]).unwrap();
    assert_eq!(
        line,
        "Function Scan on generate_series  (cost=0.00..0.10 rows=10 width=4)"
    );
}

// Antithesis r20 rowsfrom-cdate (run 267fff0cefb579e92d1c6a7736b1e55d-59-13,
// seed 3900666266787178552; reduced repro `explain ( select from lateral rows
// from ( current_date , current_date ) for update ) ;`): cost_qual_eval_walker
// charged nothing for SQLValueFunction, so a ROWS FROM (current_date,
// current_date) function scan printed cost=0.00..0.01 where C's "treat all
// these as having cost 1" arm (costsize.c) yields cost=0.01..0.01. The FOR
// UPDATE decoration is orthogonal to the cost bug and needs seams this
// harness does not install, so the test uses the minimal diverging shape.
#[test]
fn explain_rows_from_sqlvaluefunction_matches_live_pg_shape() {
    install_fixtures();

    let input: Vec<u8> = [
        simple_query_msg("explain select from rows from (current_date, current_date)"),
        msg(b'X', &[]),
    ]
    .concat();
    let wire = run_session(input);
    let all = frames(&wire);

    let datarows: Vec<&Vec<u8>> = all.iter().filter(|(t, _)| *t == b'D').map(|(_, b)| b).collect();
    let errs: Vec<String> = all
        .iter()
        .filter(|(t, _)| *t == b'E')
        .filter_map(|(_, b)| error_field(b, b'M'))
        .collect();
    assert_eq!(datarows.len(), 1, "errors: {errs:?}");
    let line = core::str::from_utf8(&datarows[0][6..]).unwrap();
    assert_eq!(
        line,
        "Function Scan on \"current_date\"  (cost=0.01..0.01 rows=1 width=0)"
    );
}

// One simple-query message of N statements must cost O(N + len), not
// N x len: exec_simple_query keeps ONE copy of the query string in
// MessageContext and per-statement analysis borrows it (C: p_sourcetext is
// a pointer). Before the fix a 4.77 MB / 45k-statement dump retained
// ~200 GB and the server was SIGKILLed.
#[test]
fn simple_query_multi_statement_message_does_not_retain_n_times_len() {
    install_generate_series_fixture();

    let n = 2000;
    let sql = "SELECT 1;".repeat(n);
    let input: Vec<u8> = [simple_query_msg(&sql), msg(b'X', &[])].concat();
    let wire = run_session(input);
    let all = frames(&wire);

    let completes = all.iter().filter(|(t, _)| *t == b'C').count();
    assert_eq!(completes, n, "frame types: {:?}", all.iter().map(|f| f.0 as char).collect::<Vec<_>>());

    let peak = PEAK_MESSAGE_USED.with(|c| c.get());
    let n_times_len = n * sql.len();
    assert!(
        peak < n_times_len / 8,
        "MessageContext held {peak} bytes for a {}-byte message of {n} statements (N x len = {n_times_len})",
        sql.len()
    );
}

// postgres.c:4986: a client EOF (unclean disconnect) records
// DISCONNECT_CLIENT_EOF (pg_stat_database.sessions_abandoned); a Terminate
// message leaves the normal cause.
#[test]
fn client_eof_sets_disconnect_client_eof_cause() {
    use pgstat::database::{pgstat_session_end_cause, pgstat_set_session_end_cause, SessionEndType};
    install_fixtures();
    pgstat_set_session_end_cause(SessionEndType::DisconnectNormal);
    run_session([simple_query_msg("SELECT 1"), msg(b'X', &[])].concat());
    assert_eq!(pgstat_session_end_cause(), SessionEndType::DisconnectNormal);

    pgstat_set_session_end_cause(SessionEndType::DisconnectNormal);
    run_session(simple_query_msg("SELECT 1"));
    assert_eq!(pgstat_session_end_cause(), SessionEndType::DisconnectClientEof);
}

/// Each error's SQLSTATE and each command tag of a session's replies.
fn outcomes(input: &[Vec<u8>]) -> Vec<String> {
    let wire = run_session([input.concat(), msg(b'X', &[])].concat());
    let text = |(t, b): (u8, Vec<u8>)| match t {
        b'E' => error_field(&b, b'C'),
        b'C' => Some(String::from_utf8_lossy(&b[..b.len() - 1]).into_owned()),
        _ => None,
    };
    frames(&wire).into_iter().filter_map(text).collect()
}

// Against PG 19: the unnamed portal of a transaction statement that failed in a block stays, failed, to the block's end.
#[test]
fn a_failed_transaction_statement_leaves_its_unnamed_portal_to_the_block() {
    install_generate_series_fixture();
    let execute = || [execute_msg("", 0), sync_msg()].concat();
    for (failing, state, after) in [
        ("COMMIT AND CHAIN", "25P01", "34000"),
        ("ROLLBACK AND CHAIN", "25P01", "34000"),
        ("BEGIN; RELEASE nosuch", "3B001", "25P02"),
        ("BEGIN; ROLLBACK TO nosuch", "3B001", "55000"),
    ] {
        let got = outcomes(&[simple_query_msg(failing), execute(), execute(), simple_query_msg("ROLLBACK"), execute()]);
        let block = failing.starts_with("BEGIN").then_some("BEGIN");
        let want: Vec<&str> = block.into_iter().chain([state, after, after, "ROLLBACK", "34000"]).collect();
        assert_eq!(got, want, "{failing}");
    }
}

#[test]
fn a_commit_of_a_failed_block_answers_rollback() {
    install_generate_series_fixture();
    let q = simple_query_msg;
    assert_eq!(
        outcomes(&[q("BEGIN"), q("RELEASE nosuch"), q("COMMIT"), q("BEGIN"), q("COMMIT"), q("BEGIN; RELEASE nosuch"), q("END")]),
        ["BEGIN", "3B001", "ROLLBACK", "BEGIN", "COMMIT", "BEGIN", "3B001", "ROLLBACK"]
    );
}

/// The path with no analysis is not for a session that computes query ids: BEGIN and COMMIT have theirs.
#[test]
fn a_transaction_statement_gets_its_query_id() {
    install_generate_series_fixture();
    fn note(query: &mut types_nodes::parsenodes::Query<'_>, _: &queryjumble::JumbleState<'_>, _: &str) -> types_error::PgResult<()> {
        QUERY_IDS.with(|q| q.borrow_mut().push(query.queryId));
        Ok(())
    }
    parser_analyze::tap_post_parse_analyze::install(note);
    // a thread's first session resets the settings
    outcomes(&[]);
    let ids = |on: i32| {
        guc_tables::backing::set_compute_query_id(on);
        QUERY_IDS.with(|q| q.borrow_mut().clear());
        assert_eq!(outcomes(&[simple_query_msg("BEGIN"), simple_query_msg("COMMIT")]), ["BEGIN", "COMMIT"]);
        guc_tables::backing::set_compute_query_id(guc_tables::consts::COMPUTE_QUERY_ID_AUTO);
        QUERY_IDS.with(|q| q.take())
    };
    assert!(matches!(ids(guc_tables::consts::COMPUTE_QUERY_ID_ON)[..], [begin, commit] if begin != 0 && commit != 0 && begin != commit));
    assert!(ids(guc_tables::consts::COMPUTE_QUERY_ID_OFF).is_empty());
}
