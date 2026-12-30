use std::cell::Cell;
use std::rc::Rc;
use std::sync::Once;

use mcx::MemoryContext;
use types_core::{Oid, INT4OID};
use types_nodes::node_tree::Node;
use types_nodes::plannodes::{Plan, Result as ResultPlan};
use types_nodes::primnodes::{Const, FieldSelect, OnConflictExpr, Param, ParamKind, SubLink, SubLinkType, TargetEntry};
use types_nodes::rawnodes::SelectStmt;
use types_snapshot::{SnapshotData, SnapshotType};
use types_storage::lock::LOCKACQUIRE_OK;

use super::*;

const TEST_RELID: Oid = 50001;
const ONCONFLICT_RELID: Oid = 50002;
const CALL_RELID: Oid = 50003;
// Composite types, each over the relation 1000 below it.
const AROUND_TYPE: Oid = 60001;
const INSIDE_TYPE: Oid = 60002;
// A funcid the generic plan depends on (setrefs would key its PlanInvalItem on
// PROCOID); the hash value the object-inval message carries.
const TEST_FUNC_HASH: u32 = 0x00AB_CDEF;

thread_local! {
    static PLANNER_CALLS: Cell<u32> = const { Cell::new(0) };
    static PLANNER_COST: Cell<f64> = const { Cell::new(1.0) };
    /// The rung the planner runs under (`ladder::under`), and what each rung's plan costs.
    pub(crate) static PLANNER_RUNG: Cell<Option<u8>> = const { Cell::new(None) };
    static PLAN_CACHE_MODE_VAR: Cell<i32> = const { Cell::new(0) };
    static LOCKS_TAKEN: Cell<u32> = const { Cell::new(0) };
    static LOCK_TRACE: std::cell::RefCell<Option<Vec<(Oid, i32)>>> = const { std::cell::RefCell::new(None) };
    static PLANNER_DEPENDS_ON_ROLE: Cell<bool> = const { Cell::new(false) };
    /// What happens during the next planning, and how it ends.
    static PLANNING: Cell<Option<Box<dyn FnOnce() -> PgResult<()>>>> = const { Cell::new(None) };
    static USAGE_TITLES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

const RUNG_COSTS: [f64; 12] = [50.0, 10.0, 30.0, 5.0, 40.0, 60.0, 65.0, 70.0, 75.0, 80.0, 85.0, 90.0];

fn stub_planner<'a, 'mcx>(
    mcx: mcx::Mcx<'mcx>,
    parse: &'mcx mut Query<'mcx>,
    _query_string: &'a str,
    _cursor_options: i32,
    _bound_params: ParamListHandle,
) -> PgResult<PlannedStmt<'mcx>> {
    PLANNER_CALLS.with(|c| c.set(c.get() + 1));
    if let Some(meanwhile) = PLANNING.take() {
        meanwhile()?;
    }
    gravity_deps::note_cat(TYPEOID, PLANNED_TYPE); // the plan alone reads it
    if PLANNER_WITHHOLDS.get() {
        fmgr_core::note_withheld_fold();
    }
    if let Some((literal, consttype)) = PLANNER_INLINES.get() {
        stub_inlines(literal, consttype);
    }
    if let Some(oid) = PLANNER_FOLDS.get() {
        fmgr_core::note_fold(oid);
    }
    if let Some(consttype) = PLANNER_INLINES_ROW.get() {
        let m = test_mcx();
        let mut q = select_query(m, false);
        retarget(m, &mut q, |konst| Node::mk(m, Const { consttype, ..*konst.as_const().unwrap() }).unwrap());
        NoteInlinedRowTypes(&q)?;
    }
    let tree = Node::mk(
        mcx,
        ResultPlan {
            plan: Plan { total_cost: PLANNER_RUNG.get().map_or(PLANNER_COST.get(), |r| RUNG_COSTS[r as usize]), ..Plan::default() },
            resconstantqual: None,
        },
    )?;
    let tree = if _query_string == LOOKUP_SQL {
        lookup_fixture(mcx, _bound_params)?
    } else {
        tree
    };
    let mut relation_oids = types_nodes::list::OidList::nil();
    relation_oids.lappend(mcx, TEST_RELID)?;
    // The generic plan carries a PROCOID PlanInvalItem the way setrefs records
    // one for a user function; the source querytree does not (source-side
    // collection is the re-analysis lane), so this drives the generic-plan arm.
    let mut inval_items = types_nodes::list::NodeList::nil();
    inval_items.lappend(
        mcx,
        Node::mk(mcx, types_nodes::plannodes::PlanInvalItem { cacheId: PROCOID, hashValue: TEST_FUNC_HASH })?,
    )?;
    Ok(PlannedStmt {
        commandType: CmdType::CMD_SELECT,
        canSetTag: parse.canSetTag,
        planTree: Some(tree),
        rtable: parse.rtable.clone_in(mcx)?,
        relationOids: relation_oids,
        invalItems: inval_items,
        dependsOnRole: PLANNER_DEPENDS_ON_ROLE.with(Cell::get),
        ..PlannedStmt::default()
    })
}

fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        planner_seams::planner::set(stub_planner);
        postgres_seams::reset_usage::set(|| USAGE_TITLES.with(|t| t.borrow_mut().push("reset".into())));
        postgres_seams::show_usage::set(|title| {
            USAGE_TITLES.with(|t| t.borrow_mut().push(title.to_owned()));
            Ok(())
        });
        syscache_seams::lookup_pg_type_shape::set(|_typid| {
            Ok(Some(types_tuple::tupdesc::PgTypeShape {
                typlen: 4,
                typbyval: true,
                typalign: b'i' as i8,
                typstorage: b'p' as i8,
                typcollation: types_core::InvalidOid,
            }))
        });
        syscache_seams::pg_type_base_shape::set(|_| {
            let shape = syscache_seams::PgTypeBaseShape { typtype: b'c' as i8, typbasetype: 0, typtypmod: -1, typelem: 0, typsubscript: 0 };
            Ok(Some(shape))
        });
        syscache_seams::pg_type_element_shape::set(|_| Ok(None));
        syscache_seams::pg_type_typrelid::set(|typid| Ok(Some(if typid >= AROUND_TYPE { typid - 1000 } else { 0 })));
        l2cache::set_messages_pending_probe(|| MESSAGE_PENDING.get());
        miscinit_seams::get_user_id::set(|| 10);
        miscinit_seams::is_bootstrap_processing_mode::set(|| false);
        aclchk_seams::object_aclcheck::set(|_, _, _, _| Ok(0));
        syscache_seams::lookup_authid_rolname::set(|_, _| Ok(None));
        syscache_seams::lookup_pg_namespace_oid_by_name::set(|_| Ok(types_core::InvalidOid));
        syscache_seams::pg_namespace_nspname::set(|_| Ok(None));
        inval_seams::accept_invalidation_messages::set(|| Ok(()));
        lock_seams::lock_acquire_extended::set(|tag, mode, _, _, _, _| {
            LOCKS_TAKEN.with(|c| c.set(c.get() + 1));
            LOCK_TRACE.with(|trace| {
                if let Some(requests) = trace.borrow_mut().as_mut() {
                    requests.push((tag.locktag_field2, mode));
                }
            });
            Ok(LOCKACQUIRE_OK)
        });
        lock_seams::lock_release::set(|_, _, _| Ok(true));
        lock_seams::mark_lock_clear::set(|_, _| {});
        xact_seams::get_current_transaction_nest_level::set(|| 1);
        catalog_seams::is_shared_relation::set(|_| false);
        analyze_seams::parse_analyze_fixedparams::set(stub_parse_analyze_fixedparams);
        rewrite_handler_seams::query_rewrite::set(stub_query_rewrite);
        rewrite_handler_seams::acquire_rewrite_locks::set(|_, _, _, _| {
            REWRITE_LOCK_CALLS.with(|c| c.set(c.get() + 1));
            Ok(())
        });
        {
            guc_tables::vars::plan_cache_mode.install_if_absent(guc_tables::GucVarAccessors {
                get: || PLAN_CACHE_MODE_VAR.with(Cell::get),
                set: |v| PLAN_CACHE_MODE_VAR.with(|c| c.set(v)),
            });
        }
        if !guc_tables::vars::cpu_operator_cost.installed() {
            guc_tables::vars::cpu_operator_cost.install(guc_tables::GucVarAccessors {
                get: || 0.0025,
                set: |_| {},
            });
        }
    });
    miscinit::SetUserIdAndSecContext(10, 0);
    PLANNER_CALLS.with(|c| c.set(0));
    PLAN_CACHE_MODE_VAR.with(|c| c.set(guc_tables::consts::PLAN_CACHE_MODE_AUTO));
}

fn test_mcx() -> mcx::Mcx<'static> {
    Box::leak(Box::new(MemoryContext::new("plancache-test"))).mcx()
}

// No matching Pop: SnapshotResetXmin needs MyProc (procarray boot); the
// pushed sentinel just satisfies ActiveSnapshotSet for the test thread.
fn push_snapshot() {
    let mcx = test_mcx();
    let snap: snapmgr::Snapshot =
        Rc::new(SnapshotData::sentinel(mcx, SnapshotType::SNAPSHOT_MVCC));
    snapmgr::PushActiveSnapshot(&snap).unwrap();
}

fn select_raw(mcx: mcx::Mcx<'static>) -> RawStmt<'static> {
    RawStmt {
        stmt: Some(Node::mk(mcx, SelectStmt::default()).unwrap()),
        stmt_location: 0,
        stmt_len: 0,
    }
}

fn select_query<'m>(mcx: mcx::Mcx<'m>, with_rel: bool) -> Query<'m> {
    let konst = Node::mk(
        mcx,
        Const {
            consttype: INT4OID,
            consttypmod: -1,
            constcollid: types_core::InvalidOid,
            constlen: 4,
            constvalue: datum::Datum::from_i32(1),
            constisnull: false,
            constbyval: true,
            location: -1,
        },
    )
    .unwrap();
    let tle = Node::mk(
        mcx,
        TargetEntry {
            expr: konst,
            resno: 1,
            resname: None,
            ressortgroupref: 0,
            resorigtbl: types_core::InvalidOid,
            resorigcol: 0,
            resjunk: false,
        },
    )
    .unwrap();
    let mut target_list = types_nodes::list::NodeList::nil();
    target_list.lappend(mcx, tle).unwrap();
    let mut rtable = types_nodes::list::NodeList::nil();
    if with_rel {
        let rte = Node::mk(
            mcx,
            RangeTblEntry {
                rtekind: RTEKind::RTE_RELATION,
                relid: TEST_RELID,
                rellockmode: 1,
                ..RangeTblEntry::default()
            },
        )
        .unwrap();
        rtable.lappend(mcx, rte).unwrap();
    }
    Query {
        commandType: CmdType::CMD_SELECT,
        canSetTag: true,
        targetList: target_list,
        rtable,
        ..Query::default()
    }
}

fn make_saved_source(with_rel: bool) -> CachedPlanSourceHandle {
    let scratch = test_mcx();
    let raw = select_raw(scratch);
    let h = CreateCachedPlan(Some(&raw), "SELECT 1", CommandTag::SELECT).unwrap();
    let qmcx = SourceQueryMcx(h);
    let mut qlist = PgVec::new_in(qmcx);
    qlist.push(select_query(qmcx, with_rel));
    CompleteCachedPlan(h, qlist, &[], types_portal::CURSOR_OPT_PARALLEL_OK, true).unwrap();
    SaveCachedPlan(h).unwrap();
    h
}

// plancache.c:432-440 copies the analyzed tree into a small context.
#[test]
fn copied_query_tree_lands_in_a_small_context() {
    install();
    let raw = select_raw(test_mcx());
    let h = CreateCachedPlan(Some(&raw), "SELECT 1", CommandTag::SELECT).unwrap();
    let scratch = test_mcx();
    let _garbage: PgVec<'static, u8> = mcx::vec_with_capacity_in(scratch, 32 * 1024).unwrap();
    let qlist = CopyQueryListToSource(h, &[select_query(scratch, false)]).unwrap();
    CompleteCachedPlan(h, qlist, &[], types_portal::CURSOR_OPT_PARALLEL_OK, true).unwrap();
    let t = SourceQueryMcx(h).context().stats_tree();
    assert!(t.arena_footprint <= 2048, "query context holds {} bytes", t.arena_footprint);
    let list = SourceQueryList(h).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].commandType, CmdType::CMD_SELECT);
    assert_eq!(list[0].targetList.len(), 1);
    DropCachedPlan(h);
}

#[test]
fn cache_ids_match_c_headers() {
    assert_eq!(PROCOID, 47);
    assert_eq!(TYPEOID, 82);
    assert_eq!(NAMESPACEOID, 38);
    assert_eq!(OPEROID, 40);
    assert_eq!(AMOPOPID, 3);
    assert_eq!(FOREIGNSERVEROID, 32);
    assert_eq!(FOREIGNDATAWRAPPEROID, 30);
}

#[test]
fn seams_route_to_this_crate() {
    init_seams();
    assert!(plancache_portal_seams::release_cached_plan::is_installed());
    assert!(plancache_portal_seams::init_plan_cache::is_installed());
}

#[test]
fn generic_plan_built_once_and_warm_hit_reuses_it() {
    install();
    push_snapshot();
    let h = make_saved_source(true);
    assert!(CachedPlanIsValid(h));
    assert!(CachedPlanResultDesc(h).is_some());

    let p1 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(PLANNER_CALLS.with(Cell::get), 1);
    let stmts = CachedPlanStmtList(p1);
    assert_eq!(stmts.len(), 1);
    assert_eq!(stmts[0].commandType, CmdType::CMD_SELECT);

    let locks_before = LOCKS_TAKEN.with(Cell::get);
    let p2 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(p1, p2);
    assert_eq!(PLANNER_CALLS.with(Cell::get), 1);
    // Warm hit: planner+executor lock walks, one lock per rtable rel each.
    assert_eq!(LOCKS_TAKEN.with(Cell::get), locks_before + 2);

    ReleaseCachedPlan(p1);
    ReleaseCachedPlan(p2);
    DropCachedPlan(h);
}

#[test]
fn a_dropped_source_offers_no_other_plan() {
    install();
    push_snapshot();
    let h = make_saved_source(true);
    let plan = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(CachedPlanLiveSource(plan), Some(h));
    DropCachedPlan(h);
    assert_eq!(CachedPlanLiveSource(plan), None, "the pinned plan outlives its source");
    assert!(with_cache(|pc| source_mut(pc, h).dead), "tombstoned, its handle still the slot's");
    let calls = PLANNER_CALLS.with(Cell::get);
    for dead in [h, CachedPlanSourceHandle(0)] {
        assert!(!CachedPlanSourceIsValid(dead));
        assert!(GetAlternativePlan(dead, plan, ParamListHandle::NULL, None, &[]).unwrap().is_none());
        let found = GetAdmittedPlan(dead, ParamListHandle::NULL, QueryEnvHandle::NULL, plan, Search::Write, 0, &mut |_, _, _| panic!("a plan of a dropped source"));
        assert!(found.unwrap().is_none());
    }
    assert_eq!(PLANNER_CALLS.with(Cell::get), calls, "nothing planned");
    ReleaseCachedPlan(plan);
    assert!(!CachedPlanSourceLives(h), "the last pin frees the slot");
}

#[test]
fn a_source_dropped_while_its_other_plans_are_tried_harms_none_of_them() {
    install();
    push_snapshot();
    for admitted in [true, false] {
        let h = make_saved_source(true);
        let refused = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
        let mut asked = 0;
        let found = GetAdmittedPlan(h, ParamListHandle::NULL, QueryEnvHandle::NULL, refused, Search::Write, 0, &mut |_, _, _| {
            asked += 1;
            if asked == 1 {
                DropCachedPlan(h);
            }
            Ok(admitted)
        })
        .unwrap();
        assert_eq!((found.is_some(), CachedPlanSourceLives(h)), (admitted, false));
        if let Some(plan) = found {
            assert_eq!(CachedPlanStmtList(plan).len(), 1);
            ReleaseCachedPlan(plan);
        }
        ReleaseCachedPlan(refused);
        let (idx, _) = decode(h.0);
        with_cache(|pc| assert!(pc.sources[idx].is_none(), "every pin is given back"));
    }
}

#[test]
fn a_cursors_other_plan_leaves_the_source_as_it_was() {
    install();
    push_snapshot();
    let h = make_saved_source(true);
    let get = || GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    let refused = get();
    let other = GetAdmittedPlan(h, ParamListHandle::NULL, QueryEnvHandle::NULL, refused, Search::Cursor, 0, &mut |_, _, _| Ok(true)).unwrap().unwrap();
    assert!(other != refused);
    assert_eq!(with_source(h, |src| src.rung), None);
    // the next cursor's search asks the plan taken first; one that found none is not made again
    let mut asked = 0;
    let again = GetAdmittedPlan(h, ParamListHandle::NULL, QueryEnvHandle::NULL, refused, Search::Cursor, 0, &mut |_, _, _| Ok({ asked += 1; true })).unwrap().unwrap();
    assert_eq!(asked, 1);
    ReleaseCachedPlan(again);
    let next = get();
    assert!(next == refused, "the statement's next execution keeps its generic plan");
    for p in [next, other, refused] {
        ReleaseCachedPlan(p);
    }
    DropCachedPlan(h);
}

#[test]
fn a_reads_search_is_remembered_for_its_reader() {
    install();
    push_snapshot();
    let h = make_saved_source(true);
    let refused = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    let ask = |reader, answer| {
        let mut asked = 0;
        let found = GetAdmittedPlan(h, ParamListHandle::NULL, QueryEnvHandle::NULL, refused, Search::Read, reader, &mut |_, _, _| Ok({ asked += 1; answer })).unwrap();
        found.into_iter().for_each(ReleaseCachedPlan);
        asked
    };
    let all = RUNG_COSTS.len();
    assert_eq!((ask(0, false), ask(0, false), ask(0, false)), (all, all, 0), "given up after the second search");
    assert_eq!(ask(1, false), all, "another reader's search is its own");
    assert_eq!(with_source(h, |src| src.rung), None);
    assert_eq!(ask(1, true), 1);
    ReleaseCachedPlan(refused);
    DropCachedPlan(h);
}

#[test]
fn an_admitted_plan_takes_the_slot_of_the_arguments_it_was_built_for() {
    install();
    push_snapshot();
    let h = make_saved_source(true);
    with_int_param(7, |params| {
        let (refused, _) = GetBoundPlan(h, params).unwrap();
        let mut admit = |_: CachedPlanHandle, _: &'static PlannedStmt<'static>, _: bool| Ok(true);
        let new = GetAdmittedPlan(h, params, QueryEnvHandle::NULL, refused, Search::Read, 0, &mut admit).unwrap().unwrap();
        ReleaseCachedPlan(refused);
        let calls = PLANNER_CALLS.with(Cell::get);
        let (again, _) = GetBoundPlan(h, params).unwrap();
        assert_eq!((again, PLANNER_CALLS.with(Cell::get)), (new, calls), "the same arguments search no more");
        ReleaseCachedPlan(again);
        ReleaseCachedPlan(new);
    });
    DropCachedPlan(h);
}

#[test]
fn a_refused_plan_gives_way_to_the_cheapest_admitted_one() {
    install();
    push_snapshot();
    let h = make_saved_source(true);
    let get = || GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    let cost = |p| cached_plan_cost(CachedPlanStmtList(p), false);
    let refused = get();
    let (mut asked, mut again) = (Vec::new(), Vec::new());
    // no plan admitted: the source keeps the one it had
    let none = GetAdmittedPlan(h, ParamListHandle::NULL, QueryEnvHandle::NULL, refused, Search::Write, 0, &mut |p, _, last| {
        if last { again.push(cost(p)) } else { asked.push(cost(p)) }
        Ok(false)
    });
    assert!(none.unwrap().is_none());
    assert_eq!(asked, [5.0, 10.0, 30.0, 40.0, 50.0, 60.0, 65.0, 70.0, 75.0, 80.0, 85.0, 90.0], "the cheapest first");
    assert_eq!((again.len(), &again[..3]), (asked.len() + 1, &[1.0, 5.0, 10.0][..]), "then once more, the plan it had first");
    assert_eq!(with_source(h, |s| (s.rung, s.gplan)), (None, Some(refused)));
    // the cheapest is refused too: the next one runs, and takes the generic slot
    let new = GetAdmittedPlan(h, ParamListHandle::NULL, QueryEnvHandle::NULL, refused, Search::Write, 0, &mut |p, _, _| Ok(cost(p) > 5.0)).unwrap().unwrap();
    assert_eq!(cost(new), 10.0);
    ReleaseCachedPlan(refused);
    let calls = PLANNER_CALLS.with(Cell::get);
    let again = get();
    assert_eq!((again, PLANNER_CALLS.with(Cell::get)), (new, calls), "a rerun searches no more");
    ReleaseCachedPlan(again);
    ReleaseCachedPlan(new);
    // a plan built later (a custom one too) is built under the rung found, until the statement is analyzed again
    let built = BuildCachedPlan(h, ParamListHandle::NULL, QueryEnvHandle::NULL).unwrap();
    with_plan(built, |p| p.refcount += 1);
    assert_eq!(cost(built), 10.0);
    ReleaseCachedPlan(built);
    PlanCacheRelCallback(Datum::from_oid(InvalidOid), TEST_RELID);
    let fresh = get();
    assert_eq!((cost(fresh), with_source(h, |s| s.rung)), (1.0, None));
    ReleaseCachedPlan(fresh);
    DropCachedPlan(h);
}

#[test]
fn an_order_picked_write_keeps_its_refusal() {
    use types_nodes::plannodes::{Append, Limit, ModifyTable, PlannedStmt};
    let m = test_mcx();
    let leaf = || Node::mk(m, ResultPlan { plan: Plan::default(), resconstantqual: None }).unwrap();
    let write = |onConflictAction, input| {
        let plan = Plan { lefttree: Some(input), ..Plan::default() };
        let tree = Node::mk(m, ModifyTable { plan, operation: CmdType::CMD_INSERT, onConflictAction, ..ModifyTable::default() }).unwrap();
        PlannedStmt { commandType: CmdType::CMD_INSERT, planTree: Some(tree), ..PlannedStmt::default() }
    };
    let limit = || Node::mk(m, Limit { plan: Plan { lefttree: Some(leaf()), ..Plan::default() }, ..Limit::default() }).unwrap();
    let append = Node::mk(m, Append { appendplans: types_nodes::NodeList::make1(m, limit()).unwrap(), ..Append::default() }).unwrap();
    assert!(replannable_write(&write(0, leaf())));
    assert!(!replannable_write(&write(1, leaf())), "ON CONFLICT DO NOTHING");
    assert!(!replannable_write(&write(0, limit())));
    assert!(!replannable_write(&write(0, append)), "a LIMIT in a UNION ALL's arm");
    let read = PlannedStmt { commandType: CmdType::CMD_SELECT, planTree: Some(leaf()), ..PlannedStmt::default() };
    assert!(!replannable_write(&read));
    assert!(!replannable(&read), "a plain read keeps its own road");
    // a SELECT .. FOR UPDATE: its rows and locks are any plan's, but for a LIMIT's
    let marks = || types_nodes::NodeList::make1(m, Node::mk(m, types_nodes::plannodes::PlanRowMark::default()).unwrap()).unwrap();
    let lock = |tree| PlannedStmt { commandType: CmdType::CMD_SELECT, planTree: Some(tree), rowMarks: marks(), ..PlannedStmt::default() };
    assert!(replannable(&lock(leaf())));
    assert!(!replannable(&lock(limit())), "LIMIT .. FOR UPDATE");
    // a CTE's own plan may be any, the reader of one inside a subplan not
    let beside = |sub| PlannedStmt { subplans: types_nodes::list::OptNodeList::make1(m, Some(sub)).unwrap(), ..lock(leaf()) };
    let cte = Node::mk(m, types_nodes::plannodes::CteScan::default()).unwrap();
    let read = Node::mk(m, ResultPlan { plan: Plan { lefttree: Some(cte), ..Plan::default() }, resconstantqual: None }).unwrap();
    assert!(replannable(&beside(leaf())));
    assert!(!replannable(&beside(read)), "its rows at a recheck are not PostgreSQL's");
}

