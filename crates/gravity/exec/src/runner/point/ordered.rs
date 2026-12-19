//! LIMIT over a single int4 sort key. Recheck the size and the memory
//! budget when a prepared plan is rebound.
use mcx::{Mcx, PgBox, PgVec};
use types_core::{ Oid, INT4OID};
use types_error::PgResult;
use types_nodes::plannodes::PlannedStmt;
use types_nodes::primnodes::Var;
use types_nodes::{Node, NodeTag};
use types_portal::params::ParamExternData;
use types_rel::Relation;
use types_slot::{SlotData, TupleSlotKind};

use super::{rel, select, small};

pub(super) struct Shape<'p> {
    pub relid: Oid,
    pub tlist: &'p [Node<'p>],
    pub count: u16,
    key: Key,
    hidden: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Key {
    attno: i16,
    desc: bool,
    nulls_first: bool,
}

pub(super) fn key<'p>(child: Node<'p>, projection: bool, base: impl FnOnce(&'p Var<'p>) -> Option<i16>) -> Option<Key> {
    if child.node_tag() != NodeTag::T_Sort {
        return None;
    }
    let sort = child.as_sort()?;
    if sort.numCols != 1
        || sort.collations != [0]
        || sort.sortColIdx.len() != 1
        || sort.nullsFirst.len() != 1
        || sort.sortOperators.len() != 1
        || sort.plan.async_capable
        || sort.plan.parallel_aware
        || !sort.plan.qual.is_nil()
        || sort.plan.righttree.is_some()
        || !sort.plan.initPlan.is_nil()
    {
        return None;
    }
    let input = sort.plan.lefttree?;
    select::identity_projection(&sort.plan, input, projection)?;
    let plan = input.as_plan()?;
    let slot = usize::try_from(sort.sortColIdx[0]).ok()?.checked_sub(1)?;
    let te = plan.targetlist.as_slice().get(slot)?.as_target_entry()?;
    let col = te.expr.as_var()?;
    if te.resno != sort.sortColIdx[0] || col.vartype != INT4OID || col.varcollid != 0 {
        return None;
    }
    let desc = match sort.sortOperators[0] {
        97 => false,
        521 => true,
        _ => return None,
    };
    let attno = base(col)?;
    (attno > 0).then_some(Key { attno, desc, nulls_first: sort.nullsFirst[0] })
}

pub(super) fn shape<'p>(p: &'p PlannedStmt<'p>, params: &[ParamExternData]) -> Option<Shape<'p>> {
    let root = p.planTree?;
    let child = root.as_limit()?.plan.lefttree?;
    let sort = child.as_sort()?;
    let input = sort.plan.lefttree?;
    if input.node_tag() != NodeTag::T_SeqScan {
        return None;
    }
    let (_, count @ 1..=64) = select::fixed_limit(root, params)? else {
        return None;
    };
    let scan = &input.as_seq_scan()?.scan;
    let plan = &scan.plan;
    if !plan.qual.is_nil()
        || plan.lefttree.is_some()
        || plan.righttree.is_some()
        || !plan.initPlan.is_nil()
        || plan.parallel_aware
        || plan.targetlist.is_nil()
    {
        return None;
    }
    let (relid, _) = select::plain_relation(p, scan).ok()?;
    let key = key(child, false, |v| (v.varno == scan.scanrelid as i32 && v.varlevelsup == 0).then_some(v.varattno))?;
    // The only junk position allowed is the trailing int4 key validated
    // above. Both projections, including the junk bit, must be identities.
    let all = plan.targetlist.as_slice();
    let (last, rest) = all.split_last()?;
    let hidden = last.as_target_entry()?.resjunk;
    let tlist = if hidden {
        if rest.is_empty() || sort.gravity_rewrite.is_some()
            || usize::try_from(sort.sortColIdx[0]).ok()? != all.len()
        {
            return None;
        }
        rest
    } else {
        all
    };
    if !tlist.iter().all(|t| t.as_target_entry().is_some_and(select::entry)) {
        return None;
    }
    Some(Shape { relid, tlist, count: count as u16, key, hidden })
}

