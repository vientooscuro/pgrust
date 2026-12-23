// Commands a driver sends by one text for good: a connection pool's reset, BEGIN, COMMIT. The parser's answer to such a
// text depends on nothing else, so the process keeps its trees by the text. The reset's one query, SELECT
// pg_advisory_unlock_all(), runs without an analysis, a plan and a snapshot of its own.
use core::cell::Cell;

use mcx::{Mcx, PgVec, SendRoot};
use pgsync::OnceLock;
use types_core::Oid;
use types_error::PgResult;
use types_nodes::node_tree::Node;
use types_nodes::parsenodes::{SetOperation, TransactionStmtKind::*, VariableSetKind::*};
use types_nodes::rawnodes::{DistinctClause, RawStmt};
use types_nodes::NodeTag;
use types_portal::{QueryCompletion, CMDTAG_SELECT};

// A driver has a handful; the rest of the texts are parsed as they come.
const PLACES: usize = 32;
const TEXT_MAX: usize = 256;

const PG_ADVISORY_UNLOCK_ALL: &str = "pg_advisory_unlock_all";
const F_PG_ADVISORY_UNLOCK_ALL: Oid = 2892;
const PROCEDURE_RELATION_ID: Oid = 1255;

struct Parsed {
    text: Box<str>,
    list: &'static [RawStmt<'static>],
    // Holds the list, for the life of the process.
    _root: SendRoot,
}

// SAFETY: the trees are plain nodes in `_root`, written once before the value
// is shared and only read since (`parsed` copies out of them), and the root is
// a parentless SendRoot that no thread frees.
unsafe impl Send for Parsed {}
// SAFETY: as `Send`: shared references only read.
unsafe impl Sync for Parsed {}

static KEPT: [OnceLock<Parsed>; PLACES] = [const { OnceLock::new() }; PLACES];

const OWNER: memledger::Owner = memledger::Owner::Cache(memledger::Holder::Of(memledger::Consumer::CatalogL2));

/// The parse of `text` when it was kept: a copy, as the statements may write to their trees.
pub(crate) fn parsed<'mcx>(mcx: Mcx<'mcx>, text: &str) -> PgResult<Option<PgVec<'mcx, RawStmt<'mcx>>>> {
    let Some(p) = KEPT.iter().map_while(|p| p.get()).find(|p| *p.text == *text) else { return Ok(None) };
    copy_list(mcx, p.list).map(Some)
}