#[test]
fn saved_join_replays_both_lock_walks_in_order() {
    install();
    push_snapshot();
    let raw = select_raw(test_mcx());
    let h = CreateCachedPlan(Some(&raw), "select 1", CommandTag::SELECT).unwrap();
    let mcx = SourceQueryMcx(h);
    let mut q = select_query(mcx, false);
    let requests = [(TEST_RELID, 1), (CALL_RELID, 2), (TEST_RELID, 1)];
    for (relid, mode) in requests {
        let rte = RangeTblEntry {
            rtekind: RTEKind::RTE_RELATION, relid, rellockmode: mode, ..Default::default()
        };
        q.rtable.lappend(mcx, Node::mk(mcx, rte).unwrap()).unwrap();
    }
    let result = RangeTblEntry { rtekind: RTEKind::RTE_RESULT, ..Default::default() };
    q.rtable.lappend(mcx, Node::mk(mcx, result).unwrap()).unwrap();
    let mut queries = PgVec::new_in(mcx);
    queries.push(q);
    CompleteCachedPlan(h, queries, &[], types_portal::CURSOR_OPT_PARALLEL_OK, true).unwrap();
    SaveCachedPlan(h).unwrap();
    let first = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    let expected = requests.repeat(2);
    for _ in 0..2 {
        LOCK_TRACE.with(|trace| trace.replace(Some(Vec::new())));
        let p = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
        assert_eq!(first, p);
        assert_eq!(LOCK_TRACE.with(|trace| trace.take()).unwrap(), expected);
        ReleaseCachedPlan(p);
    }
    ReleaseCachedPlan(first);
    DropCachedPlan(h);
}

fn query_with_onconflict_sublink_rel<'m>(mcx: mcx::Mcx<'m>) -> Query<'m> {
    let mut inner = Node::build::<Query>(mcx).unwrap();
    inner.commandType = CmdType::CMD_SELECT;
    inner.canSetTag = true;
    let inner_rte = Node::mk(
        mcx,
        RangeTblEntry {
            rtekind: RTEKind::RTE_RELATION,
            relid: ONCONFLICT_RELID,
            rellockmode: 1,
            ..RangeTblEntry::default()
        },
    )
    .unwrap();
    inner.rtable.lappend(mcx, inner_rte).unwrap();
    let sl = Node::mk(
        mcx,
        SubLink {
            subLinkType: SubLinkType::EXISTS_SUBLINK,
            subLinkId: 0,
            testexpr: None,
            operName: types_nodes::list::NodeList::nil(),
            subselect: inner.seal(),
            location: -1,
        },
    )
    .unwrap();
    let oc = Node::mk(
        mcx,
        OnConflictExpr { onConflictWhere: Some(sl), ..OnConflictExpr::default() },
    )
    .unwrap();
    let mut q = select_query(mcx, true);
    q.hasSubLinks = true;
    q.onConflict = Some(oc);
    q
}

#[test]
fn onconflict_where_sublink_rel_is_a_source_dependency() {
    install();
    push_snapshot();
    let scratch = test_mcx();
    let raw = select_raw(scratch);
    let h = CreateCachedPlan(Some(&raw), "INSERT ... ON CONFLICT", CommandTag::SELECT).unwrap();
    let qmcx = SourceQueryMcx(h);
    let mut qlist = PgVec::new_in(qmcx);
    qlist.push(query_with_onconflict_sublink_rel(qmcx));
    CompleteCachedPlan(h, qlist, &[], types_portal::CURSOR_OPT_PARALLEL_OK, true).unwrap();
    SaveCachedPlan(h).unwrap();
    assert!(CachedPlanIsValid(h));

    PlanCacheRelCallback(Datum::from_oid(InvalidOid), ONCONFLICT_RELID);
    assert!(
        !CachedPlanIsValid(h),
        "C extract_query_dependencies walks onConflict; a rel only in ON CONFLICT WHERE must invalidate the source"
    );
    DropCachedPlan(h);
}

#[test]
fn rel_inval_flushes_saved_plan_and_nonmatching_does_not() {
    install();
    push_snapshot();
    let h = make_saved_source(true);
    let p = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    ReleaseCachedPlan(p);

    PlanCacheRelCallback(Datum::from_oid(InvalidOid), TEST_RELID + 1);
    assert!(CachedPlanIsValid(h));

    PlanCacheRelCallback(Datum::from_oid(InvalidOid), TEST_RELID);
    assert!(!CachedPlanIsValid(h));

    DropCachedPlan(h);
}

// The function-dependency inval loop end-to-end through the committed inval
// machinery: a saved plan with a generic plan carrying a PROCOID PlanInvalItem,
// a PROCOID inval message dispatched via CallSyscacheCallbacks, then the next
// GetCachedPlan re-plans (the generic-plan arm; no re-analysis needed).
#[test]
fn func_inval_invalidates_generic_plan_and_replans() {
    install();
    InitPlanCache().unwrap();
    push_snapshot();
    let h = make_saved_source(true);

    let p1 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(PLANNER_CALLS.with(Cell::get), 1);
    ReleaseCachedPlan(p1);

    // A non-matching hash on PROCOID must not invalidate.
    inval::invalidate::CallSyscacheCallbacks(PROCOID, TEST_FUNC_HASH ^ 1).unwrap();
    let p2 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(PLANNER_CALLS.with(Cell::get), 1, "warm hit: no re-plan on miss");
    ReleaseCachedPlan(p2);

    // Matching PROCOID inval: source stays valid, generic plan is invalidated.
    inval::invalidate::CallSyscacheCallbacks(PROCOID, TEST_FUNC_HASH).unwrap();
    assert!(CachedPlanIsValid(h), "source querytree stays valid");

    let p3 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(PLANNER_CALLS.with(Cell::get), 2, "generic plan re-planned after inval");
    let stmts = CachedPlanStmtList(p3);
    assert_eq!(stmts.len(), 1);
    ReleaseCachedPlan(p3);
    DropCachedPlan(h);
}

#[test]
fn invalid_oid_inval_flushes_any_rel_dependent_plan() {
    install();
    push_snapshot();
    let h = make_saved_source(true);
    PlanCacheRelCallback(Datum::from_oid(InvalidOid), InvalidOid);
    assert!(!CachedPlanIsValid(h));
    DropCachedPlan(h);
}

#[test]
fn reset_plan_cache_skips_non_revalidatable_sources() {
    install();
    let h_txn = CreateCachedPlan(None, "", types_portal::CMDTAG_UNKNOWN).unwrap();
    let qmcx = SourceQueryMcx(h_txn);
    CompleteCachedPlan(h_txn, PgVec::new_in(qmcx), &[], 0, false).unwrap();
    SaveCachedPlan(h_txn).unwrap();

    push_snapshot();
    let h_sel = make_saved_source(false);

    ResetPlanCache();
    assert!(CachedPlanIsValid(h_txn));
    assert!(!CachedPlanIsValid(h_sel));

    DropCachedPlan(h_txn);
    DropCachedPlan(h_sel);
}

// DISCARD ALL: a source that is not parsed again before its use (a function's statement, SPI's) is analyzed anew, as after
// ResetPlanCache; an unnamed statement's stays with its plan while no plan setting moved since the last DISCARD ALL.
#[test]
fn discard_all_reanalyzes_all_but_the_reparsed_sources() {
    install();
    push_snapshot();
    DiscardPlans();
    let (function, unnamed) = (make_saved_source(false), make_saved_source(false));
    MarkCachedPlanReparsed(unnamed);
    let plan = |h| GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    let (f, u) = (plan(function), plan(unnamed));
    let (all, kept) = (PlanCacheInvalCounter(), PlanCacheKeptCounter());
    DiscardPlans();
    assert!(!CachedPlanIsValid(function) && !CachedPlanIsSimplyValid(function, f).unwrap());
    assert!(CachedPlanIsValid(unnamed));
    assert_ne!(PlanCacheInvalCounter(), all);
    assert_eq!(PlanCacheKeptCounter(), kept);
    let (f2, u2) = (plan(function), plan(unnamed));
    assert!(f2 != f && u2 == u, "the function's statement planned anew, the unnamed one not");

    DISCARDED_AT.set(Some(guc::store::plan_settings_generation().wrapping_sub(1)));
    DiscardPlans();
    assert!(!CachedPlanIsValid(unnamed), "a setting moved since");
    assert_ne!(PlanCacheKeptCounter(), kept);
    [f, u, f2, u2].into_iter().for_each(ReleaseCachedPlan);
    DropCachedPlan(function);
    DropCachedPlan(unnamed);
}

// A revalidatable source with no retained raw tree (the sqlbody-style
// CreateCachedPlanForQuery shape) re-analyzes through C's analyzed_parse_tree
// arm: no re-parse, no parse analysis, just AcquireRewriteLocks + the rewrite
// of a fresh copy of the retained tree (C plancache.c:816-827).
#[test]
fn invalidated_source_without_raw_tree_rewrites_analyzed_tree() {
    install();
    push_snapshot();
    DEFAULT_ANALYZE_CALLS.with(|c| c.set(0));
    let scratch = test_mcx();
    let analyzed = select_query(scratch, false);
    let h = CreateCachedPlanForQuery(&analyzed, "SELECT 1", CommandTag::SELECT).unwrap();
    let qmcx = SourceQueryMcx(h);
    let mut qlist = PgVec::new_in(qmcx);
    qlist.push(select_query(qmcx, false));
    CompleteCachedPlan(h, qlist, &[], types_portal::CURSOR_OPT_PARALLEL_OK, true).unwrap();
    SaveCachedPlan(h).unwrap();

    let p1 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    ReleaseCachedPlan(p1);
    PlanCacheSysCallback(Datum::from_oid(InvalidOid), NAMESPACEOID, 0);
    assert!(!CachedPlanIsValid(h));

    let locks_before = REWRITE_LOCK_CALLS.with(Cell::get);
    let p2 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert!(CachedPlanIsValid(h));
    // The analyzed arm never re-runs parse analysis, and it does take the
    // rewriter's locks.
    assert_eq!(DEFAULT_ANALYZE_CALLS.with(Cell::get), 0);
    assert_eq!(REWRITE_LOCK_CALLS.with(Cell::get), locks_before + 1);
    assert_eq!(CachedPlanStmtList(p2).len(), 1);
    assert_eq!(SourceQueryList(h).unwrap().len(), 1);
    ReleaseCachedPlan(p2);
    DropCachedPlan(h);
}

// The postRewrite hook (C SetPostRewriteHook) runs on the transient list of
// whichever re-analysis arm produced it, and its error propagates as an error
// rather than leaving the source half-rebuilt.
#[test]
fn post_rewrite_hook_runs_on_both_reanalysis_arms() {
    install();
    push_snapshot();

    // raw-tree arm
    POST_REWRITE_CALLS.with(|c| c.set(0));
    let h = make_saved_source(false);
    SetCachedPlanPostRewrite(h, stub_post_rewrite, 3);
    let p1 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(POST_REWRITE_CALLS.with(Cell::get), 0);
    ReleaseCachedPlan(p1);
    PlanCacheSysCallback(Datum::from_oid(InvalidOid), NAMESPACEOID, 0);
    let p2 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(POST_REWRITE_CALLS.with(Cell::get), 1);
    ReleaseCachedPlan(p2);
    DropCachedPlan(h);

    // analyzed-tree arm
    POST_REWRITE_CALLS.with(|c| c.set(0));
    let scratch = test_mcx();
    let analyzed = select_query(scratch, false);
    let h2 = CreateCachedPlanForQuery(&analyzed, "SELECT 1", CommandTag::SELECT).unwrap();
    let qmcx = SourceQueryMcx(h2);
    let mut qlist = PgVec::new_in(qmcx);
    qlist.push(select_query(qmcx, false));
    CompleteCachedPlan(h2, qlist, &[], types_portal::CURSOR_OPT_PARALLEL_OK, true).unwrap();
    SetCachedPlanPostRewrite(h2, stub_post_rewrite, 3);
    SaveCachedPlan(h2).unwrap();
    let p3 = GetCachedPlan(h2, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(POST_REWRITE_CALLS.with(Cell::get), 0);
    ReleaseCachedPlan(p3);
    PlanCacheSysCallback(Datum::from_oid(InvalidOid), NAMESPACEOID, 0);
    let p4 = GetCachedPlan(h2, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(POST_REWRITE_CALLS.with(Cell::get), 1);
    ReleaseCachedPlan(p4);
    DropCachedPlan(h2);
}

// A postRewrite hook that raises leaves the source invalid and the error at the
// caller — the next fetch retries, exactly as an analysis error does.
#[test]
fn post_rewrite_hook_error_leaves_source_invalid() {
    install();
    push_snapshot();
    let h = make_saved_source(false);
    SetCachedPlanPostRewrite(h, stub_post_rewrite_fails, 0);
    let p1 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    ReleaseCachedPlan(p1);
    PlanCacheSysCallback(Datum::from_oid(InvalidOid), NAMESPACEOID, 0);
    let err = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL)
        .err().expect("the hook's error must reach the caller");
    assert!(err.message().contains("post-rewrite refusal"), "{:?}", err.message());
    assert!(!CachedPlanIsValid(h));
    DropCachedPlan(h);
}

// Sinval flushes the querytree; with no installed hook the next fetch
// re-analyzes a copy of the retained raw tree via the fixedparams default.
#[test]
fn invalidated_source_reanalyzes_via_fixedparams_default() {
    install();
    push_snapshot();
    DEFAULT_ANALYZE_CALLS.with(|c| c.set(0));
    let h = make_saved_source(false);

    let p1 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(DEFAULT_ANALYZE_CALLS.with(Cell::get), 0);
    ReleaseCachedPlan(p1);

    PlanCacheSysCallback(Datum::from_oid(InvalidOid), NAMESPACEOID, 0);
    assert!(!CachedPlanIsValid(h));

    let p2 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(DEFAULT_ANALYZE_CALLS.with(Cell::get), 1);
    assert!(CachedPlanIsValid(h));
    assert_eq!(CachedPlanStmtList(p2).len(), 1);
    ReleaseCachedPlan(p2);
    DropCachedPlan(h);
}

thread_local! {
    static REANALYZE_CALLS: Cell<u32> = const { Cell::new(0) };
    static DEFAULT_ANALYZE_CALLS: Cell<u32> = const { Cell::new(0) };
    static POST_REWRITE_CALLS: Cell<u32> = const { Cell::new(0) };
    static REWRITE_LOCK_CALLS: Cell<u32> = const { Cell::new(0) };
}

fn stub_post_rewrite(
    _h: CachedPlanSourceHandle,
    _qmcx: mcx::Mcx<'static>,
    query_list: &mut PgVec<'static, Query<'static>>,
    arg: i32,
) -> PgResult<()> {
    assert_eq!(arg, 3);
    // The hook sees the rewritten list, before the source adopts it.
    assert_eq!(query_list.len(), 1);
    POST_REWRITE_CALLS.with(|c| c.set(c.get() + 1));
    Ok(())
}

fn stub_post_rewrite_fails(
    _h: CachedPlanSourceHandle,
    _qmcx: mcx::Mcx<'static>,
    _query_list: &mut PgVec<'static, Query<'static>>,
    _arg: i32,
) -> PgResult<()> {
    Err(ereport(ERROR).errmsg("post-rewrite refusal").into_error().into())
}

fn stub_parse_analyze_fixedparams<'a, 'mcx>(
    mcx: mcx::Mcx<'mcx>,
    raw: &'a RawStmt<'mcx>,
    _source_text: &'a str,
    _param_types: &'a [Oid],
    _query_env: QueryEnvHandle,
) -> PgResult<Query<'mcx>> {
    // The default arm hands over a copy of the retained tree.
    assert!(raw.stmt.is_some_and(|s| s.as_select_stmt().is_some()));
    DEFAULT_ANALYZE_CALLS.with(|c| c.set(c.get() + 1));
    Ok(select_query(mcx, false))
}

fn stub_query_rewrite<'mcx>(
    mcx: mcx::Mcx<'mcx>,
    query: Query<'mcx>,
) -> PgResult<PgVec<'mcx, Query<'mcx>>> {
    let mut v = PgVec::new_in(mcx);
    v.push(query);
    Ok(v)
}

fn stub_reanalyze(
    _h: CachedPlanSourceHandle,
    qmcx: mcx::Mcx<'static>,
    raw: &'static RawStmt<'static>,
    _query_string: &'static str,
    _param_types: &'static [Oid],
    _query_env: QueryEnvHandle,
    arg: i32,
) -> PgResult<PgVec<'static, Query<'static>>> {
    assert_eq!(arg, 7);
    assert!(raw.stmt.is_some_and(|s| s.as_select_stmt().is_some()));
    REANALYZE_CALLS.with(|c| c.set(c.get() + 1));
    let mut v = PgVec::new_in(qmcx);
    v.push(select_query(qmcx, false));
    Ok(v)
}

// Sinval flushes the querytree; the next fetch re-analyzes via the installed
// hook, rebuilds deps/search_path, and replans.
#[test]
fn invalidated_source_reanalyzes_via_installed_hook() {
    install();
    push_snapshot();
    REANALYZE_CALLS.with(|c| c.set(0));
    let h = make_saved_source(false);
    SetCachedPlanReanalyze(h, stub_reanalyze, 7);

    let p1 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(REANALYZE_CALLS.with(Cell::get), 0);
    ReleaseCachedPlan(p1);

    PlanCacheSysCallback(Datum::from_oid(InvalidOid), NAMESPACEOID, 0);
    assert!(!CachedPlanIsValid(h));

    let planner_before = PLANNER_CALLS.with(Cell::get);
    let p2 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(REANALYZE_CALLS.with(Cell::get), 1);
    assert!(CachedPlanIsValid(h));
    assert_eq!(PLANNER_CALLS.with(Cell::get), planner_before + 1);
    assert_eq!(CachedPlanStmtList(p2).len(), 1);
    assert_eq!(SourceQueryList(h).unwrap().len(), 1);
    ReleaseCachedPlan(p2);
    DropCachedPlan(h);
}

#[test]
fn revalidation_reports_parse_analysis_statistics() {
    install();
    push_snapshot();
    let h = make_saved_source(false);
    let p1 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    ReleaseCachedPlan(p1);
    PlanCacheSysCallback(Datum::from_oid(InvalidOid), NAMESPACEOID, 0);
    assert!(!CachedPlanIsValid(h));

    USAGE_TITLES.with(|t| t.borrow_mut().clear());
    guc_tables::backing::set_log_parser_stats(true);
    let p2 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL);
    guc_tables::backing::set_log_parser_stats(false);
    let p2 = p2.unwrap();
    assert!(CachedPlanIsValid(h));
    assert_eq!(
        USAGE_TITLES.with(|t| t.borrow().clone()),
        ["reset", "PARSE ANALYSIS STATISTICS", "reset", "REWRITER STATISTICS"]
    );
    ReleaseCachedPlan(p2);
    DropCachedPlan(h);
}

#[test]
fn requires_reanalysis_probe_tracks_invalidation() {
    install();
    push_snapshot();
    let h = make_saved_source(false);
    assert!(!CachedPlanSourceRequiresReanalysis(h).unwrap());
    ResetPlanCache();
    assert!(CachedPlanSourceRequiresReanalysis(h).unwrap());
    DropCachedPlan(h);

    let h_txn = CreateCachedPlan(None, "", types_portal::CMDTAG_UNKNOWN).unwrap();
    let qmcx = SourceQueryMcx(h_txn);
    CompleteCachedPlan(h_txn, PgVec::new_in(qmcx), &[], 0, false).unwrap();
    assert!(!CachedPlanSourceRequiresReanalysis(h_txn).unwrap());
    DropCachedPlan(h_txn);
}

#[test]
fn release_to_zero_frees_and_stale_handle_is_loud() {
    install();
    push_snapshot();
    let h = make_saved_source(false);
    let p = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    ReleaseCachedPlan(p); // portal's count; gplan still holds one
    DropCachedPlan(h); // releases the gplan refcount -> frees the plan
    let stale = std::panic::catch_unwind(|| CachedPlanStmtList(p));
    assert!(stale.is_err());
    let stale_src = std::panic::catch_unwind(|| CachedPlanIsValid(h));
    assert!(stale_src.is_err());
}