type Row<'m> = (i64, heaptuple::HeapTuple<'m>);
pub(super) struct Scan<'m> {
    input: Option<PgBox<'m, small::Scan<'m>>>,
    rows: PgVec<'m, Row<'m>>,
    slot: SlotData<'m>,
    attno: i32,
    pub(super) not_attno: i32,
    desc: bool,
    nulls_first: bool,
    count: usize,
    hidden: bool,
    mcx: Mcx<'m>,
}

// The output consumes the smallest rank first. i64 holds the negated
// minimum int4 as well as both null sentinels.
fn rank(key: i32, null: bool, desc: bool, nulls_first: bool) -> i64 {
    if null {
        if nulls_first {
            i64::MIN
        } else {
            i64::MAX
        }
    } else if desc {
        -i64::from(key)
    } else {
        i64::from(key)
    }
}

fn sort_page<T>(rows: &mut PgVec<'_, (i64, T)>, count: usize, hidden: bool) {
    if hidden && count <= 64 && rows.len() <= count * 2 {
        // Before tuplesort switches to a bounded heap, match pg_qsort's
        // permutation of equal keys. Sort indexes, not owning heap tuples.
        let mut indexes = [0u8; 128];
        let order = &mut indexes[..rows.len()];
        for (i, slot) in order.iter_mut().enumerate() {
            *slot = i as u8;
        }
        gravity_fn::pg_qsort::pg_qsort(order, |a, b| rows[*a as usize].0.cmp(&rows[*b as usize].0) as i32);
        // Rows leave by pop(). Apply the permutation in place, retiring
        // each cycle by replacing its source indexes with identity.
        let keep = count.min(order.len());
        order[..keep].reverse();
        for start in 0..order.len() {
            let mut i = start;
            while order[i] as usize != start {
                let next = order[i] as usize;
                rows.swap(i, next);
                order[i] = i as u8;
                i = next;
            }
            order[i] = i as u8;
        }
        rows.truncate(keep);
        return;
    }
    if rows.len() > count {
        rows.select_nth_unstable_by_key(count, |r| r.0);
        rows.truncate(count);
    }
    rows.sort_unstable_by_key(|r| core::cmp::Reverse(r.0));
}

impl<'m> Scan<'m> {
    pub(super) fn begin(mcx: Mcx<'m>, heap: &Relation<'m>, s: &Shape<'_>) -> PgResult<Option<PgBox<'m, Self>>> {
        let mut scan = Self::begin_key(mcx, heap, s.key, s.count, false, None)?;
        if let Some(open) = &mut scan {
            open.hidden = s.hidden;
        }
        Ok(scan)
    }

    pub(super) fn begin_key(mcx: Mcx<'m>, heap: &Relation<'m>, key: Key, count: u16, budgeted: bool, filter: Option<(i16, i32)>) -> PgResult<Option<PgBox<'m, Self>>> {
        // A bounded join can have only a few wide outer rows spanning
        // several blocks. Budget for the copies, tuple wrappers and vector
        // capacity, and stay below the synchronized scan threshold.
        let pages = if budgeted {
            (crate::inputs::hash_mem::work_mem_bytes() / (16 * types_core::BLCKSZ as u64)).clamp(2, 16) as u32
        } else {
            2
        };
        if rel::table_refusal(heap).is_some()
            || heap.rd_rel.relpages < 0
            || !heap
                .rd_att
                .attrs
                .get(key.attno as usize - 1)
                .is_some_and(|a| !a.attisdropped && a.atttypid == INT4OID && a.attbyval && a.attlen == 4)
            || !rel::walk_fits(heap, pages)?
        {
            return Ok(None);
        }
        let (attno, value) = filter.unwrap_or((0, 0));
        let input = small::Scan::begin_checked(mcx, heap, attno, value)?;
        let slot = exectuples::make_tuple_table_slot(mcx, TupleSlotKind::HeapTuple, Some(heap.rd_att.clone()));
        let scan = Self {
            input: Some(input),
            rows: PgVec::new_in(mcx),
            slot,
            attno: i32::from(key.attno),
            not_attno: 0,
            desc: key.desc,
            nulls_first: key.nulls_first,
            count: usize::from(count),
            hidden: false,
            mcx,
        };
        PgBox::try_new_in(scan, mcx)
            .map(Some)
            .map_err(|_| mcx.oom_boxed(core::mem::size_of::<Self>()))
    }

