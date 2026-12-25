//! Tier 0 (H16 (d), main 09-24): the knobs of the interpreted first execution. The backend reads both at each code-cache
//! miss (`gravity_backend::TIER0_GUC` / `TIER0_ENV`, no per-statement read) against the rows the statement reads (`rows_read`,
//! handed over around the admission); the driver's per-execution gate is `Entry::start`'s.

use mcx::Mcx;
use types_nodes::{Node, PlannedStmt};
use types_storage::lock::NoLock;

use super::{Kind, Knob};

pub static KNOBS: &[Knob] = &[
    Knob {
        name: "pgrust.gravity_tier0_rows",
        kind: Kind::Custom,
        default: "derived (the cost home's break-even for the program's IR: gravity_program::cost::compile)",
        doc: "a code-cache miss whose pipelines are serial and each predict at most this many rows interprets its first execution and serial repeats within the cap while its asynchronous compile is pending; 0 = off (every miss compiles at once, as before); unset = the rows whose interpretation costs half the compile of the program's IR (a projection's lines counted on the rows its plan node emits)",
    },
    Knob { name: "PGRUST_GRAVITY_TIER0", kind: Kind::Env, default: "unset", doc: "force: every miss the interpreter can take is tier 0 whatever its rows (the agreement run); off: tier 0 off whatever the option says; fail: force, and every promotion's compile fails (fault injection: the code stays interpreted) (read once)" },
    Knob { name: "PGRUST_GRAVITY_TIER0_HOLD_MS", kind: Kind::Env, default: "unset (no hold)", doc: "fault injection (D3811): the compile pool's compile of a module a tier-0 miss hands it holds the module's key this many ms (at most 60000, the cost home's TIER0_HOLD_MAX_MS) before it compiles, so the program's next execution waits for it as for a long compile; server start only (read once)" },
    Knob { name: "PGRUST_GRAVITY_CODE_DISK", kind: Kind::Env, default: "2048 (MiB)", doc: "the persistent code cache (gravity_backend disk.rs): every compiled module's relocatable image filed under the data directory's pg_gravity_code, mapped instead of compiled by a later process of the same binary; off = none; a number = its budget in MiB (read once)" },
    Knob { name: "PGRUST_GRAVITY_COMPILE_THREADS", kind: Kind::Env, default: "a quarter of the machine's threads, 1 to 4", doc: "the width of tier 0's compile pool (gravity_backend promote.rs) (read once)" },
    Knob { name: "PGRUST_GRAVITY_LEAN_ROWS", kind: Kind::Env, default: "unset (off)", doc: "bounded: a pipeline whose rows the graph bounds at 256 (a constant LIMIT, a constant source) is lowered with its row loop's general body alone (lowerv4 frame.rs LEAN_MASK; the mask is in the program's key); on: also one the plan only prices that low; all: every pipeline (a measurement lever) (read once)" },
    Knob { name: "PGRUST_GRAVITY_PROJECT_ISLAND", kind: Kind::Env, default: "unset (off)", doc: "on: a target entry of a projection that provably runs on at most 256 rows a run (gravity_lower inputs/project_island.rs) is evaluated by one call of the expression interpreter instead of inline IR; the decision is in the program's key (read once)" },
    Knob { name: "PGRUST_GRAVITY_CONST_REUSE", kind: Kind::Env, default: "unset (on)", doc: "off: the IR builder defines every constant anew instead of reusing a block's (a measurement lever; read once)" },
    Knob { name: "PGRUST_GRAVITY_TIERLOG", kind: Kind::Env, default: "unset", doc: "one stderr line per backend admission, tier settle and first pipeline call with the tier's inputs and choice (a measurement lever; read once)" },
];

/// The rows a statement reads, tier 0's gate (`gravity_backend::with_row_estimate`, main 09-24): over every plan node (the
/// subplans' included) the most rows it is planned to emit, and for a scan with a residual filter the most it can read, its
/// relation's tuples now (`Walk::scan_rows`; `plan_rows` counts after the filter: an index range reading 300k rows to keep
/// 10 plans 10), except an
/// index probe the facts home bounds (`rows::probe_rows`: a full-key unique point lookup reads one row at most, the filter
/// keeps what `plan_rows` says). A relation that does not open reads `u64::MAX` (compiled at once).
///
/// D3867: a heap relation no ANALYZE has counted (never analyzed, or analyzed empty and grown since) reads its line
/// pointers while it holds at most `UNCOUNTED_BLOCKS` blocks (`heap_source::small_line_pointers`), and `u64::MAX` past
/// that. Its count is a bound, not an estimate (every tuple a scan returns has a line pointer), so it also holds the planned
/// rows of the nodes above it (`Walk::rows`): a scan (and its bitmap) to its relation's count, a join to its sides' bounds
/// (`join_rows`), an Append to its children's sum, a node that never emits more rows than it takes in to its input's bound
/// (`passes_rows`). PostgreSQL plans such a relation at
/// 10 blocks of tuples at least (`table_block_relation_estimate_size`), so an ORM's freshly made tables (the Rails and Django
/// suites never ANALYZE theirs) planned thousands of rows each and every new statement over them compiled at once: 1-5 ms of
/// compile on the statement's path, where interpreting its first execution over a few rows costs microseconds.
///
/// Answers (the rows read, the most any plan node may emit: `u64::MAX` unless every node is bounded), the second the
/// driver's gate holds each pipeline's prediction to (`gravity_backend::with_row_estimate`).
pub(crate) fn rows_read(pstmt: &PlannedStmt<'_>, mcx: Mcx<'_>) -> (u64, u64) {
    if gravity_decompose::ops::empty_page(pstmt) {
        return (0, 0);
    }
    let w = Walk { pstmt, mcx };
    if let Some(rows) = w.lookup_page() {
        return (rows, rows);
    }
    let top = w.rows(pstmt.planTree, u64::MAX);
    pstmt.subplans.iter().map(|s| w.rows(s, u64::MAX)).fold((top.most, top.all), |(m, a), r| (m.max(r.most), a.max(r.all)))
}

/// D4005: each tagged plan node's lines (`gravity_lower::Lowered::tagged`: a projection's entries) with the rows that run
/// them, the node's planned rows (`plan_rows`, per execution of the node), for tier 0's break-even (gravity_backend
/// `mapped_cached_keyed`: a tagged line weighs its node's rows, at most the statement's). A node the statement may run more
/// than once (under a nested loop's or a recursive union's inner side, or in a subplan's tree) answers `u64::MAX`, and one
/// not found answers nothing: their lines weigh the statement's rows, as before.
pub(crate) fn site_rows(pstmt: &PlannedStmt<'_>, tagged: &[(i32, u32)]) -> Vec<(u32, u64)> {
    fn once(n: Node<'_>, again: bool, tagged: &[(i32, u32)], out: &mut Vec<(u32, u64)>) {
        gravity_decompose::walk::stack_check();
        let Some(p) = n.as_plan() else { return };
        if let Some(&(_, lines)) = tagged.iter().find(|t| t.0 == p.plan_node_id) {
            let planned = if p.plan_rows.is_finite() && p.plan_rows >= 0.0 { p.plan_rows.ceil() as u64 } else { u64::MAX };
            out.push((lines, if again { u64::MAX } else { planned })); // alloc: Cold
        }
        let rescans = n.as_nest_loop().is_some() || n.as_recursive_union().is_some();
        if let Some(l) = p.lefttree {
            once(l, again, tagged, out);
        }
        if let Some(r) = p.righttree {
            once(r, again || rescans, tagged, out);
        }
        let lists = [n.as_append().map(|a| &a.appendplans), n.as_merge_append().map(|a| &a.mergeplans)];
        for c in lists.into_iter().flatten().flat_map(|l| l.iter()) {
            once(c, again, tagged, out);
        }
        if let Some(s) = n.as_subquery_scan().and_then(|s| s.subplan) {
            once(s, again, tagged, out);
        }
    }
    let mut out = Vec::with_capacity(tagged.len()); // alloc: Cold
    if tagged.is_empty() {
        return out;
    }
    if let Some(root) = pstmt.planTree {
        once(root, false, tagged, &mut out);
    }
    for r in pstmt.subplans.iter().flatten() {
        once(r, true, tagged, &mut out);
    }
    out
}

/// One plan subtree's rows (`Walk::rows`).
#[derive(Clone, Copy)]
struct Rows {
    /// The most rows a node of the subtree is planned to emit, or reads (a scan with a residual filter).
    most: u64,
    /// A bound on the rows the subtree's root emits (`u64::MAX`: none).
    emits: u64,
    /// The largest of the subtree's nodes' `emits`.
    all: u64,
}

/// D3867: the most blocks an uncounted relation may hold for tier 0's gate to count its line pointers (each block one
/// buffer read, pinned and share-locked, at a lowered admission). Past it the relation reads `u64::MAX`, as before: the
/// count costs a read per block, and 8 blocks hold up to 2,328 heap tuples, past the largest cap the cost home gives (about
/// 1,100 rows, at 810 IR lines).
pub(crate) const UNCOUNTED_BLOCKS: u64 = 8;

const HEAP_TABLE_AM_OID: types_core::Oid = 2;

struct Walk<'a, 'p, 'm> {
    pstmt: &'a PlannedStmt<'p>,
    mcx: Mcx<'m>,
}

impl Walk<'_, '_, '_> {
    // A streaming left lookup emits at least one row per driving
    // row. Bound the first execution by the requested prefix and
    // the largest single lookup, not the full driving relation.
    // A sort, a filter or a join capable of skipping an outer row
    // needs the ordinary full-tree estimate instead.
    fn lookup_page(&self) -> Option<u64> {
        use gravity_decompose::ops::{limit_bounds, page_rows};
        use types_nodes::{jointype::JoinType, nodes_enums::LimitOption};
        if !self.pstmt.subplans.is_nil() || !self.pstmt.rowMarks.is_nil()
            || self.pstmt.commandType != types_nodes::CmdType::CMD_SELECT
        {
            return None;
        }
        let limit = self.pstmt.planTree?.as_limit()?;
        let (count, offset) = limit_bounds(limit);
        let mut rows = page_rows(count, offset, limit.limitOption != LimitOption::LIMIT_OPTION_COUNT)?;
        let mut n = limit.plan.lefttree?;
        let facts = gravity_hosts::facts::RelcacheFacts::new(self.mcx);
        loop {
            let p = n.as_plan()?;
            if !p.qual.is_nil() {
                return None;
            }
            if let Some(join) = n.as_nest_loop() {
                if join.join.jointype != JoinType::JOIN_LEFT {
                    return None;
                }
                let mut inner = p.righttree?;
                while inner.as_memoize().is_some() || inner.as_material().is_some() {
                    inner = inner.as_plan()?.lefttree?;
                }
                let read = if let Some(scan) = inner.as_seq_scan() {
                    // An analyzed row estimate is not a bound. Count the
                    // line pointers only on a one-block heap dimension.
                    let i = (scan.scan.scanrelid as usize).checked_sub(1)?;
                    let relid = self.pstmt.rtable.nth(i).as_range_tbl_entry()?.relid;
                    let r = table::table_open(self.mcx, relid, NoLock).ok()?;
                    let small = r.rd_rel.relam == HEAP_TABLE_AM_OID && r.rd_rel.relpages <= 1;
                    let _ = r.close(NoLock);
                    if !small {
                        return None;
                    }
                    gravity_hosts::ops::scan::heap_source::small_line_pointers(self.mcx, relid, 1).ok()??
                } else if inner.as_index_scan().is_some() || inner.as_index_only_scan().is_some() {
                    gravity_decompose::catalog::rows::probe_rows(&facts, inner)?
                } else {
                    return None;
                };
                rows = rows.max(read);
                n = p.lefttree?;
            } else if n.as_result().is_some_and(|r| r.resconstantqual.is_none()) {
                n = p.lefttree?;
            } else if let Some(scan) = n.as_subquery_scan() {
                n = scan.subplan?;
            } else if n.as_seq_scan().is_some()
                || n.as_index_scan().is_some_and(|s| s.indexqual.is_nil())
                || n.as_index_only_scan().is_some_and(|s| s.indexqual.is_nil())
            {
                return Some(rows);
            } else {
                return None;
            }
        }
    }

    /// The rows of the tree under `root` (`Rows`). A node's planned rows are held to its bound (D3867); with no uncounted
    /// relation under it every bound is `u64::MAX` and `most` is the planned rows alone, as before. `tids`: the bound on
    /// the TIDs a bitmap subtree yields, its heap scan's (an index entry names one heap tuple's line pointer).
    fn rows(&self, root: Option<Node<'_>>, tids: u64) -> Rows {
        stack_depth_core::check_stack_depth_or_panic();
        let Some(n) = root else { return Rows { most: 0, emits: 0, all: 0 } };
        let Some(p) = n.as_plan() else { return Rows { most: 0, emits: u64::MAX, all: u64::MAX } };
        if unbounded_srf(n) {
            return Rows { most: u64::MAX, emits: u64::MAX, all: u64::MAX };
        }
        let planned = if p.plan_rows.is_finite() && p.plan_rows > 0.0 { p.plan_rows as u64 } else { 0 };
        let scan = scan_of(n).map(|s| self.scan_rows(s.scanrelid));
        let bitmap = n.as_bitmap_index_scan().is_some() || n.as_bitmap_and().is_some() || n.as_bitmap_or().is_some();
        let under = match (scan, bitmap) {
            (Some((_, b)), _) => b,
            (None, true) => tids,
            (None, false) => u64::MAX,
        };
        let (l, r) = (self.rows(p.lefttree, under), self.rows(p.righttree, under));
        let (mut most, mut all) = (l.most.max(r.most), l.all.max(r.all));
        let mut emits = match (scan, join_of(n)) {
            (Some((_, b)), _) => b,
            (None, _) if bitmap => tids,
            (None, Some(j)) => join_rows(j, l.emits, r.emits),
            (None, None) if p.lefttree.is_some() && p.righttree.is_none() && passes_rows(n) => l.emits.max(1),
            // a Result over no input: one row (none when its constant qual fails)
            (None, None) if p.lefttree.is_none() && p.righttree.is_none() && n.as_result().is_some() => 1,
            (None, None) => u64::MAX,
        };
        let mut kids = |c: Rows| {
            most = most.max(c.most);
            all = all.max(c.all);
            c.emits
        };
        if let Some(list) = n.as_append().map(|a| &a.appendplans).or_else(|| n.as_merge_append().map(|a| &a.mergeplans)) {
            emits = list.iter().fold(0u64, |e, c| e.saturating_add(kids(self.rows(Some(c), u64::MAX))));
        }
        if let Some(list) = n.as_bitmap_and().map(|a| &a.bitmapplans).or_else(|| n.as_bitmap_or().map(|o| &o.bitmapplans)) {
            for c in list.iter() {
                kids(self.rows(Some(c), tids));
            }
        }
        if let Some(s) = n.as_subquery_scan() {
            emits = kids(self.rows(s.subplan, u64::MAX));
        }
        most = most.max(planned.min(emits));
        if let (Some((tuples, _)), false) = (scan, p.qual.is_nil()) {
            let facts = gravity_hosts::facts::RelcacheFacts::new(self.mcx);
            let probe = gravity_decompose::catalog::rows::probe_rows(&facts, n);
            if gravity_driver::env::set("PGRUST_GRAVITY_TIERLOG") {
                let kind = if n.as_seq_scan().is_some() { "seq" }
                    else if let Some(s) = n.as_index_scan() { if s.indexqual.is_nil() { "index_noqual" } else { "index_qual" } }
                    else if let Some(s) = n.as_index_only_scan() { if s.indexqual.is_nil() { "ionly_noqual" } else { "ionly_qual" } }
                    else if n.as_bitmap_heap_scan().is_some() { "bitmap_heap" }
                    else { "other" };
                eprintln!("TIERLOG scan kind={kind} tuples={} planned={planned} probe={:?} cost={:.1}", tuples as i64, probe, p.total_cost);
            }
            // what the index quals select, where the plan says: a residual filter runs on those rows only, not on the
            // relation's (an index scan's `index_rows`, a bitmap heap scan's bitmap: its child's `plan_rows`)
            let fetched = n.as_index_scan().filter(|s| !s.indexqual.is_nil()).map(|s| s.index_rows)
                .or_else(|| n.as_bitmap_heap_scan().and_then(|_| p.lefttree?.as_plan().map(|c| c.plan_rows)))
                .filter(|r| r.is_finite() && *r >= 1.0)
                .map_or(tuples, |r| (r.ceil() as u64).min(tuples));
            most = most.max(probe.unwrap_or(fetched));
        }
        Rows { most, emits, all: all.max(emits) }
    }

    /// The scanned relation's tuples now, and an upper bound on the rows a scan of it returns (`u64::MAX` = none).
    /// The tuples: `reltuples` while it holds no more blocks than `relpages`, else its catalog density over the blocks it
    /// holds now (one smgr size read), as PostgreSQL's own size estimate scales a relation grown since its last ANALYZE (a
    /// table analyzed at 600 rows and loaded to 300,000 since reads 300,000, not 600). D3867: a heap relation no ANALYZE has
    /// counted (never analyzed, or grown from no pages) reads its line pointers while it holds at most `UNCOUNTED_BLOCKS`
    /// blocks, which is also the bound; `u64::MAX` past that, or when it does not open.
    fn scan_rows(&self, scanrelid: u32) -> (u64, u64) {
        let Some(relid) = (scanrelid as usize).checked_sub(1).filter(|&i| i < self.pstmt.rtable.len()).and_then(|i| self.pstmt.rtable.nth(i).as_range_tbl_entry()).map(|r| r.relid) else { return (u64::MAX, u64::MAX) };
        let Ok(r) = table::table_open(self.mcx, relid, NoLock) else { return (u64::MAX, u64::MAX) };
        // C3 S5 (D3889): size statistics (a TRUNCATE's storage-scoped message moves them, not the entry)
        gravity_deps::note_stats(relid);
        let (t, pages, heap) = (r.rd_rel.reltuples, r.rd_rel.relpages, r.rd_rel.relam == HEAP_TABLE_AM_OID);
        let _ = r.close(NoLock);
        if t.is_finite() && t >= 0.0 {
            let Ok(now) = gravity_hosts::ops::scan::heap_source::nblocks(self.mcx, relid) else { return (u64::MAX, u64::MAX) };
            let grown = grown_tuples(t as f64, pages.max(0) as u64, now);
            if grown != u64::MAX {
                return (grown, u64::MAX);
            }
        }
        if !heap {
            return (u64::MAX, u64::MAX);
        }
        match gravity_hosts::ops::scan::heap_source::small_line_pointers(self.mcx, relid, UNCOUNTED_BLOCKS) {
            Ok(Some(lines)) => (lines, lines),
            _ => (u64::MAX, u64::MAX),
        }
    }
}