// The exact C fivefold heuristic: five custom plans first, then generic wins
// iff its cost undercuts the average custom cost (which carries the planning
// charge).
#[test]
fn choose_custom_plan_fivefold_heuristic() {
    install();
    push_snapshot();
    let params = ParamListHandle(0xDEAD);

    let h = make_saved_source(false);
    for expected_calls in 1..=5 {
        let p = GetCachedPlan(h, params, None, QueryEnvHandle::NULL).unwrap();
        ReleaseCachedPlan(p);
        assert_eq!(PLANNER_CALLS.with(Cell::get), expected_calls);
    }
    // Sixth call: builds the generic plan, generic_cost (1.0) < avg custom
    // (1.0 + planning charge) -> generic chosen and cached.
    let p6 = GetCachedPlan(h, params, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(PLANNER_CALLS.with(Cell::get), 6);
    let p7 = GetCachedPlan(h, params, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(PLANNER_CALLS.with(Cell::get), 6);
    assert_eq!(p6, p7);
    ReleaseCachedPlan(p6);
    ReleaseCachedPlan(p7);
    DropCachedPlan(h);

    // Expensive generic: after the probe build, choose_custom_plan flips back
    // to custom (C's recheck wart) and the losing generic is kept unexecuted.
    let h2 = make_saved_source(false);
    for _ in 0..5 {
        PLANNER_COST.with(|c| c.set(1.0));
        let p = GetCachedPlan(h2, params, None, QueryEnvHandle::NULL).unwrap();
        ReleaseCachedPlan(p);
    }
    PLANNER_COST.with(|c| c.set(1000.0));
    let calls_before = PLANNER_CALLS.with(Cell::get);
    let p = GetCachedPlan(h2, params, None, QueryEnvHandle::NULL).unwrap();
    // Generic probe build + custom rebuild.
    assert_eq!(PLANNER_CALLS.with(Cell::get), calls_before + 2);
    ReleaseCachedPlan(p);
    PLANNER_COST.with(|c| c.set(1.0));
    DropCachedPlan(h2);
}

#[test]
fn force_generic_plan_mode_skips_customs() {
    install();
    push_snapshot();
    PLAN_CACHE_MODE_VAR.with(|c| c.set(guc_tables::consts::PLAN_CACHE_MODE_FORCE_GENERIC_PLAN));
    let h = make_saved_source(false);
    let p = GetCachedPlan(h, ParamListHandle(0xBEEF), None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(PLANNER_CALLS.with(Cell::get), 1);
    ReleaseCachedPlan(p);
    DropCachedPlan(h);
}

#[test]
fn drop_with_live_plan_reference_defers_source_free() {
    install();
    push_snapshot();
    let h = make_saved_source(false);
    let p = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    DropCachedPlan(h);
    // Plan survives its dropped source until the last release (C refcount).
    assert!(!CachedPlanStmtList(p).is_empty());
    ReleaseCachedPlan(p);
}

// The t30 sqlsmith strict-count site (plancache lib.rs:173, "stale
// CachedPlanHandle ... (released)"): launch_backend runs the on_proc_exit
// ceremony (which reclaims this registry) BEFORE the session-teardown phases
// that drop the parked executor skeleton and parked portal shells — so their
// pins release after the reclaim. C abandons outstanding refcounts at process
// death (CacheMemoryContext dies with the process); post-reclaim releases
// must be no-ops, not stale-handle panics. Red at base: panicked at the
// plan_mut stale guard. Repro shape: PREPARE p AS SELECT 1; EXECUTE p; \q.
#[test]
fn release_after_exit_reclaim_is_abandoned_not_stale() {
    install();
    push_snapshot();
    let h = make_saved_source(true);
    let p = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    ReleaseAllCachedPlansAtExit(0, 0);
    ReleaseCachedPlan(p);
    DropCachedPlan(h);
    with_cache(|pc| assert!(pc.torn_down));
    let h2 = make_saved_source(true);
    with_cache(|pc| assert!(!pc.torn_down));
    let p2 = GetCachedPlan(h2, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    ReleaseCachedPlan(p2);
    DropCachedPlan(h2);
    with_cache(|pc| {
        assert_eq!(pc.sources.iter().flatten().count(), 0);
        assert_eq!(pc.plans.iter().flatten().count(), 0);
    });
}

// Session-teardown lane (OWNER-DECISIONS B.6): the exit reclaim used to
// `clear()` the registry Vecs, keeping their capacity inside a ManuallyDrop
// TLS that dies with the backend thread — 200 PREPAREs grew `sources` and
// `plans` to ~80 KiB each, left behind by every session (measured ~115 KiB
// of the ~140 KiB/session prepare-heavy residue). The reclaim must hand
// the slabs back, not just empty them.
#[test]
fn exit_reclaim_releases_registry_slabs() {
    install();
    push_snapshot();
    let mut handles = Vec::new();
    for _ in 0..64 {
        let h = make_saved_source(true);
        let p = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
        ReleaseCachedPlan(p);
        handles.push(h);
    }
    with_cache(|pc| assert!(pc.sources.capacity() >= 64 && pc.plans.capacity() >= 64));
    ReleaseAllCachedPlansAtExit(0, 0);
    with_cache(|pc| {
        assert!(pc.torn_down);
        assert_eq!(pc.sources.capacity(), 0, "sources slab kept after exit reclaim");
        assert_eq!(pc.plans.capacity(), 0, "plans slab kept after exit reclaim");
        assert_eq!(pc.saved_plan_list.capacity(), 0);
        assert_eq!(pc.source_free.capacity(), 0);
        assert_eq!(pc.plan_free.capacity(), 0);
    });
    // Post-reclaim drops are C's abandoned refcounts: no-ops.
    for h in handles {
        DropCachedPlan(h);
    }
    with_cache(|pc| pc.torn_down = false);
}


// Regression (bug_797bd58f): RevalidateCachedQuery `.take()`s the source's
// search_path before the fallible SearchPathMatchesCurrentEnvironment probe.
// The buggy code applied `?` inside the match arm, so an Err early-returned
// BEFORE the block that restores search_path — leaving a still-valid cache
// entry with is_valid=true, search_path=None. The entry survives the aborting
// transaction and the next access panics ("valid revalidatable source lost its
// search_path"), killing the connection. The fix restores search_path
// unconditionally before propagating the error.
//
// The mockable seams are set-once, so we fault the real check with a
// deterministic, seam-free error: point the source at a fresh (uncached)
// search_path string with invalid list syntax (a trailing separator), which
// makes preprocessNamespacePath -> split_identifier_string return an
// "invalid list syntax" error out of recomputeNamespacePath, and thus out of
// SearchPathMatchesCurrentEnvironment.
#[test]
fn revalidate_restores_search_path_when_environment_probe_errors() {
    install();
    push_snapshot();
    // Wire the real namespace search_path GUC accessor so we can drive the
    // crate's NAMESPACE_SEARCH_PATH string (init_seams installs it once).
    if !guc_tables::vars::namespace_search_path.installed() {
        catalog_namespace::init_seams();
    }

    let h = make_saved_source(true);
    // Warm the source: builds the generic plan and leaves it valid + revalidatable
    // with a captured search_path.
    let p = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    ReleaseCachedPlan(p);

    let (valid_before, has_path_before, requires_reval) =
        with_source(h, |s| (s.is_valid, s.search_path.is_some(), s.requires_reval));
    assert!(valid_before, "source should be valid before the fault");
    assert!(has_path_before, "revalidatable source should hold a search_path");
    assert!(requires_reval, "SELECT source must require revalidation");

    // Repoint the environment at a fresh, syntactically-invalid search path and
    // invalidate the base path so the next probe recomputes and errors.
    guc_tables::vars::namespace_search_path.write(Some("a,".to_string()));
    catalog_namespace::assign_search_path(Some("a,"));

    // The environment probe now errors; RevalidateCachedQuery must propagate it.
    let res = RevalidateCachedQuery(h, QueryEnvHandle::NULL, true);
    assert!(res.is_err(), "faulted environment probe should propagate an error");

    // ...and critically, must have restored the source's search_path first, and
    // left is_valid unchanged, so the cache entry is not corrupted.
    let (valid_after, has_path_after) = with_source(h, |s| (s.is_valid, s.search_path.is_some()));
    assert!(
        has_path_after,
        "search_path must be restored on the error path (regression: was left None)"
    );
    assert_eq!(
        valid_after, valid_before,
        "is_valid must be unchanged on the error path"
    );

    // Clear the fault and restore a valid environment; a subsequent
    // revalidation must NOT panic on a lost search_path.
    guc_tables::vars::namespace_search_path.write(None);
    catalog_namespace::assign_search_path(None);
    // Must not panic:
    let _ = RevalidateCachedQuery(h, QueryEnvHandle::NULL, true);

    DropCachedPlan(h);
}
// Invalidation-driven replan while a plan is still pinned (the parked portal
// shell / TLS executor skeleton posture): the displaced CachedPlanQuery arena
// must not leak — it parks on the source as pending and is reclaimed when the
// last plan that could reference it releases.
#[test]
fn replan_under_pin_defers_then_reclaims_old_query_arena() {
    install();
    push_snapshot();
    let h = make_saved_source(false);
    let pending = |h| with_cache(|pc| source_mut(pc, h).pending_query_ctxs.len());

    // p1 = the generic plan, still refcounted across the invalidation (the
    // parked-shell pin). The sinval flush invalidates source and plan.
    let p1 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    PlanCacheSysCallback(Datum::from_oid(InvalidOid), NAMESPACEOID, 0);
    assert!(!CachedPlanIsValid(h));

    // Revalidation replans under the pin: the old arena defers as pending
    // instead of freeing under p1 (pre-fix it silently leaked here).
    let p2 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_ne!(p1, p2);
    assert_eq!(pending(h), 1, "displaced arena parks as pending under the pin");

    // Releasing the new plan first must NOT drain: p1 (older generation) can
    // still reference the displaced arena.
    ReleaseCachedPlan(p2);
    assert_eq!(pending(h), 1, "old-generation pin still holds the arena");

    // The pin's release is the drain site: no live plan of the source has a
    // generation at-or-below the entry's barrier anymore.
    ReleaseCachedPlan(p1);
    assert_eq!(pending(h), 0, "last old-generation release reclaims the arena");

    DropCachedPlan(h);
}

// The unpinned replan keeps its eager shape: nothing defers, nothing leaks.
#[test]
fn replan_without_pin_reclaims_old_query_arena_eagerly() {
    install();
    push_snapshot();
    let h = make_saved_source(false);
    let pending = |h| with_cache(|pc| source_mut(pc, h).pending_query_ctxs.len());

    let p1 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    ReleaseCachedPlan(p1);
    PlanCacheSysCallback(Datum::from_oid(InvalidOid), NAMESPACEOID, 0);
    let p2 = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(pending(h), 0, "no pin: the old arena frees at the replan tail");
    ReleaseCachedPlan(p2);
    DropCachedPlan(h);
}

// A CMD_UTILITY Query wrapping a CALL whose transformed funcexpr carries a
// regclass Const argument (relation dependency). canSetTag=false keeps result
// desc on PORTAL_MULTI_QUERY so no utility tupdesc seam is needed.
fn call_stmt_query_with_regclass_arg<'m>(mcx: mcx::Mcx<'m>) -> Query<'m> {
    let regclass_const = Node::mk(
        mcx,
        Const {
            consttype: super::REGCLASSOID,
            consttypmod: -1,
            constcollid: types_core::InvalidOid,
            constlen: 4,
            constvalue: datum::Datum::from_oid(CALL_RELID),
            constisnull: false,
            constbyval: true,
            location: -1,
        },
    )
    .unwrap();
    let mut fe = Node::build::<types_nodes::primnodes::FuncExpr>(mcx).unwrap();
    fe.funcid = types_core::InvalidOid;
    fe.args.lappend(mcx, regclass_const).unwrap();
    let funcexpr = fe.seal_ref();
    let callstmt = Node::mk(
        mcx,
        types_nodes::rawnodes::CallStmt {
            funccall: None,
            funcexpr: Some(funcexpr),
            outargs: types_nodes::list::NodeList::nil(),
        },
    )
    .unwrap();
    Query {
        commandType: CmdType::CMD_UTILITY,
        canSetTag: false,
        utilityStmt: Some(callstmt),
        ..Query::default()
    }
}

// Regression: extract_query_dependencies' CMD_UTILITY/CallStmt arm must record
// the CALL's transformed-arg relation deps. Without it the plansource carries
// no relation_oids and survives DDL, re-planning a stale analyzed tree
// (type-confusion sink via the planner's selectivity path).
#[test]
fn call_stmt_transformed_arg_relation_is_a_source_dependency() {
    install();
    push_snapshot();
    let scratch = test_mcx();
    let raw = select_raw(scratch);
    let h = CreateCachedPlan(Some(&raw), "CALL p(...)", CommandTag::SELECT).unwrap();
    let qmcx = SourceQueryMcx(h);
    let mut qlist = PgVec::new_in(qmcx);
    qlist.push(call_stmt_query_with_regclass_arg(qmcx));
    CompleteCachedPlan(h, qlist, &[], types_portal::CURSOR_OPT_PARALLEL_OK, true).unwrap();
    SaveCachedPlan(h).unwrap();
    assert!(CachedPlanIsValid(h));

    PlanCacheRelCallback(Datum::from_oid(InvalidOid), CALL_RELID + 1);
    assert!(CachedPlanIsValid(h), "unrelated relid must not invalidate");

    PlanCacheRelCallback(Datum::from_oid(InvalidOid), CALL_RELID);
    assert!(
        !CachedPlanIsValid(h),
        "DDL on a CALL argument's relation must invalidate the cached utility statement"
    );
    DropCachedPlan(h);
}

// A saved source with its generic plan built: `rls` marks the querytree as
// rewritten under row-level security, `role_plan` makes the planner flag the
// generic plan as role-dependent.
fn make_role_source(rls: bool, role_plan: bool) -> CachedPlanSourceHandle {
    let scratch = test_mcx();
    let raw = select_raw(scratch);
    let h = CreateCachedPlan(Some(&raw), "SELECT 1", CommandTag::SELECT).unwrap();
    let qmcx = SourceQueryMcx(h);
    let mut qlist = PgVec::new_in(qmcx);
    let mut query = select_query(qmcx, false);
    query.hasRowSecurity = rls;
    qlist.push(query);
    CompleteCachedPlan(h, qlist, &[], types_portal::CURSOR_OPT_PARALLEL_OK, true).unwrap();
    SaveCachedPlan(h).unwrap();
    PLANNER_DEPENDS_ON_ROLE.with(|c| c.set(role_plan));
    let plan = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    PLANNER_DEPENDS_ON_ROLE.with(|c| c.set(false));
    ReleaseCachedPlan(plan);
    h
}

// Between Bind and Execute the statement may be rewritten for another role: a refused plan is then planned again from
// neither that query nor one rewritten on the way.
#[test]
fn a_refused_plan_is_not_replaced_by_one_of_another_query() {
    install();
    push_snapshot();
    let get = |h| GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    let role = |r| miscinit::SetUserIdAndSecContext(r, 0);
    let instead = |h, refused| {
        let null = ParamListHandle::NULL;
        let ladder = GetAdmittedPlan(h, null, QueryEnvHandle::NULL, refused, Search::Write, 0, &mut |_, _, _| Ok(true)).unwrap();
        let other = GetAlternativePlan(h, refused, null, None, &[]).unwrap().map(|a| a.handle);
        for p in ladder.into_iter().chain(other) {
            ReleaseCachedPlan(p);
        }
        (ladder.is_some(), other.is_some())
    };
    for (rls, role_plan) in [(true, false), (false, true)] {
        let h = make_role_source(rls, role_plan);
        let refused = get(h);
        assert_eq!(instead(h, refused), (true, true), "nothing changed");
        role(11);
        assert_eq!(instead(h, refused), (false, false), "another role, rls {rls}");
        let theirs = get(h);
        role(10);
        ReleaseCachedPlan(theirs);
        if rls {
            assert_eq!(instead(h, refused), (false, false), "rewritten for another role");
            let mine = get(h);
            assert_eq!(instead(h, refused), (false, false), "rewritten since, for this one again");
            assert_eq!(instead(h, mine), (true, true));
            ReleaseCachedPlan(mine);
        } else {
            assert_eq!(instead(h, refused), (true, true), "the same query, planned for another role in between");
        }
        let last = get(h);
        invalidate_source(h);
        assert_eq!(instead(h, last), (false, false), "invalidated");
        ReleaseCachedPlan(last);
        ReleaseCachedPlan(refused);
        DropCachedPlan(h);
    }
}

fn generic_plan_valid(h: CachedPlanSourceHandle) -> bool {
    with_cache(|pc| {
        let gplan = source_mut(pc, h).gplan.expect("saved source keeps its generic plan");
        plan_mut(pc, gplan).is_valid
    })
}

// upstream 0b12f56bfac1 (18.6): pg_auth_members / pg_authid / pg_database
// invals drop the querytree and generic plan of an RLS-rewritten source, only
// the generic plan of a role-dependent one, and nothing else; a pg_database
// row of another database (hash != ours, != 0) is ignored.
#[test]
fn role_callback_invalidates_only_role_dependent_plans() {
    install();
    push_snapshot();
    let no_arg = Datum::from_oid(InvalidOid);
    for cacheid in [AUTHMEMROLEMEM, AUTHOID, DATABASEOID] {
        let rls = make_role_source(true, false);
        let role = make_role_source(false, true);
        let plain = make_role_source(false, false);
        for h in [rls, role, plain] {
            assert!(CachedPlanIsValid(h) && generic_plan_valid(h));
        }

        // another database's pg_database row: our hash is initialize_acl's
        // (0 here, never run), so any nonzero hash is some other database
        PlanCacheRoleCallback(no_arg, DATABASEOID, 0x5EED);
        for h in [rls, role, plain] {
            assert!(CachedPlanIsValid(h) && generic_plan_valid(h), "cacheid {cacheid}");
        }

        PlanCacheRoleCallback(no_arg, cacheid, 0);
        assert!(!CachedPlanIsValid(rls), "cacheid {cacheid}");
        assert!(!generic_plan_valid(rls), "cacheid {cacheid}");
        assert!(CachedPlanIsValid(role), "cacheid {cacheid}");
        assert!(!generic_plan_valid(role), "cacheid {cacheid}");
        assert!(CachedPlanIsValid(plain), "cacheid {cacheid}");
        assert!(generic_plan_valid(plain), "cacheid {cacheid}");

        // the next fetch rebuilds what was dropped
        for h in [rls, role, plain] {
            let plan = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
            ReleaseCachedPlan(plan);
            assert!(CachedPlanIsValid(h) && generic_plan_valid(h), "cacheid {cacheid}");
            DropCachedPlan(h);
        }
    }
}

// plancache.c:222-223 CreateCachedPlan: plansource->query_string =
// pstrdup(query_string); MemoryContextSetIdentifier(source_context,
// plansource->query_string) — the CachedPlanSource context is identified by
// its query text (pg_backend_memory_contexts.ident, the memory-context dump).
#[test]
fn cached_plan_source_context_ident_is_the_query_string() {
    install();
    let scratch = test_mcx();
    let raw = select_raw(scratch);
    let h = CreateCachedPlan(Some(&raw), "SELECT 1 AS ident_probe", CommandTag::SELECT).unwrap();
    // SAFETY: source_ctx is a leak_ctx pointer alive until DropCachedPlan.
    let ident = with_cache(|pc| unsafe { (*source_mut(pc, h).source_ctx).ident() });
    assert_eq!(ident.as_deref(), Some("SELECT 1 AS ident_probe"));
    DropCachedPlan(h);
}

// setrefs.c fix_expr_common records nothing for a retained CoerceToDomain;
// only a folded-away domain reaches invalItems (record_plan_type_dependency,
// through the plan). ALTER DOMAIN therefore must not re-analyze the source.
#[test]
fn retained_coerce_to_domain_is_not_a_query_dependency() {
    let mcx = test_mcx();
    let arg = Node::mk(
        mcx,
        Const {
            consttype: INT4OID,
            consttypmod: -1,
            constcollid: types_core::InvalidOid,
            constlen: 4,
            constvalue: datum::Datum::from_i32(1),
            constisnull: false,
            constbyval: true,
            location: -1,
        },
    )
    .unwrap();
    let cd = Node::mk(
        mcx,
        types_nodes::primnodes::CoerceToDomain {
            arg,
            resulttype: 20000,
            resulttypmod: -1,
            resultcollid: types_core::InvalidOid,
            coercionformat: Default::default(),
            location: -1,
        },
    )
    .unwrap();
    let mut out = PgVec::new_in(mcx);
    let mut items = PgVec::new_in(mcx);
    record_expr_tree_deps(cd, &mut out, &mut items).unwrap();
    assert!(items.is_empty(), "CoerceToDomain must not add a TYPEOID invalItem");
    assert!(out.is_empty());
}

#[test]
fn saved_list_and_plan_pins_track_drops_in_any_order() {
    install();
    push_snapshot();
    let hs: Vec<_> = (0..4).map(|_| make_saved_source(true)).collect();
    let pinned = GetCachedPlan(hs[3], ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    DropCachedPlan(hs[0]);
    DropCachedPlan(hs[3]);
    with_cache(|pc| {
        assert_eq!(pc.saved_plan_list.len(), 2);
        for (i, h) in pc.saved_plan_list.clone().into_iter().enumerate() {
            assert_eq!(source_mut(pc, h).saved_pos, i);
        }
        assert!(source_mut(pc, hs[3]).dead, "a pinned source is tombstoned, not freed");
    });
    PlanCacheRelCallback(Datum::from_oid(InvalidOid), TEST_RELID);
    assert!(!CachedPlanIsValid(hs[1]));
    assert!(!CachedPlanIsValid(hs[2]));
    ReleaseCachedPlan(pinned);
    let (idx, _) = decode(hs[3].0);
    with_cache(|pc| assert!(pc.sources[idx].is_none(), "last release frees the tombstone"));
    DropCachedPlan(hs[1]);
    DropCachedPlan(hs[2]);
    with_cache(|pc| assert!(pc.saved_plan_list.is_empty()));
}

const LOOKUP_SQL: &str = "select wrap((select sum(v) from input where k = $1))";

fn lookup_fixture<'m>(m: mcx::Mcx<'m>, params: ParamListHandle) -> PgResult<Node<'m>> {
    use types_nodes::list::NodeList;
    use types_nodes::plannodes::{Agg, IndexScan};
    use types_nodes::primnodes::{Aggref, FuncExpr, OpExpr, Param, ParamKind, Var, INDEX_VAR, OUTER_VAR};

    fn target<'a>(m: mcx::Mcx<'a>, expr: Node<'a>) -> PgResult<Node<'a>> {
        Node::mk(m, TargetEntry {
            expr, resno: 1, resname: None, ressortgroupref: 0, resorigtbl: 0, resorigcol: 0, resjunk: false,
        })
    }

    let key = types_portal::params::slot(params, 1);
    let lhs = Node::mk(m, Var { varno: INDEX_VAR, varattno: 1, vartype: INT4OID, ..Var::default() })?;
    let rhs = match key {
        Some(k) => Node::mk(m, Const {
            consttype: INT4OID, consttypmod: -1, constcollid: 0, constlen: 4, constvalue: k.value,
            constisnull: false, constbyval: true, location: -1,
        })?,
        None => Node::mk(m, Param {
            paramkind: ParamKind::PARAM_EXTERN, paramid: 1, paramtype: INT4OID, ..Param::default()
        })?,
    };
    let eq = Node::mk(m, OpExpr {
        opno: 96, opfuncid: 65, opresulttype: types_core::BOOLOID,
        args: NodeList::make2(m, lhs, rhs)?, ..OpExpr::default()
    })?;
    let mut scan = IndexScan::default();
    scan.indexid = 50004;
    scan.scan.scanrelid = 1;
    scan.scan.plan.plan_rows = match key.map(|k| k.value.as_i32()) {
        Some(-1) => 1.0,
        Some(-9) => 100.0,
        _ => 2.0,
    };
    scan.indexqual = NodeList::make1(m, eq)?;
    let ag = Node::mk(m, Aggref { aggfnoid: 2108, aggtype: types_core::INT8OID, ..Aggref::default() })?;
    let mut agg = Agg::default();
    agg.plan.lefttree = Some(Node::mk(m, scan)?);
    agg.plan.targetlist = NodeList::make1(m, target(m, ag)?)?;
    let row = Node::mk(m, Var {
        varno: OUTER_VAR, varattno: 1, vartype: types_core::INT8OID, ..Var::default()
    })?;
    let call = Node::mk(m, FuncExpr {
        funcid: 50005, funcresulttype: INT4OID, args: NodeList::make1(m, row)?, ..FuncExpr::default()
    })?;
    Node::mk(m, ResultPlan {
        plan: Plan {
            total_cost: PLANNER_COST.with(Cell::get), lefttree: Some(Node::mk(m, agg)?),
            targetlist: NodeList::make1(m, target(m, call)?)?, ..Plan::default()
        },
        resconstantqual: None,
    })
}

fn lookup_source(argc: usize) -> CachedPlanSourceHandle {
    let raw = select_raw(test_mcx());
    let h = CreateCachedPlan(Some(&raw), LOOKUP_SQL, CommandTag::SELECT).unwrap();
    let m = SourceQueryMcx(h);
    let mut list = PgVec::new_in(m);
    let mut q = select_query(m, true);
    q.hasSubLinks = true;
    list.push(q);
    CompleteCachedPlan(h, list, &vec![INT4OID; argc], types_portal::CURSOR_OPT_NO_SCROLL, true).unwrap();
    SaveCachedPlan(h).unwrap();
    h
}

fn lookup_call(h: CachedPlanSourceHandle, key: i32, argc: usize) -> (CachedPlanHandle, bool, bool) {
    use types_portal::params;
    let slots = vec![params::ParamExternData {
        value: datum::Datum::from_i32(key), isnull: false, pflags: params::PARAM_FLAG_CONST, ptype: INT4OID,
    }; argc];
    // SAFETY: all datums are by value, and slots stay in scope through free.
    let params = unsafe { params::register_pl_owned(&slots) };
    let result = GetFunctionPlan(h, params);
    params::free(params);
    let plan = result.unwrap();
    let proof = with_plan(plan, |p| p.function_lookup);
    let generic = CachedPlanIsSourceGeneric(plan);
    ReleaseCachedPlan(plan);
    (plan, proof, generic)
}

#[test]
fn function_lookup_requires_one_changed_binding_and_rechecks_invalidation() {
    install();
    InitPlanCache().unwrap();
    push_snapshot();
    let h = lookup_source(1);
    let first = lookup_call(h, 1, 1);
    assert_eq!(first, (first.0, false, false));
    assert_eq!(lookup_call(h, 1, 1), first);
    let next = lookup_call(h, 2, 1);
    assert_eq!(next, (next.0, true, true));
    assert_eq!(lookup_call(h, 3, 1), next);
    assert_eq!(CachedPlanCounts(h), (2, 1));
    assert_eq!(PLANNER_CALLS.with(Cell::get), 2);

    inval::invalidate::CallSyscacheCallbacks(PROCOID, TEST_FUNC_HASH).unwrap();
    assert!(CachedPlanIsValid(h));
    let fresh = lookup_call(h, 3, 1);
    assert_ne!(fresh.0, next.0);
    assert_eq!(fresh, (fresh.0, false, false));
    assert_eq!(lookup_call(h, 3, 1), fresh);
    assert_eq!(CachedPlanCounts(h), (2, 2));
    assert_eq!(PLANNER_CALLS.with(Cell::get), 3);
    assert_eq!(with_source(h, |s| s.live_plans), 1);
    DropCachedPlan(h);
}

#[test]
fn function_lookup_cannot_inherit_a_forced_generic() {
    install();
    push_snapshot();
    let h = lookup_source(1);
    lookup_call(h, 1, 1);
    PLAN_CACHE_MODE_VAR.with(|v| v.set(guc_tables::consts::PLAN_CACHE_MODE_FORCE_GENERIC_PLAN));
    let forced = lookup_call(h, 2, 1);
    PLAN_CACHE_MODE_VAR.with(|v| v.set(guc_tables::consts::PLAN_CACHE_MODE_AUTO));
    assert_eq!(forced, (forced.0, false, true));
    let next = lookup_call(h, 3, 1);
    assert_eq!(next, (next.0, false, false));
    assert_eq!(lookup_call(h, 3, 1), next);
    assert_eq!(CachedPlanCounts(h), (1, 2));
    assert_eq!(PLANNER_CALLS.with(Cell::get), 3);
    DropCachedPlan(h);
}

#[test]
fn function_lookup_rejected_skew_keeps_second_key() {
    install();
    push_snapshot();
    for first in [-1, -9] {
        let calls = PLANNER_CALLS.with(Cell::get);
        let h = lookup_source(1);
        lookup_call(h, first, 1);
        let second = lookup_call(h, 2, 1);
        assert_eq!(second, (second.0, false, false));
        assert_eq!(lookup_call(h, 2, 1), second);
        assert_eq!(PLANNER_CALLS.with(Cell::get) - calls, 3);
        assert_eq!(CachedPlanCounts(h), (0, 2));
        assert_eq!(with_source(h, |s| s.live_plans), 1);
        DropCachedPlan(h);
    }
}

#[test]
fn function_lookup_key_width_boundary() {
    install();
    push_snapshot();
    for argc in [64, 65] {
        let h = lookup_source(argc);
        lookup_call(h, 1, argc);
        let next = lookup_call(h, 2, argc);
        assert_eq!(next, (next.0, argc == 64, argc == 64));
        assert_eq!(CachedPlanCounts(h), if argc == 64 { (1, 1) } else { (0, 2) });
        assert_eq!(with_source(h, |s| s.live_plans), if argc == 64 { 1 } else { 0 });
        DropCachedPlan(h);
    }
}

// Process-wide statements (shared.rs). The generations are the process's, so
// these tests take turns.
use super::shared::test_support::{
    body_literal_is_sessions, entry_bytes, entry_plan, lazy_counts, one_root_bytes, past_outlived_during, published_split,
    raw_names_the_clock, TestStore, SERIAL,
};

fn shared_source(sql: &str) -> CachedPlanSourceHandle {
    let raw = select_raw(test_mcx());
    let h = CreateCachedPlan(Some(&raw), sql, CommandTag::SELECT).unwrap();
    let m = SourceQueryMcx(h);
    let mut list = PgVec::new_in(m);
    list.push(select_query(m, true));
    CompleteCachedPlan(h, list, &[INT4OID], types_portal::CURSOR_OPT_PARALLEL_OK, true).unwrap();
    SaveCachedPlan(h).unwrap();
    h
}

fn with_int_param<R>(key: i32, f: impl FnOnce(ParamListHandle) -> R) -> R {
    use types_portal::params;
    let slots = [params::ParamExternData {
        value: datum::Datum::from_i32(key), isnull: false, pflags: params::PARAM_FLAG_CONST, ptype: INT4OID,
    }];
    // SAFETY: the datum is by value, and the slot outlives the handle.
    let handle = unsafe { params::register_pl_owned(&slots) };
    let out = f(handle);
    params::free(handle);
    out
}

fn bound(h: CachedPlanSourceHandle, key: i32) -> (CachedPlanHandle, bool) {
    with_int_param(key, |params| GetBoundPlan(h, params).unwrap())
}

fn query_text(queries: &[Query<'static>]) -> Vec<String> {
    let m = test_mcx();
    queries.iter().map(|q| outfuncs::queryToStringWithLocations(m, q).unwrap().as_str().to_owned()).collect()
}

fn plan_text(plan: CachedPlanHandle) -> Vec<String> {
    let m = test_mcx();
    CachedPlanStmtList(plan)
        .iter()
        .map(|s| outfuncs::plannedStmtToStringWithLocations(m, s).unwrap().as_str().to_owned())
        .collect()
}

fn shared_setup() -> std::sync::MutexGuard<'static, ()> {
    let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    install();
    InitPlanCache().unwrap();
    push_snapshot();
    serial
}

fn open_probe() -> SharedProbe {
    SharedStatementProbe(test_mcx()).unwrap().expect("the store is open to this thread")
}

#[test]
fn shared_statement_is_adopted_without_analysis_or_planning() {
    let _serial = shared_setup();
    let sql = "SELECT shared round trip";
    let store = TestStore::new(64 << 20);
    let probe = open_probe();
    let h = shared_source(sql);
    let (plan, hit) = bound(h, 7);
    assert!(!hit);
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Duplicate);
    assert_eq!(store.len(), 1);

    let reader = open_probe();
    let found = store.candidates(&reader, sql, &[INT4OID]);
    assert_eq!(found.len(), 1);
    assert!(store.candidates(&reader, sql, &[]).is_empty(), "other declared types are another statement");
    let planned = PLANNER_CALLS.with(Cell::get);
    let h2 = AdoptCachedPlan(&found[0], reader.moves()).unwrap().expect("adopted");
    assert_ne!(h2, h);
    assert_eq!(CachedPlanQueryString(h2), sql);
    assert_eq!(query_text(CachedPlanQueryList(h2).unwrap()), query_text(CachedPlanQueryList(h).unwrap()));
    assert_eq!(CachedPlanParamTypes(h2), CachedPlanParamTypes(h));
    assert_eq!(CachedPlanCommandTag(h2), CachedPlanCommandTag(h));
    assert_eq!(CachedPlanFixedResult(h2), CachedPlanFixedResult(h));
    assert_eq!(CachedPlanRequiresSnapshot(h2), CachedPlanRequiresSnapshot(h));
    assert_eq!(CachedPlanIsTransactionExitStmt(h2), CachedPlanIsTransactionExitStmt(h));
    assert!(CachedPlanRawParseTree(h2).unwrap().is_some());
    let deps = |h| with_source(h, |s| (s.relation_oids.to_vec(), s.inval_items.to_vec(), s.cursor_options, s.requires_reval));
    assert_eq!(deps(h2), deps(h));
    assert_eq!(deps(h2).0, vec![TEST_RELID]);
    {
        // The descriptors live in their sources' contexts: gone before the drops below.
        let (d1, d2) = (CachedPlanResultDesc(h).unwrap(), CachedPlanResultDesc(h2).unwrap());
        assert!(tupdesc::equalRowTypes(&d1, &d2));
    }
    assert!(with_source(h2, |s| s.is_complete && s.is_valid && !s.is_saved && s.search_path.is_some()));

    SaveCachedPlan(h2).unwrap();
    with_int_param(8, |params| assert!(!AdoptBoundPlan(h2, &found, params).unwrap(), "no entry for 8"));
    let (plan2, hit) = with_int_param(7, |params| {
        assert!(AdoptBoundPlan(h2, &found, params).unwrap());
        GetBoundPlan(h2, params).unwrap()
    });
    assert!(hit, "the copied plan is the source's bound plan");
    assert_eq!(PLANNER_CALLS.with(Cell::get), planned, "neither the source nor the plan was built here");
    assert_eq!(plan_text(plan2), plan_text(plan));
    assert_eq!(CachedPlanCounts(h2), (0, 1));
    assert_eq!(CachedPlanBoundGeneration(h2), Some(CachedPlanGeneration(plan2)));

    // The copy is under this backend's callbacks like any saved source.
    PlanCacheRelCallback(datum::Datum::from_oid(types_core::InvalidOid), TEST_RELID);
    assert!(!CachedPlanIsValid(h2));
    ReleaseCachedPlan(plan2);
    let (plan3, hit) = bound(h2, 7);
    assert!(!hit);
    assert_eq!(PLANNER_CALLS.with(Cell::get), planned + 1);
    ReleaseCachedPlan(plan3);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h2);
    DropCachedPlan(h);
}