    pub(super) fn current(&mut self) -> &mut SlotData<'m> {
        match &mut self.input {
            Some(scan) => &mut scan.slot,
            None => &mut self.slot,
        }
    }

    // Each heap row is retained once. An enclosing lookup can inspect it
    // in input order before the page removes any rows.
    pub(super) fn collect_one(&mut self) -> PgResult<bool> {
        let Some(input) = &mut self.input else { return Ok(false) };
        while let Some(row) = input.next()? {
            let mut null = false;
            // A negated boolean rejects null as well as true. Filter the
            // preserved side before ranking, any projections, and LIMIT.
            if self.not_attno != 0 {
                let value = exectuples::slot_getattr(row, self.not_attno, &mut null);
                if null || value.as_bool() { continue; }
            }
            let key = exectuples::slot_getattr(row, self.attno, &mut null);
            let k = rank(key.as_i32(), null, self.desc, self.nulls_first);
            self.rows
                .try_reserve(1)
                .map_err(|_| self.mcx.oom((self.rows.len() + 1) * core::mem::size_of::<Row<'m>>()))?;
            self.rows.push((k, exectuples::exec_copy_slot_heap_tuple(row, self.mcx, self.mcx)?));
            return Ok(true);
        }
        self.input = None;
        sort_page(&mut self.rows, self.count, self.hidden);
        Ok(false)
    }

    pub(super) fn next(&mut self) -> PgResult<Option<&mut SlotData<'m>>> {
        while self.collect_one()? {}
        cancelpoll::interrupts::check()?;
        let Some((_, row)) = self.rows.pop() else { return Ok(None) };
        exectuples::exec_store_heap_tuple_owned(&mut self.slot, self.mcx, row);
        Ok(Some(&mut self.slot))
    }
}