/// Cold-start estimate for a streaming page of left lookups. A scan residual
/// can reject an arbitrary number of tuples. Reserve twice its estimated
/// work, then reject the page if even this prefix is no longer small.
fn filtered_prefix(page: u64, planned: f64, tuples: u64) -> Option<u64> {
    if tuples == u64::MAX || !planned.is_finite() || planned <= 0.0 {
        return None;
    }
    let per_row = (tuples as f64 / planned).max(1.0);
    Some((2.0 * page as f64 * per_row).ceil() as u64)
}

/// An ascending merge of a whole primary-key index with a pulled foreign-key
/// index usually visits only rows contributing to the page. A nonvalidated
/// or temporarily deferred FK can still have unmatched keys. Use this
/// strictly for pricing, never as a stop condition or a uniqueness proof.
#[derive(Default)]
struct MergedChildren {
    key: Option<i16>,
    refs: Vec<(u32, u32, i16, u32)>, // alloc: Cold
}

impl MergedChildren {
    /// Trace an inherited key through joins without equating expressions.
    fn key_at(node: Node<'_>, n: i16, varno: i64) -> Option<i16> {
        let target = node.as_plan()?.targetlist.iter().nth(usize::try_from(n).ok()?.checked_sub(1)?)?.as_target_entry()?;
        let v = target.expr.as_var()?;
        (target.resno == n && i64::from(v.varno) == varno && v.varlevelsup == 0
            && v.varattno > 0 && v.vartype == types_core::INT4OID).then_some(v.varattno)
    }

    fn pass(&mut self, node: Node<'_>) -> Option<()> {
        if let Some(n) = self.key {
            self.key = Some(Self::key_at(node, n, i64::from(types_nodes::primnodes::OUTER_VAR))?);
        }
        Some(())
    }

    fn index(node: Node<'_>, facts: &impl gravity_decompose::catalog::Facts, key: i16)
        -> Option<(u32, u32, i16, u32)> {
        let scan = node.as_index_scan()?;
        let table = scan.scan.scanrelid;
        let att = Self::key_at(node, key, i64::from(table))?;
        let index = facts.index(scan.indexid)?;
        if scan.indexorderdir != 1 || !scan.indexqual.is_nil() || !scan.indexorderby.is_nil()
            || !scan.scan.plan.qual.is_nil() || !index.btree || index.partial || index.nkeys != 1
            || index.keys[0] != att || index.desc(0) || index.nulls_first(0)
            || facts.index_family(scan.indexid, 0) != 0 || facts.index_coll(scan.indexid, 0) != Some(0)
        {
            return None;
        }
        Some((table, index.relid, att, facts.default_family(types_core::INT4OID)?))
    }

    fn add(&mut self, node: Node<'_>, facts: &impl gravity_decompose::catalog::Facts) -> Option<()> {
        use types_nodes::primnodes::{INNER_VAR, OUTER_VAR};
        let m = node.as_merge_join()?;
        let p = &m.join.plan;
        if m.join.jointype != types_nodes::jointype::JoinType::JOIN_LEFT
            || !p.qual.is_nil() || !m.join.joinqual.is_nil() || m.mergeclauses.len() != 1
            || m.mergeReversals != [false] || m.mergeNullsFirst != [false] || m.mergeCollations != [0]
        {
            return None;
        }
        let op = m.mergeclauses.nth(0).as_op_expr()?;
        if op.opno != 96 || op.opfuncid != 65 || op.inputcollid != 0 || op.args.len() != 2 {
            return None;
        }
        let (left, right) = (op.args.nth(0).as_var()?, op.args.nth(1).as_var()?);
        if left.varno != OUTER_VAR || right.varno != INNER_VAR
            || [left, right].iter().any(|v| v.varlevelsup != 0 || v.varattno <= 0 || v.vartype != types_core::INT4OID)
            || self.key.is_some_and(|k| k != left.varattno)
        {
            return None;
        }
        let inner = Self::index(p.righttree?, facts, right.varattno)?;
        if m.mergeFamilies != [inner.3] || inner.3 == 0 {
            return None;
        }
        self.refs.push(inner); // alloc: Cold
        self.key = Some(left.varattno);
        Some(())
    }

    fn matches_parent(&self, node: Node<'_>, facts: &impl gravity_decompose::catalog::Facts) -> Option<()> {
        use gravity_decompose::catalog::KeyBind;
        use relcache_seams::relation_get_fkey_list;
        let Some(n) = self.key else { return Some(()) };
        let (_, parent, att, family) = Self::index(node, facts, n)?;
        let index = node.as_index_scan()?.indexid;
        let ext = facts.index_ext(index);
        let bind = KeyBind { col: 0, opno: 96, collid: 0, nullable: false };
        if !ext.known || !ext.primary || !facts.unique_bound(index, &[bind], false)
            || !relation_get_fkey_list::is_installed()
        {
            return None;
        }
        for &(_, child, foreign, opfamily) in &self.refs {
            if opfamily != family || !relation_get_fkey_list::call(child).ok()?.iter().any(|fk| {
                fk.conenforced && fk.nkeys == 1 && fk.conrelid == child && fk.confrelid == parent
                    && fk.conkey[0] == foreign && fk.confkey[0] == att && fk.conpfeqop[0] == 96
            }) {
                return None;
            }
        }
        Some(())
    }

    /// MJ-AHEAD doubles the pull budget from one, then grows by at
    /// most the stored length. Include one lookahead key and its batch.
    fn take(&mut self, id: u32, entry: usize, l: &gravity_lower::Lowered, page: u64) -> Option<u64> {
        use gravity_program::protos::{MERGE_PULLED, ProtoKind};
        let idx = self.refs.iter().position(|r| r.0 == id)?;
        if !l.descs.v4.protos.iter().any(|p| usize::from(p.pipeline) == entry
            && p.kind == ProtoKind::Markable && p.arg & MERGE_PULLED != 0)
        {
            return None;
        }
        self.refs.swap_remove(idx);
        Some(page.saturating_add(1).saturating_mul(2))
    }
}

struct PageDriver {
    children: MergedChildren,
    scan: u32,
    reads: u64,
    ranges: Vec<(u32, u64)>,
}

impl Walk<'_, '_, '_> {
    /// An InitPlan scan may be priced separately only if it has one
    /// linear driver. A join can perform one immediate lookup per row.
    fn init_scan(&self, id: i32) -> Option<u32> {
        use gravity_decompose::catalog::rows::probe_rows;
        use types_nodes::jointype::JoinType::{JOIN_INNER, JOIN_LEFT};
        let facts = gravity_hosts::facts::RelcacheFacts::new(self.mcx);
        let index = usize::try_from(id).ok()?.checked_sub(1)?;
        if index >= self.pstmt.subplans.len() {
            return None;
        }
        let mut node = self.pstmt.subplans.nth(index)?;
        while let Some(nest) = node.as_nest_loop() {
            let p = node.as_plan()?;
            let right = p.righttree?;
            if !matches!(nest.join.jointype, JOIN_INNER | JOIN_LEFT)
                || !nest.join.inner_unique
                || !(right.as_index_scan().is_some() || right.as_index_only_scan().is_some())
                || probe_rows(&facts, right)? != 1
            {
                return None;
            }
            node = p.lefttree?;
        }
        Some(node.as_seq_scan()?.scan.scanrelid)
    }

    /// Only the outer index can skip rows. Every subsequent left join
    /// produces one row per input. This is a cost hint, never a demand cap.
    fn page_driver(&self, mut node: Node<'_>, page: u64, budget: u64) -> Option<PageDriver> {
        use gravity_decompose::catalog::rows::probe_rows;
        use types_nodes::jointype::JoinType;
        let facts = gravity_hosts::facts::RelcacheFacts::new(self.mcx);
        let mut children = MergedChildren::default();
        let mut lookups = 0;
        let mut largest = page;
        let mut ranges = Vec::new(); // alloc: Cold
        loop {
            let p = node.as_plan()?;
            if let Some(join) = node.as_nest_loop() {
                if join.join.jointype != JoinType::JOIN_LEFT || !join.join.inner_unique || !p.qual.is_nil() {
                    return None;
                }
                let mut right = p.righttree?;
                while right.as_memoize().is_some() || right.as_material().is_some() {
                    right = right.as_plan()?.lefttree?;
                }
                let read = if let Some(scan) = right.as_seq_scan() {
                    let count = self.scan_rows(scan.scan.scanrelid).0;
                    ranges.push((scan.scan.scanrelid, count.max(1))); // alloc: Cold
                    count
                } else if right.as_index_scan().is_some() || right.as_index_only_scan().is_some() {
                    probe_rows(&facts, right)?
                } else {
                    return None;
                };
                if read > budget {
                    return None;
                }
                largest = largest.max(read);
                children.pass(node)?;
                lookups += 1;
                node = p.lefttree?;
            } else if node.as_result().is_some_and(|r| r.resconstantqual.is_none()) && p.qual.is_nil() {
                children.pass(node)?;
                node = p.lefttree?;
            } else if node.as_merge_join().is_some_and(|m| m.join.jointype == JoinType::JOIN_LEFT) {
                children.pass(node)?;
                children.add(node, &facts)?;
                node = p.lefttree?;
            } else {
                let scan = node.as_index_scan()?;
                if lookups == 0 && children.key.is_none() {
                    return None;
                }
                children.matches_parent(node, &facts)?;
                let id = scan.scan.scanrelid;
                let read = if !scan.indexqual.is_nil() {
                    probe_rows(&facts, node)?
                } else if !p.qual.is_nil() {
                    filtered_prefix(page, p.plan_rows, self.scan_rows(id).0)?
                } else {
                    page
                };
                ranges.sort_unstable_by_key(|&(id, _)| id);
                return (read <= budget).then_some(PageDriver { scan: id, reads: largest.max(read), ranges, children });
            }
        }
    }
}