#[test]
fn shared_statement_dies_with_a_dependency_generation() {
    let _serial = shared_setup();
    let sql = "SELECT shared generation";
    let store = TestStore::new(64 << 20);
    let probe = open_probe();
    let h = shared_source(sql);
    let (plan, _) = bound(h, 1);
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
    assert_eq!(store.candidates(&open_probe(), sql, &[INT4OID]).len(), 1);

    // A committed change to the relation: the sender bumps before it queues.
    l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
    assert!(store.candidates(&open_probe(), sql, &[INT4OID]).is_empty());
    assert_eq!((store.len(), store.bytes()), (0, 0), "a dead entry is removed");
    // What was built before the view moved cannot be published after.
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Moved);
    assert_eq!(store.publish(h, plan, &open_probe(), &[INT4OID]), SharedEvent::Published);

    // A plan that is not the one in the source's slot is not published.
    let (other, _) = bound(h, 2);
    assert_eq!(store.publish(h, plan, &open_probe(), &[INT4OID]), SharedEvent::Ineligible);
    ReleaseCachedPlan(other);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

#[test]
fn shared_statement_waits_for_the_readers_view_and_crosses_threads() {
    let _serial = shared_setup();
    let sql = "SELECT shared threads";
    let store = std::sync::Arc::new(TestStore::new(64 << 20));
    // This thread's view, taken before the other thread's change.
    let behind = open_probe();
    let publisher = store.clone();
    std::thread::spawn(move || {
        install();
        InitPlanCache().unwrap();
        push_snapshot();
        l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
        let probe = open_probe();
        let h = shared_source(sql);
        let (plan, _) = bound(h, 3);
        assert_eq!(publisher.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
    })
    .join()
    .unwrap();

    assert!(store.candidates(&behind, sql, &[INT4OID]).is_empty(), "an older view misses");
    assert_eq!(store.len(), 1, "but the entry is current and stays");
    assert!(l2cache::sync_view(l2cache::Domain::Rel(TEST_RELID)));
    let reader = open_probe();
    let found = store.candidates(&reader, sql, &[INT4OID]);
    assert_eq!(found.len(), 1);
    let planned = PLANNER_CALLS.with(Cell::get);
    let h = AdoptCachedPlan(&found[0], reader.moves()).unwrap().expect("adopted from another thread");
    SaveCachedPlan(h).unwrap();
    let (plan, hit) = with_int_param(3, |params| {
        assert!(AdoptBoundPlan(h, &found, params).unwrap());
        GetBoundPlan(h, params).unwrap()
    });
    assert!(hit);
    assert_eq!(PLANNER_CALLS.with(Cell::get), planned);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
    // The last references free the other thread's entry here.
    drop(found);
    drop(store);
}

#[test]
fn shared_store_keeps_its_budget_and_two_bindings_per_statement() {
    let _serial = shared_setup();
    let probe = open_probe();
    let measure = TestStore::new(64 << 20);
    let h = shared_source("SELECT shared evict 0");
    let (plan, _) = bound(h, 1);
    assert_eq!(measure.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
    let one = entry_bytes(&measure.candidates(&probe, "SELECT shared evict 0", &[INT4OID])[0]);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);

    let store = TestStore::new(one * 4 + one / 2);
    for i in 1..=6 {
        let sql = format!("SELECT shared evict {i}");
        let h = shared_source(&sql);
        let (plan, _) = bound(h, 1);
        assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
    }
    assert!(store.bytes() <= one * 4 + one / 2, "{} bytes", store.bytes());
    assert_eq!(store.len(), 4);
    assert!(store.candidates(&probe, "SELECT shared evict 1", &[INT4OID]).is_empty(), "least recently used goes first");
    assert_eq!(store.candidates(&probe, "SELECT shared evict 6", &[INT4OID]).len(), 1);

    store.trim_to(one * 2);
    assert_eq!(store.len(), 2, "the memory watchdog's trim");
    assert_eq!(store.candidates(&probe, "SELECT shared evict 6", &[INT4OID]).len(), 1, "the most recent stay");
    assert_eq!([0, 512 << 20, 2 << 30, 64 << 30].map(crate::shared::default_budget), [512 << 20, 32 << 20, 224 << 20, 512 << 20]);

    let tiny = TestStore::new(one * 2);
    let h = shared_source("SELECT shared evict 7");
    let (plan, _) = bound(h, 1);
    assert_eq!(tiny.publish(h, plan, &probe, &[INT4OID]), SharedEvent::TooLarge);
    ReleaseCachedPlan(plan);

    let group = TestStore::new(64 << 20);
    for key in 1..=3 {
        let (plan, _) = bound(h, key);
        assert_eq!(group.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
        ReleaseCachedPlan(plan);
    }
    let pair = group.candidates(&probe, "SELECT shared evict 7", &[INT4OID]);
    assert_eq!(pair.len(), 2);
    // Two bindings of one statement hold one source part, charged once.
    assert!(group.bytes() < entry_bytes(&pair[0]) + entry_bytes(&pair[1]));
    drop(pair);
    DropCachedPlan(h);
}

#[test]
fn source_is_published_without_a_plan_and_adopted_for_any_arguments() {
    let _serial = shared_setup();
    let sql = "SELECT shared source alone";
    let store = TestStore::new(64 << 20);
    let probe = open_probe();
    let h = shared_source(sql);
    assert_eq!(store.publish_source(h, &probe, &[INT4OID]), SharedEvent::Published);
    assert_eq!(store.publish_source(h, &probe, &[INT4OID]), SharedEvent::Duplicate);
    assert_eq!(store.len(), 1);
    let alone = store.bytes();

    let reader = open_probe();
    let found = store.candidates(&reader, sql, &[INT4OID]);
    assert_eq!(found.len(), 1);
    assert!(store.candidates(&reader, sql, &[]).is_empty(), "other declared types are another statement");
    let planned = PLANNER_CALLS.with(Cell::get);
    let h2 = AdoptCachedPlan(&found[0], reader.moves()).unwrap().expect("adopted");
    assert_eq!(query_text(CachedPlanQueryList(h2).unwrap()), query_text(CachedPlanQueryList(h).unwrap()));
    assert_eq!(CachedPlanParamTypes(h2), CachedPlanParamTypes(h));
    // One reader of a published statement is its first.
    assert!(found[0].first_use());
    assert!(!store.candidates(&reader, sql, &[INT4OID])[0].first_use());
    SaveCachedPlan(h2).unwrap();
    // The entry holds no plan, whatever the arguments: the reader plans for itself.
    for key in [7, 8] {
        with_int_param(key, |params| assert!(!AdoptBoundPlan(h2, &found, params).unwrap()));
        let (plan, hit) = bound(h2, key);
        assert!(!hit);
        ReleaseCachedPlan(plan);
    }
    assert_eq!(PLANNER_CALLS.with(Cell::get), planned + 2);

    // Plans published later hold the same source part beside the entry without one.
    for key in 1..=3 {
        let (plan, _) = bound(h, key);
        assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
        ReleaseCachedPlan(plan);
    }
    let all = store.candidates(&probe, sql, &[INT4OID]);
    assert_eq!(all.len(), 3, "the source and two bindings");
    // Each entry counts the source part: a second copy of it anywhere would take more than `alone` spares.
    let counted: usize = all.iter().map(entry_bytes).sum();
    assert!(store.bytes() + alone < counted, "{} bytes of {counted}, the source {alone}", store.bytes());
    assert_eq!(store.publish_source(h, &probe, &[INT4OID]), SharedEvent::Duplicate);
    drop(all);

    // It dies with a dependency like any entry, and what was analyzed before the change is not published after it.
    l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
    assert!(store.candidates(&open_probe(), sql, &[INT4OID]).is_empty());
    assert_eq!((store.len(), store.bytes()), (0, 0));
    assert_eq!(store.publish_source(h, &probe, &[INT4OID]), SharedEvent::Moved);
    assert_eq!(store.publish_source(h, &open_probe(), &[INT4OID]), SharedEvent::Published);
    // A reader's copy finds its statement published.
    assert_eq!(store.publish_source(h2, &open_probe(), &[INT4OID]), SharedEvent::Duplicate);
    drop(found);
    DropCachedPlan(h2);
    DropCachedPlan(h);
}

#[test]
fn shared_store_evicts_never_adopted_entries_first() {
    let _serial = shared_setup();
    let probe = open_probe();
    let measure = TestStore::new(64 << 20);
    let h = shared_source("SELECT shared rank 0");
    let (plan, _) = bound(h, 1);
    assert_eq!(measure.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
    let one = entry_bytes(&measure.candidates(&probe, "SELECT shared rank 0", &[INT4OID])[0]);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);

    // Room for four. One entry may take a quarter of the budget at most.
    let store = TestStore::new(one * 4 + one / 2);
    let publish = |i: usize| {
        let sql = format!("SELECT shared rank {i}");
        let h = shared_source(&sql);
        let (plan, _) = bound(h, 1);
        assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
    };
    // The oldest entry is the one another backend has copied.
    publish(1);
    let hot = store.candidates(&probe, "SELECT shared rank 1", &[INT4OID]);
    let adopted = AdoptCachedPlan(&hot[0], probe.moves()).unwrap().expect("adopted");
    DropCachedPlan(adopted);
    drop(hot);
    // A sweep of statements nobody copies.
    for i in 2..=8 {
        publish(i);
    }
    assert_eq!(store.len(), 4);
    let held = |i: usize| store.candidates(&probe, &format!("SELECT shared rank {i}"), &[INT4OID]).len();
    assert_eq!(held(1), 1, "the copied entry outlives the sweep");
    assert_eq!((held(2), held(5), held(6), held(7), held(8)), (0, 0, 1, 1, 1));
}

fn wide_query<'m>(m: mcx::Mcx<'m>, columns: i16, relations: u32) -> Query<'m> {
    let mut q = select_query(m, true);
    for i in 0..columns {
        let konst = Node::mk(m, Const {
            consttype: INT4OID, consttypmod: -1, constcollid: types_core::InvalidOid, constlen: 4,
            constvalue: datum::Datum::from_i32(i32::from(i)), constisnull: false, constbyval: true, location: -1,
        }).unwrap();
        let tle = Node::mk(m, TargetEntry {
            expr: konst, resno: i + 2, resname: None, ressortgroupref: 0,
            resorigtbl: types_core::InvalidOid, resorigcol: 0, resjunk: false,
        }).unwrap();
        q.targetList.lappend(m, tle).unwrap();
    }
    for i in 0..relations {
        let rte = Node::mk(m, RangeTblEntry {
            rtekind: RTEKind::RTE_RELATION, relid: TEST_RELID + 100 + i, rellockmode: 1, ..RangeTblEntry::default()
        }).unwrap();
        q.rtable.lappend(m, rte).unwrap();
    }
    q
}