/// Keep the parse of `text` if it is all commands of constant meaning.
pub(crate) fn keep(text: &str, list: &[RawStmt<'_>]) {
    if text.len() > TEXT_MAX || list.is_empty() || KEPT[PLACES - 1].get().is_some() || !list.iter().all(|r| r.stmt.is_some_and(constant)) {
        return;
    }
    // Nothing of the parse follows a setting: no string, no quoted or non-ASCII name.
    if !text.bytes().all(|b| b.is_ascii() && !matches!(b, b'\'' | b'"' | b'\\' | b'$')) {
        return;
    }
    if KEPT.iter().map_while(|p| p.get()).any(|p| *p.text == *text) {
        return;
    }
    let _home = memledger::Home::of(OWNER.acct()).enter();
    let mut root = SendRoot::new_owned_unpooled("ServiceText", OWNER);
    // SAFETY: the list lives in the root's context, which its holder never frees.
    let kept = copy_list(unsafe { core::mem::transmute::<Mcx<'_>, Mcx<'static>>(root.mcx()) }, list);
    let Ok(kept) = kept else { return };
    let mut p = Parsed { text: text.into(), list: kept.leak(), _root: root };
    for place in &KEPT {
        match place.set(p) {
            Ok(()) => return,
            Err(back) => p = back,
        }
    }
}

fn copy_list<'d>(mcx: Mcx<'d>, list: &[RawStmt<'_>]) -> PgResult<PgVec<'d, RawStmt<'d>>> {
    let mut out = PgVec::new_in(mcx);
    out.try_reserve_exact(list.len()).map_err(|_| mcx.oom(list.len()))?;
    for r in list {
        let stmt = r.stmt.map(|s| copyfuncs::copy_object(mcx, s)).transpose()?;
        out.push(RawStmt { stmt, stmt_location: r.stmt_location, stmt_len: r.stmt_len });
    }
    Ok(out)
}

fn constant(stmt: Node<'_>) -> bool {
    match stmt.node_tag() {
        NodeTag::T_DiscardStmt => true,
        NodeTag::T_ClosePortalStmt => stmt.as_close_portal_stmt().is_some_and(|c| c.portalname.is_none()),
        NodeTag::T_UnlistenStmt => stmt.as_unlisten_stmt().is_some_and(|u| u.conditionname.is_none()),
        NodeTag::T_VariableSetStmt => stmt
            .as_variable_set_stmt()
            .is_some_and(|v| v.args.is_nil() && matches!(v.kind, VAR_SET_DEFAULT | VAR_RESET | VAR_RESET_ALL)),
        NodeTag::T_TransactionStmt => stmt
            .as_transaction_stmt()
            .is_some_and(|t| matches!(t.kind, TRANS_STMT_BEGIN | TRANS_STMT_START | TRANS_STMT_COMMIT | TRANS_STMT_ROLLBACK)),
        NodeTag::T_SelectStmt => unlocks_all(stmt),
        _ => false,
    }
}

// SELECT pg_advisory_unlock_all(), with or without pg_catalog, and nothing else.
fn unlocks_all(stmt: Node<'_>) -> bool {
    let Some(s) = stmt.as_select_stmt() else { return false };
    let plain = matches!(s.distinctClause, DistinctClause::None)
        && s.intoClause.is_none()
        && s.targetList.len() == 1
        && s.fromClause.is_nil()
        && s.whereClause.is_none()
        && s.groupClause.is_nil()
        && s.havingClause.is_none()
        && s.windowClause.is_nil()
        && s.valuesLists.is_nil()
        && s.sortClause.is_nil()
        && s.limitOffset.is_none()
        && s.limitCount.is_none()
        && s.lockingClause.is_nil()
        && s.withClause.is_none()
        && s.op == SetOperation::SETOP_NONE;
    let Some(t) = plain.then(|| s.targetList.nth(0)).and_then(|t| t.as_res_target()) else { return false };
    let Some(f) = t.val.filter(|_| t.name.is_none() && t.indirection.is_nil()).and_then(|v| v.as_func_call()) else {
        return false;
    };
    let named = |i: usize, name: &str| f.funcname.nth(i).as_string().is_some_and(|s| s.sval == name);
    let name = match f.funcname.len() {
        1 => named(0, PG_ADVISORY_UNLOCK_ALL),
        2 => named(0, "pg_catalog") && named(1, PG_ADVISORY_UNLOCK_ALL),
        _ => false,
    };
    name && f.args.is_nil() && f.agg_order.is_nil() && f.agg_filter.is_none() && f.over.is_none()
        && !f.agg_within_group && !f.agg_star && !f.agg_distinct && !f.func_variadic
}

thread_local! {
    // The views, the role and the search path under which the name was found
    // to be the built-in function's and the role to have EXECUTE on it.
    static CLEARED: Cell<Option<(u64, Oid, u64)>> = const { Cell::new(None) };
}

// RowDescription of one column, void, by the function's name; its row, void's empty text.
const ROW_DESCRIPTION: &[u8] = b"\x00\x01pg_advisory_unlock_all\x00\x00\x00\x00\x00\x00\x00\x00\x00\x08\xe6\x00\x04\xff\xff\xff\xff\x00\x00";
const DATA_ROW: &[u8] = b"\x00\x01\x00\x00\x00\x00";

/// `stmt` run here when it is the reset's query, its rows sent. None: it takes the ordinary way, as anything that would
/// tell the two apart asks for: a snapshot the transaction keeps (`explicit`: a block the client opened), another
/// function under the name, no EXECUTE on this one, a hook or a setting that reports queries or plans.
pub(crate) fn run_unlock_all(mcx: Mcx<'_>, stmt: Node<'_>, explicit: bool) -> PgResult<Option<QueryCompletion>> {
    use guc_tables::backing as g;
    if stmt.node_tag() != NodeTag::T_SelectStmt || !unlocks_all(stmt)
        || (explicit && xact::IsolationUsesXactSnapshot())
        || execmain_seams::tap_executor_hooks_active::call_if_or(false, |f| f())
        || queryjumble::IsQueryIdEnabled()
        || g::Debug_print_parse() || g::Debug_print_rewritten() || g::Debug_print_plan()
        || g::log_parser_stats() || g::log_planner_stats() || g::log_executor_stats()
        || !cleared(mcx)?
    {
        return Ok(None);
    }
    // The query's own unnamed portal would take the place of one the extended protocol left.
    if let Some(left) = portalmem::GetPortalByName(Some("")) {
        portalmem::PortalDrop(&left, false)?;
    }
    lock::LockReleaseSession(types_storage::lock::USER_LOCKMETHOD.into())?;
    pqcomm_seams::pq_putmessage::call(b'T', ROW_DESCRIPTION)?;
    pqcomm_seams::pq_putmessage::call(b'D', DATA_ROW)?;
    Ok(Some(QueryCompletion { commandTag: CMDTAG_SELECT, nprocessed: 1 }))
}

fn cleared(mcx: Mcx<'_>) -> PgResult<bool> {
    let user = miscinit::GetUserId();
    let path = catalog_namespace::ActiveSearchPathGeneration()?;
    let now = |moves| Some((moves, user, path));
    if CLEARED.get() == now(l2cache::view_moves()) {
        return Ok(true);
    }
    // Every function a call without arguments could mean, a schema-qualified name's too.
    let found = catalog_namespace::FuncnameGetCandidates(mcx, &[PG_ADVISORY_UNLOCK_ALL], 0, &[], true, true)?;
    let ours = matches!(&found[..], [f] if f.oid == F_PG_ADVISORY_UNLOCK_ALL)
        && aclchk_seams::object_aclcheck::call(
            PROCEDURE_RELATION_ID,
            F_PG_ADVISORY_UNLOCK_ALL,
            user,
            types_nodes::parsenodes::ACL_EXECUTE,
        )? == 0;
    if ours {
        CLEARED.set(now(l2cache::view_moves()));
    }
    Ok(ours)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The description says what the function's row is: void (2278), four bytes by catalog, no type modifier, text.
    #[test]
    fn the_answer_is_one_void_column() {
        let name = PG_ADVISORY_UNLOCK_ALL.len();
        assert_eq!(&ROW_DESCRIPTION[2..2 + name], PG_ADVISORY_UNLOCK_ALL.as_bytes());
        let rest = &ROW_DESCRIPTION[2 + name + 1..];
        assert_eq!(rest.len(), 18);
        assert_eq!(rest[..6], [0; 6], "no table, no column");
        assert_eq!(u32::from_be_bytes(rest[6..10].try_into().unwrap()), 2278);
        assert_eq!((i16::from_be_bytes([rest[10], rest[11]]), i32::from_be_bytes(rest[12..16].try_into().unwrap())), (4, -1));
        assert_eq!((rest[16], rest[17]), (0, 0));
        assert_eq!(DATA_ROW, [0, 1, 0, 0, 0, 0], "one value of no bytes");
    }

    // The parser itself: this crate's fixtures would share their process-wide store with the session tests.
    fn raw<'m>(mcx: Mcx<'m>, text: &str) -> Vec<RawStmt<'m>> {
        let list = gram_core::raw_parser(mcx, text, parser_seams::RawParseMode::RAW_PARSE_DEFAULT).unwrap();
        let stmts = list.iter().map(|n| n.as_raw_stmt().unwrap());
        stmts.map(|r| RawStmt { stmt: r.stmt, stmt_location: r.stmt_location, stmt_len: r.stmt_len }).collect()
    }

    /// A kept parse is the parser's, statement for statement; a text with anything a session or a user decides (a value,
    /// a quoted name, another query) is never kept.
    #[test]
    fn a_kept_parse_is_the_parsers_and_only_constant_commands_are_kept() {
        let ctx = mcx::MemoryContext::new("service text test");
        let mcx = ctx.mcx();
        let reset = "SET SESSION AUTHORIZATION DEFAULT;RESET ALL;CLOSE ALL;UNLISTEN *;SELECT pg_advisory_unlock_all();\
                     DISCARD SEQUENCES;DISCARD TEMP";
        for text in [reset, "DISCARD ALL", "BEGIN ISOLATION LEVEL SERIALIZABLE", "COMMIT", "select pg_catalog.pg_advisory_unlock_all()"] {
            assert!(parsed(mcx, text).unwrap().is_none(), "{text}: nothing kept yet");
            let list = raw(mcx, text);
            for _ in 0..2 {
                keep(text, &list);
                let kept = parsed(mcx, text).unwrap().unwrap_or_else(|| panic!("{text}: not kept"));
                assert_eq!(kept.len(), list.len());
                for (k, p) in kept.iter().zip(list.iter()) {
                    let (a, b) = (k.stmt.unwrap(), p.stmt.unwrap());
                    assert_eq!(format!("{a:?}"), format!("{b:?}"), "{text}");
                    assert!(!a.ptr_eq(b), "{text}: a copy of the parser's tree");
                    assert_eq!((k.stmt_location, k.stmt_len), (p.stmt_location, p.stmt_len));
                }
            }
        }
        for text in [
            "SELECT 1", "RESET ALL;SELECT 1", "SELECT pg_advisory_unlock_all(), 1", "SELECT pg_advisory_unlock_all() LIMIT 1",
            "SELECT pg_advisory_unlock_all() AS x", "SET work_mem = 1", "SAVEPOINT a", "CLOSE c", "UNLISTEN c", "RESET \"work_mem\"", "",
        ] {
            keep(text, &raw(mcx, text));
            assert!(parsed(mcx, text).unwrap().is_none(), "{text}");
        }
    }
}