/// An independent estimate for whole functions. Never stack these discounts
/// on top of projection tags: a tagged projection lives in one of the functions.
pub(crate) fn page_sites(
    pstmt: &PlannedStmt<'_>,
    mcx: Mcx<'_>,
    graph: &gravity_decompose::PipelineGraph<'_>,
    lowered: &gravity_lower::Lowered,
) -> Option<Vec<(u32, u64)>> {
    use gravity_decompose::{Op, Source, ops::{limit_bounds, page_rows}};
    use types_nodes::{CmdType, nodes_enums::LimitOption};
    if pstmt.commandType != CmdType::CMD_SELECT || pstmt.hasModifyingCTE || !pstmt.rowMarks.is_nil()
        || super::width::forced_width().is_some()
    {
        return None;
    }
    let limit = pstmt.planTree?.as_limit()?;
    let outer = limit.plan.lefttree?;
    if outer.as_nest_loop().is_none() && outer.as_result().is_none() && outer.as_merge_join().is_none() {
        return None;
    }
    let (count, offset) = limit_bounds(limit);
    let page = page_rows(count, offset, limit.limitOption != LimitOption::LIMIT_OPTION_COUNT)?;
    let pipes = &lowered.descs.pipelines;
    let budget = gravity_backend::tier0_cap(&lowered.ir);
    if page > budget || pipes.len() != lowered.funcs.len()
        || pipes.iter().any(|p| p.post || p.predicted_rows.max(p.build_rows) > budget)
    {
        return None;
    }
    let mut priced = vec![false; lowered.ir.funcs.len()]; // alloc: Cold
    for f in lowered.funcs.iter() {
        if core::mem::replace(priced.get_mut(f.index())?, true) {
            return None;
        }
    }
    let walk = Walk { pstmt, mcx };
    let point = || walk.point_sites(outer, graph, lowered, budget)
        .or_else(|| walk.equality_sites(outer, graph, lowered, budget))
        .or_else(|| walk.ordered_probe_sites(outer, graph, lowered, budget));
    if limit.plan.initPlan.len() != pstmt.subplans.len() || !graph.reruns.is_empty() {
        return point();
    }
    let Some(PageDriver { scan: driver, reads, ranges, mut children }) = walk.page_driver(outer, page, budget) else {
        return point();
    };
    let mut charges = Vec::new(); // alloc: Cold
    let mut inits = vec![None; graph.pipelines.len()]; // alloc: Cold
    for init in graph.init_plans.iter() {
        let slot = inits.get_mut(init.pipeline as usize)?;
        if slot.is_some() {
            return None;
        }
        *slot = Some(walk.init_scan(init.plan_id)?);
    }
    let mut main = false;
    for (i, (&entry, p)) in lowered.funcs.iter().zip(pipes.iter()).enumerate() {
        let q = graph.pipelines.get(p.rows_of as usize)?;
        if p.pass_of != u16::MAX || q.union.is_some() {
            return None;
        }
        let rows = match &q.source {
            Source::Index { scanrelid, .. } if u32::from(*scanrelid) == driver
                && matches!(p.ends_in, gravity_program::End::Sink)
                && q.ops.iter().any(|op| matches!(op, Op::Limit { .. })) =>
            {
                if main || i + 1 != pipes.len() {
                    return None;
                }
                main = true;
                reads
            }
            Source::Index { scanrelid, .. } if !children.refs.is_empty() => {
                children.take(u32::from(*scanrelid), i, lowered, page)?.max(p.predicted_rows).max(p.build_rows)
            }
            // Charge the entire physical input of a separate, one-shot
            // init scan, including tuples removed by its residual filter.
            Source::Range { scanrelid, .. } if inits[p.rows_of as usize] == Some(u32::from(*scanrelid)) => {
                walk.scan_rows(u32::from(*scanrelid)).0.max(p.predicted_rows)
            }
            // Auxiliary ranges in the lookup chain: allow a full scan
            // per candidate, even when a materialized inner runs once.
            Source::Range { scanrelid, .. } => {
                let Ok(i) = ranges.binary_search_by_key(&u32::from(*scanrelid), |&(id, _)| id) else { continue };
                ranges[i].1.saturating_mul(reads).max(p.predicted_rows).max(p.build_rows)
            }
            _ => return None,
        };
        let lines = lowered.ir.func(entry).blocks.iter().map(|b| b.insts.len() + 1).sum::<usize>();
        charges.push((u32::try_from(lines).ok()?, rows.max(1))); // alloc: Cold
    }
    (main && children.refs.is_empty()).then_some(charges)
}

impl<'p> Walk<'_, 'p, '_> {
    /// A one-row driving probe with a scalar aggregate on the inner side.
    /// Price the aggregate's residual scan independently. If no frequency
    /// is available, it keeps the full ordinary row estimate.
    fn point_sites(
        &self,
        root: Node<'p>,
        graph: &gravity_decompose::PipelineGraph<'_>,
        lowered: &gravity_lower::Lowered,
        budget: u64,
    ) -> Option<Vec<(u32, u64)>> {
        use gravity_decompose::{Source, catalog::rows::{max_rows, probe_rows}};
        use types_nodes::jointype::JoinType::{JOIN_INNER, JOIN_LEFT};
        if root.as_nest_loop().is_none() {
            return None;
        }
        let facts = gravity_hosts::facts::RelcacheFacts::new(self.mcx);
        let mut scans = Vec::new(); // alloc: Cold
        let mut scalars = 0usize;
        for tree in Some(root).into_iter().chain(self.pstmt.subplans.iter().flatten()) {
            if max_rows(&facts, self.pstmt, tree)? > 1 {
                return None;
            }
            let mut left = tree;
            while let Some(j) = left.as_nest_loop() {
                let plan = left.as_plan()?;
                let right = plan.righttree?;
                if !matches!(j.join.jointype, JOIN_INNER | JOIN_LEFT) {
                    return None;
                }
                if let Some(agg) = right.as_agg() {
                    if agg.aggstrategy != gravity_decompose::ops::shared::agg::AGG_PLAIN || !agg.groupingSets.is_nil() {
                        return None;
                    }
                    let source = agg.plan.lefttree?;
                    let scan = source.as_index_scan()?;
                    let p = &scan.scan.plan;
                    // rows_read includes the whole relation for a
                    // non-point index scan with a residual predicate.
                    if p.qual.is_nil() || scan.indexqual.is_nil() {
                        return None;
                    }
                    scalars += 1;
                    let read = self.equality_rows(source).unwrap_or(u64::MAX);
                    scans.push((p.plan_node_id, read, true)); // alloc: Cold
                } else if let Some(scan) = right.as_seq_scan() {
                    let read = self.scan_rows(scan.scan.scanrelid).0;
                    if !j.join.inner_unique || read > budget {
                        return None;
                    }
                    scans.push((scan.scan.plan.plan_node_id, read.max(1), false)); // alloc: Cold
                } else {
                    if !j.join.inner_unique || probe_rows(&facts, right)? != 1 {
                        return None;
                    }
                    scans.push((right.as_plan()?.plan_node_id, 1, false)); // alloc: Cold
                }
                left = plan.lefttree?;
            }
            if !(left.as_index_scan().is_some() || left.as_index_only_scan().is_some())
                || probe_rows(&facts, left)? != 1
            {
                return None;
            }
            scans.push((left.as_plan()?.plan_node_id, 1, false)); // alloc: Cold
        }
        if scalars == 0 {
            return None;
        }
        scans.sort_unstable_by_key(|&(id, _, _)| id);
        if scans.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return None;
        }
        let mut charges = Vec::with_capacity(lowered.funcs.len()); // alloc: Cold
        for (&entry, p) in lowered.funcs.iter().zip(lowered.descs.pipelines.iter()) {
            let q = graph.pipelines.get(p.rows_of as usize)?;
            if p.pass_of != u16::MAX || q.union.is_some() || !matches!(&q.source, Source::Range { .. } | Source::Index { .. }) {
                return None;
            }
            let idx = scans.binary_search_by_key(&q.node_id, |&(id, _, _)| id).ok()?;
            let (_, rows, scalar) = scans[idx];
            if rows == 0 {
                return None;
            }
            scans[idx].1 = 0;
            if scalar {
                // A broad inner must have its own entry. Never discount the
                // outer entry when it contains this scan's loop as well.
                scalars = scalars.checked_sub(1)?;
                if rows == u64::MAX { continue; }
            }
            let lines = lowered.ir.func(entry).blocks.iter().map(|b| b.insts.len() + 1).sum::<usize>();
            charges.push((u32::try_from(lines).ok()?, rows.max(p.predicted_rows).max(p.build_rows))); // alloc: Cold
        }
        (scalars == 0).then_some(charges)
    }
}

/// Largest equality bucket observed by ANALYZE, reserving another bucket
/// for skew. This is only a cost estimate. A count used to bound execution
/// (or to stop scanning) cannot be derived from sampled frequencies.
fn peak_bucket(tuples: f32, pages: i32, now: u64, freq: f32, nd: f32, plan: f64) -> Option<u64> {
    if !tuples.is_finite() || tuples <= 0.0 || pages <= 0 || now != pages as u64
        || !(freq > 0.0 && freq <= 1.0) || !nd.is_finite() || nd == 0.0 || nd < -1.0
        || !plan.is_finite() || plan <= 0.0
    {
        return None;
    }
    let t = f64::from(tuples);
    let d = if nd < 0.0 { -f64::from(nd) * t } else { f64::from(nd) };
    let rows = plan.max(t * f64::from(freq)).max(t / d.max(1.0));
    Some((2.0 * rows).ceil() as u64)
}

impl<'p> Walk<'_, 'p, '_> {
    /// Leading-key equality in both forms of the index condition. Only
    /// the column frequency is needed, never a parameter or an MCV value.
    fn equality_rows(&self, node: Node<'p>) -> Option<u64> {
        use types_nodes::primnodes::INDEX_VAR;
        const MCV: i16 = 1;
        if !syscache_seams::lookup_pg_statistic_bundle::is_installed() { return None; }
        let s = node.as_index_scan()?;
        if s.indexqual.len() != 1 || s.indexqualorig.len() != 1 || s.scan.plan.qual.is_nil() { return None; }
        let mut attno = 0;
        for (key, tree) in [(true, &s.indexqual), (false, &s.indexqualorig)] {
            let op = tree.nth(0).as_op_expr()?;
            if op.opno != 96 || op.opfuncid != 65 || op.inputcollid != 0 || op.args.len() != 2 { return None; }
            let v = op.args.nth(0).as_var()?;
            let rhs = op.args.nth(1);
            if v.varlevelsup != 0 || v.varattno <= 0 || v.vartype != types_core::INT4OID
                || !(rhs.as_param().is_some_and(|p| p.paramtype == types_core::INT4OID)
                    || rhs.as_const().is_some_and(|c| c.consttype == types_core::INT4OID && !c.constisnull))
            {
                return None;
            }
            if key {
                if v.varno != INDEX_VAR || v.varattno != 1 { return None; }
            } else {
                if i64::from(v.varno) != i64::from(s.scan.scanrelid) { return None; }
                attno = v.varattno;
            }
        }
        let ix = (s.scan.scanrelid as usize).checked_sub(1)?;
        let relid = self.pstmt.rtable.iter().nth(ix)?.as_range_tbl_entry()?.relid;
        let r = table::table_open(self.mcx, relid, NoLock).ok()?;
        gravity_deps::note_stats(relid);
        let (tuples, pages, heap) = (r.rd_rel.reltuples, r.rd_rel.relpages, r.rd_rel.relam == HEAP_TABLE_AM_OID);
        let _ = r.close(NoLock);
        if !heap { return None; }
        let now = gravity_hosts::ops::scan::heap_source::nblocks(self.mcx, relid).ok()?;
        let b = syscache_seams::lookup_pg_statistic_bundle::call(self.mcx, relid, attno, false).ok().flatten()?;
        let slot = b.slots.iter().find(|k| k.kind == MCV)?;
        let freq = slot.numbers().ok()?.iter().copied().reduce(f32::max)?;
        peak_bucket(tuples, pages, now, freq, b.stadistinct, s.scan.plan.plan_rows)
    }

    /// A single residual-bearing equality lookup in a chain of point
    /// probes. The other probes return at most one row even before their
    /// filters. Thus the estimated bucket is read once. Charge every
    /// function for its full size, including rows filtered out before a
    /// sort or lateral LIMIT. An unrelated subplan must never be discounted.
    fn equality_sites(&self, mut node: Node<'p>, graph: &gravity_decompose::PipelineGraph<'_>,
                      lowered: &gravity_lower::Lowered, budget: u64) -> Option<Vec<(u32, u64)>> {
        use gravity_decompose::{Source, catalog::rows::{max_rows, probe_rows}, ops::{limit_bounds, page_rows}};
        use types_nodes::{jointype::JoinType::{JOIN_INNER, JOIN_LEFT}, nodes_enums::LimitOption};
        if !self.pstmt.subplans.is_nil() || node.as_nest_loop().is_none() { return None; }
        let facts = gravity_hosts::facts::RelcacheFacts::new(self.mcx);
        let mut candidate = None;
        while let Some(j) = node.as_nest_loop() {
            let p = node.as_plan()?;
            if !matches!(j.join.jointype, JOIN_INNER | JOIN_LEFT) { return None; }
            let mut right = p.righttree?;
            if let Some(l) = right.as_limit() {
                let (count, offset) = limit_bounds(l);
                if page_rows(count, offset, l.limitOption != LimitOption::LIMIT_OPTION_COUNT)? != 1 { return None; }
                right = l.plan.lefttree?;
                if let Some(sort) = right.as_sort() { right = sort.plan.lefttree?; }
            }
            if !(right.as_index_scan().is_some() || right.as_index_only_scan().is_some()) { return None; }
            if probe_rows(&facts, right) != Some(1) && candidate.replace(right).is_some() { return None; }
            node = p.lefttree?;
        }
        let mut floor = 1;
        if let Some(scan) = node.as_seq_scan() {
            if max_rows(&facts, self.pstmt, node)? > 1 { return None; }
            floor = self.scan_rows(scan.scan.scanrelid).0;
        } else if !(node.as_index_scan().is_some() || node.as_index_only_scan().is_some())
            || probe_rows(&facts, node) != Some(1) && candidate.replace(node).is_some()
        {
            return None;
        }
        let rows = floor.max(self.equality_rows(candidate?)?);
        if rows > budget { return None; }
        let mut charges = Vec::with_capacity(lowered.funcs.len()); // alloc: Cold
        for (&entry, p) in lowered.funcs.iter().zip(lowered.descs.pipelines.iter()) {
            let q = graph.pipelines.get(p.rows_of as usize)?;
            if p.pass_of != u16::MAX || q.union.is_some() || !matches!(&q.source, Source::Range { .. } | Source::Index { .. }) { return None; }
            let lines = lowered.ir.func(entry).blocks.iter().map(|b| b.insts.len() + 1).sum::<usize>();
            charges.push((u32::try_from(lines).ok()?, rows.max(p.predicted_rows).max(p.build_rows))); // alloc: Cold
        }
        Some(charges)
    }
}

