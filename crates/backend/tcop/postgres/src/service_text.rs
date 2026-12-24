// Commands a driver sends by one text for good: a connection pool's reset, BEGIN, COMMIT. The parser's answer to such a
// text depends on nothing else, so the process keeps its trees by the text. The reset's one query, SELECT
// pg_advisory_unlock_all(), runs without an analysis, a plan and a snapshot of its own.
use core::cell::Cell;

use mcx::{Mcx, PgVec, SendRoot};
use pgsync::atomic::{AtomicBool, Ordering};
use pgsync::RwLock;
use types_core::Oid;
use types_dest::CommandDest;
use types_error::PgResult;
use types_nodes::node_tree::Node;
use types_nodes::parsenodes::{SetOperation, TransactionStmtKind::*, VariableSetKind::*};
use types_nodes::rawnodes::{DistinctClause, RawStmt};
use types_nodes::NodeTag;
use types_portal::{QueryCompletion, CMDTAG_SELECT};

// A driver has a handful. Past them a new text takes the place of one no one sent lately (`Kept::place`).
const PLACES: usize = 32;
const TEXT_MAX: usize = 256;

const PG_ADVISORY_UNLOCK_ALL: &str = "pg_advisory_unlock_all";
const F_PG_ADVISORY_UNLOCK_ALL: Oid = 2892;
const PROCEDURE_RELATION_ID: Oid = 1255;

struct Parsed {
    text: Box<str>,
    // Lives in `root`; read under the lock alone, which hands no reference out (`parsed`).
    list: &'static [RawStmt<'static>],
    // Taken only by the drop.
    root: Option<SendRoot>,
    // Sent since the hand last passed.
    used: AtomicBool,
}

// SAFETY: the trees are plain nodes in `root`, a parentless SendRoot any
// thread may free, written once before the value is shared and only read since.
unsafe impl Send for Parsed {}
// SAFETY: as `Send`: shared references only read.
unsafe impl Sync for Parsed {}

impl Parsed {
    // `list` copied. The root goes with the value however the copy ends.
    fn of(text: &str, list: &[RawStmt<'_>]) -> PgResult<Parsed> {
        let root = SendRoot::new_owned_unpooled_sized("ServiceText", OWNER, 1024);
        let mut p = Parsed { text: text.into(), list: &[], root: Some(root), used: AtomicBool::new(false) };
        let mcx = p.root.as_mut().expect("made above").mcx();
        // SAFETY: what is allocated through the handle is reached through the value alone, whose drop frees the root.
        p.list = copy_list(unsafe { core::mem::transmute::<Mcx<'_>, Mcx<'static>>(mcx) }, list)?.leak();
        Ok(p)
    }
}

impl Drop for Parsed {
    fn drop(&mut self) {
        if let Some(root) = self.root.take() {
            // SAFETY: the list was reached through this value alone.
            unsafe { root.free_arena() };
        }
    }
}

struct Kept {
    texts: Vec<Parsed>,
    hand: usize,
}

static KEPT: RwLock<Kept> = RwLock::new(Kept { texts: Vec::new(), hand: 0 });

impl Kept {
    fn of(&self, text: &str) -> Option<&Parsed> {
        self.texts.iter().find(|p| *p.text == *text)
    }

    // The text the newcomer takes the place of: the next one not sent since the hand was there before.
    fn place(&mut self) -> usize {
        // a turn of the hand clears them all: the first is free by then
        for _ in 0..=self.texts.len() {
            let i = self.hand;
            self.hand = (i + 1) % self.texts.len();
            if !self.texts[i].used.swap(false, Ordering::Relaxed) {
                return i;
            }
        }
        self.hand
    }
}

const OWNER: memledger::Owner = memledger::Owner::Cache(memledger::Holder::Of(memledger::Consumer::CatalogL2));

/// The parse of `text` when it was kept: a copy, as the statements may write to their trees.
pub(crate) fn parsed<'mcx>(mcx: Mcx<'mcx>, text: &str) -> PgResult<Option<PgVec<'mcx, RawStmt<'mcx>>>> {
    let kept = KEPT.read().unwrap_or_else(|e| e.into_inner());
    let Some(p) = kept.of(text) else { return Ok(None) };
    if !p.used.load(Ordering::Relaxed) {
        p.used.store(true, Ordering::Relaxed);
    }
    copy_list(mcx, p.list).map(Some)
}

