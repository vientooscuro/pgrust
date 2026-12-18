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
            most = most.max(gravity_decompose::catalog::rows::probe_rows(&facts, n).unwrap_or(tuples));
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
        .or_else(|| walk.equality_sites(outer, graph, lowered, budget));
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