#[cfg(test)]
mod page_sites_tests {
    #[test]
    fn equality_cost_guards_stale_or_skewed_buckets() {
        use super::peak_bucket;
        assert_eq!(peak_bucket(1024.0, 8, 8, 0.03125, -0.5, 1.0), Some(64));
        assert_eq!(peak_bucket(1024.0, 8, 8, 0.03125, 8.0, 1.0), Some(256));
        assert_eq!(peak_bucket(1024.0, 8, 8, 0.03125, -0.5, 49.5), Some(99));
        assert_eq!(peak_bucket(1024.0, 8, 8, 0.625, -0.25, 1.0), Some(1280));
        assert_eq!(peak_bucket(1024.0, 8, 9, 0.03125, -0.5, 1.0), None);
        assert_eq!(peak_bucket(1024.0, 8, 8, 0.0, -0.5, 1.0), None);
        assert_eq!(peak_bucket(1024.0, 8, 8, f32::NAN, -0.5, 1.0), None);
        assert_eq!(peak_bucket(1024.0, 8, 8, 0.03125, 0.0, 1.0), None);
    }

    use super::filtered_prefix;

    #[test]
    fn filtered_lookup_charges_skips_and_relation_growth() {
        assert_eq!(filtered_prefix(10, 1_000.0, 1_000), Some(20));
        assert_eq!(filtered_prefix(10, 1_000.0, 5_000), Some(100));
        assert_eq!(filtered_prefix(10, 5_000.0, 1_000), Some(20));
        assert_eq!(filtered_prefix(10, 3.0, 11), Some(74));
        assert_eq!(filtered_prefix(10, 1.0, u64::MAX), None);
        assert_eq!(filtered_prefix(10, 0.0, 100), None);
        assert_eq!(filtered_prefix(10, f64::NAN, 100), None);
        assert_eq!(filtered_prefix(u64::MAX, 1.0, 100), Some(u64::MAX));
    }
}

/// The join node's `Join` (its type and the planner's uniqueness proof).
fn join_of<'n>(n: Node<'n>) -> Option<&'n types_nodes::plannodes::Join<'n>> {
    n.as_nest_loop().map(|j| &j.join).or_else(|| n.as_hash_join().map(|j| &j.join)).or_else(|| n.as_merge_join().map(|j| &j.join))
}

/// D3867: a bound on the rows a join of sides bounded by `l` (outer) and `r` (inner) rows emits: each outer row once per
/// inner match or null-extended, and each inner row once more unmatched (a right / full join): `l * r + l + r`. An inner
/// side the planner proved unique on the join clauses (`inner_unique`) matches each outer row at most once, and a semi /
/// anti join emits each of its side's rows at most once: `l + r`.
fn join_rows(j: &types_nodes::plannodes::Join<'_>, l: u64, r: u64) -> u64 {
    use types_nodes::jointype::JoinType::{JOIN_ANTI, JOIN_RIGHT_ANTI, JOIN_RIGHT_SEMI, JOIN_SEMI};
    let sides = l.saturating_add(r);
    match j.inner_unique || matches!(j.jointype, JOIN_SEMI | JOIN_ANTI | JOIN_RIGHT_SEMI | JOIN_RIGHT_ANTI) {
        true => sides,
        false => l.saturating_mul(r).saturating_add(sides),
    }
}

/// D3867: a plan node that never emits more rows than its one input brings (`max(input, 1)`: a plain aggregate's one row
/// over none): a sort, a hash, a materialize / memoize, a de-duplication, a limit, a row lock, a gather, a window, a
/// group, a set operation, a projecting Result, a ModifyTable's RETURNING, an aggregate without grouping sets.
fn passes_rows(n: Node<'_>) -> bool {
    n.as_sort().is_some()
        || n.as_incremental_sort().is_some()
        || n.as_hash().is_some()
        || n.as_material().is_some()
        || n.as_memoize().is_some()
        || n.as_unique().is_some()
        || n.as_limit().is_some()
        || n.as_lock_rows().is_some()
        || n.as_gather().is_some()
        || n.as_gather_merge().is_some()
        || n.as_window_agg().is_some()
        || n.as_group().is_some()
        || n.as_set_op().is_some()
        || n.as_result().is_some()
        || n.as_modify_table().is_some()
        || n.as_agg().is_some_and(|a| a.groupingSets.is_nil())
}

/// D1227 / D1228: a ProjectSet or a FunctionScan calling a set-returning function whose rows the planner could not know:
/// no planner support function (`prosupport`, so `plan_rows` is the catalog's `prorows` guess, 100 for
/// jsonb_array_elements / json_each) over an argument that is not a constant (a column's document: 200 k elements read as
/// 100). Its rows are unknown, so the gate compiles at once: tier 0 interpreted the whole set on the first execution (the
/// cold N2 / N3 cells, ~60 ms of interpretation against ~0.5 ms of compile).
fn unbounded_srf(n: Node<'_>) -> bool {
    let mut exprs: Vec<Node<'_>> = Vec::new(); // alloc: Cold
    if let Some(ps) = n.as_project_set() {
        exprs.extend(ps.plan.targetlist.iter());
    } else if let Some(fs) = n.as_function_scan() {
        exprs.extend(fs.functions.iter().filter_map(|f| f.as_range_tbl_function().and_then(|r| r.funcexpr)));
    } else {
        return false;
    }
    let mut unbounded = false;
    for e in exprs {
        gravity_decompose::expr::walk(e, &mut |x| {
            if let Some(f) = x.as_func_expr().filter(|f| f.funcretset) {
                let guessed = lsyscache::get_func_support(f.funcid).map_or(true, |s| s == 0);
                unbounded |= guessed && f.args.iter().any(|a| strip(a).as_const().is_none());
            }
            !unbounded
        });
    }
    unbounded
}

/// `reltuples` (`tuples` over `pages` blocks at the last ANALYZE) of a relation holding `now` blocks: the same while it has
/// not grown, its density over `now` blocks once it has, `u64::MAX` when it grew from no pages (no density to scale).
fn grown_tuples(tuples: f64, pages: u64, now: u64) -> u64 {
    if now <= pages {
        tuples as u64
    } else if pages == 0 {
        u64::MAX
    } else {
        (tuples / pages as f64 * now as f64).ceil() as u64
    }
}

fn strip(n: Node<'_>) -> Node<'_> {
    n.as_relabel_type().map_or(n, |r| r.arg)
}

/// The scan node's `Scan` (its relation): the heap / index / bitmap / tid scans.
fn scan_of<'n>(n: Node<'n>) -> Option<&'n types_nodes::plannodes::Scan<'n>> {
    n.as_seq_scan().map(|s| &s.scan).or_else(|| n.as_index_scan().map(|s| &s.scan)).or_else(|| n.as_index_only_scan().map(|s| &s.scan)).or_else(|| n.as_bitmap_heap_scan().map(|s| &s.scan)).or_else(|| n.as_tid_range_scan().map(|s| &s.scan)).or_else(|| n.as_tid_scan().map(|s| &s.scan))
}

#[cfg(test)]
mod tests {
    /// The census rows name what the backend reads.
    #[test]
    fn the_rows_are_the_backends_names() {
        assert_eq!(super::KNOBS[0].name, gravity_backend::TIER0_GUC);
        assert_eq!(super::KNOBS[1].name, gravity_backend::TIER0_ENV);
        assert_eq!(super::KNOBS[2].name, gravity_backend::TIER0_HOLD_ENV);
    }

    /// A relation grown since its ANALYZE reads its catalog density over the blocks it holds now, never its stale count.
    #[test]
    fn a_grown_relation_reads_its_density_over_its_blocks_now() {
        use super::grown_tuples;
        assert_eq!(grown_tuples(600.0, 5, 5), 600, "not grown: the catalog's count");
        assert_eq!(grown_tuples(600.0, 5, 3), 600, "shrunk (truncated pages not yet counted): the catalog's count");
        assert_eq!(grown_tuples(600.0, 5, 2_500), 300_000, "analyzed at 600 rows, 2,500 blocks now");
        assert_eq!(grown_tuples(0.0, 0, 0), 0, "analyzed empty, still empty");
        assert_eq!(grown_tuples(0.0, 0, 40), u64::MAX, "analyzed empty, grown since: unknown");
    }
}

// Charge an ordered index walk only when the planner priced a short
// prefix. Sort has to finish before its row can participate. Treat all
// remaining join cost as index work, include one lookahead and reserve a
// second prefix. Never use this estimate as a limit or a cardinality proof.
fn ordered_probe_cost(rows: f64, start: f64, full: f64, sort: f64, join: f64) -> Option<u64> {
    if ![rows, start, full, sort, join].iter().all(|x| x.is_finite() && *x >= 0.0)
        || rows < 1.0 || full <= start || join < sort + start
    {
        return None;
    }
    let fraction = (join - sort - start) / (full - start);
    (fraction < 1.0).then(|| (2.0 * (rows * fraction + 1.0)).ceil() as u64)
}

// The sort key may be late even with a good selectivity estimate.
// Reserve two estimated passes AND the interpreter's per-visited-row
// floor over the full relation. Both must fit the native compile price.
// This is a risk screen, not a worst-case bound on CPU time.
fn ordered_probe_fits(lines: u64, visits: u64, full: u64) -> bool {
    use gravity_program::cost::compile::{tier0_rows, tier0_rows_running};
    let cap = tier0_rows(lines);
    let floor = tier0_rows_running(lines, 1.0);
    visits < cap && u128::from(full) * u128::from(cap)
        <= 2 * u128::from(floor) * u128::from(cap - visits)
}

impl Walk<'_, '_, '_> {
    fn ordered_probe_sites(
        &self,
        mut n: Node<'_>,
        graph: &gravity_decompose::PipelineGraph<'_>,
        lowered: &gravity_lower::Lowered,
        budget: u64,
    ) -> Option<Vec<(u32, u64)>> {
        use gravity_decompose::{Source, catalog::{Facts, KeyBind, rows::probe_rows}};
        use types_nodes::{jointype::JoinType, primnodes::{INNER_VAR, OUTER_VAR}};
        if !self.pstmt.subplans.is_nil() || !graph.reruns.is_empty()
            || lowered.funcs.len() != lowered.ir.funcs.len()
        {
            return None;
        }
        // A one-row right input probes a unique ordered key. Above
        // that merge each dimension is read at most once. First check
        // the shape so an ordinary lookup page does no catalog work.
        let mut top = n;
        while let Some(j) = n.as_nest_loop() {
            let p = &j.join.plan;
            if j.join.jointype != JoinType::JOIN_LEFT || !j.join.inner_unique || !p.qual.is_nil() {
                return None;
            }
            n = p.lefttree?;
        }
        let merge = n.as_merge_join()?;
        let p = &merge.join.plan;
        if merge.join.jointype != JoinType::JOIN_RIGHT || !merge.join.inner_unique
            || !p.qual.is_nil() || !merge.join.joinqual.is_nil() || p.disabled_nodes != 0
            || merge.mergeclauses.len() != 1 || merge.mergeReversals != [false]
            || merge.mergeNullsFirst != [false] || merge.mergeCollations != [0]
        {
            return None;
        }
        let sort = &p.righttree?.as_sort()?.plan;
        let probe = sort.lefttree?;
        let scan = p.lefttree?.as_index_scan()?;
        let l = &scan.scan.plan;
        if !sort.qual.is_nil() || probe.as_index_scan().is_none()
            || l.plan_rows <= budget as f64
            || l.targetlist.iter().any(|x| !x.as_target_entry().is_some_and(|t| t.expr.as_var().is_some()))
        {
            return None;
        }
        let mut visits = ordered_probe_cost(l.plan_rows, l.startup_cost, l.total_cost, sort.total_cost, p.total_cost)?;
        if visits > budget {
            return None;
        }
        let eq = merge.mergeclauses.nth(0).as_op_expr()?;
        if eq.opno != 96 || eq.opfuncid != 65 || eq.inputcollid != 0 || eq.args.len() != 2 {
            return None;
        }
        let left = eq.args.nth(0).as_var()?;
        let right = eq.args.nth(1).as_var()?;
        if left.varno != OUTER_VAR || right.varno != INNER_VAR
            || [left, right].iter().any(|v| v.varlevelsup != 0 || v.varattno <= 0 || v.vartype != types_core::INT4OID)
        {
            return None;
        }
        let facts = gravity_hosts::facts::RelcacheFacts::new(self.mcx);
        let (table, _, _, family) = MergedChildren::index(p.lefttree?, &facts, left.varattno)?;
        let bind = KeyBind { col: 0, opno: eq.opno, collid: eq.inputcollid, nullable: false };
        if family == 0 || merge.mergeFamilies != [family]
            || !facts.unique_bound(scan.indexid, &[bind], false)
            || probe_rows(&facts, probe)? != 1
        {
            return None;
        }
        let full = l.plan_rows.ceil() as u64;
        if self.scan_rows(table).0 > full {
            return None;
        }
        visits = visits.checked_add(1)?;
        while let Some(j) = top.as_nest_loop() {
            let right = j.join.plan.righttree?;
            let rows = if let Some(s) = right.as_seq_scan() {
                self.scan_rows(s.scan.scanrelid).0.max(1)
            } else if right.as_index_scan().is_some() || right.as_index_only_scan().is_some() {
                probe_rows(&facts, right)?
            } else {
                return None;
            };
            visits = visits.checked_add(rows)?;
            top = j.join.plan.lefttree?;
        }
        let mut charges = Vec::with_capacity(lowered.funcs.len()); // alloc: Cold
        let mut lines = 0u64;
        for (&entry, pipe) in lowered.funcs.iter().zip(lowered.descs.pipelines.iter()) {
            let q = graph.pipelines.get(pipe.rows_of as usize)?;
            if pipe.pass_of != u16::MAX || q.union.is_some()
                || !matches!(&q.source, Source::Range { .. } | Source::Index { .. })
            {
                return None;
            }
            visits = visits.max(pipe.predicted_rows).max(pipe.build_rows);
            let n = lowered.ir.func(entry).blocks.iter().map(|b| b.insts.len() + 1).sum::<usize>();
            lines = lines.checked_add(n as u64)?;
            charges.push((u32::try_from(n).ok()?, visits)); // alloc: Cold
        }
        ordered_probe_fits(lines, visits, full).then_some(charges)
    }
}

#[cfg(test)]
mod ordered_probe_tests {
    use super::{ordered_probe_cost, ordered_probe_fits};

    #[test]
    fn ordered_probe_cost_charges_lookahead_and_full_index_risk() {
        assert_eq!(ordered_probe_cost(1000., 2., 102., 8., 11.), Some(22));
        assert_eq!(ordered_probe_cost(1000., 2., 102., 8., 110.), None);
        assert_eq!(ordered_probe_cost(1000., 2., 2., 8., 11.), None);
        assert_eq!(ordered_probe_cost(1000., 2., 102., 8., f64::NAN), None);
        assert_eq!(ordered_probe_cost(1000., 2., 102., 8., 9.), None);
        assert!(ordered_probe_fits(32_000, 40, 20_000));
        assert!(!ordered_probe_fits(32_000, 40, 200_000));
        assert!(!ordered_probe_fits(32_000, u64::MAX, 1));
    }
}