impl Drop for Scan<'_> {
    fn drop(&mut self) {
        exectuples::exec_clear_tuple(&mut self.slot, self.mcx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use types_nodes::list::NodeList;
    use types_nodes::nodes_enums::{CmdType, LimitOption};
    use types_nodes::parsenodes::{RangeTblEntry, RTEKind};
    use types_nodes::plannodes::{Limit, SeqScan, Sort};
    use types_nodes::primnodes::OUTER_VAR;

    #[test]
    fn ordered_hidden_key_only_skips_the_verified_trailing_column() {
        let ctx = mcx::MemoryContext::new("OrderedKey");
        let m = ctx.mcx();
        let accepted = |junk: [bool; 3], sort_col: i16, ty: Oid, coll: Oid, wrong_root: bool| {
            let target = |outer: bool, wrong: bool| {
                let mut tl = NodeList::nil();
                for (i, hidden) in junk.into_iter().enumerate() {
                    let no = (i + 1) as i16;
                    let att = if outer { no } else { [1, 1, 4][i] };
                    let var = Node::mk_var(m, if outer { OUTER_VAR } else { 1 }, att,
                        if i == 2 { ty } else { INT4OID }, -1, 0, 0).unwrap();
                    let te = Node::mk_target_entry(m, var, no, Some("k"), hidden ^ (wrong && i == 2)).unwrap();
                    tl.lappend(m, te).unwrap();
                }
                tl
            };
            let mut seq = Node::build::<SeqScan>(m).unwrap();
            seq.scan.scanrelid = 1;
            seq.scan.plan.targetlist = target(false, false);
            let mut sort = Node::build::<Sort>(m).unwrap();
            sort.numCols = 1;
            sort.sortColIdx = mcx::slice_borrow_in(m, &[sort_col]).unwrap();
            sort.sortOperators = &[97];
            sort.collations = mcx::slice_borrow_in(m, &[coll]).unwrap();
            sort.nullsFirst = &[false];
            sort.plan.lefttree = Some(seq.seal());
            sort.plan.targetlist = target(true, false);
            let mut limit = Node::build::<Limit>(m).unwrap();
            limit.plan.targetlist = target(true, wrong_root);
            limit.plan.lefttree = Some(sort.seal());
            limit.limitOption = LimitOption::LIMIT_OPTION_COUNT;
            limit.limitCount = Some(Node::mk_const(m, types_core::INT8OID, -1, 0, 8,
                datum::Datum::from_i64(50), false, true).unwrap());
            let mut rte = Node::build::<RangeTblEntry>(m).unwrap();
            rte.rtekind = RTEKind::RTE_RELATION;
            rte.relid = 70_000;
            rte.rellockmode = 1;
            let stmt = PlannedStmt {
                commandType: CmdType::CMD_SELECT, canSetTag: true,
                rtable: NodeList::make1(m, rte.seal()).unwrap(),
                planTree: Some(limit.seal()), ..PlannedStmt::default()
            };
            shape(&stmt, &[]).map(|s| (s.tlist.len(), s.key.attno, s.hidden))
        };
        let trailing = [false, false, true];
        assert_eq!(accepted(trailing, 3, INT4OID, 0, false), Some((2, 4, true)));
        assert_eq!(accepted([false; 3], 3, INT4OID, 0, false), Some((3, 4, false)));
        assert!(accepted([false, true, false], 2, INT4OID, 0, false).is_none());
        assert!(accepted([true, false, true], 3, INT4OID, 0, false).is_none());
        assert!(accepted(trailing, 1, INT4OID, 0, false).is_none());
        assert!(accepted(trailing, 3, types_core::INT8OID, 0, false).is_none());
        assert!(accepted(trailing, 3, INT4OID, 100, false).is_none());
        assert!(accepted(trailing, 3, INT4OID, 0, true).is_none());
    }

    #[test]
    fn ordered_hidden_key_preserves_ranks_and_page_bounds() {
        let ctx = mcx::MemoryContext::new("OrderedTies");
        let keys = [None, Some(4_i32), Some(i32::MIN), None, Some(4), Some(i32::MAX), Some(-2)];
        for (n, bound) in [(0, 4), (1, 4), (10, 50), (16, 8), (17, 8), (128, 64), (129, 64)] {
            for (desc, first) in [(false, false), (false, true), (true, false), (true, true)] {
                let mut rows = PgVec::new_in(ctx.mcx());
                let mut positions = [0usize; 129];
                let expected = &mut positions[..n];
                let key = |i: usize| keys[i % keys.len()];
                for (i, pos) in expected.iter_mut().enumerate() {
                    *pos = i;
                    let k = key(i);
                    rows.push((rank(k.unwrap_or_default(), k.is_none(), desc, first), i));
                }
                gravity_fn::pg_qsort::pg_qsort(expected, |a, b| match (key(*a), key(*b)) {
                    (None, None) => 0,
                    (None, _) => if first { -1 } else { 1 },
                    (_, None) => if first { 1 } else { -1 },
                    (Some(x), Some(y)) => if desc { y.cmp(&x) as i32 } else { x.cmp(&y) as i32 },
                });
                sort_page(&mut rows, bound, true);
                assert_eq!(rows.len(), n.min(bound));
                let mut seen = [false; 129];
                for &want in expected.iter().take(bound) {
                    let (_, got) = rows.pop().unwrap();
                    assert!(!seen[got] && got < n);
                    seen[got] = true;
                    assert_eq!(key(got), key(want));
                    if n <= 2 * bound {
                        assert_eq!(got, want);
                    }
                }
            }
        }
    }
}
