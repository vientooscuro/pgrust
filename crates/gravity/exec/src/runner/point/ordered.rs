//! LIMIT over a single int4 sort key. Restrict the direct sort to at most
//! two heap blocks and recheck the size when a prepared plan is rebound.
use mcx::{Mcx, PgBox, PgVec};
use types_core::{ForkNumber, Oid, INT4OID};
use types_error::PgResult;
use types_nodes::list::NodeList;
use types_nodes::plannodes::PlannedStmt;
use types_nodes::primnodes::Var;
use types_nodes::{Node, NodeTag};
use types_portal::params::ParamExternData;
use types_rel::Relation;
use types_slot::{SlotData, TupleSlotKind};

use super::{rel, select, small};

pub(super) struct Shape<'p> {
    pub relid: Oid,
    pub tlist: &'p NodeList<'p>,
    pub count: u16,
    key: Key,
}

#[derive(Clone, Copy)]
pub(super) struct Key {
    attno: i16,
    desc: bool,
    nulls_first: bool,
}

pub(super) fn key<'p>(child: Node<'p>, base: impl FnOnce(&'p Var<'p>) -> Option<i16>) -> Option<Key> {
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
    select::identity_projection(&sort.plan, input)?;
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
    let input = child.as_sort()?.plan.lefttree?;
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
        || !plan.targetlist.iter().all(|t| t.as_target_entry().is_some_and(select::entry))
    {
        return None;
    }
    let (relid, _) = select::plain_relation(p, scan).ok()?;
    let key = key(child, |v| (v.varno == scan.scanrelid as i32 && v.varlevelsup == 0).then_some(v.varattno))?;
    Some(Shape { relid, tlist: &plan.targetlist, count: count as u16, key })
}

type Row<'m> = (i64, heaptuple::HeapTuple<'m>);
pub(super) struct Scan<'m> {
    input: Option<PgBox<'m, small::Scan<'m>>>,
    rows: PgVec<'m, Row<'m>>,
    slot: SlotData<'m>,
    attno: i32,
    desc: bool,
    nulls_first: bool,
    count: usize,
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

impl<'m> Scan<'m> {
    pub(super) fn begin(mcx: Mcx<'m>, heap: &Relation<'m>, s: &Shape<'_>) -> PgResult<Option<PgBox<'m, Self>>> {
        Self::begin_key(mcx, heap, s.key, s.count)
    }

    pub(super) fn begin_key(mcx: Mcx<'m>, heap: &Relation<'m>, key: Key, count: u16) -> PgResult<Option<PgBox<'m, Self>>> {
        if rel::table_refusal(heap).is_some()
            || !(0..=2).contains(&heap.rd_rel.relpages)
            || !heap
                .rd_att
                .attrs
                .get(key.attno as usize - 1)
                .is_some_and(|a| !a.attisdropped && a.atttypid == INT4OID && a.attbyval && a.attlen == 4)
            || bufmgr_seams::relation_get_number_of_blocks_in_fork::call(heap, ForkNumber::MAIN_FORKNUM)? > 2
        {
            return Ok(None);
        }
        let input = small::Scan::begin_checked(mcx, heap, 0, 0)?;
        let slot = exectuples::make_tuple_table_slot(mcx, TupleSlotKind::HeapTuple, Some(heap.rd_att.clone()));
        let scan = Self {
            input: Some(input),
            rows: PgVec::new_in(mcx),
            slot,
            attno: i32::from(key.attno),
            desc: key.desc,
            nulls_first: key.nulls_first,
            count: usize::from(count),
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
        if let Some(row) = input.next()? {
            let mut null = false;
            let key = exectuples::slot_getattr(row, self.attno, &mut null);
            let k = rank(key.as_i32(), null, self.desc, self.nulls_first);
            self.rows
                .try_reserve(1)
                .map_err(|_| self.mcx.oom((self.rows.len() + 1) * core::mem::size_of::<Row<'m>>()))?;
            self.rows.push((k, exectuples::exec_copy_slot_heap_tuple(row, self.mcx, self.mcx)?));
            return Ok(true);
        }
        self.input = None;
        // Keep only the first page. Ties have no additional sort key.
        if self.rows.len() > self.count {
            self.rows.select_nth_unstable_by_key(self.count, |r| r.0);
            self.rows.truncate(self.count);
        }
        self.rows.sort_unstable_by_key(|r| core::cmp::Reverse(r.0));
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