// An inexpensive tree may have several small pipelines with shared or
// repeated inputs. Charge every entry the same peak, including hidden
// children of LIMIT, bitmap arms, and the roots of all subplans. This is
// only a price for tier selection, never a bound on rows the executor reads.
const SMALL_ROWS: u64 = 64;
const RANDOM_PAGE: f64 = 4.0;

const READ_BUDGET: u64 = SMALL_ROWS * 2;

enum SmallPlan {
    Regular,
    Split(Vec<ScanCharge>),
    Nested { internal_set: bool },
}

impl SmallPlan {
    fn charge(&self, rows: u64, cost: f64) -> Option<u64> {
        let budget = match self {
            Self::Regular | Self::Split(_) => SMALL_ROWS,
            Self::Nested { .. } => READ_BUDGET,
        };
        // Reserve at least one visit per random-page cost unit at the default
        // setting. Very selective estimates over expensive scans stay native.
        if !cost.is_finite() || cost < 0.0 || rows > budget || cost > RANDOM_PAGE * budget as f64 {
            return None;
        }
        Some(rows.max((cost / RANDOM_PAGE).ceil() as u64).max(1))
    }

    fn input(&mut self, n: Node<'_>) -> Option<u64> {
        use gravity_decompose::catalog::srf::{F_JSONB_ARRAY_ELEMENTS, F_JSONB_ARRAY_ELEMENTS_TEXT, F_UNNEST_ANYARRAY};
        use types_nodes::primnodes::ParamKind;

        let rows = form_rows(n)?;
        if let Some(scan) = n.as_function_scan() {
            let Self::Nested { internal_set } = self else { return None };
            if scan.functions.len() != 1 { return None; }
            let f = scan.functions.nth(0).as_range_tbl_function()?.funcexpr?.as_func_expr()?;
            if !matches!(f.funcid, F_UNNEST_ANYARRAY | F_JSONB_ARRAY_ELEMENTS | F_JSONB_ARRAY_ELEMENTS_TEXT)
                || !f.funcretset || f.args.len() != 1
            {
                return None;
            }
            // An external parameter can switch from an empty array to a large
            // document on the same generic plan. Never estimate it here.
            let arg = strip(f.args.nth(0));
            let mut external = false;
            gravity_decompose::expr::walk(arg, &mut |x| {
                external |= x.as_param().is_some_and(|p| p.paramkind != ParamKind::PARAM_EXEC);
                !external
            });
            if external { return None; }
            *internal_set |= arg.as_param().is_some_and(|p| p.paramkind == ParamKind::PARAM_EXEC);
        }
        // For a derived join the two scan estimates can multiply. Price
        // its work through total_cost, keeping the full charge on sources.
        if matches!(self, Self::Nested { .. }) && n.as_nest_loop().is_some() && rows <= READ_BUDGET * READ_BUDGET {
            return Some(1);
        }
        Some(rows)
    }
}


// Split a narrow result from a large input only if the read can be
// attributed to a specific entry, including scans inside nested code.
struct ScanCharge {
    id: i32,
    rel: u32,
    visits: u64,
    seen: bool,
}

impl ScanCharge {
    fn price(scans: &mut [Self], q: &gravity_decompose::PipelineNode<'_>) -> Option<u64> {
        use gravity_decompose::{Op, join::JoinDesc, ops::shared::subplan::SubForm};
        stack_depth_core::check_stack_depth_or_panic();
        let mut visits = 0;
        if let Some((sid, _, _)) = q.source.relation() {
            for s in scans.iter_mut().filter(|s| s.id == q.node_id && s.rel == u32::from(sid)) {
                visits = visits.max(s.visits);
                s.seen = true;
            }
        }
        for op in q.ops.iter() {
            let nested = match op {
                Op::Join(JoinDesc::Nest { inner, .. }) => Some(inner),
                Op::SubPlan(sp) => match &sp.form {
                    SubForm::Nested { inner } => Some(inner),
                    _ => None,
                },
                _ => None,
            };
            if let Some(inner) = nested {
                // Price a nested scan once per outer row of the page.
                visits = visits.max(Self::price(scans, inner)?.checked_mul(SMALL_ROWS)?);
            }
        }
        Some(visits)
    }
}

impl<'p> Walk<'_, 'p, '_> {
    fn scan_charge(&self, n: Node<'p>, rows: u64, scans: &mut Vec<ScanCharge>) -> Option<()> {
        let p = n.as_plan()?;
        let Some(s) = scan_of(n) else { return Some(()) };
        let restricted = n.as_index_scan().is_some_and(|s| !s.indexqual.is_nil())
            || n.as_index_only_scan().is_some_and(|s| !s.indexqual.is_nil());
        let read = if n.as_bitmap_heap_scan().is_some() {
            // Count before recheck and filters. More complex trees need
            // their own charges for intersections and rescans.
            let arm = p.lefttree?;
            if arm.as_bitmap_index_scan()?.indexqual.is_nil() { return None; }
            form_rows(arm)?.checked_mul(2)?
        } else if restricted {
            let base = ((p.total_cost / RANDOM_PAGE).ceil() as u64).max(rows);
            if p.qual.is_nil() {
                base
            } else {
                self.equality_rows(n).unwrap_or(base).max(base)
            }
        } else {
            self.scan_rows(s.scanrelid).0
        };
        if read == u64::MAX { return None; }
        if read > SMALL_ROWS {
            scans.push(ScanCharge { id: p.plan_node_id, rel: s.scanrelid, visits: read, seen: false }); // alloc: Cold
        }
        Some(())
    }

    fn small_node(&self, n: Node<'p>, left: &mut usize, mut peak: u64, mode: &mut SmallPlan) -> Option<u64> {
        stack_depth_core::check_stack_depth_or_panic();
        *left = left.checked_sub(1)?;
        let p = n.as_plan()?;
        if p.parallel_aware || p.async_capable || n.as_recursive_union().is_some()
            || n.as_project_set().is_some()
            || n.as_table_func_scan().is_some() || n.as_foreign_scan().is_some()
            || n.as_work_table_scan().is_some()
        {
            return None;
        }
        let input = mode.input(n)?;
        if let SmallPlan::Split(scans) = mode {
            if input > SMALL_ROWS || !p.total_cost.is_finite() || p.total_cost < 0.0 { return None; }
            peak = peak.max(input);
            self.scan_charge(n, input, scans)?;
            if n.as_bitmap_heap_scan().is_some() {
                // Its only child is the index arm charged above.
                return Some(peak);
            }
        } else {
            peak = mode.charge(peak.max(input), p.total_cost)?;
            // No index restriction: the output estimate may hide an entire
            // filtered table. Include its grown tuple count even under LIMIT.
            if n.as_seq_scan().is_some()
                || n.as_index_scan().is_some_and(|s| s.indexqual.is_nil())
                || n.as_index_only_scan().is_some_and(|s| s.indexqual.is_nil())
            {
                let (rows, _) = self.scan_rows(scan_of(n)?.scanrelid);
                peak = mode.charge(peak.max(rows), p.total_cost)?;
            }
        }
        let sub = n.as_subquery_scan().and_then(|s| s.subplan);
        for child in [p.lefttree, p.righttree, sub].into_iter().flatten() {
            peak = self.small_node(child, left, peak, mode)?;
        }
        let lists = [
            n.as_append().map(|a| &a.appendplans), n.as_merge_append().map(|a| &a.mergeplans),
            n.as_bitmap_and().map(|a| &a.bitmapplans), n.as_bitmap_or().map(|a| &a.bitmapplans),
        ];
        for child in lists.into_iter().flatten().flat_map(|q| q.iter()) {
            peak = self.small_node(child, left, peak, mode)?;
        }
        Some(peak)
    }

    fn small_entries(
        &self, graph: &gravity_decompose::PipelineGraph<'_>, lowered: &gravity_lower::Lowered, mut mode: SmallPlan,
    ) -> Option<Vec<u64>> {
        let pipes = &lowered.descs.pipelines;
        if pipes.len() < 2 || pipes.len() != lowered.funcs.len()
            || !matches!(mode, SmallPlan::Nested { .. }) && lowered.ir.funcs.len() != pipes.len()
            || !matches!(mode, SmallPlan::Split(_)) && graph.pipelines.len() != pipes.len()
            || !graph.refills.is_empty() || self.pstmt.parallelModeNeeded
        {
            return None;
        }
        let peak = pipes.iter().map(|p| p.predicted_rows.max(p.build_rows)).max()?;
        let limit = if matches!(mode, SmallPlan::Nested { .. }) { 1 } else { SMALL_ROWS };
        if peak > limit { return None; }
        let mut left = 128;
        if self.pstmt.subplans.len() > left { return None; }
        let mut visits = self.small_node(self.pstmt.planTree?, &mut left, peak, &mut mode)?;
        // Pruned subplans leave holes to preserve plan IDs. Charge each
        // live root just as site_rows does, without shifting any IDs.
        for n in self.pstmt.subplans.iter().flatten() {
            visits = self.small_node(n, &mut left, visits, &mut mode)?;
        }
        if matches!(mode, SmallPlan::Nested { internal_set: false }) {
            return None;
        }
        if let SmallPlan::Split(mut scans) = mode {
            if scans.is_empty() { return None; }
            // Lowering can generate more than one function per pipeline.
            // Charge each one, and decline if any expensive input is missing.
            let mut prices = Vec::with_capacity(pipes.len()); // alloc: Cold
            for desc in pipes.iter() {
                let pipe = graph.pipelines.get(usize::from(desc.rows_of))?;
                prices.push(ScanCharge::price(&mut scans, pipe)?.max(SMALL_ROWS)); // alloc: Cold
            }
            return scans.iter().all(|s| s.seen).then_some(prices);
        }
        Some(vec![visits; pipes.len()]) // alloc: Cold
    }
}

#[cfg(test)]
mod small_price_tests {
    use super::{READ_BUDGET, SMALL_ROWS, RANDOM_PAGE, SmallPlan};

    #[test]
    fn internal_set_price_counts_both_read_and_cost_limits() {
        let mode = SmallPlan::Nested { internal_set: true };
        let cap = READ_BUDGET as f64 * RANDOM_PAGE;
        assert_eq!(mode.charge(READ_BUDGET, cap), Some(READ_BUDGET));
        assert_eq!(mode.charge(READ_BUDGET + 1, 0.0), None);
        assert_eq!(mode.charge(1, cap + 0.01), None);
        assert_eq!(mode.charge(1, f64::NAN), None);
        assert_eq!(SmallPlan::Regular.charge(1, cap), None);
    }

    #[test]
    fn estimate_includes_reads_and_rejects_unknown_or_expensive_nodes() {
        let limit = SMALL_ROWS as f64 * RANDOM_PAGE;
        assert_eq!(SmallPlan::Regular.charge(0, 0.0), Some(1));
        assert_eq!(SmallPlan::Regular.charge(1, RANDOM_PAGE + 0.1), Some(2));
        assert_eq!(SmallPlan::Regular.charge(1, limit), Some(SMALL_ROWS));
        assert_eq!(SmallPlan::Regular.charge(SMALL_ROWS + 1, 0.0), None);
        for cost in [limit + 0.1, -1.0, f64::INFINITY, f64::NAN] {
            assert_eq!(SmallPlan::Regular.charge(1, cost), None);
        }
    }
}

/// Only small serial subqueries with internal arrays may use their plan
/// costs in place of a missing scan estimate. Keep the true row bound
/// unknown. The backend prices helper calls and the driver rechecks widths.
pub(crate) fn nested_set_price(
    pstmt: &PlannedStmt<'_>,
    mcx: Mcx<'_>,
    graph: &gravity_decompose::PipelineGraph<'_>,
    lowered: &gravity_lower::Lowered,
) -> Option<gravity_backend::PagePrice> {
    if !crate::admit::is_nested() || pstmt.commandType != types_nodes::CmdType::CMD_SELECT
        || pstmt.hasModifyingCTE || !pstmt.rowMarks.is_nil() || super::width::forced_width().is_some()
        || graph.init_plans.is_empty() || graph.reruns.is_empty() || form_rows(pstmt.planTree?)? != 1
    {
        return None;
    }
    let walk = Walk { pstmt, mcx };
    let visits = walk.small_entries(graph, lowered, SmallPlan::Nested { internal_set: false })?;
    Some(gravity_backend::PagePrice::Entries { visits, ceiling: 1 })
}


/// Preserve the established page estimate whenever one exists. Price a
/// separate class of serial, scalar queries only after that path declines.
pub(crate) fn page_price(
    pstmt: &PlannedStmt<'_>,
    mcx: Mcx<'_>,
    graph: &gravity_decompose::PipelineGraph<'_>,
    lowered: &gravity_lower::Lowered,
) -> Option<gravity_backend::PagePrice> {
    if let Some(sites) = page_sites(pstmt, mcx, graph, lowered) {
        return Some(gravity_backend::PagePrice::Sites(sites));
    }
    if let Some(sites) = (Walk { pstmt, mcx }).scan_page(graph, lowered) {
        return Some(gravity_backend::PagePrice::Sites(sites));
    }
    if pstmt.commandType != types_nodes::CmdType::CMD_SELECT || pstmt.hasModifyingCTE
        || !pstmt.rowMarks.is_nil()
        || super::width::forced_width().is_some()
    {
        return None;
    }
    let walk = Walk { pstmt, mcx };
    if let Some(price) = walk.sorted_page(graph, lowered) {
        return Some(price);
    }
    if let Some(price) = shaped_entries(&walk, pstmt, graph, lowered) {
        return Some(price);
    }
    let reads = walk.entry_reads(graph, lowered);
    if gravity_driver::env::set("PGRUST_GRAVITY_TIERLOG") {
        let pipes = &lowered.descs.pipelines;
        eprintln!("TIERLOG reads pipes={} funcs={} irfuncs={} graph={} reruns={} visits={:?}", pipes.len(), lowered.funcs.len(), lowered.ir.funcs.len(), graph.pipelines.len(), graph.reruns.len(), reads.as_ref().map(|v| v.iter().map(|&r| r as i64).collect::<Vec<_>>())); // alloc: Cold
        if reads.is_none() && pipes.len() == graph.pipelines.len() {
            let mut nodes = Vec::new(); // alloc: Cold
            if let Some(t) = pstmt.planTree { plan_nodes(t, &mut nodes); }
            for sub in pstmt.subplans.iter().flatten() { plan_nodes(sub, &mut nodes); }
            nodes.sort_unstable_by_key(|n| n.0);
            let dup = nodes.windows(2).any(|w| w[0].0 == w[1].0);
            let fails: Vec<(usize, i32, &str)> = graph.pipelines.iter().enumerate().filter(|(_, q)| walk.pipeline_reads(q, &nodes).is_none()).map(|(i, q)| (i, q.node_id, match &q.source { // alloc: Cold
                gravity_decompose::Source::Range { .. } => "range", gravity_decompose::Source::Index { .. } => "index", gravity_decompose::Source::Bitmap { .. } => "bitmap",
                gravity_decompose::Source::Const => "const", gravity_decompose::Source::Values { .. } => "values", gravity_decompose::Source::Breaker { .. } => "breaker",
                gravity_decompose::Source::Named { .. } => "named", gravity_decompose::Source::Tid { .. } => "tid", gravity_decompose::Source::Sample { .. } => "sample", gravity_decompose::Source::TableFunc { .. } => "tablefunc" })).collect();
            eprintln!("TIERLOG readsfail dup={dup} nodes={} fails={fails:?}", nodes.len());
        }
    }
    reads.map(gravity_backend::PagePrice::Reads)
}