// The byte split of one entry of a wider statement (run with --nocapture).
#[test]
fn shared_entry_fits_its_trees() {
    let _serial = shared_setup();
    let sql = "SELECT shared wide";
    let probe = open_probe();
    let raw = select_raw(test_mcx());
    let h = CreateCachedPlan(Some(&raw), sql, CommandTag::SELECT).unwrap();
    let m = SourceQueryMcx(h);
    let mut list = PgVec::new_in(m);
    list.push(wide_query(m, 400, 40));
    CompleteCachedPlan(h, list, &[INT4OID], types_portal::CURSOR_OPT_PARALLEL_OK, true).unwrap();
    SaveCachedPlan(h).unwrap();
    let (plan, _) = bound(h, 1);

    let before = published_split();
    let store = TestStore::new(64 << 20);
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
    let split: Vec<u64> = published_split().iter().zip(before).map(|(now, then)| now - then).collect();
    let [raw, query, plan_bytes, other] = split[..] else { unreachable!() };
    let total = store.bytes() as u64;
    let grown = one_root_bytes(h, plan, &probe) as u64;
    eprintln!("shared entry split: raw={raw} query={query} plan={plan_bytes} other={other} total={total} one_doubling_root={grown}");
    assert_eq!(raw + query + plan_bytes + other, total);
    let trees = raw + query + plan_bytes;
    assert!(other <= trees / 4 + 3 * 4096, "slack {other} over trees {trees}");

    // The fitted copies still adopt whole.
    let found = store.candidates(&probe, sql, &[INT4OID]);
    let h2 = AdoptCachedPlan(&found[0], probe.moves()).unwrap().expect("adopted");
    assert_eq!(query_text(CachedPlanQueryList(h2).unwrap()), query_text(CachedPlanQueryList(h).unwrap()));
    DropCachedPlan(h2);
    drop(found);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

// A published statement with the plan for argument 7, and a source adopted from it.
fn published(store: &TestStore, sql: &str) -> (CachedPlanSourceHandle, CachedPlanHandle, Vec<SharedStatement>) {
    let probe = open_probe();
    let h = shared_source(sql);
    let (plan, _) = bound(h, 7);
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
    let found = store.candidates(&open_probe(), sql, &[INT4OID]);
    assert_eq!(found.len(), 1);
    (h, plan, found)
}

fn adopt_saved(found: &[SharedStatement]) -> CachedPlanSourceHandle {
    let h = AdoptCachedPlan(&found[0], open_probe().moves()).unwrap().expect("adopted");
    SaveCachedPlan(h).unwrap();
    h
}

fn holds_no_trees(h: CachedPlanSourceHandle) -> bool {
    with_source(h, |s| s.lazy.is_some() && s.raw_parse_tree.is_none() && s.query_list.is_empty())
}

#[test]
fn lazy_source_bound_to_its_shared_plan_copies_no_tree() {
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let (h, plan, found) = published(&store, "SELECT shared lazy hit");
    let (lazy, copied) = lazy_counts();
    let planned = PLANNER_CALLS.with(Cell::get);
    let h2 = adopt_saved(&found);
    assert!(CachedPlanSharedSelect(h2) && !CachedPlanSharedSelect(h));
    assert!(holds_no_trees(h2));

    let locks = LOCKS_TAKEN.with(Cell::get);
    for round in 0..2 {
        let (bound_plan, hit) = with_int_param(7, |params| {
            assert_eq!(AdoptBoundPlan(h2, &found, params).unwrap(), round == 0);
            GetBoundPlan(h2, params).unwrap()
        });
        assert!(hit);
        assert_eq!(plan_text(bound_plan), plan_text(plan));
        ReleaseCachedPlan(bound_plan);
    }
    assert!(LOCKS_TAKEN.with(Cell::get) > locks, "the recorded lock requests are taken");
    // What Bind and Describe read of the source comes from the entry.
    assert_eq!(CachedPlanQueryId(h2), CachedPlanQueryId(h));
    assert_eq!(CachedPlanGetTargetList(test_mcx(), h2, QueryEnvHandle::NULL).unwrap().len(), 1);
    assert!(CachedPlanResultDesc(h2).is_some());
    assert!(CachedPlanIdleBytes(h2).is_some());
    assert!(holds_no_trees(h2));
    assert_eq!(lazy_counts(), (lazy + 1, copied));
    assert_eq!(PLANNER_CALLS.with(Cell::get), planned);

    ReleaseCachedPlan(plan);
    DropCachedPlan(h2);
    DropCachedPlan(h);
}

#[test]
fn adopted_bound_plan_reads_the_entry_in_place_and_pins_it() {
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let (h, plan, found) = published(&store, "SELECT shared in place");
    let keep = found[0].clone();
    let h2 = adopt_saved(&found);
    let (tree, refs) = entry_plan(&keep);
    assert_eq!(refs, 4, "this test, the candidates, the store and the lazy source");
    let (bound_plan, hit) = with_int_param(7, |params| {
        assert!(AdoptBoundPlan(h2, &found, params).unwrap());
        GetBoundPlan(h2, params).unwrap()
    });
    assert!(hit);
    assert!(core::ptr::eq(CachedPlanStmtList(bound_plan), tree), "the plan is the entry's tree, not a copy");
    assert_eq!(entry_plan(&keep).1, refs + 1, "the plan pins its entry");
    assert!(with_plan(bound_plan, |p| p.plan_ctx.is_null()));
    assert!(CachedPlanIdleBytes(h2).is_some_and(|n| n >= entry_bytes(&keep) / 2), "charged for the trees it keeps alive");
    // What the plan stores of its own goes to a context of its own, never the entry's arena.
    let targets = executor_lock_targets(bound_plan, &tree[0]).unwrap();
    assert!(!targets.is_empty());
    assert!(with_plan(bound_plan, |p| !p.plan_ctx.is_null() && ctx_ref(p.plan_ctx).subtree_used() >= core::mem::size_of_val(targets)));
    ReleaseCachedPlan(bound_plan);

    // Evicted from the store and forgotten by the lookup, the entry stays for the plan that reads it.
    drop(found);
    drop(store);
    assert_eq!(entry_plan(&keep).1, 3);
    assert_eq!(plan_text(with_source(h2, |s| s.gplan).unwrap()), plan_text(plan));
    DropCachedPlan(h2);
    assert_eq!(entry_plan(&keep).1, 1, "the dropped source let go of its plan and its trees");
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

/// What one backend notes beside a published plan the next one finds, on the plan's own handle: never on a plan of its
/// own, one note a place, and gone with the entry.
#[test]
fn a_published_plans_notes_are_every_readers_until_it_goes() {
    struct Note(u32, std::sync::Arc<()>);
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let (h, plan, found) = published(&store, "SELECT shared noted");
    assert!(CachedPlanNotes(plan).is_none(), "the publisher runs the plan it built, not the entry's copy");
    let bound = |h2| {
        with_int_param(7, |params| {
            assert!(AdoptBoundPlan(h2, &found, params).unwrap());
            GetBoundPlan(h2, params).unwrap().0
        })
    };
    let seen = |notes: &PlanNotes| notes.all().iter().flatten().map(|n| n.get::<Note>().expect("a note").0).collect::<Vec<_>>();
    let alive = std::sync::Arc::new(());
    let first = adopt_saved(&found);
    let read = bound(first);
    let notes = CachedPlanNotes(read).expect("a plan read in place");
    assert!(seen(notes).is_empty());
    for i in 1..=4 {
        assert!(!notes.keep(None, || std::sync::Arc::new(Note(i, alive.clone()))), "a free place");
    }
    // Full: a note its reader found spent goes first, else the oldest; a reader keeps what it holds.
    let held = notes.all();
    assert!(notes.keep(held[2].as_ref(), || std::sync::Arc::new(Note(5, alive.clone()))));
    assert_eq!(seen(notes), [1, 2, 4, 5]);
    assert!(notes.keep(held[2].as_ref(), || std::sync::Arc::new(Note(6, alive.clone()))));
    assert_eq!(seen(notes), [2, 4, 5, 6]);
    assert_eq!(held[0].as_ref().and_then(|n| n.get::<Note>()).map(|n| n.0), Some(1));
    drop(held);
    ReleaseCachedPlan(read);
    DropCachedPlan(first);

    let second = adopt_saved(&found);
    let read = bound(second);
    assert_eq!(seen(CachedPlanNotes(read).unwrap()), [2, 4, 5, 6]);
    drop(found);
    drop(store);
    assert_eq!(std::sync::Arc::strong_count(&alive), 5, "the plan keeps its entry, and the entry its notes");
    assert!(CachedPlanLives(read));
    ReleaseCachedPlan(read);
    DropCachedPlan(second);
    assert!(!CachedPlanLives(read) && !CachedPlanLives(CachedPlanHandle::NULL));
    assert_eq!(std::sync::Arc::strong_count(&alive), 1);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

#[test]
fn lazy_source_plans_a_new_binding_from_its_entry_and_copies_its_trees_once() {
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let (h, plan, found) = published(&store, "SELECT shared lazy miss");
    let (_, copied) = lazy_counts();
    // One source reads its trees at once, as every adoption used to.
    let eager = adopt_saved(&found);
    let eager_list = CachedPlanQueryList(eager).unwrap();
    assert_eq!(lazy_counts().1, copied + 1);
    let lazy = adopt_saved(&found);
    assert!(holds_no_trees(lazy));

    let planned = PLANNER_CALLS.with(Cell::get);
    let (eager_plan, _) = bound(eager, 9);
    let (lazy_plan, hit) = bound(lazy, 9);
    assert!(!hit);
    assert_eq!(PLANNER_CALLS.with(Cell::get), planned + 2, "no entry holds a plan for 9");
    assert_eq!(lazy_counts().1, copied + 1, "the planner copied the entry's query list");
    assert_eq!(plan_text(lazy_plan), plan_text(eager_plan));
    assert!(!CachedPlanIsCopied(lazy_plan), "made here, so it may be offered");
    assert!(CachedPlanSharedSelect(lazy) && holds_no_trees(lazy));
    assert!(with_source(lazy, |s| s.source_ctx.is_null() && s.query_ctx.is_null()));

    // The accessors hand out one copy.
    let first = CachedPlanQueryList(lazy).unwrap();
    assert!(!CachedPlanSharedSelect(lazy));
    let again = CachedPlanQueryList(lazy).unwrap();
    assert!(core::ptr::eq(first, again));
    assert_eq!(query_text(first), query_text(eager_list));
    assert_eq!(query_text(first), query_text(CachedPlanQueryList(h).unwrap()));
    let raw = CachedPlanRawParseTree(lazy).unwrap().expect("its own raw tree");
    assert!(core::ptr::eq(raw, CachedPlanRawParseTree(lazy).unwrap().unwrap()));
    assert_eq!(lazy_counts().1, copied + 2);

    for p in [eager_plan, lazy_plan, plan] {
        ReleaseCachedPlan(p);
    }
    for s in [eager, lazy, h] {
        DropCachedPlan(s);
    }
}

#[test]
fn lazy_source_invalidated_before_its_first_read_is_analyzed_again() {
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let (h, plan, found) = published(&store, "SELECT shared lazy inval");

    // This backend's own callback reaches the source before anything read it.
    let h2 = adopt_saved(&found);
    PlanCacheRelCallback(datum::Datum::from_oid(types_core::InvalidOid), TEST_RELID);
    assert!(!CachedPlanIsValid(h2) && with_source(h2, |s| s.lazy.is_some()));
    let analyzed = DEFAULT_ANALYZE_CALLS.with(Cell::get);
    let (p2, hit) = with_int_param(7, |params| {
        assert!(!AdoptBoundPlan(h2, &found, params).unwrap(), "no plan for an invalid source");
        GetBoundPlan(h2, params).unwrap()
    });
    assert!(!hit);
    assert_eq!(DEFAULT_ANALYZE_CALLS.with(Cell::get), analyzed + 1);
    // The stub analysis yields a query over no relation: not the entry's tree.
    assert!(with_source(h2, |s| {
        s.is_valid && s.lazy.is_none() && s.raw_parse_tree.is_some() && s.query_list.len() == 1 && s.relation_oids.is_empty()
    }));
    ReleaseCachedPlan(p2);

    // The entry stops being current for this backend with no callback run:
    // its tree is not handed out, the source analyzes again.
    let found = store.candidates(&open_probe(), "SELECT shared lazy inval", &[INT4OID]);
    let h3 = adopt_saved(&found);
    l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
    assert!(CachedPlanIsValid(h3));
    assert!(CachedPlanQueryList(h3).unwrap().is_empty());
    assert!(!CachedPlanIsValid(h3) && with_source(h3, |s| s.lazy.is_none() && s.raw_parse_tree.is_some()));
    let (p3, _) = bound(h3, 7);
    assert_eq!(DEFAULT_ANALYZE_CALLS.with(Cell::get), analyzed + 2);
    assert!(CachedPlanIsValid(h3));
    assert_eq!(CachedPlanQueryList(h3).unwrap().len(), 1);
    ReleaseCachedPlan(p3);

    ReleaseCachedPlan(plan);
    for s in [h3, h2, h] {
        DropCachedPlan(s);
    }
}

/// An adopted source reads its entry's text, types and lists in place and has no arena. Whole, it holds nothing of the
/// entry but the text, which a portal may still name after the entry is gone.
#[test]
fn an_adopted_source_has_no_arena_until_it_leaves_its_entry() {
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let sql = "SELECT shared source in place";
    let (h, plan, found) = published(&store, sql);
    let keep = found[0].clone();
    let (h2, h3) = (adopt_saved(&found), adopt_saved(&found));
    let same = |a, b| {
        let of = |h| with_source(h, |s| (s.relation_oids.as_ptr(), s.inval_items.as_ptr(), s.planner_locks.map(<[_]>::as_ptr)));
        of(a) == of(b)
    };
    assert!(same(h2, h3) && core::ptr::eq(CachedPlanQueryString(h2), CachedPlanQueryString(h3)), "both read the entry's");
    for s in [h2, h3] {
        assert!(with_source(s, |s| s.source_ctx.is_null() && s.query_ctx.is_null() && s.relation_oids == [TEST_RELID]));
        assert_eq!((CachedPlanQueryString(s), CachedPlanParamTypes(s)), (sql, &[INT4OID][..]));
    }
    {
        // The publisher's lies in its source's arena: not held past the source.
        let (ours, theirs) = (CachedPlanResultDesc(h2).unwrap(), CachedPlanResultDesc(h).unwrap());
        assert!(tupdesc::equalRowTypes(&ours, &theirs) && ours.tdtypmod == -1);
    }

    let text = CachedPlanQueryString(h2);
    assert_eq!(CachedPlanQueryList(h2).unwrap().len(), 1);
    assert!(with_source(h2, |s| {
        s.lazy.is_none() && !s.source_ctx.is_null() && !s.query_ctx.is_null() && s.relation_oids == [TEST_RELID]
    }));
    assert!(!same(h2, h3));
    // An invalid one keeps its raw tree and no list: the callbacks have no more to match.
    PlanCacheRelCallback(datum::Datum::from_oid(types_core::InvalidOid), TEST_RELID);
    assert!(CachedPlanRawParseTree(h3).unwrap().is_some());
    assert!(with_source(h3, |s| s.lazy.is_none() && !s.is_valid && s.relation_oids.is_empty() && s.query_ctx.is_null()));
    drop(found);
    drop(store);
    assert_eq!(entry_plan(&keep).1, 1, "neither source holds the entry");
    drop(keep);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
    assert_eq!((text, CachedPlanQueryString(h3), CachedPlanParamTypes(h3)), (sql, sql, &[INT4OID][..]));
    DropCachedPlan(h2);
    DropCachedPlan(h3);
}

/// Each reason a source has to stop reading its entry goes through `materialize`: the entry is let go, and the statement
/// answers from what the source has of its own.
#[test]
fn every_reason_to_leave_the_entry_lets_it_go() {
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let zero = || datum::Datum::from_oid(types_core::InvalidOid);
    let run = |h, key| {
        let (plan, _) = bound(h, key);
        ReleaseCachedPlan(plan);
    };
    type Reason<'r> = (&'r str, bool, &'r dyn Fn(CachedPlanSourceHandle));
    let reasons: [Reason<'_>; 6] = [
        ("its relation changed", false, &|h| { PlanCacheRelCallback(zero(), TEST_RELID); run(h, 7) }),
        ("every relation may have", false, &|h| { PlanCacheRelCallback(zero(), types_core::InvalidOid); run(h, 7) }),
        ("a catalog row all statements watch changed", false, &|h| { PlanCacheSysCallback(zero(), 0, 0); run(h, 7) }),
        ("the plan cache was reset", false, &|h| { ResetPlanCache(); run(h, 7) }),
        ("the entry is out of date, no callback run", false, &|h| {
            l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
            assert!(CachedPlanQueryList(h).unwrap().is_empty());
            run(h, 7)
        }),
        ("its raw tree is read", true, &|h| assert!(CachedPlanRawParseTree(h).unwrap().is_some())),
    ];
    for (i, (why, own_copy, leave)) in reasons.into_iter().enumerate() {
        let sql = format!("SELECT shared leaves {i}");
        l2cache::sync_view(l2cache::Domain::Rel(TEST_RELID));
        let (h, plan, found) = published(&store, &sql);
        let keep = found[0].clone();
        let taker = adopt_saved(&found);
        drop(found);
        let refs = entry_plan(&keep).1;
        leave(taker);
        assert_eq!(entry_plan(&keep).1, refs - 1, "{why}");
        assert!(with_source(taker, |s| {
            s.lazy.is_none() && s.is_valid && s.raw_parse_tree.is_some() && !s.source_ctx.is_null() && !s.query_ctx.is_null()
                && s.query_list.len() == 1 && (s.relation_oids == [TEST_RELID]) == own_copy
        }), "{why}");
        assert_eq!(CachedPlanQueryString(taker), sql, "{why}");
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
        DropCachedPlan(taker);
    }
}

/// The publisher reads its own entry once the statement is out: its query arena goes, its plan and its row stay. It plans
/// and publishes other bindings from there. Made whole again, it keeps its trees whatever it publishes next.
#[test]
fn the_publisher_reads_what_it_published() {
    let _serial = shared_setup();
    let sql = "SELECT shared by its publisher";
    let probe = open_probe();
    let h = shared_source(sql);
    let (plan, _) = bound(h, 7);
    let text = plan_text(plan);
    assert!(ShareCachedPlan(h, plan, &probe, &[INT4OID]));
    assert!(with_source(h, |s| {
        s.lazy.is_some() && s.query_ctx.is_null() && !s.source_ctx.is_null() && s.relation_oids == [TEST_RELID] && s.search_path.is_some()
    }));
    let planned = PLANNER_CALLS.with(Cell::get);
    let (again, hit) = bound(h, 7);
    assert!(hit && again == plan && plan_text(again) == text);
    assert_eq!(PLANNER_CALLS.with(Cell::get), planned);
    assert!(CachedPlanResultDesc(h).is_some() && with_source(h, |s| s.lazy.is_some()));
    ReleaseCachedPlan(again);

    let (other, hit) = bound(h, 9);
    assert!(!hit && with_source(h, |s| s.lazy.is_some() && s.query_ctx.is_null()));
    assert!(ShareCachedPlan(h, other, &open_probe(), &[INT4OID]));
    assert_eq!(SharedStatementCandidates(&open_probe(), sql, &[INT4OID]).len(), 2);

    assert_eq!(CachedPlanQueryList(h).unwrap().len(), 1);
    let (third, hit) = bound(h, 11);
    assert!(!hit && ShareCachedPlan(h, third, &open_probe(), &[INT4OID]));
    assert!(with_source(h, |s| s.lazy.is_none() && !s.query_ctx.is_null()), "it left the entry once");
    assert_eq!(plan_text(plan), text);
    ReleaseCachedPlan(plan);
    ReleaseCachedPlan(other);
    ReleaseCachedPlan(third);
    DropCachedPlan(h);
}

/// The session that published a statement drops it, discards everything or ends, while another one reads its entry: the
/// reader's text, lists, row and plan stay, and so does what it copies of the entry after.
#[test]
fn a_reader_outlives_its_publisher() {
    let _serial = shared_setup();
    let ends: [(&str, fn(CachedPlanSourceHandle)); 4] = [
        ("dropped", |h| {
            DropCachedPlan(h);
            assert_eq!(PlanCacheCensus(), (0, 0, 0));
        }),
        ("DISCARD ALL", |h| {
            DropCachedPlan(h);
            DiscardPlans();
        }),
        ("DISCARD PLANS", |_| DiscardPlans()),
        ("the connection closed", |_| ReleaseAllCachedPlansAtExit(0, 0)),
    ];
    for (i, (how, end)) in ends.into_iter().enumerate() {
        let sql = format!("SELECT shared publisher ends {i}");
        let (published, is_out) = std::sync::mpsc::channel::<Vec<String>>();
        let (read, go) = std::sync::mpsc::channel::<()>();
        let text = sql.clone();
        let publisher = std::thread::spawn(move || {
            install();
            InitPlanCache().unwrap();
            push_snapshot();
            l2cache::sync_view(l2cache::Domain::Rel(TEST_RELID));
            let probe = open_probe();
            let h = shared_source(&text);
            let (plan, _) = bound(h, 7);
            assert!(ShareCachedPlan(h, plan, &probe, &[INT4OID]));
            assert!(with_source(h, |s| s.lazy.is_some()), "the publisher reads the entry too");
            published.send(plan_text(plan)).unwrap();
            ReleaseCachedPlan(plan);
            go.recv().unwrap();
            end(h);
            // The thread's own end is every session's.
            ReleaseAllCachedPlansAtExit(0, 0);
        });
        let plan_was = is_out.recv().unwrap();
        l2cache::sync_view(l2cache::Domain::Rel(TEST_RELID));
        let probe = open_probe();
        let found = SharedStatementCandidates(&probe, &sql, &[INT4OID]);
        let readers = [adopt_saved(&found), adopt_saved(&found)];
        let (plan, hit) = with_int_param(7, |params| {
            assert!(AdoptBoundPlan(readers[0], &found, params).unwrap());
            GetBoundPlan(readers[0], params).unwrap()
        });
        assert!(hit);
        drop(found);
        read.send(()).unwrap();
        publisher.join().unwrap();

        assert_eq!(plan_text(plan), plan_was, "{how}");
        for h in readers {
            assert_eq!((CachedPlanQueryString(h), CachedPlanParamTypes(h)), (&*sql, &[INT4OID][..]), "{how}");
            assert!(CachedPlanIsValid(h) && with_source(h, |s| s.lazy.is_some() && s.relation_oids == [TEST_RELID]), "{how}");
            assert!(CachedPlanResultDesc(h).is_some_and(|d| d.natts == 1), "{how}");
            assert_eq!(CachedPlanQueryList(h).unwrap().len(), 1, "{how}");
            assert!(with_source(h, |s| s.lazy.is_none() && s.is_valid), "{how}");
        }
        ReleaseCachedPlan(plan);
        readers.into_iter().for_each(DropCachedPlan);
    }
}

/// An entry a session reads is counted, stays in a store past its budget, and once a catalog change takes it out counts
/// as outlived until its last reader is done.
#[test]
fn entries_sessions_read_are_counted_and_never_evicted() {
    let _serial = shared_setup();
    let sql = |i: usize| format!("SELECT shared read {i}");
    let publish = |store: &TestStore, i: usize| {
        let h = shared_source(&sql(i));
        let (plan, _) = bound(h, 1);
        assert_eq!(store.publish(h, plan, &open_probe(), &[INT4OID]), SharedEvent::Published);
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
    };
    let measure = TestStore::new(64 << 20);
    publish(&measure, 0);
    let one = measure.bytes();
    let outlived = measure.memory().outlived;
    drop(measure);

    let store = TestStore::new(one * 4 + one / 2);
    let read = |i: usize| adopt_saved(&store.candidates(&open_probe(), &sql(i), &[INT4OID]));
    let held = |i: usize| !store.candidates(&open_probe(), &sql(i), &[INT4OID]).is_empty();
    publish(&store, 1);
    let mut readers = vec![read(1)];
    for i in 2..=9 {
        publish(&store, i);
    }
    assert!(held(1) && !held(2) && !held(6) && held(9));
    let m = store.memory();
    assert_eq!((m.stored, m.read, m.outlived - outlived), (one * 4, one, 0));
    readers.extend([7, 8, 9].map(read));
    assert_eq!(store.memory().read, one * 4);
    // No entry could go: the one just made does.
    publish(&store, 10);
    assert!(!held(10) && [1, 7, 8, 9].into_iter().all(held));
    assert_eq!(store.memory().stored, one * 4);

    // Dead entries leave the store at the next lookup, their readers keep them.
    l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
    l2cache::sync_view(l2cache::Domain::Rel(TEST_RELID));
    assert!(![1, 7, 8, 9].into_iter().any(held));
    let m = store.memory();
    assert_eq!((m.stored, m.read, m.outlived - outlived), (0, 0, one * 4));
    assert_eq!(CachedPlanQueryString(readers[0]), sql(1));
    // The use that finds a source out of date takes it off its entry, as the drop does.
    assert!(CachedPlanQueryList(readers[0]).unwrap().is_empty());
    assert_eq!(store.memory().outlived - outlived, one * 3);
    readers.into_iter().for_each(DropCachedPlan);
    assert_eq!(store.memory().outlived, outlived);
}

/// DROP DATABASE takes that database's entries out of the store, one a session reads too, and no other's.
#[test]
fn a_dropped_database_takes_its_entries_along() {
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let outlived = store.memory().outlived;
    let (h, plan, found) = published(&store, "SELECT shared dropped 1");
    let (h2, plan2, _) = published(&store, "SELECT shared dropped 2");
    let reader = adopt_saved(&found);
    let (held, all) = (entry_bytes(&found[0]), store.bytes());
    drop(found);
    let db = init_small::globals::MyDatabaseId();
    store.forget_database(db + 1);
    assert_eq!((store.len(), store.bytes()), (2, all));
    store.forget_database(db);
    let m = store.memory();
    assert_eq!((store.len(), m.stored, m.outlived - outlived), (0, 0, held));
    DropCachedPlan(reader);
    assert_eq!(store.memory().outlived, outlived);
    for (h, plan) in [(h, plan), (h2, plan2)] {
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
    }
}

/// A catalog change kills every entry while sessions read them: the next publication past the budget takes the dead ones out,
/// whoever reads them, and keeps what it made. What the readers keep is counted as outlived.
#[test]
fn dead_entries_make_room_while_sessions_read_them() {
    let _serial = shared_setup();
    let sql = |i: usize| format!("SELECT shared dead {i}");
    let publish = |store: &TestStore, i: usize| {
        let h = shared_source(&sql(i));
        let (plan, _) = bound(h, 1);
        assert_eq!(store.publish(h, plan, &open_probe(), &[INT4OID]), SharedEvent::Published);
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
    };
    let measure = TestStore::new(64 << 20);
    publish(&measure, 1);
    let one = measure.bytes();
    let outlived = measure.memory().outlived;
    drop(measure);

    let store = TestStore::new(one * 4 + one / 2);
    let candidates = |i: usize| store.candidates(&open_probe(), &sql(i), &[INT4OID]);
    let readers: Vec<_> = (1..=4).map(|i| { publish(&store, i); adopt_saved(&candidates(i)) }).collect();
    l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
    l2cache::sync_view(l2cache::Domain::Rel(TEST_RELID));
    publish(&store, 5);
    let m = store.memory();
    assert_eq!((store.len(), m.stored, m.outlived - outlived), (1, one, one * 4));
    assert!(!candidates(5).is_empty(), "the live one is kept");
    readers.into_iter().for_each(DropCachedPlan);
    assert_eq!(store.memory().outlived, outlived);
}

// Rows the recorded statement below reads: a type in its planning, the others in its analysis.
const PLANNED_TYPE: u32 = 0x5e00_0900;
const NAMED_TYPE: u32 = 0x5e00_0001;
const CALLED: u32 = 0x5e00_0002;
const SCHEMA: u32 = 0x5e00_0003;
const MISSING_NAME: u32 = 0x5e00_0004;
const STATISTIC: u32 = 0x5e00_0005;

/// A statement whose analysis and planning were recorded depends on the rows they read of the catalogs every CREATE writes
/// to, a name found missing among them, on every change of the rest, and on no new statistics. One that was not recorded
/// depends on every change of each.
#[test]
fn entries_stand_by_what_was_read_of_a_catalog() {
    use cache_syscache::cacheinfo::{COLLOID, PROCNAMEARGSNSP, RELNAMENSP, STATRELATTINH};
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let serial = Cell::new(0);
    let publish = |recorded: bool| {
        let sql = format!("SELECT shared by row {}", serial.replace(serial.get() + 1));
        let probe = open_probe();
        let (h, reads) = gravity_deps::recording(|| {
            gravity_deps::note_cat(TYPEOID, NAMED_TYPE);
            gravity_deps::note_cat(PROCOID, CALLED);
            gravity_deps::note_cat_list(PROCNAMEARGSNSP);
            gravity_deps::note_cat(NAMESPACEOID, SCHEMA);
            gravity_deps::note_cat(RELNAMENSP, MISSING_NAME);
            gravity_deps::note_cat(STATRELATTINH, STATISTIC);
            shared_source(&sql)
        });
        if recorded {
            KeepCachedPlanReads(h, reads);
        }
        let (plan, _) = bound(h, 7);
        assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
        sql
    };
    // What a committed transaction's message does, and this session taking it in. `kept`: the row was there before.
    let change = |cache: i32, hash: u32, kept: bool| {
        l2cache::invalidate_key(l2cache::Domain::Cat(cache), l2cache::cat_key(cache, InvalidOid, hash));
        if kept && l2cache::row_stamped(cache) {
            l2cache::bump_stamp(cache, hash, InvalidOid);
        }
        l2cache::sync_view(l2cache::Domain::Cat(cache));
    };
    let stands = |sql: &str| !store.candidates(&open_probe(), sql, &[INT4OID]).is_empty();
    const OTHER: u32 = 0x5e00_7777;
    let new_rows = [(TYPEOID, OTHER, false), (TYPEOID, OTHER, true), (PROCOID, OTHER, true), (NAMESPACEOID, OTHER, true), (AUTHOID, OTHER, true),
        (AUTHMEMROLEMEM, OTHER, true), (RELNAMENSP, OTHER, true), (STATRELATTINH, STATISTIC, true)];
    let by_row = publish(true);
    for (cache, hash, kept) in new_rows {
        change(cache, hash, kept);
        assert!(stands(&by_row), "cache {cache}: another's row");
    }
    for (cache, hash) in [(TYPEOID, NAMED_TYPE), (TYPEOID, PLANNED_TYPE), (PROCOID, CALLED), (PROCNAMEARGSNSP, OTHER), (NAMESPACEOID, SCHEMA), (RELNAMENSP, MISSING_NAME)] {
        let sql = publish(true);
        assert!(stands(&sql));
        change(cache, hash, true);
        assert!(!stands(&sql), "cache {cache}: a row it read");
    }
    for id in shared::WATCHED {
        let whole = publish(false);
        assert!(stands(&whole));
        change(id, OTHER, false);
        assert!(!stands(&whole), "cache {id}: not recorded, any row");
        let sql = publish(true);
        change(id, OTHER, false);
        assert_eq!(stands(&sql), shared::WATCHED[..shared::BY_ROW].contains(&id), "cache {id}");
    }
    assert!(!shared::WATCHED[..shared::BY_ROW].contains(&COLLOID));

    // A message taken in between two reads: which of them it came before nobody knows.
    let probe = open_probe();
    let (h, reads) = gravity_deps::recording(|| {
        gravity_deps::note_cat(TYPEOID, NAMED_TYPE);
        change(RELNAMENSP, OTHER, true);
        shared_source("SELECT shared in between")
    });
    assert!(!reads.shareable());
    KeepCachedPlanReads(h, reads);
    let (plan, _) = bound(h, 7);
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Moved);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

/// A statement is offered with the plan it ran by, not always its first: Parse, Bind, Bind, Execute. Past the offer the plan
/// of one more argument is planned unrecorded; it depends on every change, and the statement's own reads still serve others.
#[test]
fn a_plan_is_recorded_until_the_statement_is_offered() {
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let recorded = |sql: &str| {
        let probe = open_probe();
        let (h, reads) = gravity_deps::recording(|| {
            gravity_deps::note_cat(TYPEOID, NAMED_TYPE);
            shared_source(sql)
        });
        KeepCachedPlanReads(h, reads);
        (h, probe)
    };
    let others = || {
        l2cache::invalidate_key(l2cache::Domain::Cat(TYPEOID), l2cache::cat_key(TYPEOID, InvalidOid, 0x5e00_7780));
        l2cache::sync_view(l2cache::Domain::Cat(TYPEOID));
    };
    let entries = |sql: &str| store.candidates(&open_probe(), sql, &[INT4OID]).len();
    let has_reads = |plan| with_plan(plan, |p| p.reads.is_some());

    let sql = "SELECT shared by its second plan";
    let (h, probe) = recorded(sql);
    for key in [1, 2] {
        let (plan, _) = bound(h, key);
        assert!(has_reads(plan), "argument {key}");
        if key == 2 {
            assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
        }
        ReleaseCachedPlan(plan);
    }
    others();
    assert_eq!(entries(sql), 1, "another's row");
    DropCachedPlanReads(h);
    let (third, _) = bound(h, 3);
    assert!(!has_reads(third), "one more argument");
    ReleaseCachedPlan(third);
    DropCachedPlan(h);

    let sql = "SELECT shared without the plan's reads";
    let (h, probe) = recorded(sql);
    let (plan, _) = bound(h, 1);
    with_plan(plan, |p| p.reads = None);
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
    ReleaseCachedPlan(plan);
    let (plan, _) = bound(h, 2);
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
    ReleaseCachedPlan(plan);
    assert_eq!(entries(sql), 2);
    others();
    assert_eq!(entries(sql), 1, "the entry whose plan was recorded stands");
    DropCachedPlan(h);
}

/// One session's look at an entry's generations serves every later one until some catalog changes, and only if the entry
/// stood; a session that has not taken a change in finds nothing of its own to adopt.
#[test]
fn an_entry_is_looked_at_once_a_change_of_the_catalog() {
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let sql = "SELECT shared looked at once";
    let probe = open_probe();
    let (h, reads) = gravity_deps::recording(|| {
        gravity_deps::note_cat(TYPEOID, NAMED_TYPE);
        shared_source(sql)
    });
    KeepCachedPlanReads(h, reads);
    let (plan, _) = bound(h, 7);
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
    let find = || store.candidates(&open_probe(), sql, &[INT4OID]);
    let found = find();
    assert!(found[0].looked_at());
    let bump = |hash| {
        l2cache::invalidate_key(l2cache::Domain::Cat(TYPEOID), l2cache::cat_key(TYPEOID, InvalidOid, hash));
        l2cache::bump_stamp(TYPEOID, hash, InvalidOid);
    };
    bump(0x5e00_7778);
    assert!(!found[0].looked_at());
    assert!(!find().is_empty() && found[0].looked_at(), "another's row: it stands, and need not be looked at again");
    // Another thread makes the change: this one lags until it takes the message in.
    std::thread::scope(|s| s.spawn(|| bump(0x5e00_7779)).join().unwrap());
    assert!(find().is_empty(), "this session's caches are from before a change of pg_type");
    l2cache::sync_view(l2cache::Domain::Cat(TYPEOID));
    assert!(!find().is_empty());
    bump(NAMED_TYPE);
    assert!(find().is_empty() && !found[0].looked_at());
    drop(found);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

/// What a source plans from the entry it reads stays to the end of the planning, however that ends and whatever becomes of
/// the store, the entry's standing and the source meanwhile; then only the source holds it.
#[test]
fn a_planning_holds_the_entry_it_reads_and_lets_it_go() {
    let _serial = shared_setup();
    let ends: [(&str, fn() -> PgResult<()>); 3] = [
        ("planned", || Ok(())),
        ("refused", || Err(ereport(ERROR).errmsg("stub planner").into_error().into())),
        ("unwound", || std::panic::panic_any("stub planner")),
    ];
    for (i, (how, end)) in ends.into_iter().enumerate() {
        let store = TestStore::new(64 << 20);
        l2cache::sync_view(l2cache::Domain::Rel(TEST_RELID));
        let (h, plan, found) = published(&store, &format!("SELECT shared held {i}"));
        let keep = found[0].clone();
        let reader = adopt_saved(&found);
        drop(found);
        let (_, copied) = lazy_counts();
        assert_eq!(entry_plan(&keep).1, 3, "this test, the store and the source");
        let seen = keep.clone();
        PLANNING.set(Some(Box::new(move || {
            drop(store);
            assert_eq!(entry_plan(&seen).1, 4, "this test twice, the source and the planning");
            l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
            PlanCacheRelCallback(datum::Datum::from_oid(types_core::InvalidOid), TEST_RELID);
            // Off its entry: only the planning holds it for the source.
            CachedPlanRawParseTree(reader).unwrap();
            assert_eq!(entry_plan(&seen).1, 3);
            drop(seen);
            end()
        })));
        let run = std::panic::AssertUnwindSafe(|| with_int_param(9, |params| GetBoundPlan(reader, params)));
        match std::panic::catch_unwind(run) {
            Ok(Ok((other, hit))) => {
                assert!(!hit && plan_text(other) == plan_text(plan), "{how}");
                ReleaseCachedPlan(other);
            }
            Ok(Err(_)) => assert_eq!(how, "refused"),
            Err(_) => assert_eq!(how, "unwound"),
        }
        assert_eq!(entry_plan(&keep).1, 1, "{how}");
        assert_eq!(lazy_counts().1, copied + 1, "{how}: the raw tree, for the analysis to come");
        assert!(!CachedPlanIsValid(reader), "{how}");
        let (again, _) = bound(reader, 9);
        assert!(CachedPlanIsValid(reader), "{how}");
        ReleaseCachedPlan(again);
        ReleaseCachedPlan(plan);
        DropCachedPlan(reader);
        DropCachedPlan(h);
    }
}

/// Two sessions plan one statement for arguments of their own and publish at once: an entry each, told apart by the
/// arguments' bytes in its key, over one source part. A third session runs a published plan only for its very arguments.
#[test]
fn plans_for_other_arguments_are_entries_of_their_own() {
    let _serial = shared_setup();
    let sql = "SELECT shared arguments at once";
    let probe = open_probe();
    let h = shared_source(sql);
    assert_eq!(ShareCachedSource(h, &probe, &[INT4OID]), SharedEvent::SourcePublished);
    let turn = std::sync::Barrier::new(2);
    for (keys, wins) in [([8, 9], 2), ([5, 5], 1)] {
        let published: usize = std::thread::scope(|s| {
            let session = |key: i32| {
                let turn = &turn;
                s.spawn(move || {
                    install();
                    InitPlanCache().unwrap();
                    push_snapshot();
                    l2cache::sync_view(l2cache::Domain::Rel(TEST_RELID));
                    let probe = open_probe();
                    let found = SharedStatementCandidates(&probe, sql, &[INT4OID]);
                    let reader = adopt_saved(&found);
                    let copied = lazy_counts().1;
                    // The plan says whose arguments it is for.
                    PLANNER_COST.set(f64::from(key));
                    let (plan, hit) = bound(reader, key);
                    turn.wait();
                    assert!(!hit);
                    let won = ShareCachedPlan(reader, plan, &probe, &[INT4OID]);
                    assert!(with_source(reader, |s| s.lazy.is_some() && s.query_ctx.is_null() && s.source_ctx.is_null()));
                    assert_eq!(lazy_counts().1, copied, "no tree was copied");
                    ReleaseCachedPlan(plan);
                    DropCachedPlan(reader);
                    ReleaseAllCachedPlansAtExit(0, 0);
                    usize::from(won)
                })
            };
            keys.map(session).into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!(published, wins, "{keys:?}");
        let found = SharedStatementCandidates(&open_probe(), sql, &[INT4OID]);
        assert!(found.iter().all(|e| core::ptr::eq(e.queries(), found[0].queries())), "one source part");
        let planned = PLANNER_CALLS.with(Cell::get);
        for key in keys {
            let third = adopt_saved(&found);
            with_int_param(7, |params| assert!(!AdoptBoundPlan(third, &found, params).unwrap(), "nobody planned for 7"));
            let (plan, hit) = with_int_param(key, |params| {
                assert!(AdoptBoundPlan(third, &found, params).unwrap(), "{key}");
                GetBoundPlan(third, params).unwrap()
            });
            assert!(hit);
            assert_eq!(cached_plan_cost(CachedPlanStmtList(plan), false), f64::from(key));
            ReleaseCachedPlan(plan);
            DropCachedPlan(third);
        }
        assert_eq!(PLANNER_CALLS.with(Cell::get), planned);
    }
    DropCachedPlan(h);
}

/// A session is charged for the plan of an entry it reads the trees of once the store let the entry go, and takes trees of
/// its own when sessions keep too much of those.
#[test]
fn what_a_source_keeps_of_a_let_go_entry_is_charged_and_bounded() {
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let (h, plan, found) = published(&store, "SELECT shared let go");
    let keep = found[0].clone();
    let reader = adopt_saved(&found);
    drop(found);
    let run = |key| ReleaseCachedPlan(bound(reader, key).0);
    let outlived = store.memory().outlived;
    run(9);
    let before = CachedPlanIdleBytes(reader).unwrap();
    // The entry dies of a change that is not one of the source's.
    l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
    assert!(store.candidates(&open_probe(), "SELECT shared let go", &[INT4OID]).is_empty());
    assert_eq!(store.memory().outlived - outlived, entry_bytes(&keep));
    assert_eq!(CachedPlanIdleBytes(reader).unwrap() - before, keep.plan_bytes());

    let analyzed = DEFAULT_ANALYZE_CALLS.with(Cell::get);
    run(10);
    assert!(with_source(reader, |s| s.lazy.is_some()));
    past_outlived_during(|| run(11));
    assert!(with_source(reader, |s| s.lazy.is_none() && s.is_valid));
    assert_eq!((entry_plan(&keep).1, DEFAULT_ANALYZE_CALLS.with(Cell::get)), (1, analyzed + 1));
    drop(keep);
    assert_eq!(store.memory().outlived, outlived);
    ReleaseCachedPlan(plan);
    DropCachedPlan(reader);
    DropCachedPlan(h);
}

/// Sessions that read entries of a store with no room left plan other arguments from them: the store keeps what they read
/// and takes nothing new, and nobody copies.
#[test]
fn readers_plan_from_a_full_store() {
    let _serial = shared_setup();
    let sql = |i: usize| format!("SELECT shared full {i}");
    let measure = TestStore::new(64 << 20);
    let (h, plan, found) = published(&measure, &sql(0));
    let one = measure.bytes();
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
    drop((found, measure));

    let store = TestStore::new(one * 4);
    let readers: Vec<_> = (1..=4).map(|i| {
        let (h, plan, found) = published(&store, &sql(i));
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
        adopt_saved(&found)
    }).collect();
    let (copied, probe) = (lazy_counts().1, open_probe());
    for &reader in &readers {
        let (plan, hit) = bound(reader, 9);
        assert!(!hit);
        store.publish(reader, plan, &probe, &[INT4OID]);
        ReleaseCachedPlan(plan);
        assert!(CachedPlanIdleBytes(reader).is_some());
        assert!(store.bytes() <= one * 4 && with_source(reader, |s| s.lazy.is_some() && s.query_ctx.is_null()));
    }
    let m = store.memory();
    assert_eq!((store.len(), m.stored, m.read), (4, one * 4, one * 4));
    assert_eq!(lazy_counts().1, copied);
    readers.into_iter().for_each(DropCachedPlan);
}

/// A statement is taken from an entry of its own role and search path alone; a source that reads one plans from it under
/// another role, as from trees of its own, publishes nothing there, and is analyzed anew under another path.
#[test]
fn an_entry_serves_its_own_role_and_search_path() {
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let sql = "SELECT shared role and path";
    let (h, plan, found) = published(&store, sql);
    let probe = open_probe();
    let reader = adopt_saved(&found);
    let analyzed = DEFAULT_ANALYZE_CALLS.with(Cell::get);

    miscinit::SetUserIdAndSecContext(11, 0);
    let theirs = open_probe();
    assert!(store.candidates(&theirs, sql, &[INT4OID]).is_empty());
    with_int_param(7, |params| assert!(!AdoptBoundPlan(reader, &found, params).unwrap(), "another role's plan"));
    let (other, hit) = bound(reader, 9);
    assert!(!hit && with_source(reader, |s| s.lazy.is_some()));
    assert_eq!(store.publish(reader, other, &probe, &[INT4OID]), SharedEvent::Environment);
    assert_eq!(store.publish(reader, other, &theirs, &[INT4OID]), SharedEvent::Environment);
    miscinit::SetUserIdAndSecContext(10, 0);
    ReleaseCachedPlan(other);
    assert_eq!(DEFAULT_ANALYZE_CALLS.with(Cell::get), analyzed);

    with_source(reader, |s| {
        let path = s.search_path.as_mut().unwrap();
        (path.generation, path.addCatalog) = (0, !path.addCatalog);
    });
    let (other, hit) = bound(reader, 8);
    assert!(!hit && with_source(reader, |s| s.lazy.is_none() && s.is_valid));
    assert_eq!(DEFAULT_ANALYZE_CALLS.with(Cell::get), analyzed + 1);
    ReleaseCachedPlan(other);
    ReleaseCachedPlan(plan);
    DropCachedPlan(reader);
    DropCachedPlan(h);
}

/// Publishers replace, kill and evict entries while other threads adopt them, read them and leave them. What it finds is a
/// sanitizer's to say; the answers are the statements' own either way.
#[test]
fn entries_go_while_other_threads_read_them() {
    use std::sync::atomic::{AtomicBool, Ordering};
    const STATEMENTS: usize = 10;
    let _serial = shared_setup();
    let sql = |i: usize| format!("SELECT shared race {i}");
    let measure = TestStore::new(64 << 20);
    let first = published(&measure, &sql(0));
    let one = measure.bytes();
    ReleaseCachedPlan(first.1);
    DropCachedPlan(first.0);
    drop((first.2, measure));

    let store = std::sync::Arc::new(TestStore::new(one * 5));
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let readers: Vec<_> = (0..3).map(|t| {
        let (store, done) = (store.clone(), done.clone());
        std::thread::spawn(move || {
            install();
            InitPlanCache().unwrap();
            push_snapshot();
            let mut kept: Vec<(CachedPlanSourceHandle, usize)> = Vec::new();
            let mut adopted = 0;
            for round in 0.. {
                l2cache::sync_view(l2cache::Domain::Rel(TEST_RELID));
                let (i, probe) = ((round * 7 + t) % STATEMENTS, open_probe());
                let found = store.candidates(&probe, &sql(i), &[INT4OID]);
                if let Some(h) = found.first().and_then(|f| AdoptCachedPlan(f, probe.moves()).unwrap()) {
                    drop(found);
                    SaveCachedPlan(h).unwrap();
                    kept.push((h, i));
                    adopted += 1;
                }
                if kept.len() > 4 || (done.load(Ordering::Relaxed) && !kept.is_empty()) {
                    let (h, i) = kept.remove(0);
                    assert!(with_source(h, |s| s.relation_oids == [TEST_RELID] || !s.is_valid));
                    if round % 2 == 0 {
                        // Its own copy, or the raw tree alone when the entry died.
                        assert!(CachedPlanQueryList(h).unwrap().len() <= 1);
                    }
                    assert_eq!(CachedPlanQueryString(h), sql(i));
                    DropCachedPlan(h);
                } else if done.load(Ordering::Relaxed) {
                    return adopted;
                }
            }
            unreachable!()
        })
    }).collect();
    for round in 0..400 {
        if round % 50 == 49 {
            l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
            l2cache::sync_view(l2cache::Domain::Rel(TEST_RELID));
        }
        let h = shared_source(&sql(round % STATEMENTS));
        let (plan, _) = bound(h, 1);
        let outcome = store.publish(h, plan, &open_probe(), &[INT4OID]);
        assert!(matches!(outcome, SharedEvent::Published | SharedEvent::Duplicate), "{outcome:?}");
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
        if round % 8 == 0 {
            std::thread::yield_now();
        }
    }
    done.store(true, Ordering::Relaxed);
    let adopted: usize = readers.into_iter().map(|r| r.join().unwrap()).sum();
    assert!(adopted > 0);
}

// Statements of SQL function bodies (shared.rs). Their entries live in the
// process's own store: every test names its own function.
const BODY_OPTIONS: i32 = types_portal::CURSOR_OPT_PARALLEL_OK | types_portal::CURSOR_OPT_NO_SCROLL;

fn function_probe(scope: &[u8]) -> SharedProbe {
    SharedFunctionProbe(test_mcx(), scope).unwrap().expect("the store is open to this thread")
}

fn own_hooks(h: CachedPlanSourceHandle, probe: &SharedProbe) {
    SetCachedPlanReanalyze(h, stub_reanalyze, 7);
    SetCachedPlanPostRewrite(h, stub_post_rewrite, 3);
    LinkSharedFunction(h, probe, 0);
    SaveCachedPlan(h).unwrap();
}

fn function_source(sql: &str, argtypes: &[Oid], probe: &SharedProbe) -> CachedPlanSourceHandle {
    let raw = select_raw(test_mcx());
    let h = CreateCachedPlan(Some(&raw), sql, CommandTag::SELECT).unwrap();
    let m = SourceQueryMcx(h);
    let mut list = PgVec::new_in(m);
    let mut q = select_query(m, true);
    q.hasSubLinks = sql == LOOKUP_SQL;
    list.push(q);
    CompleteCachedPlan(h, list, argtypes, BODY_OPTIONS, false).unwrap();
    own_hooks(h, probe);
    h
}

fn adopt_function(probe: &SharedProbe, sql: &str, argtypes: &[Oid]) -> (CachedPlanSourceHandle, Vec<SharedStatement>) {
    let found = SharedStatementCandidates(probe, sql, argtypes);
    let h = AdoptCachedPlan(&found[0], probe.moves()).unwrap().expect("adopted");
    own_hooks(h, probe);
    (h, found)
}

// On another thread, as another backend: build the statement, take its plan
// without arguments and publish both.
fn publish_generic(sql: &'static str, scope: &'static [u8], word: u32) {
    std::thread::spawn(move || {
        install();
        InitPlanCache().unwrap();
        push_snapshot();
        let probe = function_probe(scope);
        let h = function_source(sql, &[], &probe);
        let plan = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
        assert_eq!(CachedPlanSlotBound(h, plan), Some(false));
        assert_eq!(ShareFunctionPlan(h, plan, &probe, word), SharedEvent::FunctionPublished);
        assert_eq!(ShareFunctionPlan(h, plan, &probe, word), SharedEvent::Duplicate, "published once");
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
    })
    .join()
    .unwrap();
}

#[test]
fn function_body_statement_is_adopted_with_its_generic_plan() {
    let _serial = shared_setup();
    let (sql, scope): (_, &[u8]) = ("select body generic", b"fn generic 0");
    publish_generic(sql, scope, 1);

    assert!(SharedStatementCandidates(&open_probe(), sql, &[]).is_empty(), "not a top-level statement");
    assert!(SharedStatementCandidates(&function_probe(b"fn generic 1"), sql, &[]).is_empty(), "another statement of the body");
    assert!(SharedStatementCandidates(&function_probe(scope), sql, &[INT4OID]).is_empty(), "other argument types");

    let probe = function_probe(scope);
    let planned = PLANNER_CALLS.with(Cell::get);
    let reanalyzed = REANALYZE_CALLS.with(Cell::get);
    let lazy = lazy_counts();
    let (h, found) = adopt_function(&probe, sql, &[]);
    assert_eq!(found[0].word(), 1);
    let plan = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert!(CachedPlanIsSourceGeneric(plan));
    assert_eq!(PLANNER_CALLS.with(Cell::get), planned, "the plan is the other backend's");
    assert_eq!(CachedPlanCounts(h), (1, 0));
    assert_eq!(WithCachedPlanQueryList(h, |list| list.len()), 1);
    assert_eq!((lazy_counts().0 - lazy.0, lazy_counts().1 - lazy.1), (1, 0), "no tree was copied");
    assert_eq!(ShareFunctionPlan(h, plan, &probe, 1), SharedEvent::Ineligible, "a source that copied no tree publishes none");
    ReleaseCachedPlan(plan);
    // The slot's plan serves the next call as any generic plan does.
    let again = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(again, plan);
    ReleaseCachedPlan(again);

    // A committed change to the relation the body reads, then its message.
    l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
    PlanCacheRelCallback(datum::Datum::from_oid(types_core::InvalidOid), TEST_RELID);
    assert!(!CachedPlanIsValid(h));
    let rebuilt = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(REANALYZE_CALLS.with(Cell::get), reanalyzed + 1, "through this backend's own hook");
    assert_eq!(PLANNER_CALLS.with(Cell::get), planned + 1, "the dead entry's plan is not copied");
    assert!(SharedStatementCandidates(&function_probe(scope), sql, &[]).is_empty());
    ReleaseCachedPlan(rebuilt);
    DropCachedPlan(h);
}

#[test]
fn function_body_dies_with_its_pg_proc_generation() {
    let _serial = shared_setup();
    let (sql, scope): (_, &[u8]) = ("select body replaced", b"fn replaced 0");
    publish_generic(sql, scope, 0);
    let probe = function_probe(scope);
    let (h, _) = adopt_function(&probe, sql, &[]);
    // CREATE OR REPLACE FUNCTION committed elsewhere; its message is not processed here yet.
    let planned = PLANNER_CALLS.with(Cell::get);
    l2cache::bump(l2cache::Domain::Cat(PROCOID));
    let plan = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(PLANNER_CALLS.with(Cell::get), planned + 1);
    assert!(SharedStatementCandidates(&function_probe(scope), sql, &[]).is_empty());
    // Analyzed before the view moved: this backend's copy is never published.
    assert!(!probe.current());
    assert_eq!(ShareFunctionPlan(h, plan, &probe, 0), SharedEvent::Moved);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

#[test]
fn function_body_bound_plan_and_lookup_trial_are_copied() {
    let _serial = shared_setup();
    let scope: &'static [u8] = b"fn lookup 0";
    std::thread::spawn(move || {
        install();
        InitPlanCache().unwrap();
        push_snapshot();
        let probe = function_probe(scope);
        let h = function_source(LOOKUP_SQL, &[INT4OID], &probe);
        for key in [1, 2] {
            with_int_param(key, |params| {
                let plan = GetFunctionPlan(h, params).unwrap();
                assert_eq!(CachedPlanSlotBound(h, plan), Some(key == 1));
                assert_eq!(ShareFunctionPlan(h, plan, &probe, 0), SharedEvent::FunctionPublished);
                ReleaseCachedPlan(plan);
            });
        }
        // A top-level statement is not published through a function's probe, nor a body as a statement.
        assert!(!ShareCachedPlan(h, with_source(h, |s| s.gplan.unwrap()), &open_probe(), &[INT4OID]));
        DropCachedPlan(h);
    })
    .join()
    .unwrap();

    let probe = function_probe(scope);
    let planned = PLANNER_CALLS.with(Cell::get);
    let (h, found) = adopt_function(&probe, LOOKUP_SQL, &[INT4OID]);
    assert_eq!(found.len(), 2, "the first call's plan and the plan without arguments");
    with_int_param(1, |params| {
        let plan = GetFunctionPlan(h, params).unwrap();
        assert_eq!(CachedPlanSlotBound(h, plan), Some(true));
        assert_eq!(ShareFunctionPlan(h, plan, &probe, 0), SharedEvent::Ineligible, "nothing here is this backend's");
        ReleaseCachedPlan(plan);
    });
    assert_eq!(PLANNER_CALLS.with(Cell::get), planned, "the first call's plan is the one bound to 1");
    assert_eq!(CachedPlanCounts(h), (0, 1));
    // A changed argument: the published plan without arguments, known to cost less than making another one ready.
    let next = lookup_call(h, 2, 1);
    assert_eq!(next, (next.0, false, true));
    assert_eq!(PLANNER_CALLS.with(Cell::get), planned, "nothing was planned here");
    assert_eq!(lookup_call(h, 3, 1), next);
    DropCachedPlan(h);
}

#[test]
fn function_body_keeps_its_generic_plan_beside_two_bindings() {
    let _serial = shared_setup();
    let (sql, scope): (_, &[u8]) = ("select body bindings", b"fn bindings 0");
    let probe = function_probe(scope);
    // Too dear a generic plan to be taken untried.
    PLANNER_COST.with(|c| c.set(1000.0));
    let h = function_source(sql, &[INT4OID], &probe);
    let generic = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(ShareFunctionPlan(h, generic, &probe, 0), SharedEvent::FunctionPublished);
    ReleaseCachedPlan(generic);
    for key in [1, 2, 3] {
        let (plan, _) = bound(h, key);
        assert_eq!(ShareFunctionPlan(h, plan, &probe, 0), SharedEvent::FunctionPublished);
        ReleaseCachedPlan(plan);
    }
    // A binding that is published is copied, one that was displaced is planned.
    let planned = PLANNER_CALLS.with(Cell::get);
    for (key, built) in [(2, 0), (1, 1)] {
        let (plan, hit) = bound(h, key);
        assert!(!hit);
        assert_eq!(PLANNER_CALLS.with(Cell::get) - planned, built, "{key}");
        ReleaseCachedPlan(plan);
    }
    assert_eq!(SharedStatementCandidates(&function_probe(scope), sql, &[INT4OID]).len(), 3);
    // A plan built under other settings than the statement's is not this environment's plan.
    let generic = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(CachedPlanSlotBound(h, generic), Some(false));
    l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
    let fresh = function_probe(scope);
    assert!(SharedStatementCandidates(&fresh, sql, &[INT4OID]).is_empty(), "the dead entries are gone");
    let count = |name| SharedStatementStats().iter().find(|(n, _)| *n == name).unwrap().1;
    let refused = count("ineligible");
    with_plan(generic, |p| p.settings ^= 1);
    assert_eq!(ShareFunctionPlan(h, generic, &fresh, 0), SharedEvent::Ineligible);
    assert_eq!(count("ineligible"), refused + 1);
    with_plan(generic, |p| p.settings ^= 1);
    assert_eq!(ShareFunctionPlan(h, generic, &fresh, 0), SharedEvent::FunctionPublished);
    ReleaseCachedPlan(generic);
    DropCachedPlan(h);
}

#[test]
fn function_body_literals_that_read_the_session_stay_private() {
    use types_nodes::rawnodes::{A_Const, ResTarget, ValUnion};
    let m = test_mcx();
    let raw_with = |literal: &'static str| {
        let val = Node::mk(m, A_Const { val: Some(ValUnion::String(types_nodes::node_tree::String { sval: literal })), location: -1 }).unwrap();
        let target = Node::mk(m, ResTarget { val: Some(val), ..ResTarget::default() }).unwrap();
        let mut stmt = SelectStmt::default();
        stmt.targetList.lappend(m, target).unwrap();
        RawStmt { stmt: Some(Node::mk(m, stmt).unwrap()), stmt_location: 0, stmt_len: 0 }
    };
    assert!(!raw_names_the_clock(&raw_with("2024-01-01 00:00:00+00")));
    assert!(!raw_names_the_clock(&raw_with("infinity")));
    for literal in ["now", "Today", " TOMORROW ", "yesterday allballs", "known"] {
        assert!(raw_names_the_clock(&raw_with(literal)), "{literal}");
    }

    let with_const = |consttype: Oid| {
        let mut q = select_query(m, false);
        let tle = q.targetList.nth(0).as_target_entry().unwrap();
        let konst = Node::mk(m, Const { consttype, ..*tle.expr.as_const().unwrap() }).unwrap();
        let entry = TargetEntry {
            expr: konst,
            resno: 1,
            resname: None,
            ressortgroupref: 0,
            resorigtbl: types_core::InvalidOid,
            resorigcol: 0,
            resjunk: false,
        };
        let mut list = types_nodes::list::NodeList::nil();
        list.lappend(m, Node::mk(m, entry).unwrap()).unwrap();
        q.targetList = list;
        q
    };
    use types_core::{DATEOID, TIMEOID, TIMESTAMPTZOID};
    let (fixed, clock) = (raw_with("2024-01-01"), raw_with("today"));
    for (consttype, clock_free, sessions) in [
        (INT4OID, false, false),
        (types_core::catalog::UNKNOWNOID, false, false),
        (types_core::catalog::TEXTARRAYOID, false, false),
        (TIMESTAMPTZOID, true, false),
        (DATEOID, true, false),
        (TIMESTAMPTZOID, false, true),
        (DATEOID, false, true),
        (TIMEOID, true, true),
        (REGCLASSOID, true, true),
    ] {
        let raw = if clock_free { &fixed } else { &clock };
        assert_eq!(body_literal_is_sessions(raw, &with_const(consttype)), sessions, "{consttype} {clock_free}");
    }
    // A top-level statement keeps the stricter rule.
    let top_level = |consttype| QueryHasSessionLiteral(Box::leak(Box::new(with_const(consttype)))).unwrap();
    assert!(top_level(TIMESTAMPTZOID));
    assert!(top_level(types_core::catalog::UNKNOWNOID));
    assert!(!top_level(INT4OID));
}

// What the planner's inliner reports of a body it parsed for the plan being
// built: (a string literal of the body, the type of the constant it became).
thread_local! {
    static PLANNER_INLINES: Cell<Option<(&'static str, Oid)>> = const { Cell::new(None) };
    // A fold of a user function the statement replay bars.
    static PLANNER_WITHHOLDS: Cell<bool> = const { Cell::new(false) };
    // The function whose answer the planner puts into the plan.
    static PLANNER_FOLDS: Cell<Option<Oid>> = const { Cell::new(None) };
    // The type of a value in a body the planner inlined, all of which it folded away.
    static PLANNER_INLINES_ROW: Cell<Option<Oid>> = const { Cell::new(None) };
    // A message queued for this backend.
    static MESSAGE_PENDING: Cell<bool> = const { Cell::new(false) };
    // The inliner analyzed the body, then declined it (a body with a FROM clause): nothing of it is in the plan.
    static PLANNER_DECLINES: Cell<bool> = const { Cell::new(false) };
}

fn stub_inlines(literal: &'static str, consttype: Oid) {
    use types_nodes::rawnodes::{A_Const, ResTarget, ValUnion};
    let m = test_mcx();
    let val = Node::mk(m, A_Const { val: Some(ValUnion::String(types_nodes::node_tree::String { sval: literal })), location: -1 }).unwrap();
    let target = Node::mk(m, ResTarget { val: Some(val), ..ResTarget::default() }).unwrap();
    let mut stmt = SelectStmt::default();
    stmt.targetList.lappend(m, target).unwrap();
    let raw = RawStmt { stmt: Some(Node::mk(m, stmt).unwrap()), stmt_location: 0, stmt_len: 0 };
    let mut q = select_query(m, false);
    let tle = q.targetList.nth(0).as_target_entry().unwrap();
    let konst = Node::mk(m, Const { consttype, ..*tle.expr.as_const().unwrap() }).unwrap();
    let entry = TargetEntry {
        expr: konst,
        resno: 1,
        resname: None,
        ressortgroupref: 0,
        resorigtbl: types_core::InvalidOid,
        resorigcol: 0,
        resjunk: false,
    };
    let mut list = types_nodes::list::NodeList::nil();
    list.lappend(m, Node::mk(m, entry).unwrap()).unwrap();
    q.targetList = list;
    let reads = InlinedBodyReadsSession(&raw, &q);
    if !PLANNER_DECLINES.get() {
        NoteInlinedSessionLiteral(reads);
    }
}

// A STABLE wrapper of a literal, inlined by the planner into the plan of a
// function body or of a top-level statement: `'today'::date` and
// `'name'::regclass` keep the plan in this backend, a fixed date does not.
#[test]
fn plan_with_an_inlined_session_literal_is_not_published() {
    use types_core::DATEOID;
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    for (n, (literal, consttype, shared)) in
        [("today", DATEOID, false), ("some_table", REGCLASSOID, false), ("2024-01-01", DATEOID, true)].into_iter().enumerate()
    {
        PLANNER_INLINES.set(Some((literal, consttype)));
        // The body of another function calls the wrapper.
        let scope: &'static [u8] = Box::leak(format!("fn inlined {n}").into_bytes().into_boxed_slice());
        let sql: &'static str = Box::leak(format!("select body inlined {n}").into_boxed_str());
        let probe = function_probe(scope);
        let h = function_source(sql, &[INT4OID], &probe);
        let (plan, _) = with_int_param(1, |params| (GetFunctionPlan(h, params).unwrap(), ()));
        let outcome = ShareFunctionPlan(h, plan, &probe, 0);
        assert_eq!(outcome == SharedEvent::FunctionPublished, shared, "{literal} in a body: {outcome:?}");
        ReleaseCachedPlan(plan);
        // The plan without arguments holds the constant too.
        let generic = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
        let outcome = ShareFunctionPlan(h, generic, &probe, 0);
        assert_eq!(outcome == SharedEvent::FunctionPublished, shared, "{literal} in a generic plan: {outcome:?}");
        ReleaseCachedPlan(generic);
        assert_eq!(!SharedStatementCandidates(&function_probe(scope), sql, &[INT4OID]).is_empty(), shared);
        DropCachedPlan(h);

        // A top-level statement calls the wrapper.
        let sql: &'static str = Box::leak(format!("SELECT top inlined {n}").into_boxed_str());
        let probe = open_probe();
        let h = shared_source(sql);
        let (plan, _) = bound(h, 1);
        let outcome = store.publish(h, plan, &probe, &[INT4OID]);
        assert_eq!(outcome == SharedEvent::Published, shared, "{literal} at top level: {outcome:?}");
        assert_eq!(!store.candidates(&open_probe(), sql, &[INT4OID]).is_empty(), shared);
        // Nor is it this backend's plan for the next Bind of the same arguments.
        let (again, hit) = bound(h, 1);
        assert_eq!(hit, shared, "{literal}");
        ReleaseCachedPlan(again);
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
    }
    PLANNER_INLINES.set(None);

    // The mark is the plan's whose planning inlined the body: a plan built
    // while another is planned keeps its own.
    stub_inlines("today", DATEOID);
    let probe = function_probe(b"fn inlined outer");
    let h = function_source("select body not inlining", &[INT4OID], &probe);
    let (plan, _) = with_int_param(1, |params| (GetFunctionPlan(h, params).unwrap(), ()));
    assert_eq!(ShareFunctionPlan(h, plan, &probe, 0), SharedEvent::FunctionPublished);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

// A body the planner analyzed but did not inline leaves the plan this backend's next Bind of the same arguments.
#[test]
fn plan_with_a_declined_body_is_kept_for_the_same_arguments() {
    use types_core::DATEOID;
    let _serial = shared_setup();
    PLANNER_INLINES.set(Some(("today", DATEOID)));
    PLANNER_DECLINES.set(true);
    let h = shared_source("SELECT top declined");
    let (plan, _) = bound(h, 1);
    let (again, hit) = bound(h, 1);
    PLANNER_DECLINES.set(false);
    PLANNER_INLINES.set(None);
    assert!(hit);
    ReleaseCachedPlan(again);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

// On another thread, as another backend: plan the statement for `keys` in turn and publish what each call ran.
fn publish_calls(sql: &'static str, scope: &'static [u8], keys: std::ops::Range<i32>) {
    std::thread::spawn(move || {
        install();
        InitPlanCache().unwrap();
        push_snapshot();
        let probe = function_probe(scope);
        let h = function_source(sql, &[INT4OID], &probe);
        for key in keys {
            let plan = with_int_param(key, |params| GetFunctionPlan(h, params).unwrap());
            ShareFunctionPlan(h, plan, &probe, 0);
            ReleaseCachedPlan(plan);
        }
        DropCachedPlan(h);
    })
    .join()
    .unwrap();
}

fn calls() -> (usize, usize) {
    (REANALYZE_CALLS.with(Cell::get) as usize, PLANNER_CALLS.with(Cell::get) as usize)
}

fn function_call(h: CachedPlanSourceHandle, key: i32) -> CachedPlanHandle {
    let plan = with_int_param(key, |params| GetFunctionPlan(h, params).unwrap());
    ReleaseCachedPlan(plan);
    plan
}

#[test]
fn function_body_is_copied_again_after_discard_all() {
    let _serial = shared_setup();
    let (sql, scope): (_, &[u8]) = ("select body discarded", b"fn discarded 0");
    publish_calls(sql, scope, 1..2);
    let before = calls();
    let (h, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    function_call(h, 1);
    for _ in 0..8 {
        DiscardPlans();
        assert!(!CachedPlanIsValid(h));
        let plan = function_call(h, 1);
        assert_eq!(CachedPlanSlotBound(h, plan), Some(true));
    }
    assert_eq!(calls(), before, "neither analyzed nor planned here");
    assert_eq!(CachedPlanCounts(h), (0, 1), "copies do not count towards a generic plan");
    // Other arguments: planned here, from the copied analysis.
    DiscardPlans();
    function_call(h, 2);
    assert_eq!(calls(), (before.0, before.1 + 1));

    // ANALYZE or ALTER TABLE: the published statement is of before.
    l2cache::bump(l2cache::Domain::Rel(TEST_RELID));
    PlanCacheRelCallback(datum::Datum::from_oid(types_core::InvalidOid), TEST_RELID);
    function_call(h, 1);
    assert_eq!(calls(), (before.0 + 1, before.1 + 2));
    assert!(with_source(h, |s| s.choice.is_none()), "nor do the costs of before count");
    DropCachedPlan(h);
}

// A body with 'today' or 'now' is never published, so each DISCARD ALL has it read anew; so is a body whose published
// analysis is another user's, another path's or another result row's.
#[test]
fn function_body_that_may_not_be_copied_is_analyzed_after_discard_all() {
    let _serial = shared_setup();
    let (sql, scope): (_, &[u8]) = ("select body private", b"fn private 0");
    let probe = function_probe(scope);
    let h = function_source(sql, &[INT4OID], &probe);
    function_call(h, 1);
    let before = calls();
    for n in 1..4 {
        DiscardPlans();
        function_call(h, 1);
        assert_eq!(calls().0, before.0 + n);
    }
    DropCachedPlan(h);

    let (sql, scope): (_, &[u8]) = ("select body other user", b"fn other user 0");
    publish_calls(sql, scope, 1..2);
    let (h, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    function_call(h, 1);
    let before = calls();
    miscinit::SetUserIdAndSecContext(11, 0);
    DiscardPlans();
    function_call(h, 1);
    miscinit::SetUserIdAndSecContext(10, 0);
    assert_eq!(calls(), (before.0 + 1, before.1 + 1), "the other role's analysis and plan stay its own");
    DiscardPlans();
    function_call(h, 1);
    assert_eq!(calls(), (before.0 + 1, before.1 + 1));
    with_source(h, |s| s.share_word = 1);
    DiscardPlans();
    function_call(h, 1);
    assert_eq!(calls().0, before.0 + 2, "another result shape is for the reanalysis to judge");
    DropCachedPlan(h);
}

#[test]
fn custom_plan_costs_of_every_backend_choose_the_generic_plan() {
    let _serial = shared_setup();
    let (sql, scope): (_, &[u8]) = ("select body chosen", b"fn chosen 0");
    // Three plans there and two here: the sixth call, here, takes the generic plan.
    publish_calls(sql, scope, 1..4);
    let (h, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    for key in [11, 12] {
        let plan = function_call(h, key);
        assert_eq!(CachedPlanSlotBound(h, plan), Some(true), "{key}");
    }
    let plan = function_call(h, 13);
    assert_eq!(CachedPlanSlotBound(h, plan), Some(false));
    assert_eq!(CachedPlanCounts(h), (1, 2));
    // A new session starts with it.
    let probe = function_probe(scope);
    let plan = with_int_param(14, |params| GetFunctionPlan(h, params).unwrap());
    assert_eq!(ShareFunctionPlan(h, plan, &probe, 0), SharedEvent::FunctionPublished);
    ReleaseCachedPlan(plan);
    let planned = calls();
    let (fresh, _) = adopt_function(&probe, sql, &[INT4OID]);
    let plan = function_call(fresh, 21);
    assert_eq!(CachedPlanSlotBound(fresh, plan), Some(false));
    assert_eq!(calls(), planned);
    // plan_cache_mode outranks what the process knows.
    guc_tables::vars::plan_cache_mode.write(guc_tables::consts::PLAN_CACHE_MODE_FORCE_CUSTOM_PLAN);
    function_call(fresh, 22);
    guc_tables::vars::plan_cache_mode.write(guc_tables::consts::PLAN_CACHE_MODE_AUTO);
    assert_eq!(calls(), (planned.0, planned.1 + 1));
    DropCachedPlan(fresh);
    DropCachedPlan(h);

    // A generic plan that costs more than the custom ones is built once in the process, not once per session.
    let (sql, scope): (_, &[u8]) = ("select body custom", b"fn custom 0");
    publish_calls(sql, scope, 1..6);
    PLANNER_COST.with(|c| c.set(1e9));
    let (h, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    let planned = calls();
    function_call(h, 31);
    PLANNER_COST.with(|c| c.set(1.0));
    assert_eq!(calls().1 - planned.1, 2, "the generic plan, then the custom one");
    let (fresh, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    let planned = calls();
    let plan = function_call(fresh, 32);
    assert_eq!(CachedPlanSlotBound(fresh, plan), Some(true));
    assert_eq!(calls().1 - planned.1, 1);
    DropCachedPlan(fresh);
    DropCachedPlan(h);
}

#[test]
fn cheap_published_generic_plan_is_taken_before_any_custom_one() {
    let _serial = shared_setup();
    let publish = |sql: &'static str, scope: &'static [u8], cost: f64| {
        std::thread::spawn(move || {
            install();
            InitPlanCache().unwrap();
            push_snapshot();
            PLANNER_COST.with(|c| c.set(cost));
            let probe = function_probe(scope);
            let h = function_source(sql, &[INT4OID], &probe);
            let bound = with_int_param(1, |params| GetFunctionPlan(h, params).unwrap());
            assert_eq!(ShareFunctionPlan(h, bound, &probe, 0), SharedEvent::FunctionPublished);
            ReleaseCachedPlan(bound);
            let generic = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
            assert_eq!(ShareFunctionPlan(h, generic, &probe, 0), SharedEvent::FunctionPublished);
            ReleaseCachedPlan(generic);
            DropCachedPlan(h);
        })
        .join()
        .unwrap();
    };
    for (sql, scope, cost, cheap) in [
        ("select body cheap", &b"fn cheap 0"[..], 1.0, true),
        ("select body dear", &b"fn dear 0"[..], 1000.0, false),
    ] {
        publish(sql, scope, cost);
        let (h, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
        let planned = calls();
        // The plan for these very arguments goes first.
        let plan = function_call(h, 1);
        assert_eq!(CachedPlanSlotBound(h, plan), Some(true));
        assert_eq!(calls(), planned);
        let plan = function_call(h, 2);
        assert_eq!(CachedPlanSlotBound(h, plan), Some(!cheap), "{sql}");
        assert_eq!(calls().1 - planned.1, usize::from(!cheap));
        DropCachedPlan(h);
    }
}

// The plan a session runs in place of one no program takes is another session's to copy, unless it was asked for
// under the settings of a planning in progress.
#[test]
fn alternative_of_a_refused_generic_plan_is_published() {
    let _serial = shared_setup();
    for (n, own) in [true, false].into_iter().enumerate() {
        let scope: &'static [u8] = Box::leak(format!("fn alternative {n}").into_bytes().into_boxed_slice());
        let sql: &'static str = Box::leak(format!("select body alternative {n}").into_boxed_str());
        let probe = function_probe(scope);
        let h = function_source(sql, &[INT4OID], &probe);
        let refused = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
        let candidate = GetAlternativePlan(h, refused, ParamListHandle::NULL, Some(refused), &[]).unwrap().unwrap();
        let plan = candidate.handle;
        if !own {
            with_plan(plan, |p| p.settings ^= 1);
        }
        ReleaseCachedPlan(refused);
        candidate.admitted();
        let outcome = ShareFunctionPlan(h, plan, &probe, 0);
        assert_eq!(outcome == SharedEvent::FunctionPublished, own, "{outcome:?}");
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
    }
}

// 'now' of an inlined body: PostgreSQL reads it anew in each of a session's first five plans, whatever other sessions planned.
#[test]
fn inlined_session_literal_keeps_each_session_to_its_own_count() {
    use types_core::DATEOID;
    let _serial = shared_setup();
    let (sql, scope): (_, &[u8]) = ("select body counts alone", b"fn counts alone 0");
    publish_calls(sql, scope, 1..6);
    let (h, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    PLANNER_INLINES.set(Some(("today", DATEOID)));
    let before = calls();
    for key in 11..16 {
        let plan = with_int_param(key, |params| GetFunctionPlan(h, params).unwrap());
        assert_ne!(CachedPlanSlotBound(h, plan), Some(false), "{key}");
        ReleaseCachedPlan(plan);
    }
    assert_eq!(calls().1 - before.1, 6, "the generic plan was built once, to be told apart, and five custom ones");
    let plan = function_call(h, 16);
    assert_eq!(CachedPlanSlotBound(h, plan), Some(false), "the sixth call's");
    assert_eq!(calls().1 - before.1, 7, "and built then: the first one's literal is five calls old");
    PLANNER_INLINES.set(None);
    DropCachedPlan(h);
}

// Two published bindings called in turn: the trial of a plan without arguments is refused once, not at every change.
#[test]
fn refused_lookup_trial_is_not_repeated_over_copied_plans() {
    let _serial = shared_setup();
    let scope: &'static [u8] = b"fn refused trial 0";
    // Neither key's scan returns the rows the plan without arguments expects.
    std::thread::spawn(move || {
        install();
        InitPlanCache().unwrap();
        push_snapshot();
        let probe = function_probe(scope);
        let h = function_source(LOOKUP_SQL, &[INT4OID], &probe);
        for key in [-1, -9] {
            let plan = with_int_param(key, |params| GetFunctionPlan(h, params).unwrap());
            assert_eq!(ShareFunctionPlan(h, plan, &probe, 0), SharedEvent::FunctionPublished);
            ReleaseCachedPlan(plan);
        }
        DropCachedPlan(h);
    })
    .join()
    .unwrap();

    let (h, _) = adopt_function(&function_probe(scope), LOOKUP_SQL, &[INT4OID]);
    let planned = calls().1;
    for key in [-1, -9, -1, -9, -1, -9] {
        let plan = function_call(h, key);
        assert_eq!(CachedPlanSlotBound(h, plan), Some(true), "{key}");
    }
    assert_eq!(calls().1 - planned, 1, "one trial");
    DropCachedPlan(h);
}

// SET of a planner setting or a changed security context leaves the source valid, but what is planned then is not what
// the statement's other sessions would plan.
#[test]
fn costs_of_another_environment_are_not_the_process_s() {
    let _serial = shared_setup();
    let elsewhere = |on: bool| miscinit::SetUserIdAndSecContext(10, i32::from(on));
    // Too dear a generic plan to be taken untried.
    PLANNER_COST.with(|c| c.set(1000.0));
    let (sql, scope): (_, &[u8]) = ("select body elsewhere", b"fn elsewhere 0");
    publish_calls(sql, scope, 1..2);
    let (h, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    elsewhere(true);
    PLANNER_COST.with(|c| c.set(1e9));
    for key in 11..17 {
        function_call(h, key);
    }
    elsewhere(false);
    PLANNER_COST.with(|c| c.set(1000.0));
    let (fresh, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    let plan = function_call(fresh, 21);
    assert_eq!(CachedPlanSlotBound(fresh, plan), Some(true), "one custom plan is known, not seven");
    DropCachedPlan(fresh);
    DropCachedPlan(h);

    // Built before the statement was published: only what was planned at home is told.
    let (sql, scope): (_, &[u8]) = ("select body told later", b"fn told later 0");
    let probe = function_probe(scope);
    let h = function_source(sql, &[INT4OID], &probe);
    elsewhere(true);
    for key in 1..5 {
        function_call(h, key);
    }
    elsewhere(false);
    let plan = with_int_param(5, |params| GetFunctionPlan(h, params).unwrap());
    assert_eq!(ShareFunctionPlan(h, plan, &probe, 0), SharedEvent::FunctionPublished);
    ReleaseCachedPlan(plan);
    let (fresh, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    let plan = function_call(fresh, 21);
    assert_eq!(CachedPlanSlotBound(fresh, plan), Some(true));
    DropCachedPlan(fresh);
    DropCachedPlan(h);

    // The process's word is for its own environment too.
    PLANNER_COST.with(|c| c.set(1.0));
    let (sql, scope): (_, &[u8]) = ("select body decided", b"fn decided 0");
    publish_calls(sql, scope, 1..6);
    let (h, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    elsewhere(true);
    let plan = function_call(h, 11);
    assert_eq!(CachedPlanSlotBound(h, plan), Some(true), "this session has built no plan yet");
    elsewhere(false);
    let plan = function_call(h, 12);
    assert_eq!(CachedPlanSlotBound(h, plan), Some(false));
    DropCachedPlan(h);
}

// The statement replay's plan that lacks a barred fold stays the replay's, whenever it is offered, and its cost is told
// to nobody.
#[test]
fn plan_with_a_withheld_fold_is_not_published_from_the_slot() {
    let _serial = shared_setup();
    let (sql, scope): (_, &[u8]) = ("select body withheld", b"fn withheld 0");
    let probe = function_probe(scope);
    let h = function_source(sql, &[INT4OID], &probe);
    PLANNER_WITHHOLDS.set(true);
    function_call(h, 8);
    PLANNER_WITHHOLDS.set(false);
    // The next statement's call of the same arguments: nothing is planned, the slot answers.
    let planned = calls().1;
    let plan = with_int_param(8, |params| GetFunctionPlan(h, params).unwrap());
    assert_eq!(calls().1, planned);
    assert_eq!(ShareFunctionPlan(h, plan, &probe, 0), SharedEvent::Ineligible);
    ReleaseCachedPlan(plan);

    PLANNER_COST.with(|c| c.set(1000.0));
    PLANNER_WITHHOLDS.set(true);
    for key in 11..17 {
        function_call(h, key);
    }
    PLANNER_WITHHOLDS.set(false);
    ReleaseGenericPlan(h);
    with_source(h, |s| s.num_custom_plans = 0);
    let plan = with_int_param(21, |params| GetFunctionPlan(h, params).unwrap());
    assert_eq!(ShareFunctionPlan(h, plan, &probe, 0), SharedEvent::FunctionPublished);
    ReleaseCachedPlan(plan);
    let (fresh, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    let plan = function_call(fresh, 22);
    assert_eq!(CachedPlanSlotBound(fresh, plan), Some(true), "one custom plan is told");
    PLANNER_COST.with(|c| c.set(1.0));
    DropCachedPlan(fresh);
    DropCachedPlan(h);
}

// Whether a program takes a plan without arguments can hang on their values (LIMIT $1): one refusal is one call's.
#[test]
fn refused_generic_plan_is_given_up_by_who_keeps_being_refused() {
    let _serial = shared_setup();
    // Refused, as a call finds out once it has the plan.
    let refused = |h: CachedPlanSourceHandle, key: i32| {
        let plan = function_call(h, key);
        let generic = CachedPlanSlotBound(h, plan) == Some(false);
        if generic {
            RefuseGenericPlan(h);
        }
        generic
    };
    let (sql, scope): (_, &[u8]) = ("select body refused", b"fn refused 0");
    publish_calls(sql, scope, 1..6);
    let sessions: Vec<_> = (0..3).map(|_| adopt_function(&function_probe(scope), sql, &[INT4OID]).0).collect();
    assert!(refused(sessions[0], 11));
    assert!(refused(sessions[0], 12), "one refusal may be its arguments'");
    assert!(!refused(sessions[0], 13), "always refused here");
    assert!(refused(sessions[1], 14), "one session's refusals are not the process's");
    assert!(!refused(sessions[2], 15), "two sessions' are, while no session ran the plan");

    // A session runs it after all: from then on a refusal is the session's own matter.
    let probe = function_probe(scope);
    let h = function_source(sql, &[INT4OID], &probe);
    let plan = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(ShareFunctionPlan(h, plan, &probe, 0), SharedEvent::FunctionPublished);
    ReleaseCachedPlan(plan);
    let (fresh, _) = adopt_function(&probe, sql, &[INT4OID]);
    for key in 21..31 {
        assert_eq!(CachedPlanSlotBound(fresh, function_call(fresh, key)), Some(false));
    }
    for key in [31, 32] {
        assert!(refused(fresh, key));
    }
    assert_eq!(CachedPlanSlotBound(fresh, function_call(fresh, 33)), Some(false), "most of its calls ran");
    // The session that gave up stays so when the published plan is copied elsewhere.
    assert!(!refused(sessions[0], 34));
    for s in sessions.into_iter().chain([h, fresh]) {
        DropCachedPlan(s);
    }
}

#[test]
fn racing_first_publications_share_one_source_part() {
    let _serial = shared_setup();
    let store = TestStore::new(64 << 20);
    let (sql, scope): (_, &[u8]) = ("select body raced", b"fn raced 0");
    let probe = function_probe(scope);
    let both = [1, 2].map(|key| {
        let h = function_source(sql, &[INT4OID], &probe);
        (h, function_call(h, key))
    });
    assert!(store.publish_race(both, &probe));
    // The part that was not kept is not charged.
    let entries = store.candidates(&probe, sql, &[INT4OID]);
    let part = entry_bytes(&entries[0]) - entries[0].own_bytes();
    assert_eq!(store.bytes(), part + entries.iter().map(SharedStatement::own_bytes).sum::<usize>());
    drop(entries);
    for (h, _) in both {
        DropCachedPlan(h);
    }
}

// One statement of a PL/pgSQL function: its plan without arguments, or its analysis alone while custom plans run.
#[test]
fn plpgsql_statement_is_adopted_with_its_plan_or_its_analysis() {
    let _serial = shared_setup();
    let expression = |h: CachedPlanSourceHandle, probe: &SharedProbe| {
        with_source(h, |s| s.post_rewrite = None);
        LinkSharedExpression(h, probe);
    };
    let (sql, scope): (_, &[u8]) = ("select plpgsql statement", b"pl statement 0");
    std::thread::spawn(move || {
        install();
        InitPlanCache().unwrap();
        push_snapshot();
        let probe = function_probe(scope);
        let h = function_source(sql, &[INT4OID], &probe);
        assert_eq!(CachedPlanSlotGeneric(h), None);
        assert_eq!(ShareFunctionSource(h, &probe, 0), SharedEvent::SourcePublished);
        assert_eq!(ShareFunctionSource(h, &probe, 0), SharedEvent::Duplicate);
        DropCachedPlan(h);
    })
    .join()
    .unwrap();

    let before = calls();
    let (h, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    expression(h, &function_probe(scope));
    let plan = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(calls(), (before.0, before.1 + 1), "the analysis is the other backend's, the plan is built here");
    assert_eq!(CachedPlanSlotGeneric(h), Some(plan));
    assert_eq!(ShareFunctionPlan(h, plan, &function_probe(scope), 0), SharedEvent::FunctionPublished);
    ReleaseCachedPlan(plan);
    let (next, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    expression(next, &function_probe(scope));
    let plan = GetCachedPlan(next, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert_eq!(calls(), (before.0, before.1 + 1), "both are");
    ReleaseCachedPlan(plan);

    // Only the owner knows what its records are by now: the source does not take the published analysis by itself.
    DiscardPlans();
    ReleaseCachedPlan(GetCachedPlan(next, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap());
    assert_eq!(calls().0, before.0 + 1);
    // Analyzed under other variables than the key names: the published plan is not its plan.
    UnlinkSharedFunction(next);
    DiscardPlans();
    ReleaseCachedPlan(GetCachedPlan(next, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap());
    assert_eq!(calls(), (before.0 + 2, before.1 + 2));
    DropCachedPlan(next);
    DropCachedPlan(h);
}

// The EXECUTE checks of a plan's start are remembered for the user that passed them, until this backend's view of the
// catalogs moves (a REVOKE is one more invalidation).
#[test]
fn passed_start_checks_hold_for_their_user_and_view() {
    let _serial = shared_setup();
    let probe = function_probe(b"fn start checks 0");
    let h = function_source("select body start checks", &[], &probe);
    let plan = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    let mark = StartCheckMark();
    assert!(!CachedPlanStartChecked(plan, mark));
    NoteCachedPlanStartChecked(plan, mark);
    assert!(CachedPlanStartChecked(plan, StartCheckMark()));
    miscinit::SetUserIdAndSecContext(11, 0);
    assert!(!CachedPlanStartChecked(plan, StartCheckMark()), "another role");
    miscinit::SetUserIdAndSecContext(10, 0);
    assert!(CachedPlanStartChecked(plan, StartCheckMark()));
    l2cache::bump(l2cache::Domain::Cat(PROCOID));
    assert!(!CachedPlanStartChecked(plan, StartCheckMark()), "pg_proc changed");
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

// Replaces the expression of the query's only target.
fn retarget<'m>(m: mcx::Mcx<'m>, q: &mut Query<'m>, expr: impl FnOnce(Node<'m>) -> Node<'m>) {
    let tle = q.targetList.nth(0).as_target_entry().unwrap();
    let expr = expr(tle.expr);
    let entry = TargetEntry {
        expr,
        resno: 1,
        resname: None,
        ressortgroupref: 0,
        resorigtbl: types_core::InvalidOid,
        resorigcol: 0,
        resjunk: false,
    };
    let mut list = types_nodes::list::NodeList::nil();
    list.lappend(m, Node::mk(m, entry).unwrap()).unwrap();
    q.targetList = list;
}

fn relation_moves(typid: Oid) {
    l2cache::bump(l2cache::Domain::Rel(typid - 1000));
}

// `((p).f).g`: nothing but the selection of `f` says what type `g` is a field of.
#[test]
fn a_field_of_a_field_depends_on_the_row_type_between() {
    let _serial = shared_setup();
    let sql = "SELECT nested fields";
    let store = TestStore::new(64 << 20);
    for typid in [AROUND_TYPE, INSIDE_TYPE] {
        let probe = open_probe();
        let h = CreateCachedPlan(Some(&select_raw(test_mcx())), sql, CommandTag::SELECT).unwrap();
        let m = SourceQueryMcx(h);
        let mut q = select_query(m, true);
        retarget(m, &mut q, |_| {
            let param = Param {
                paramkind: ParamKind::PARAM_EXTERN, paramid: 1, paramtype: AROUND_TYPE, paramtypmod: -1,
                paramcollid: types_core::InvalidOid, location: -1,
            };
            [INSIDE_TYPE, INT4OID].into_iter().fold(Node::mk(m, param).unwrap(), |arg, resulttype| {
                let field = FieldSelect { arg, fieldnum: 1, resulttype, resulttypmod: -1, resultcollid: types_core::InvalidOid };
                Node::mk(m, field).unwrap()
            })
        });
        let mut list = PgVec::new_in(m);
        list.push(q);
        CompleteCachedPlan(h, list, &[INT4OID], types_portal::CURSOR_OPT_PARALLEL_OK, true).unwrap();
        SaveCachedPlan(h).unwrap();
        let (plan, _) = bound(h, 1);
        assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);
        assert_eq!(store.candidates(&open_probe(), sql, &[INT4OID]).len(), 1);
        relation_moves(typid);
        assert!(store.candidates(&open_probe(), sql, &[INT4OID]).is_empty(), "ALTER TYPE of {typid}");
        ReleaseCachedPlan(plan);
        DropCachedPlan(h);
    }
}

// `(row(1, 2)::t).a` of an inlined body is `1` in the plan.
#[test]
fn a_plan_depends_on_the_row_types_of_the_bodies_inlined_into_it() {
    let _serial = shared_setup();
    let sql = "SELECT inlined row";
    let stores = [TestStore::new(64 << 20), TestStore::new(64 << 20)];
    let probe = open_probe();
    let h = shared_source(sql);
    PLANNER_INLINES_ROW.set(Some(INSIDE_TYPE));
    let (plan, _) = bound(h, 1);
    PLANNER_INLINES_ROW.set(None);
    assert_eq!(stores[0].publish(h, plan, &probe, &[INT4OID]), SharedEvent::Published);

    // Whoever copied the plan did not build it, and publishes it for the same types.
    let reader = open_probe();
    let found = stores[0].candidates(&reader, sql, &[INT4OID]);
    let copy = AdoptCachedPlan(&found[0], reader.moves()).unwrap().expect("adopted");
    SaveCachedPlan(copy).unwrap();
    CachedPlanQueryList(copy).unwrap();
    let copied = with_int_param(1, |params| {
        assert!(AdoptBoundPlan(copy, &found, params).unwrap());
        GetBoundPlan(copy, params).unwrap().0
    });
    assert_eq!(stores[1].publish(copy, copied, &reader, &[INT4OID]), SharedEvent::Published);
    drop(found);

    relation_moves(INSIDE_TYPE);
    for store in &stores {
        assert!(store.candidates(&open_probe(), sql, &[INT4OID]).is_empty());
    }
    // The next plan of the thread inlined nothing.
    let (other, _) = bound(h, 2);
    assert_eq!(stores[0].publish(h, other, &open_probe(), &[INT4OID]), SharedEvent::Published);
    relation_moves(INSIDE_TYPE);
    assert_eq!(stores[0].candidates(&open_probe(), sql, &[INT4OID]).len(), 1);
    for plan in [plan, copied, other] {
        ReleaseCachedPlan(plan);
    }
    DropCachedPlan(copy);
    DropCachedPlan(h);
}

// What analysis and planning read beside the plancache callbacks' caches: a name of these catalogs can mean another
// object, or the object something else, with the statement's text and relations as they were.
#[test]
fn a_statement_depends_on_every_catalog_its_analysis_reads() {
    let _serial = shared_setup();
    let sql = "SELECT every catalog";
    let store = TestStore::new(64 << 20);
    let h = shared_source(sql);
    let (plan, _) = bound(h, 1);
    for cache in [CASTSOURCETARGET, COLLOID, CLAOID, AMPROCNUM, TSCONFIGOID, TSCONFIGMAP, TSDICTOID, ENUMOID] {
        assert_eq!(store.publish(h, plan, &open_probe(), &[INT4OID]), SharedEvent::Published, "after cache {cache}'s");
        l2cache::bump(l2cache::Domain::Cat(cache));
        assert!(store.candidates(&open_probe(), sql, &[INT4OID]).is_empty(), "cache {cache}");
    }
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

// A committer has moved the generation of pg_proc and not queued its message, when another message of that cache reaches
// this backend: its view is the new one, the rows it read are the old ones, and no session to come is told so.
#[test]
fn nothing_is_published_between_a_senders_bump_and_its_message() {
    use std::sync::mpsc::channel;
    let _serial = shared_setup();
    let sql = "SELECT old row";
    let store = TestStore::new(64 << 20);
    open_probe();
    let (stands, bumped) = channel();
    let (queue, queued) = channel::<()>();
    let committer = std::thread::spawn(move || {
        let sending = l2cache::sending();
        l2cache::bump(l2cache::Domain::Cat(PROCOID));
        stands.send(()).unwrap();
        queued.recv().unwrap();
        drop(sending);
    });
    bumped.recv().unwrap();
    assert!(l2cache::sync_view(l2cache::Domain::Cat(PROCOID)), "another sender's message");
    let probe = open_probe();
    let h = shared_source(sql);
    let (plan, _) = bound(h, 1);
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Stale, "the message is not in the queue");
    MESSAGE_PENDING.set(true);
    queue.send(()).unwrap();
    committer.join().unwrap();
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Stale, "the message is not processed");

    // It is: the generation is known already, and still what was read before no longer holds.
    assert!(!l2cache::sync_view(l2cache::Domain::Cat(PROCOID)));
    MESSAGE_PENDING.set(false);
    assert_eq!(store.publish(h, plan, &probe, &[INT4OID]), SharedEvent::Moved);
    assert_eq!(store.publish(h, plan, &open_probe(), &[INT4OID]), SharedEvent::Published);
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

// A user-made function marked immutable may read a table all the same. PostgreSQL asks it at each planning, so the plan
// that holds its answer lives as long as there and is no other session's; the analysis has asked nothing.
#[test]
fn a_plan_with_a_folded_user_function_is_its_sessions_alone() {
    let _serial = shared_setup();
    let (sql, scope): (_, &[u8]) = ("select body folded", b"fn folded 0");
    let probe = function_probe(scope);
    let h = function_source(sql, &[INT4OID], &probe);
    PLANNER_FOLDS.set(Some(types_core::catalog::FirstNormalObjectId));
    let folds = SharedStatementStats()[SharedEvent::UserFold as usize].1;
    let ask = |h, key| with_int_param(key, |params| GetFunctionPlan(h, params).unwrap());
    let before = calls().1;
    for _ in 0..2 {
        let plan = ask(h, 1);
        assert!(CachedPlanIsOwn(plan));
        assert_eq!(CachedPlanSlotBound(h, plan), None, "the next call with the same argument asks the function again");
        assert_eq!(ShareFunctionPlan(h, plan, &probe, 0), SharedEvent::Ineligible);
        ReleaseCachedPlan(plan);
    }
    assert_eq!(calls().1 - before, 2);
    assert_eq!(SharedStatementStats()[SharedEvent::UserFold as usize].1 - folds, 2);
    assert_eq!(ShareFunctionSource(h, &probe, 0), SharedEvent::SourcePublished);

    // Another session takes the analysis and asks for itself, five times over before it settles on one plan.
    let (next, _) = adopt_function(&function_probe(scope), sql, &[INT4OID]);
    let before = calls();
    for key in 11..16 {
        let plan = ask(next, key);
        assert_ne!(CachedPlanSlotBound(next, plan), Some(false), "{key}");
        ReleaseCachedPlan(plan);
    }
    let sixth = ask(next, 16);
    assert_eq!(CachedPlanSlotBound(next, sixth), Some(false));
    assert_eq!(ShareFunctionPlan(next, sixth, &function_probe(scope), 0), SharedEvent::Ineligible);
    ReleaseCachedPlan(sixth);
    let seventh = ask(next, 17);
    assert_eq!(seventh, sixth, "PostgreSQL's generic plan keeps the answer it was built with");
    ReleaseCachedPlan(seventh);
    assert_eq!(calls().0, before.0, "nothing was analyzed");

    // A builtin's answer is the catalogs'.
    PLANNER_FOLDS.set(Some(types_core::catalog::FirstNormalObjectId - 1));
    let (sql, scope): (_, &[u8]) = ("select body folded builtin", b"fn folded 1");
    let probe = function_probe(scope);
    let builtin = function_source(sql, &[INT4OID], &probe);
    let plan = ask(builtin, 1);
    assert!(!CachedPlanIsOwn(plan));
    assert_eq!(ShareFunctionPlan(builtin, plan, &probe, 0), SharedEvent::FunctionPublished);
    ReleaseCachedPlan(plan);
    PLANNER_FOLDS.set(None);

    // A statement planned while another is (the function's own) marks its own plan only.
    fmgr_core::note_fold(types_core::catalog::FirstNormalObjectId);
    let plan = ask(builtin, 2);
    assert!(!CachedPlanIsOwn(plan));
    assert!(fmgr_core::replace_user_fold(false), "the outer planning's mark stands");
    ReleaseCachedPlan(plan);
    for h in [builtin, next, h] {
        DropCachedPlan(h);
    }
}

// An unnamed statement the client parses again is a new one to PostgreSQL: its plan is built, and the function asked, anew.
#[test]
fn a_parse_of_the_same_text_asks_a_folded_user_function_again() {
    let _serial = shared_setup();
    let ask = |h| {
        let plan = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
        ReleaseCachedPlan(plan);
        plan
    };
    let h = shared_source("SELECT folded unnamed");
    PLANNER_FOLDS.set(Some(types_core::catalog::FirstNormalObjectId));
    let first = ask(h);
    assert_eq!(ask(h), first, "two executions of one Parse");
    RestartCachedPlan(h);
    assert_ne!(ask(h), first);
    for key in 1..8 {
        ReleaseCachedPlan(bound(h, key).0);
        RestartCachedPlan(h);
        assert_eq!(CachedPlanCounts(h), (0, 0), "no count of plans outlives its statement");
    }
    PLANNER_FOLDS.set(None);

    let h2 = shared_source("SELECT unfolded unnamed");
    let first = ask(h2);
    RestartCachedPlan(h2);
    assert_eq!(ask(h2), first, "any other plan is kept");
    DropCachedPlan(h2);
    DropCachedPlan(h);
}

fn raising() -> PgResult<()> {
    types_error::raise_elog!("failed to build any {}-way joins", 4)
}

// An error the planner raises as a panic leaves nothing behind: the statement plans again, twice over, as after an Err.
#[test]
fn an_elog_raised_in_the_planner_is_the_error_of_the_plan() {
    install();
    push_snapshot();
    let h = make_saved_source(false);
    for _ in 0..2 {
        PLANNING.set(Some(Box::new(raising)));
        let e = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap_err();
        assert_eq!((e.message(), e.sqlstate()), ("failed to build any 4-way joins", types_error::ERRCODE_INTERNAL_ERROR));
    }
    let plan = GetCachedPlan(h, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    ReleaseCachedPlan(plan);
    DropCachedPlan(h);
}

// A function the planner runs plans a statement of its own, which fails so; the function goes on (its EXCEPTION block). What
// the outer plan had read of the session before it stays known: that plan is no other session's.
#[test]
fn a_nested_planning_that_raises_keeps_the_outer_plans_marks() {
    install();
    push_snapshot();
    let (outer, nested) = (make_saved_source(false), make_saved_source(false));
    PLANNING.set(Some(Box::new(move || {
        NoteInlinedSessionLiteral(true);
        PLANNING.set(Some(Box::new(raising)));
        let caught = types_error::catch_error(|| GetCachedPlan(nested, ParamListHandle::NULL, None, QueryEnvHandle::NULL));
        assert_eq!(caught.unwrap_err().message(), "failed to build any 4-way joins");
        Ok(())
    })));
    let plan = GetCachedPlan(outer, ParamListHandle::NULL, None, QueryEnvHandle::NULL).unwrap();
    assert!(CachedPlanIsOwn(plan));
    ReleaseCachedPlan(plan);
    DropCachedPlan(outer);
    DropCachedPlan(nested);
}