/// Keep the parse of `text` if it is all commands of constant meaning.
pub(crate) fn keep(text: &str, list: &[RawStmt<'_>]) {
    if text.len() > TEXT_MAX || list.is_empty() || !list.iter().all(|r| r.stmt.is_some_and(constant)) {
        return;
    }
    // Nothing of the parse follows a setting: no string, no quoted or non-ASCII name. Nor has the parser a word to say each
    // time: a name past its length is cut with a NOTICE.
    let long = |w: &str| w.len() >= types_core::fmgr::NAMEDATALEN as usize;
    if text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(long) {
        return;
    }
    if !text.bytes().all(|b| b.is_ascii() && !matches!(b, b'\'' | b'"' | b'\\' | b'$')) {
        return;
    }
    if KEPT.read().unwrap_or_else(|e| e.into_inner()).of(text).is_some() {
        return;
    }
    // What the texts take is made and freed on their account, whichever session does it: declared first, it ends last.
    let _home = memledger::Home::of(OWNER.acct()).enter();
    let Ok(p) = Parsed::of(text, list) else { return };
    let mut kept = KEPT.write().unwrap_or_else(|e| e.into_inner());
    // Another session was quicker: `p` goes, once the lock is let go.
    let gone = if kept.of(text).is_some() {
        Some(p)
    } else if kept.texts.len() < PLACES {
        kept.texts.push(p);
        None
    } else {
        let i = kept.place();
        Some(core::mem::replace(&mut kept.texts[i], p))
    };
    drop(kept);
    drop(gone);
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

// SELECT pg_advisory_unlock_all() and nothing else. With a schema named it takes the ordinary way: that asks for USAGE.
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
    f.funcname.len() == 1 && f.funcname.nth(0).as_string().is_some_and(|s| s.sval == PG_ADVISORY_UNLOCK_ALL)
        && f.args.is_nil() && f.agg_order.is_nil() && f.agg_filter.is_none() && f.over.is_none()
        && !f.agg_within_group && !f.agg_star && !f.agg_distinct && !f.func_variadic
}

thread_local! {
    // The invalidations taken in (the views' moves, the messages), the role and the search path under which the name
    // was found to be the built-in function's and the role to have EXECUTE on it.
    static CLEARED: Cell<Option<(u64, u64, Oid, u64)>> = const { Cell::new(None) };
}

// RowDescription of one column, void, by the function's name; its row, void's empty text.
const ROW_DESCRIPTION: &[u8] = b"\x00\x01pg_advisory_unlock_all\x00\x00\x00\x00\x00\x00\x00\x00\x00\x08\xe6\x00\x04\xff\xff\xff\xff\x00\x00";
const DATA_ROW: &[u8] = b"\x00\x01\x00\x00\x00\x00";

/// `stmt` run here when it is the reset's query, its rows sent. None: it takes the ordinary way, as anything that would
/// tell the two apart asks for: a client that reads no wire (--single), the transaction's first snapshot, another
/// function under the name, no EXECUTE on this one, a hook or a setting that reports queries or plans.
/// `block`: in a block the client opened. `later`: the statements the message runs after it.
pub(crate) fn run_unlock_all(mcx: Mcx<'_>, stmt: Node<'_>, block: bool, later: &[RawStmt<'_>], dest: CommandDest) -> PgResult<Option<QueryCompletion>> {
    use guc_tables::backing as g;
    // A query takes its transaction's first snapshot: what the transaction sees from then on, and no isolation level after
    // it (25001). Only a reset's DISCARDs, or the end of the message, ask nothing of it.
    let snapshot_shows = || {
        !snapmgr::FirstSnapshotSet()
            && (block || !later.iter().all(|r| r.stmt.is_some_and(|s| s.node_tag() == NodeTag::T_DiscardStmt)))
    };
    if stmt.node_tag() != NodeTag::T_SelectStmt || !unlocks_all(stmt)
        || dest != CommandDest::Remote
        || snapshot_shows()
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
    cleared_under(
        || (l2cache::view_moves(), sinval::SharedInvalidMessageCounter(), user, path),
        || {
            // Every function a call without arguments could mean.
            let found = catalog_namespace::FuncnameGetCandidates(mcx, &[PG_ADVISORY_UNLOCK_ALL], 0, &[], true, true)?;
            Ok(matches!(&found[..], [f] if f.oid == F_PG_ADVISORY_UNLOCK_ALL)
                && aclchk_seams::object_aclcheck::call(
                    PROCEDURE_RELATION_ID,
                    F_PG_ADVISORY_UNLOCK_ALL,
                    user,
                    types_nodes::parsenodes::ACL_EXECUTE,
                )? == 0)
        },
    )
}

// The key is taken before the look: what an invalidation changes while it goes on is asked again at the next call.
fn cleared_under(key: impl FnOnce() -> (u64, u64, Oid, u64), look: impl FnOnce() -> PgResult<bool>) -> PgResult<bool> {
    let now = Some(key());
    if CLEARED.get() == now {
        return Ok(true);
    }
    let ours = look()?;
    if ours {
        CLEARED.set(now);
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

    /// postgres --single prints its rows, it reads no wire: the query takes the ordinary way there, asked before anything
    /// of a session (this test has none).
    #[test]
    fn a_client_without_a_wire_gets_no_wire_answer() {
        let ctx = mcx::MemoryContext::new("service text dest");
        let list = raw(ctx.mcx(), "SELECT pg_advisory_unlock_all()");
        for dest in [CommandDest::Debug, CommandDest::None] {
            assert!(run_unlock_all(ctx.mcx(), list[0].stmt.unwrap(), false, &[], dest).unwrap().is_none());
        }
    }

    /// An invalidation taken in while the rights are read may have changed them after they were read: the finding does not
    /// answer the next call. Nor does a refusal, or a finding under another key.
    #[test]
    fn a_finding_answers_only_under_the_key_it_was_begun_with() {
        let (moves, looks) = (Cell::new(1), Cell::new(0));
        let ask = |found: bool, moved_meanwhile: bool| {
            let look = || {
                looks.set(looks.get() + 1);
                moves.set(moves.get() + u64::from(moved_meanwhile));
                Ok(found)
            };
            (cleared_under(|| (moves.get(), 0, 10, 0), look).unwrap(), looks.replace(0))
        };
        CLEARED.set(None);
        assert_eq!(ask(true, true), (true, 1));
        assert_eq!(ask(false, false), (false, 1), "the rights went meanwhile");
        assert_eq!(ask(true, false), (true, 1), "a refusal is not kept");
        assert_eq!(ask(false, false), (true, 0), "nothing came since");
        moves.set(9);
        assert_eq!(ask(false, false), (false, 1), "an invalidation came");
        CLEARED.set(None);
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
        for text in [reset, "DISCARD ALL", "BEGIN ISOLATION LEVEL SERIALIZABLE", "COMMIT", "select pg_advisory_unlock_all()"] {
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
            "SELECT pg_advisory_unlock_all() AS x", "SELECT pg_catalog.pg_advisory_unlock_all()", "SET work_mem = 1", "SAVEPOINT a", "CLOSE c", "UNLISTEN c", "RESET \"work_mem\"", "", &*format!("RESET {}", "a".repeat(64)),
        ] {
            keep(text, &raw(mcx, text));
            assert!(parsed(mcx, text).unwrap().is_none(), "{text}");
        }
        texts_make_room(mcx);
    }

    // A part of the test above: the texts are the process's.
    fn texts_make_room(mcx: Mcx<'_>) {
        // One in use stays while others come once and go.
        for n in 0..3 * PLACES {
            assert!(parsed(mcx, "COMMIT").unwrap().is_some(), "after {n} others");
            let text = format!("RESET ALL{}", " ".repeat(n + 1));
            keep(&text, &raw(mcx, &text));
            assert!(KEPT.read().unwrap().of(&text).is_some(), "{n}: not kept");
        }
        assert_eq!(KEPT.read().unwrap().texts.len(), PLACES);

        // A thousand texts in turn, while another session sends one they push out: it reads the parser's tree or none, and
        // what the texts take stays what PLACES of them take.
        static DONE: AtomicBool = AtomicBool::new(false);
        let victim = "RESET victim;CLOSE ALL";
        let turns = |rounds: usize| {
            let ctx = mcx::MemoryContext::new("service text turns");
            let texts: Vec<String> = (0..1000).map(|n| format!("RESET a{n};UNLISTEN *")).collect();
            let lists: Vec<_> = texts.iter().map(|t| raw(ctx.mcx(), t)).collect();
            let before = NET.get();
            for _ in 0..rounds {
                texts.iter().zip(&lists).for_each(|(t, l)| keep(t, l));
            }
            NET.get() - before
        };
        let other = std::thread::spawn(move || {
            let ctx = mcx::MemoryContext::new("service text reader");
            let list = raw(ctx.mcx(), victim);
            let want = format!("{:?}", list.iter().map(|r| r.stmt).collect::<Vec<_>>());
            let (mut net, mut read, mut lost) = (0, 0, 0);
            while !DONE.load(Ordering::Relaxed) || read == 0 || lost == 0 {
                let scratch = mcx::MemoryContext::new("service text read");
                let kept = parsed(scratch.mcx(), victim).unwrap();
                match kept {
                    Some(got) => {
                        read += 1;
                        assert_eq!(format!("{:?}", got.iter().map(|r| r.stmt).collect::<Vec<_>>()), want);
                    }
                    None => {
                        lost += 1;
                        let before = NET.get();
                        keep(victim, &list);
                        net += NET.get() - before;
                    }
                }
            }
            net
        });
        let mut net = turns(5);
        DONE.store(true, Ordering::Relaxed);
        while !other.is_finished() {
            net += turns(1);
        }
        net += other.join().unwrap();
        // the places held smaller texts before: they grow once, not with every text
        assert!(net < (PLACES * 8192) as isize, "{net} bytes more after thousands of texts");
    }

    /// A parse taken in gives back every byte when it goes, and one whose copy fails half-way leaves none.
    #[test]
    fn a_kept_parse_gives_its_root_back() {
        let ctx = mcx::MemoryContext::new("service text root");
        let list = raw(ctx.mcx(), &"CLOSE ALL;".repeat(400));
        // what a root takes to be made at all
        BLOCKS.set(1000);
        drop(Parsed::of("a text", &[]).unwrap());
        let bare = 1000 - BLOCKS.replace(u32::MAX);
        let mut failed = 0;
        for blocks in bare.. {
            let before = NET.get();
            BLOCKS.set(blocks);
            let p = Parsed::of("a text", &list);
            BLOCKS.set(u32::MAX);
            let done = p.is_ok();
            if done {
                assert!(NET.get() - before > 400 * core::mem::size_of::<RawStmt<'_>>() as isize, "the counter sees the root's blocks");
            }
            drop(p);
            assert_eq!(NET.get(), before, "{blocks} blocks");
            if done {
                break;
            }
            failed += 1;
        }
        assert!(failed >= 2, "the copy failed before its vector and in its trees");
    }

    thread_local! {
        // This thread's bytes from the global allocator, less those it gave back.
        static NET: Cell<isize> = const { Cell::new(0) };
        // How many blocks as large as a context's this thread still gets.
        static BLOCKS: Cell<u32> = const { Cell::new(u32::MAX) };
    }

    struct Counting;

    // SAFETY: the system's allocator, counted.
    unsafe impl std::alloc::GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
            if l.size() >= 1024 {
                match BLOCKS.try_with(Cell::get) {
                    Ok(0) => return core::ptr::null_mut(),
                    Ok(n) if n != u32::MAX => BLOCKS.set(n - 1),
                    _ => {}
                }
            }
            let _ = NET.try_with(|n| n.set(n.get() + l.size() as isize));
            // SAFETY: the caller's contract.
            unsafe { std::alloc::System.alloc(l) }
        }

        unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
            let _ = NET.try_with(|n| n.set(n.get() - l.size() as isize));
            // SAFETY: the caller's contract.
            unsafe { std::alloc::System.dealloc(p, l) }
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;
}