/// The shape-specific entry prices (a form's cells, a small tree, a split page), tried before the general per-entry reads.
fn shaped_entries(
    walk: &Walk<'_, '_, '_>,
    pstmt: &PlannedStmt<'_>,
    graph: &gravity_decompose::PipelineGraph<'_>,
    lowered: &gravity_lower::Lowered,
) -> Option<gravity_backend::PagePrice> {
    let visits = walk.form_entries(graph, lowered)
        .or_else(|| walk.small_entries(graph, lowered, SmallPlan::Regular))
        .or_else(|| {
            let lim = pstmt.planTree?.as_limit()?;
            use gravity_decompose::ops::{limit_bounds, page_rows};
            use types_nodes::nodes_enums::LimitOption;
            let (count, offset) = limit_bounds(lim);
            if page_rows(count, offset, lim.limitOption != LimitOption::LIMIT_OPTION_COUNT)? > SMALL_ROWS {
                return None;
            }
            walk.small_entries(graph, lowered, SmallPlan::Split(Vec::new())) // alloc: Cold
        })?;
    let ceiling = lowered.descs.pipelines.iter().map(|p| p.predicted_rows.max(p.build_rows)).max()?.max(1);
    Some(gravity_backend::PagePrice::Entries { visits, ceiling })
}

/// The rows at most a pipeline visits (`Walk::pipeline_reads`, its restarts counted) to be lowered lean (lowerv4
/// frame.rs `LEAN_MASK`). CHOSEN, not fitted: about tier 0's break-even for a program of a few thousand lines; the fast
/// bodies it leaves out pay per row.
const LEAN_ROWS: u64 = 256;

thread_local! {
    /// The admission's lean mask, from its key (`admit_in`) to its lowering (`install`).
    static LEAN: core::cell::Cell<u128> = const { core::cell::Cell::new(0) };
}

pub(crate) fn set_lean(mask: u128) {
    LEAN.with(|m| m.set(mask));
}

/// The mask `set_lean` left, taken once (the next lowering on this thread is another admission's).
pub(crate) fn take_lean() -> u128 {
    LEAN.with(|m| m.replace(0))
}

/// The graph pipelines (bit `i`: pipeline `i`, the first 128) whose row loop provably runs at most `LEAN_ROWS` rows a
/// run, whatever the data (`bounded_rows`), and that no rerun set runs again; 0 for a write or a lock. `estimated`
/// (`PGRUST_GRAVITY_LEAN_ROWS=on`) adds the pipelines the plan only prices that low (`Walk::pipeline_reads`).
pub(crate) fn lean_mask(pstmt: &PlannedStmt<'_>, mcx: Mcx<'_>, graph: &gravity_decompose::PipelineGraph<'_>, estimated: bool) -> u128 {
    if pstmt.commandType != types_nodes::CmdType::CMD_SELECT || pstmt.hasModifyingCTE || !pstmt.rowMarks.is_nil()
        || pstmt.parallelModeNeeded || super::width::forced_width().is_some()
    {
        return 0;
    }
    let mut mask = 0u128;
    for (i, q) in graph.pipelines.iter().enumerate().take(128) {
        if bounded_rows(q, graph).is_some_and(|n| n <= LEAN_ROWS) {
            mask |= 1 << i;
        }
    }
    for set in graph.reruns.iter() {
        for &id in set.pipelines.iter() {
            if usize::from(id) < 128 {
                mask &= !(1 << id);
            }
        }
    }
    if !estimated {
        return mask;
    }
    let walk = Walk { pstmt, mcx };
    let mut nodes = Vec::new(); // alloc: Cold
    let Some(top) = pstmt.planTree else { return mask };
    plan_nodes(top, &mut nodes);
    for sub in pstmt.subplans.iter().flatten() {
        plan_nodes(sub, &mut nodes);
    }
    nodes.sort_unstable_by_key(|n| n.0);
    if nodes.windows(2).any(|w| w[0].0 == w[1].0) {
        return mask;
    }
    let n = graph.pipelines.len();
    let mut times = vec![1u64; n]; // alloc: Cold
    for set in graph.reruns.iter() {
        let Ok(i) = nodes.binary_search_by_key(&set.node_id, |x| x.0) else { return mask };
        let runs = walk.rows(Some(nodes[i].1), u64::MAX).most.saturating_add(1);
        for &id in set.pipelines.iter() {
            let Some(t) = times.get_mut(usize::from(id)) else { return mask };
            *t = t.saturating_mul(runs);
        }
    }
    for (i, q) in graph.pipelines.iter().enumerate().take(128) {
        if walk.pipeline_reads(q, &nodes).is_some_and(|r| r.saturating_mul(times[i]) <= LEAN_ROWS) {
            mask |= 1 << i;
        }
    }
    mask
}

/// A bound on the rows one run of the pipeline's row loop takes from its source, from the graph alone: a constant LIMIT
/// (no ties) reached through steps that hand on at least one row for every row they take (a projection, a LEFT nested
/// loop) stops the loop after `count + offset` rows; a constant source has one row, a VALUES list its rows.
pub(crate) fn bounded_rows(q: &gravity_decompose::PipelineNode<'_>, graph: &gravity_decompose::PipelineGraph<'_>) -> Option<u64> {
    use gravity_decompose::{Bound, Op, Source, join::JoinDesc, ops::shared::sort::SortForm};
    use types_nodes::jointype::JoinType;
    let page = |count: &Bound<'_>, offset: &Bound<'_>| -> Option<u64> {
        let Bound::Const(n) = count else { return None };
        let skip = match offset {
            Bound::All => 0,
            Bound::Const(o) => u64::try_from(*o).ok()?,
            Bound::Expr(_) => return None,
        };
        u64::try_from(*n).ok()?.checked_add(skip)
    };
    match &q.source {
        Source::Const => return Some(1),
        Source::Values { lists, .. } => return Some(lists.len() as u64),
        // a reader of a top-k sort (a constant LIMIT folded into the Sort, no ties): the breaker holds at most the page
        Source::Breaker { slot } => {
            let producer = graph.pipelines.get(usize::from(graph.breakers.get(usize::from(*slot))?.producer))?;
            if let Some(Op::Sort(sort)) = producer.ops.last() {
                if let SortForm::TopK { count, offset, ties: false } = &sort.form {
                    if let Some(n) = page(count, offset) {
                        return Some(n);
                    }
                }
            }
        }
        _ => {}
    }
    for op in q.ops.iter() {
        match op {
            Op::Project(_) => {}
            Op::Join(JoinDesc::Nest { jointype: JoinType::JOIN_LEFT, .. }) => {}
            Op::Limit { count, offset, ties: None } => return page(count, offset),
            _ => return None,
        }
    }
    None
}

/// Every plan node of a tree by its id (the main tree's and each subplan's), for `Walk::entry_reads` and `admit::row_types`.
pub(crate) fn plan_nodes<'n>(root: Node<'n>, out: &mut Vec<(i32, Node<'n>)>) {
    stack_depth_core::check_stack_depth_or_panic();
    let Some(p) = root.as_plan() else { return };
    out.push((p.plan_node_id, root)); // alloc: Cold
    let sub = root.as_subquery_scan().and_then(|s| s.subplan);
    for child in [p.lefttree, p.righttree, sub].into_iter().flatten() {
        plan_nodes(child, out);
    }
    let lists = [
        root.as_append().map(|a| &a.appendplans), root.as_merge_append().map(|a| &a.mergeplans),
        root.as_bitmap_and().map(|a| &a.bitmapplans), root.as_bitmap_or().map(|a| &a.bitmapplans),
    ];
    for child in lists.into_iter().flatten().flat_map(|q| q.iter()) {
        plan_nodes(child, out);
    }
}

impl Walk<'_, '_, '_> {
    /// The rows each pipeline entry visits over the whole first execution, for a per-entry tier choice: a statement of
    /// many pipelines usually reads many rows in a few of them (a filtered scan, a build) and a handful in the rest
    /// (lookups, InitPlans, CTE readers), so compiling the whole module before the first row pays for code that runs on
    /// a few rows. A pipeline's visits are the most rows any of its plan nodes handles (a scan with a residual filter:
    /// its relation's tuples, `rows`), times the rows that restart it (a nested loop's or a per-row SubPlan's inner side,
    /// a rerun set's driver). Only a price for the tier: it bounds nothing the executor reads. `None` (the whole-module
    /// path) for any shape or estimate this does not know.
    fn entry_reads(&self, graph: &gravity_decompose::PipelineGraph<'_>, lowered: &gravity_lower::Lowered) -> Option<Vec<u64>> {
        let pipes = &lowered.descs.pipelines;
        if pipes.len() < 2 || pipes.len() != lowered.funcs.len() || lowered.ir.funcs.len() != pipes.len()
            || graph.pipelines.len() != pipes.len() || self.pstmt.parallelModeNeeded
        {
            return None;
        }
        let mut nodes = Vec::new(); // alloc: Cold
        plan_nodes(self.pstmt.planTree?, &mut nodes);
        for sub in self.pstmt.subplans.iter().flatten() {
            plan_nodes(sub, &mut nodes);
        }
        nodes.sort_unstable_by_key(|n| n.0);
        if nodes.windows(2).any(|w| w[0].0 == w[1].0) {
            return None;
        }
        let mut times = vec![1u64; pipes.len()]; // alloc: Cold
        for set in graph.reruns.iter() {
            // every row of the set's owner may run its pipelines again (and its first pass)
            let i = nodes.binary_search_by_key(&set.node_id, |n| n.0).ok()?;
            let runs = self.rows(Some(nodes[i].1), u64::MAX).most.checked_add(1)?;
            for &id in set.pipelines.iter() {
                let t = times.get_mut(usize::from(id))?;
                *t = t.checked_mul(runs)?;
            }
        }
        let mut visits = Vec::with_capacity(pipes.len()); // alloc: Cold
        for (i, p) in pipes.iter().enumerate() {
            let rows = self.pipeline_reads(graph.pipelines.get(i)?, &nodes)?.max(p.predicted_rows).max(p.build_rows);
            visits.push(rows.checked_mul(times[i]).filter(|&r| r != u64::MAX)?); // alloc: Cold
        }
        Some(visits)
    }

    /// One graph pipeline's visits per run (`entry_reads`), its nested inner sides included.
    fn pipeline_reads(&self, q: &gravity_decompose::PipelineNode<'_>, nodes: &[(i32, Node<'_>)]) -> Option<u64> {
        use gravity_decompose::{Op, Source, join::JoinDesc, ops::shared::subplan::SubForm};
        stack_depth_core::check_stack_depth_or_panic();
        let node = |id: i32| nodes.binary_search_by_key(&id, |n| n.0).ok().map(|i| nodes[i].1);
        // a node's own rows: what a scan reads (`rows`: the relation's tuples under a residual filter), else its plan's
        let own = |n: Node<'_>| -> Option<u64> {
            if unbounded_srf(n) {
                return None;
            }
            match scan_of(n) {
                Some(_) => Some(self.rows(Some(n), u64::MAX).most),
                None => form_rows(n),
            }
        };
        let mut rows = q.desc.predicted_rows.max(q.desc.build_rows).max(1);
        match &q.source {
            Source::Range { .. } | Source::Index { .. } | Source::Bitmap { .. } | Source::Tid { .. } => {
                let n = node(q.node_id)?;
                scan_of(n)?;
                rows = rows.max(own(n)?);
            }
            Source::Values { lists, .. } => rows = rows.max(lists.len() as u64),
            Source::Const | Source::Breaker { .. } => {}
            _ => return None,
        }
        for n in q.node_ops.iter() {
            rows = rows.max(own(node(n.node_id)?)?);
        }
        if rows == u64::MAX {
            return None;
        }
        let input = rows;
        for op in q.ops.iter() {
            let inner = match op {
                Op::Join(JoinDesc::Nest { inner, .. }) => inner,
                Op::SubPlan(sp) => match &sp.form {
                    SubForm::Nested { inner } => inner,
                    _ => continue,
                },
                Op::Srf(_) | Op::Write(_) | Op::Lock(_) => return None,
                _ => continue,
            };
            rows = rows.max(input.checked_mul(self.pipeline_reads(inner, nodes)?)?);
        }
        Some(rows)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CatalogUse {
    Other,
    Eligible,
    Built(u8),
}

/// Per-source work for the whole execution, including loop restarts.
/// "rows" is a cost estimate only. It cannot terminate a scan.
struct FormNode {
    id: i32,
    rows: u64,
    scan: Option<u32>,
    charged: bool,
    catalog: CatalogUse,
    hash_build: bool,
    extra: bool,
    opens: Option<(u64, bool)>,
}

// A blocking sort must consume all its input. Above it, left lookups
// without a post-join qual retain at least one row per driving tuple.
// Price only bounded, cheap index trees on the inside of those loops.
// This estimate never changes how many rows the executor can return.
fn page_inner(n: Node<'_>, left: &mut usize) -> Option<()> {
    stack_depth_core::check_stack_depth_or_panic();
    *left = left.checked_sub(1)?;
    let p = n.as_plan()?;
    if form_rows(n)? > 64 || !p.total_cost.is_finite() || !(0.0..=64.0 * RANDOM_PAGE).contains(&p.total_cost) {
        return None;
    }
    if let Some(s) = n.as_index_scan() { return (!s.indexqual.is_nil()).then_some(()); }
    if let Some(s) = n.as_index_only_scan() { return (!s.indexqual.is_nil()).then_some(()); }
    if n.as_nest_loop().is_some() {
        page_inner(p.righttree?, left)?;
    } else if !(n.as_memoize().is_some() || n.as_group().is_some() || n.as_sort().is_some()
        || n.as_agg().is_some_and(|a| a.groupingSets.is_nil()))
    {
        return None;
    }
    page_inner(p.lefttree?, left)
}

