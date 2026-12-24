//! A portal's row-locking SELECT refused at its start with nothing to plan it again from (no cached plan, or a statement
//! that cannot be analyzed as it was) raises the refusal: no other statement is run and no dead plan source is read.

use std::cell::{Cell, RefCell};

use mcx::MemoryContext;
use types_error::PgError;
use types_nodes::list::NodeList;
use types_nodes::node_tree::Node;
use types_nodes::nodes_enums::CmdType;
use types_nodes::plannodes::{Plan, PlanRowMark, PlannedStmt, Result as ResultPlan};
use types_portal::{CachedPlanHandle, ParamListHandle, QueryDescHandle, CMDTAG_SELECT};
use types_snapshot::{SnapshotData, SnapshotType};

const REFUSAL: &str = "gravity: refused (a shape)";

thread_local! {
    static QD_SNAPSHOT: RefCell<Option<execmain_seams::Snapshot>> = const { RefCell::new(None) };
}

fn install() {
    guc_tables::init_seams();
    postgres_seams::check_for_interrupts::set(|| Ok(()));
    resowner_seams::current_resource_owner::set(|| types_resowner::ResourceOwner::NULL);
    resowner_seams::set_current_resource_owner::set(|_| {});
    resowner_seams::top_transaction_resource_owner::set(|| types_resowner::ResourceOwner::NULL);
    resowner_portal_seams::resource_owner_create_portal::set(|| types_resowner::ResourceOwner::from_parts(1, 1));
    resowner_portal_seams::resource_owner_release::set(|_, _, _, _| {});
    resowner_portal_seams::resource_owner_delete::set(|_| {});
    xact_seams::get_current_transaction_nest_level::set(|| 1);
    xact_seams::get_current_sub_transaction_id::set(|| 1);
    xact_portal_seams::get_current_statement_start_timestamp::set(|| 424_242);
    ipc_portal_seams::shmem_exit_inprogress::set(|| false);
    portalcmds_seams::portal_cleanup::set(|_| Ok(()));
    execmain_seams::create_query_desc::set(|_, _, snapshot, _, _, _, _, _| {
        QD_SNAPSHOT.with(|s| *s.borrow_mut() = snapshot);
        Ok(QueryDescHandle(7))
    });
    execmain_seams::free_query_desc::set(|_| {});
    execmain_seams::release_query_desc::set(|_| {});
    pquery::init_seams();
    execmain_seams::executor_start::set(|_, _| Ok(()));
    execmain_seams::query_desc_snapshot::set(|_| QD_SNAPSHOT.with(|s| s.borrow().clone()));
    execmain_seams::query_desc_result_tupdesc::set(|_| None);
    execmain_seams::query_desc_operation::set(|_| CmdType::CMD_SELECT);
    gravity_entry_seams::start_bound::set(|_, _| {
        Ok(gravity_entry_seams::BindOutcome::Alternative { strategy: gravity_entry_seams::Replan::BindParameters, error: Box::new(PgError::error(REFUSAL)) })
    });
    gravity_entry_seams::admit_nested::set(|_, _, _| panic!("a plan of a statement that has no source"));
    portalmem::EnablePortalManager();
}

/// A SELECT .. FOR UPDATE's plan.
fn locking() -> types_portal::StmtListHandle {
    let base: &'static MemoryContext = Box::leak(Box::new(MemoryContext::new("replan plan")));
    let mcx = base.mcx();
    let tree = Node::mk(mcx, ResultPlan { plan: Plan { total_cost: 0.01, ..Plan::default() }, resconstantqual: None }).unwrap();
    let mark = Node::mk(mcx, PlanRowMark { rti: 1, prti: 1, ..PlanRowMark::default() }).unwrap();
    let stmt = PlannedStmt { commandType: CmdType::CMD_SELECT, canSetTag: true, planTree: Some(tree), rowMarks: NodeList::make1(mcx, mark).unwrap(), ..PlannedStmt::default() };
    let stmts: &'static [PlannedStmt<'static>] = Box::leak(vec![stmt].into_boxed_slice());
    // SAFETY: the statements are leaked 'static.
    unsafe { pquery::stmt_list::register(stmts) }
}

#[test]
fn a_refusal_with_no_statement_to_plan_again_is_raised() {
    install();
    let base: &'static MemoryContext = Box::leak(Box::new(MemoryContext::new("replan snap")));
    let snap: snapmgr::Snapshot = std::rc::Rc::new(SnapshotData::sentinel(base.mcx(), SnapshotType::SNAPSHOT_MVCC));
    snapmgr::PushActiveSnapshot(&snap).unwrap();
    let start = |name: &str, statement: Option<pquery::StatementSource<'_>>| {
        let portal = portalmem::CreatePortal(name, true, true).unwrap();
        portalmem::PortalDefineQuery(&portal, None, "SELECT 1; DECLARE c CURSOR FOR SELECT x FROM t FOR UPDATE", CMDTAG_SELECT, locking(), CachedPlanHandle::NULL).unwrap();
        let raised = pquery::PortalStartFrom(&portal, ParamListHandle::NULL, 0, Some(snap.clone()), statement).unwrap_err();
        assert_eq!(raised.message(), REFUSAL);
    };
    start("no source", None);
    let asked = Cell::new(0);
    start("moved settings", Some(&|| {
        asked.set(asked.get() + 1);
        Ok(None)
    }));
    assert_eq!(asked.get(), 1);
    start("a dropped source", Some(&|| Ok(Some(plancache::CachedPlanSourceHandle(0)))));
}