impl Walk<'_, '_, '_> {
    fn sorted_page(&self, graph: &gravity_decompose::PipelineGraph<'_>, lowered: &gravity_lower::Lowered)
        -> Option<gravity_backend::PagePrice> {
        use gravity_decompose::{Op, Source, ops::{limit_bounds, page_rows}};
        use types_nodes::{jointype::JoinType, nodes_enums::LimitOption};
        let pipes = &lowered.descs.pipelines;
        if self.pstmt.parallelModeNeeded || !self.pstmt.subplans.is_nil()
            || pipes.len() < 2 || graph.pipelines.len() != pipes.len() || graph.root as usize != pipes.len() - 1
            || !graph.init_plans.is_empty() || !graph.refills.is_empty() || !graph.unions.is_empty()
            || lowered.funcs.len() != pipes.len() || lowered.ir.funcs.len() != pipes.len()
        {
            return None;
        }
        let lim = self.pstmt.planTree?.as_limit()?;
        let (count, offset) = limit_bounds(lim);
        let page = page_rows(count, offset, lim.limitOption != LimitOption::LIMIT_OPTION_COUNT)?;
        if page > 64 || pipes.iter().enumerate().any(|(i, p)| p.post || p.pass_of != u16::MAX || p.rows_of as usize != i
            || i != 0 && p.predicted_rows.max(p.build_rows) > page * 2)
        {
            return None;
        }
        let first = &graph.pipelines[0];
        let Source::Range { scanrelid, .. } = &first.source else { return None };
        if !first.ops.iter().any(|op| matches!(op, Op::Sort(_))) { return None; }
        let mut node = lim.plan.lefttree?;
        let mut left = 128;
        node.as_nest_loop()?;
        while let Some(j) = node.as_nest_loop() {
            let p = &j.join.plan;
            if j.join.jointype != JoinType::JOIN_LEFT || !p.qual.is_nil() { return None; }
            page_inner(p.righttree?, &mut left)?;
            node = p.lefttree?;
        }
        let scan = node.as_sort()?.plan.lefttree?.as_seq_scan()?.scan.scanrelid;
        if scan != u32::from(*scanrelid) { return None; }
        let read = self.scan_rows(scan).0.max(pipes[0].predicted_rows.max(pipes[0].build_rows));
        // Allow for a rescan of the entire page. The caller independently
        // checks the measured IR size, calls and initial compilation cost.
        Some(gravity_backend::PagePrice::SortedPage { read, visits: page * 2 })
    }
}

fn form_rows(n: Node<'_>) -> Option<u64> {
    let rows = n.as_plan()?.plan_rows;
    (rows.is_finite() && rows >= 0.0).then_some((rows.ceil() as u64).max(1))
}

fn form_bitmap(n: Node<'_>, times: u64, out: &mut Vec<FormNode>) -> Option<u64> {
    stack_depth_core::check_stack_depth_or_panic();
    let estimate = form_rows(n)?;
    let read = if let Some(b) = n.as_bitmap_index_scan() {
        if b.indexqual.is_nil() {
            return None;
        }
        estimate
    } else {
        let arms = n.as_bitmap_or().map(|b| &b.bitmapplans)
            .or_else(|| n.as_bitmap_and().map(|b| &b.bitmapplans))?;
        let sum = arms.iter().try_fold(0u64, |v, x| v.checked_add(form_bitmap(x, times, out)?))?;
        estimate.max(sum)
    };
    // The bitmap tree has a single heap source. Its index and boolean
    // nodes appear in that pipeline's node_ops, with their own plan ids.
    let rows = read.checked_mul(2)?.checked_mul(times)?;
    out.push(FormNode { id: n.as_plan()?.plan_node_id, rows, scan: None, charged: false, catalog: CatalogUse::Other, hash_build: false, extra: false, opens: None }); // alloc: Cold
    Some(read)
}

impl<'p> Walk<'_, 'p, '_> {
    // Require a scalar driving probe, not just a Limit over a broad scan.
    fn form_driver(&self, mut n: Node<'p>, facts: &impl gravity_decompose::catalog::Facts,
        owners: &mut Vec<(i32, bool)>,
    ) -> Option<()> {
        use gravity_decompose::catalog::rows::probe_rows;
        use types_nodes::jointype::JoinType::{JOIN_INNER, JOIN_LEFT};
        loop {
            let p = n.as_plan()?;
            if form_rows(n)? > 1 {
                return None;
            }
            if n.as_result().is_some() {
                owners.push((p.plan_node_id, false)); // alloc: Cold
                if p.lefttree.is_none() { return Some(()); }
            } else if let Some(j) = n.as_nest_loop() {
                owners.push((p.plan_node_id, true)); // alloc: Cold
                if !matches!(j.join.jointype, JOIN_LEFT | JOIN_INNER) {
                    return None;
                }
            } else if n.as_agg().is_some_and(|a| a.aggstrategy == gravity_decompose::ops::shared::agg::AGG_PLAIN
                && a.groupingSets.is_nil())
            {
                return Some(());
            } else if n.as_limit().is_none() && n.as_sort().is_none() {
                return (probe_rows(facts, n)? == 1).then_some(());
            }
            n = p.lefttree?;
        }
    }


    // A right join with a unique outer key can emit at most one
    // match per preserved tuple, including in the unmatched drain.
    // A unique inner alone says nothing about outer duplicates.
    fn page_join(&self, n: Node<'p>, facts: &impl gravity_decompose::catalog::Facts) -> Option<u64> {
        use gravity_decompose::catalog::KeyBind;
        use types_nodes::{jointype::JoinType, primnodes::{INNER_VAR, OUTER_VAR}};
        let j = join_of(n)?;
        let (l, r) = (j.plan.lefttree?, j.plan.righttree?);
        let merge = n.as_merge_join();
        let keys = if let Some(h) = n.as_hash_join() {
            r.as_hash()?;
            &h.hashclauses
        } else {
            &merge?.mergeclauses
        };
        if keys.len() != 1 { return None; }
        let probe = form_rows(l)?;
        let build = form_rows(r)?;
        let pairs = match j.jointype {
            JoinType::JOIN_INNER | JoinType::JOIN_LEFT if j.inner_unique => probe,
            JoinType::JOIN_RIGHT => {
                let op = keys.nth(0).as_op_expr()?;
                if op.opno != 96 || op.inputcollid != 0 || op.args.len() != 2 { return None; }
                let a = op.args.nth(0).as_var()?;
                let b = op.args.nth(1).as_var()?;
                if a.varno != OUTER_VAR || b.varno != INNER_VAR
                    || [a, b].iter().any(|v| v.varlevelsup != 0 || v.varattno <= 0 || v.vartype != types_core::INT4OID)
                {
                    return None;
                }
                let scan = l.as_seq_scan().map(|v| &v.scan).or_else(|| l.as_index_scan().map(|v| &v.scan))?;
                let col = scan.plan.targetlist.iter().filter_map(|x| x.as_target_entry()).find(|x| x.resno == a.varattno)?;
                let key = col.expr.as_var()?;
                if key.varno as u32 != scan.scanrelid || key.varlevelsup != 0 || key.varattno <= 0
                    || key.vartype != types_core::INT4OID { return None; }
                let i = (scan.scanrelid as usize).checked_sub(1)?;
                if i >= self.pstmt.rtable.len() { return None; }
                let relid = self.pstmt.rtable.nth(i).as_range_tbl_entry()?.relid;
                let eq = KeyBind { col: 0, opno: op.opno, collid: op.inputcollid, nullable: false };
                let mut unique = false;
                facts.indexes_of(relid, &mut |idx| {
                    if !unique && idx.unique && idx.immediate && !idx.partial && idx.keys() == [key.varattno] {
                        unique = facts.unique_bound(idx.indexid, &[eq], false);
                    }
                });
                if !unique { return None; }
                build
            }
            _ => return None,
        };
        // The hash build and probe have separate entries. A merge
        // advances both inputs in its probe entry.
        if merge.is_some() { probe.checked_add(build) } else { Some(pairs) }
    }

    fn form_work(
        &self,
        n: Node<'p>,
        times: u64,
        facts: &impl gravity_decompose::catalog::Facts,
        out: &mut Vec<FormNode>,
        cells: bool,
        direct: bool,
    ) -> Option<()> {
        use gravity_decompose::catalog::rows::probe_rows;
        use types_nodes::jointype::JoinType::{JOIN_INNER, JOIN_LEFT};
        stack_depth_core::check_stack_depth_or_panic();
        let p = n.as_plan()?;
        let mut rows = form_rows(n)?;
        let mut scan = None;
        let mut extra = false;
        let mut opens = None;
        if let Some(s) = scan_of(n) {
            scan = Some(s.scanrelid);
            let read = if n.as_bitmap_heap_scan().is_some() {
                // Bitmap index cardinalities precede heap rechecks and
                // residual filtering. Sum the arms even for intersections.
                form_bitmap(p.lefttree?, times, out)?.checked_mul(2)?
            } else if let Some(one) = probe_rows(facts, n) {
                one.max(1)
            } else if p.qual.is_nil() && (n.as_index_scan().is_some_and(|i| !i.indexqual.is_nil())
                || n.as_index_only_scan().is_some_and(|i| !i.indexqual.is_nil()))
            {
                rows.checked_mul(2)?
            } else if let Some(freq) = self.equality_rows(n) {
                freq
            } else {
                // A residual may hide a relation-sized read.
                self.scan_rows(s.scanrelid).0
            };
            rows = rows.max(read);
        } else if let Some(c) = n.as_cte_scan().filter(|_| cells) {
            let i = usize::try_from(c.ctePlanId).ok()?.checked_sub(1)?;
            if i >= self.pstmt.subplans.len() { return None; }
            // A local predicate can hide a full traversal of this cursor.
            rows = rows.max(form_rows(self.pstmt.subplans.nth(i)?)?);
            extra = true;
        } else if let Some(s) = n.as_values_scan().filter(|_| cells) {
            rows = rows.max(s.values_lists.len() as u64);
            extra = true;
        } else if let Some(fs) = n.as_function_scan().filter(|_| cells) {
            if fs.functions.len() != 1 { return None; }
            let f = fs.functions.nth(0).as_range_tbl_function()?.funcexpr?.as_func_expr()?;
            if f.funcretset {
                // Built-in unnest over a one-dimensional array constructor.
                // The array expression may be parameterized. Its arity is
                // fixed before the scan's own predicate is applied.
                if f.funcid != 2331 || f.args.len() != 1 { return None; }
                let a = strip(f.args.nth(0)).as_array_expr()?;
                if a.multidims { return None; }
                rows = rows.max(a.elements.len() as u64);
            }
            extra = true;
        } else if let Some(s) = n.as_subquery_scan().filter(|_| cells) {
            let child = s.subplan?;
            rows = rows.max(form_rows(child)?);
            self.form_work(child, times, facts, out, cells, direct)?;
        } else if !cells && direct && times == 1 && self.pstmt.subplans.is_nil()
            && (n.as_hash_join().is_some() || n.as_merge_join().is_some())
        {
            rows = rows.max(self.page_join(n, facts)?);
            self.form_work(p.lefttree?, times, facts, out, cells, direct)?;
            self.form_work(p.righttree?, times, facts, out, cells, direct)?;
        } else if let Some(j) = n.as_hash_join().filter(|_| cells) {
            let (l, r) = (p.lefttree?, p.righttree?);
            if j.join.jointype != JOIN_INNER || r.as_hash().is_none() || form_rows(r)? > 1 {
                return None;
            }
            rows = rows.max(form_rows(l)?);
            self.form_work(l, times, facts, out, cells, direct)?;
            self.form_work(r, times, facts, out, cells, direct)?;
        } else if let Some(j) = n.as_nest_loop() {
            if !matches!(j.join.jointype, JOIN_LEFT | JOIN_INNER)
                && !(cells && j.join.jointype == types_nodes::jointype::JoinType::JOIN_SEMI)
                && !(self.pstmt.subplans.is_nil() && matches!(j.join.jointype,
                    types_nodes::jointype::JoinType::JOIN_SEMI | types_nodes::jointype::JoinType::JOIN_ANTI))
            {
                return None;
            }
            let (l, r) = (p.lefttree?, p.righttree?);
            let outer = form_rows(l)?;
            if cells && direct && times == 1 && outer == 1 {
                // A join-qual subplan may run on every candidate pair.
                opens = Some((rows.max(outer.checked_mul(form_rows(r)?)?), true));
            }
            self.form_work(l, times, facts, out, cells, direct)?;
            self.form_work(r, times.checked_mul(outer)?, facts, out, cells, cells && direct)?;
            // map_catalog can turn an immediate unique dimension
            // under a Nest into a separate build and a hash probe. Keep
            // the full physical scan, even when it has a residual filter.
            if !cells && j.join.inner_unique && matches!(j.join.jointype, JOIN_LEFT | JOIN_INNER)
                && r.as_seq_scan().is_some()
            {
                let source = out.last_mut()?;
                if source.id != r.as_plan()?.plan_node_id || source.scan.is_none() {
                    return None;
                }
                source.catalog = CatalogUse::Eligible;
            }
            if !j.join.inner_unique {
                rows = rows.max(outer.checked_mul(form_rows(r)?)?);
            }
        } else if !cells && n.as_memoize().is_some() {
            // A memoized unique lookup can emit at most one row per key.
            // Price *every* call as a miss, including after purges, with
            // the same outer multiplicity as the ordinary nested probe.
            let child = p.lefttree?;
            if p.righttree.is_some() || !p.qual.is_nil() || !p.initPlan.is_nil()
                || !(child.as_index_scan().is_some() || child.as_index_only_scan().is_some())
                || probe_rows(facts, child)? != 1
            {
                return None;
            }
            self.form_work(child, times, facts, out, cells, direct)?;
        } else if n.as_result().is_some() {
            if let Some(l) = p.lefttree {
                self.form_work(l, times, facts, out, cells, direct)?;
            }
        } else if n.as_sort().is_some() || n.as_group().is_some()
            // Price the whole child on every rescan, even if the spool can rewind.
            || self.pstmt.subplans.is_nil() && n.as_material().is_some()
            || (cells || direct && self.pstmt.subplans.is_nil()) && n.as_hash().is_some()
            || cells && n.as_unique().is_some()
            || n.as_limit().is_some() || n.as_window_agg().is_some()
            || n.as_agg().is_some_and(|a| a.groupingSets.is_nil())
        {
            let l = p.lefttree?;
            if cells && direct && times == 1 && n.as_agg().is_some() && form_rows(l)? == 1 {
                opens = Some((rows, false));
            }
            self.form_work(l, times, facts, out, cells, direct)?;
        } else {
            return None;
        }
        rows = rows.checked_mul(times)?;
        if rows == u64::MAX {
            return None;
        }
        out.push(FormNode { id: p.plan_node_id, rows, scan, charged: false, catalog: CatalogUse::Other, hash_build: n.as_hash().is_some(), extra, opens }); // alloc: Cold
        Some(())
    }

    fn form_entries(&self, graph: &gravity_decompose::PipelineGraph<'_>, lowered: &gravity_lower::Lowered)
        -> Option<Vec<u64>> {
        let pipes = &lowered.descs.pipelines;
        // This path is disjoint from independent entries. Extra IR
        // functions must be shared bodies of materialized scalar readers.
        let cells = lowered.funcs.len() < lowered.ir.funcs.len()
            && self.pstmt.planTree?.as_result().is_some_and(|r|
                r.plan.lefttree.is_none() && r.plan.righttree.is_none())
            && graph.init_plans.iter().any(|s| s.slot.is_some());
        // A terminal descriptor may replace its row estimate and lose
        // rows_of. With a single source, entry and pipeline the mapping
        // is unambiguous. Account for both the graph and the new estimate.
        let sole = self.pstmt.subplans.is_nil() && pipes.len() == 1;
        if pipes.len() != lowered.funcs.len() || !cells && lowered.funcs.len() != lowered.ir.funcs.len()
            || graph.pipelines.len() != pipes.len()
            || !graph.refills.is_empty() || !graph.unions.is_empty()
            || pipes.iter().enumerate().any(|(i, p)| p.post || p.pass_of != u16::MAX
                || p.rows_of as usize != i && !(sole && p.rows_of == u16::MAX)
                || p.source_of != u16::MAX && p.source_of as usize != i
                || p.build_of != u16::MAX && p.build_of as usize != i)
        {
            return None;
        }
        let facts = gravity_hosts::facts::RelcacheFacts::new(self.mcx);
        let mut owners = Vec::new(); // alloc: Cold
        if self.pstmt.subplans.is_nil() {
            use gravity_decompose::ops::{limit_bounds, page_rows};
            use types_nodes::nodes_enums::LimitOption;
            // A bounded page without reruns needs no scalar driver.
            // Charge the reads under the limit, including bitmap arms
            // and every restart of the inner side of a nested loop.
            let lim = self.pstmt.planTree?.as_limit()?;
            let (count, offset) = limit_bounds(lim);
            if !graph.init_plans.is_empty()
                || page_rows(count, offset, lim.limitOption != LimitOption::LIMIT_OPTION_COUNT)? > 64
            { return None; }
            if !graph.reruns.is_empty() {
                self.form_driver(self.pstmt.planTree?, &facts, &mut owners)?;
            }
        } else {
            self.form_driver(self.pstmt.planTree?, &facts, &mut owners)?;
        }
        let mut reopened = Vec::new(); // alloc: Cold
        if !cells && !graph.reruns.is_empty() {
            // Only a Nest on the main scalar driver or a row sublink
            // attached to that same spine can reopen a priced entry.
            // No repeat under an inner branch, another subplan, a join
            // qual or an aggregate. Charge kept entries as ordinary ones.
            owners.sort_unstable_by_key(|&(id, _)| id);
            reopened.resize(pipes.len(), false);
            for set in graph.reruns.iter() {
                let i = owners.binary_search_by_key(&set.node_id, |&(id, _)| id).ok()?;
                let sub = usize::try_from(set.plan_id).ok()?;
                if sub == 0 && !owners[i].1 || sub > self.pstmt.subplans.len() {
                    return None;
                }
                for &id in set.pipelines.iter() {
                    if core::mem::replace(reopened.get_mut(usize::from(id))?, true) {
                        return None;
                    }
                }
            }
        }
        let mut nodes = Vec::new(); // alloc: Cold
        let root = self.pstmt.planTree?;
        self.form_work(root, 1, &facts, &mut nodes, cells, cells || graph.reruns.is_empty())?;
        let mut once = Vec::new(); // alloc: Cold
        if cells {
            once.resize(self.pstmt.subplans.len(), false);
            let top = root.as_plan()?.plan_node_id;
            for init in graph.init_plans.iter().filter(|e| e.attach == top) {
                let k = usize::try_from(init.plan_id).ok()?.checked_sub(1)?;
                *once.get_mut(k)? = true;
            }
        }
        for (i, sub) in self.pstmt.subplans.iter().enumerate() {
            if let Some(s) = sub {
                self.form_work(s, 1, &facts, &mut nodes, cells, cells && once[i])?;
            }
        }
        nodes.sort_unstable_by_key(|p| p.id);
        if nodes.windows(2).any(|w| w[0].id == w[1].id) {
            return None;
        }
        let mut counts = Vec::new(); // alloc: Cold
        if cells {
            counts.resize(pipes.len(), 1u64);
            for set in graph.reruns.iter() {
                // Only an owner in a once-only tree with one driving
                // input may reopen an entry. Pay the initial pass AND
                // a rescan per candidate, compounding nested sets.
                let i = nodes.binary_search_by_key(&set.node_id, |x| x.id).ok()?;
                let (pairs, nest) = nodes[i].opens?;
                if set.plan_id == 0 && !nest { return None; }
                let calls = if set.plan_id == 0 { 1 } else { pairs };
                for &id in set.pipelines.iter() {
                    let c = counts.get_mut(usize::from(id))?;
                    *c = c.checked_mul(calls.checked_add(1)?)?;
                }
            }
        }
        let mut visits = Vec::with_capacity(pipes.len()); // alloc: Cold
        for (i, p) in pipes.iter().enumerate() {
            let q = graph.pipelines.get(i)?;
            // The initial pass and one reopen by a single-row driver.
            let factor = if cells { counts[i] }
                else if self.pstmt.subplans.is_nil() && reopened.get(i) == Some(&true) { 2 } else { 1 };
            let visits_here = form_pipeline(q, &mut nodes, cells)?.max(p.predicted_rows).max(p.build_rows).checked_mul(factor)?;
            visits.push(visits_here); // alloc: Cold
        }
        if nodes.iter().any(|n| matches!(n.catalog, CatalogUse::Built(_))) {
            return None;
        }
        nodes.iter().all(|x| x.scan.is_none() && !x.extra || x.charged).then_some(visits)
    }
}

fn form_pipeline(q: &gravity_decompose::PipelineNode<'_>, nodes: &mut [FormNode], cells: bool) -> Option<u64> {
    use gravity_decompose::{Op, Source, join::JoinDesc, ops::shared::subplan::SubForm};
    stack_depth_core::check_stack_depth_or_panic();
    let lookup = |id: i32| nodes.binary_search_by_key(&id, |x| x.id).ok();
    let found = lookup(q.node_id);
    let mut rows = q.desc.predicted_rows.max(q.desc.build_rows).max(1);
    let mut builds_hash = false;
    for n in q.node_ops.iter() {
        let at = &nodes[lookup(n.node_id)?];
        builds_hash |= at.hash_build;
        rows = rows.max(at.rows);
    }
    if let Some(id) = found { rows = rows.max(nodes[id].rows); }
    match &q.source {
        Source::Range { scanrelid, .. } | Source::Index { scanrelid, .. } | Source::Bitmap { scanrelid, .. } => {
            let src = &mut nodes[found?];
            if src.scan != Some(u32::from(*scanrelid)) {
                return None;
            }
            src.charged = true;
        }
        Source::Values { .. } if cells => {
            if !nodes[found?].extra { return None; }
            nodes[found?].charged = true;
        }
        Source::Const | Source::Breaker { .. } => {
            if let Some(i) = found.filter(|&i| nodes[i].extra) { nodes[i].charged = true; }
        }
        _ => return None,
    }
    let input = rows;
    for op in q.ops.iter() {
        match op {
            Op::Join(JoinDesc::Nest { inner, .. }) => {
                rows = rows.max(form_pipeline(inner, nodes, cells)?);
            }
            Op::SubPlan(sp) => {
                if let SubForm::Nested { inner } = &sp.form {
                    if !matches!(sp.site, gravity_decompose::ops::shared::subplan::SubSite::Row)
                        && (!cells || matches!(sp.site, gravity_decompose::ops::shared::subplan::SubSite::Values))
                    {
                        return None;
                    }
                    rows = rows.max(input.checked_mul(form_pipeline(inner, nodes, cells)?)?);
                }
            }
            Op::Join(JoinDesc::Build { .. }) if !cells && builds_hash => {}
            Op::Join(JoinDesc::Probe { catalog: false, .. } | JoinDesc::Drain { .. } | JoinDesc::Merge { .. }) if !cells => {}
            Op::Join(JoinDesc::Build { keys, decls, .. }) if !cells => {
                let i = found?;
                if !matches!(&q.source, Source::Range { .. }) || !nodes[i].charged
                    || nodes[i].catalog != CatalogUse::Eligible || keys.len() != 1 || decls.len() != 1
                {
                    return None;
                }
                let slot = q.desc.produces()?;
                nodes[i].catalog = CatalogUse::Built(slot);

            }
            Op::Join(JoinDesc::Probe { slot, jointype, keys, clauses, inner_node,
                catalog: true, unique: true, outer_first: true, .. }) if !cells => {
                use types_nodes::jointype::JoinType::{JOIN_INNER, JOIN_LEFT};
                let i = nodes.binary_search_by_key(inner_node, |n| n.id).ok()?;
                if nodes[i].catalog != CatalogUse::Built(*slot) || !matches!(*jointype, JOIN_LEFT | JOIN_INNER)
                    || keys.len() != 1 || clauses.len() != 1
                {
                    return None;
                }
                nodes[i].catalog = CatalogUse::Other;

            }
            Op::Srf(_) | Op::FirstOfRun(_) | Op::Join(JoinDesc::Build { .. })
                | Op::Join(JoinDesc::Probe { jointype: types_nodes::jointype::JoinType::JOIN_INNER, .. }) if cells => {}
            Op::Join(JoinDesc::Memo { .. }) if !cells => {}
            Op::Join(JoinDesc::Spool) | Op::Filter(_) | Op::Gate(_) | Op::Project(_) | Op::Limit { .. } | Op::Sort(_)
                | Op::Window(_) | Op::GroupRun(_) => {}
            _ => return None,
        }
    }
    Some(rows)
}

impl<'p> Walk<'_, 'p, '_> {
    // Charge a leading scan ending directly at the page, possibly with
    // point lookups and a single sort. A sort or a rejecting join can
    // consume the whole scan, including every non-matching input row.
    fn scan_page(&self, graph: &gravity_decompose::PipelineGraph<'_>, lowered: &gravity_lower::Lowered)
        -> Option<Vec<(u32, u64)>> {
        use gravity_decompose::{Op, Source, catalog::rows::probe_rows, ops::{limit_bounds, page_rows}};
        use types_nodes::{CmdType, jointype::JoinType, nodes_enums::LimitOption};

        let ps = self.pstmt;
        let pipes = &lowered.descs.pipelines;
        let n = pipes.len();
        if !(1..=2).contains(&n) || ps.commandType != CmdType::CMD_SELECT || ps.hasModifyingCTE
            || !ps.rowMarks.is_nil() || !ps.subplans.is_nil() || super::width::forced_width().is_some()
            || !graph.reruns.is_empty() || !graph.refills.is_empty() || !graph.unions.is_empty()
            || graph.pipelines.len() != n || lowered.ir.funcs.len() != n || lowered.funcs.len() != n
        {
            return None;
        }
        let lim = ps.planTree?.as_limit()?;
        let (count, offset) = limit_bounds(lim);
        let page = page_rows(count, offset, lim.limitOption != LimitOption::LIMIT_OPTION_COUNT)?;
        let budget = gravity_backend::tier0_cap(&lowered.ir);
        if page > budget { return None; }
        let mut node = lim.plan.lefttree?;
        let mut sort = None;
        let mut stream = true;
        let facts = gravity_hosts::facts::RelcacheFacts::new(self.mcx);
        loop {
            let p = node.as_plan()?;
            if node.as_sort().is_some() {
                if sort.replace(p.plan_node_id).is_some() { return None; }
                stream = false;
            } else if let Some(j) = node.as_nest_loop() {
                if !matches!(j.join.jointype, JoinType::JOIN_LEFT | JoinType::JOIN_INNER) || !j.join.inner_unique { return None; }
                let mut inner = p.righttree?;
                while inner.as_memoize().is_some() || inner.as_material().is_some() {
                    inner = inner.as_plan()?.lefttree?;
                }
                if probe_rows(&facts, inner)? != 1 { return None; }
                stream &= j.join.jointype == JoinType::JOIN_LEFT && p.qual.is_nil();
            } else if node.as_result().is_some_and(|r| r.resconstantqual.is_none()) {
                stream &= p.qual.is_nil();
            } else {
                break;
            }
            node = p.lefttree?;
        }
        if sort.is_some() != (n == 2) { return None; }
        let p = node.as_plan()?;
        let scan = scan_of(node)?.scanrelid;
        let heap = node.as_seq_scan().is_some();
        let qual = if let Some(s) = node.as_index_scan() {
            !s.indexqual.is_nil()
        } else if let Some(s) = node.as_index_only_scan() {
            !s.indexqual.is_nil()
        } else if heap { false } else { return None };
        let visits = if let Some(rows) = probe_rows(&facts, node) {
            rows
        } else if stream && p.qual.is_nil() {
            page
        } else {
            let available = if qual { self.equality_rows(node)? } else { self.scan_rows(scan).0 };
            if stream && !qual {
                available.min(filtered_prefix(page, p.plan_rows, available)?)
            } else { available }
        }.max(1);
        if visits > budget { return None; }
        let mut charges = Vec::with_capacity(n); // alloc: Cold
        for (i, (&entry, desc)) in lowered.funcs.iter().zip(pipes.iter()).enumerate() {
            if entry.index() != i || desc.post || desc.pass_of != u16::MAX || desc.predicted_rows.max(desc.build_rows) > budget {
                return None;
            }
            let q = graph.pipelines.get(i)?;
            if q.union.is_some() { return None; }
            match &q.source {
                Source::Range { scanrelid, .. } if i == 0 && heap && u32::from(*scanrelid) == scan => (),
                Source::Index { scanrelid, .. } if i == 0 && !heap && u32::from(*scanrelid) == scan => (),
                Source::Breaker { .. } if i == 1 && Some(q.node_id) == sort => (),
                _ => return None,
            }
            if i == 0 && (q.node_id != p.plan_node_id || desc.source_of != 0 && desc.source_of != u16::MAX) { return None; }
            if i + 1 == n && (!matches!(desc.ends_in, gravity_program::End::Sink) || !q.ops.iter().any(|op| matches!(op, Op::Limit { .. }))) {
                return None;
            }
            let lines = lowered.ir.func(entry).blocks.iter().map(|b| b.insts.len() + 1).sum::<usize>();
            charges.push((u32::try_from(lines).ok()?, visits.max(desc.predicted_rows).max(desc.build_rows))); // alloc: Cold
        }
        Some(charges)
    }
}
