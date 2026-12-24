//! Open the proven inputs together under the portal snapshot. Each
//! probe retains at most one row until a new key is requested.
use mcx::{Mcx, PgBox};
use types_core::{Oid, INT4OID};
use types_error::PgResult;
use types_nodes::plannodes::{IndexScan, PlannedStmt, Scan as BaseScan};
use types_nodes::Node;
use types_portal::params::ParamExternData;
use types_rel::{NoLock, Relation, RELKIND_RELATION};
use types_scan::sdir::ScanDirection;

use super::{column, inner, ordered, probe, rel, scan_relation, select, small, Driver, Inner, Shape, Source};

fn accepts(heap: &Relation<'_>, scan: &BaseScan<'_>) -> bool {
    if rel::table_refusal(heap).is_some() || heap.rd_rel.relkind != RELKIND_RELATION {
        return false;
    }
    attributes(heap, scan.scanrelid as i32, &scan.plan.targetlist)
}

fn attributes(heap: &Relation<'_>, varno: i32, cols: &types_nodes::list::NodeList<'_>) -> bool {
    cols.iter().all(|t| {
        let Some(v) = t.as_target_entry().and_then(|t| t.expr.as_var()) else { return false };
        v.varno == varno && v.varattno > 0
            && valid_attribute(heap, v)
    })
}

fn valid_attribute(heap: &Relation<'_>, v: &types_nodes::primnodes::Var<'_>) -> bool {
    v.varattno > 0 && heap.rd_att.attrs.get(v.varattno as usize - 1).is_some_and(|a| {
        !a.attisdropped && a.atttypid == v.vartype && a.atttypmod == v.vartypmod && a.attcollation == v.varcollid
            && (a.atttypid != INT4OID || a.attbyval && a.attlen == 4)
    })
}

fn accepts_driver(heap: &Relation<'_>, scan: &BaseScan<'_>, shape: &Shape<'_>) -> bool {
    if shape.joins == 0 {
        rel::table_refusal(heap).is_none() && heap.rd_rel.relkind == RELKIND_RELATION
    } else {
        accepts(heap, scan)
    }
}

fn ordinary_page() -> bool {
    !xact::IsolationUsesXactSnapshot() && !xact::IsInParallelMode() && !xact::TransactionStartedDuringRecovery()
        && snapmgr::GetActiveSnapshot().snapshot_type == types_snapshot::SNAPSHOT_MVCC
}

// A bounded heap walk under the portal's snapshot, a serializable one too:
// heapam's scan locks the table before it is sized.
fn bounded_walk() -> bool {
    ordinary_page() || xact::IsolationIsSerializable() && !xact::IsInParallelMode() && !xact::TransactionStartedDuringRecovery()
        && snapmgr::GetActiveSnapshot().snapshot_type == types_snapshot::SNAPSHOT_MVCC
}

// A driver never discards further matches on its key. Keep unique probes
// mandatory on the other side, and for one-row right joins and SSI.
fn page_index(heap: &Relation<'_>, index: &Relation<'_>, i: &select::Shape<'_>, ps: &[ParamExternData], ops: &mut probe::KeyOps) -> bool {
    if !ordinary_page() || !rel::index_of(heap, index) || probe::scan_refusal(index, false).is_some() {
        return false;
    }
    if i.page.is_some() { return true; }
    if i.scan.indexqualorig.len() != 1 || i.scan.indexqualorig.nth(0).node_tag() != types_nodes::NodeTag::T_OpExpr
        || !probe::int4_prefix(heap, index, i.scan)
        || !probe::params_fit(&i.scan.indexqual, ps)
    {
        return false;
    }
    ops[0] = (probe::BT_EQUAL, INT4OID);
    true
}

// A planner estimate of one row, even with inner_unique, is not a proof
// that dropping the rest of an index scan is sound.
fn unique_key(heap: &Relation<'_>, index: &Relation<'_>, s: &IndexScan<'_>) -> bool {
    let op = s.indexqualorig.nth(0).as_op_expr().expect("checked equality");
    let key = op.args.nth(0).as_var().expect("checked column").varattno;
    unique_column(heap, index, key)
}

fn unique_column(heap: &Relation<'_>, index: &Relation<'_>, key: i16) -> bool {
    const INTEGER_OPS: Oid = 1976;
    if !rel::index_of(heap, index) || probe::btree_refusal(index).is_some()
        || index.rd_opfamily.first() != Some(&INTEGER_OPS)
    {
        return false;
    }
    let form = index.rd_index.as_ref().expect("validated btree");
    form.indnkeyatts == 1 && form.indkey.get(0) == Some(&key)
        && heap.rd_att.attrs.get(key as usize - 1).is_some_and(|a| {
            !a.attisdropped && a.atttypid == INT4OID && a.attbyval && a.attlen == 4
        })
}

// A one-page unique dimension is cheaper to read once than to
// rescan per driver row. Copy under the active snapshot on first use.
// Keep the images for the portal lifetime: output values may borrow them.
struct Lookup<'m> {
    attno: i32,
    rows: mcx::PgVec<'m, (i32, heaptuple::HeapTuple<'m>)>,
    ready: bool,
    values: mcx::PgVec<'m, datum::Datum>,
    nulls: mcx::PgVec<'m, bool>,
}

impl<'m> Lookup<'m> {
    fn new(mcx: Mcx<'m>, attno: i16) -> PgResult<PgBox<'m, Self>> {
        let state = Self {
            attno: i32::from(attno),
            rows: mcx::PgVec::new_in(mcx),
            ready: false,
            values: mcx::PgVec::new_in(mcx),
            nulls: mcx::PgVec::new_in(mcx),
        };
        PgBox::try_new_in(state, mcx).map_err(|_| mcx.oom_boxed(core::mem::size_of::<Self>()))
    }

    fn seek(&mut self, mcx: Mcx<'m>, heap: &Relation<'m>, key: i32) -> PgResult<bool> {
        if !self.ready {
            let mut input = small::Scan::begin_checked(mcx, heap, 0, 0)?;
            while let Some(row) = input.next()? {
                let mut null = false;
                let id = exectuples::slot_getattr(row, self.attno, &mut null);
                if !null {
                    self.rows.try_reserve(1).map_err(|_| mcx.oom((self.rows.len() + 1) * core::mem::size_of::<(i32, heaptuple::HeapTuple<'m>)>()))?;
                    self.rows.push((id.as_i32(), exectuples::exec_copy_slot_heap_tuple(row, mcx, mcx)?));
                }
            }
            self.rows.sort_unstable_by_key(|r| r.0);
            let n = heap.rd_att.attrs.len();
            mcx::pgvec_resize(&mut self.values, n, datum::Datum::from_u64(0))?;
            mcx::pgvec_resize(&mut self.nulls, n, true)?;
            self.ready = true;
        }
        let Ok(i) = self.rows.binary_search_by_key(&key, |r| r.0) else { return Ok(false) };
        types_tuple::heap_deform_tuple(&self.rows[i].1, &heap.rd_att, &mut self.values, &mut self.nulls);
        Ok(true)
    }
}

enum Reader<'m> {
    Lookup(PgBox<'m, Lookup<'m>>),
    Index {
        scan: Option<probe::Scan<'m>>,
        _index: Relation<'m>,
        direction: ScanDirection,
    },
    Heap(PgBox<'m, small::Scan<'m>>),
    Ordered(PgBox<'m, ordered::Scan<'m>>),
}

pub(super) struct Input<'m> {
    mcx: Mcx<'m>,
    reader: Reader<'m>,
    heap: Relation<'m>,
    pub(super) source: Source,
    pub(super) present: bool,
    memo: bool,
    last: Option<i32>,
}

impl<'m> Input<'m> {
    fn new(mcx: Mcx<'m>, heap: Relation<'m>, reader: Reader<'m>, source: Source, memo: bool) -> Self {
        Self { mcx, heap, reader, source, present: false, memo, last: None }
    }

    pub(super) fn accepts_var(&self, v: &types_nodes::primnodes::Var<'_>) -> bool {
        valid_attribute(&self.heap, v)
    }

    pub(super) fn driver(mcx: Mcx<'m>, s: &Shape<'_>, ps: &[ParamExternData], filters_rows: bool) -> PgResult<Option<Self>> {
        let (heap, reader) = match &s.driver {
            Driver::Index(i) => {
                let heap = table::table_open(mcx, i.relid, NoLock)?;
                let index = indexam::index_open(mcx, i.scan.indexid, select::index_lockmode(i))?;
                let mut ops: probe::KeyOps = [(0, 0); types_core::fmgr::INDEX_MAX_KEYS as usize];
                if !accepts_driver(&heap, &i.scan.scan, s) { return Ok(None); }
                // The driving key need not be among the columns `accepts_driver` tests.
                if select::relation_refusal(&heap, &index, i, ps, &mut ops)?.or_else(|| select::column_refusal(&heap, i)).is_some() {
                    if s.ssi || s.order.is_some() || super::right_build(s.root) || !page_index(&heap, &index, i, ps, &mut ops)
                        || filters_rows && !rel::small_walk(&heap)?
                    {
                        return Ok(None);
                    }
                }
                if (s.ssi || super::right_build(s.root)) && !probe::ssi_index(&heap, &index, i.scan) { return Ok(None); }
                // A missing inner key can force an unbounded walk before
                // LIMIT. Keep a full index scan on the ordinary path unless
                // the heap also passes the direct scan size guard.
                if filters_rows && i.page.is_some() && !rel::small_walk(&heap)? { return Ok(None); }
                let scan = probe::Scan::begin(mcx, &heap, &index, &i.scan.indexqual, ps, &ops, snapmgr::GetActiveSnapshot())?;
                let direction = if i.scan.indexorderdir < 0 { ScanDirection::BackwardScanDirection } else { ScanDirection::ForwardScanDirection };
                (heap, Reader::Index { scan: Some(scan), _index: index, direction })
            }
            Driver::Heap(base, relid, filter) if s.order.is_some() => {
                let heap = table::table_open(mcx, *relid, NoLock)?;
                if !accepts_driver(&heap, base, s) { return Ok(None); }
                let key = s.order.expect("checked ordered driver");
                let bound = if let Some(h) = filter {
                    let Some(value) = h.key(&heap, ps) else { return Ok(None) };
                    Some((h.attno, value))
                } else { None };
                let budget = s.root.as_hash_join().is_some() || s.joins != 0 && bounded_walk();
                let not_attno = if let Some(v) = s.page_not {
                    if !valid_attribute(&heap, v) { return Ok(None); }
                    let a = &heap.rd_att.attrs[v.varattno as usize - 1];
                    if !a.attbyval || a.attlen != 1 { return Ok(None); }
                    i32::from(v.varattno)
                } else { 0 };
                let Some(mut scan) = ordered::Scan::begin_key(mcx, &heap, key, s.count, budget, bound)? else { return Ok(None) };
                scan.not_attno = not_attno;
                (heap, Reader::Ordered(scan))
            }
            Driver::Heap(base, relid, filter) => {
                let heap = table::table_open(mcx, *relid, NoLock)?;
                if !accepts_driver(&heap, base, s) { return Ok(None); }
                // With no rejecting predicate, LIMIT caps live tuples read.
                // Still stay below the synchronized scan threshold.
                if !rel::small_walk(&heap)? {
                    if filters_rows || filter.is_some() || !bounded_walk() || !rel::walk_fits(&heap, 4096)? { return Ok(None); }
                }
                let (attno, key) = if let Some(h) = filter {
                    let key = if let Some(key) = h.key(&heap, ps) {
                        key
                    } else {
                        if !bounded_walk() || super::right_build(s.root) { return Ok(None); }
                        let Some(key) = h.bound_key(&heap, ps) else { return Ok(None) };
                        key
                    };
                    if super::right_build(s.root) && !rel::single_i32_key(&heap, h.attno)? { return Ok(None); }
                    (h.attno, key)
                } else { (0, 0) };
                let scan = small::Scan::begin_checked(mcx, &heap, attno, key)?;
                (heap, Reader::Heap(scan))
            }
        };
        let mut input = Self::new(mcx, heap, reader, Source::Driver, false);
        if let Reader::Index { scan: Some(ref mut scan), .. } = input.reader {
            scan.rescan()?;
        }
        Ok(Some(input))
    }

    pub(super) fn attach<'p>(mcx: Mcx<'m>, p: &'p PlannedStmt<'p>, node: Node<'p>, level: usize, ssi: bool, ps: &[ParamExternData], reverse_pages: u32) -> PgResult<Option<Self>> {
        let reverse_page = reverse_pages != 0;
        let inner = inner(p, node, reverse_page).expect("checked equality");
        let source = match inner {
            Inner::Only { param, .. } | Inner::Index { param: Some(param), .. } | Inner::Heap { param: Some(param), .. } => {
                let Some(col) = column(node, level, param) else { return Ok(None) };
                if col.input >= level { return Ok(None); }
                Source::Outer(col)
            }
            Inner::Heap { scan, attno, param: None } => {
                if snapmgr::GetActiveSnapshot().snapshot_type != types_snapshot::SNAPSHOT_MVCC { return Ok(None); }
                let (relid, _) = scan_relation(p, scan).expect("checked base relation");
                let heap = table::table_open(mcx, relid, NoLock)?;
                let filter = small::filtered(scan, relid, 1).expect("checked equality");
                let Some(key) = filter.key(&heap, ps) else { return Ok(None) };
                if !accepts(&heap, scan) || !rel::single_i32_key(&heap, attno)? || !rel::walk_fits(&heap, 4)? {
                    return Ok(None);
                }
                let pending = small::Scan::pending(mcx, &heap, attno, 0)?;
                return Ok(Some(Self::new(mcx, heap, Reader::Heap(pending), Source::Fixed(Some(key)), true)));
            }
            Inner::Index { scan, param: None, .. } => {
                if snapmgr::GetActiveSnapshot().snapshot_type != types_snapshot::SNAPSHOT_MVCC { return Ok(None); }
                let key = probe::key_of(scan.indexqual.nth(0)).expect("checked equality");
                let Some((d, null)) = key.value.get(ps) else { return Ok(None) };
                Source::Fixed((!null).then(|| d.as_i32()))
            }
        };
        let (scan, memo) = match inner {
            Inner::Heap { scan, attno, .. } => {
                let (relid, _) = scan_relation(p, scan).expect("checked base relation");
                let heap = table::table_open(mcx, relid, NoLock)?;
                // The one-row right build needs just one seek into the lookup.
                let material = super::material_input(node);
                if material && snapmgr::GetActiveSnapshot().snapshot_type != types_snapshot::SNAPSHOT_MVCC {
                    return Ok(None);
                }
                // A reversed hash has more than one preserved row. Its
                // dimension lives in the same sorted lookup as a left hash.
                let reversed = reverse_page && super::right_build(node);
                let keep = material || node.as_hash_join().is_some() && (!super::right_build(node) || reversed);
                let pages = if reversed { reverse_pages } else if keep { 1 } else { 64 };
                if !accepts(&heap, scan) || !rel::single_i32_key(&heap, attno)? || !rel::walk_fits(&heap, pages)? {
                    return Ok(None);
                }
                if keep {
                    let lookup = Lookup::new(mcx, attno)?;
                    return Ok(Some(Self::new(mcx, heap, Reader::Lookup(lookup), source, true)));
                }
                let pending = small::Scan::pending(mcx, &heap, attno, 0)?;
                return Ok(Some(Self::new(mcx, heap, Reader::Heap(pending), source, false)));
            }
            Inner::Only { scan, memo, .. } => {
                if snapmgr::GetActiveSnapshot().snapshot_type != types_snapshot::SNAPSHOT_MVCC { return Ok(None); }
                let (relid, lockmode) = scan_relation(p, &scan.scan).expect("checked index-only input");
                let heap = table::table_open(mcx, relid, NoLock)?;
                let mode = if lmgr_seams::check_relation_locked_by_me::call(scan.indexid, lockmode, false) {
                    NoLock
                } else {
                    lockmode
                };
                let index = indexam::index_open(mcx, scan.indexid, mode)?;
                let key = scan.indextlist.nth(0).as_target_entry().and_then(|t| t.expr.as_var()).expect("checked index key");
                if rel::table_refusal(&heap).is_some() || heap.rd_rel.relkind != RELKIND_RELATION
                    || !attributes(&heap, scan.scan.scanrelid as i32, &scan.indextlist)
                    || index.rd_opcintype.first() != Some(&INT4OID) || !unique_column(&heap, &index, key.varattno)
                {
                    return Ok(None);
                }
                return Self::open_index(mcx, heap, index, source, memo);
            }
            Inner::Index { scan, memo, .. } => (scan, memo),
        };
        let (relid, lockmode) = scan_relation(p, &scan.scan).expect("checked base relation");
        let i = select::Shape { scan, relid, lockmode, page: None };
        let heap = table::table_open(mcx, i.relid, NoLock)?;
        let index = indexam::index_open(mcx, i.scan.indexid, select::index_lockmode(&i))?;
        if !accepts(&heap, &i.scan.scan) || !unique_key(&heap, &index, scan) || ssi && !probe::ssi_index(&heap, &index, scan) {
            return Ok(None);
        }
        Self::open_index(mcx, heap, index, source, memo)
    }

    fn open_index(mcx: Mcx<'m>, heap: Relation<'m>, index: Relation<'m>, source: Source, memo: bool) -> PgResult<Option<Self>> {
        let scan = probe::Scan::begin_join_i32(mcx, &heap, &index)?;
        let reader = Reader::Index { scan: Some(scan), _index: index, direction: ScanDirection::ForwardScanDirection };
        Ok(Some(Self::new(mcx, heap, reader, source, memo)))
    }

    pub(super) fn collect_one(&mut self) -> PgResult<bool> {
        let Reader::Ordered(scan) = &mut self.reader else { unreachable!("expected sorted driver") };
        self.present = scan.collect_one()?;
        Ok(self.present)
    }

    pub(super) fn advance(&mut self) -> PgResult<bool> {
        self.present = match &mut self.reader {
            Reader::Lookup(_) => unreachable!("hash input cannot drive the portal"),
            Reader::Heap(scan) => scan.next()?.is_some(),
            Reader::Ordered(scan) => scan.next()?.is_some(),
            Reader::Index { scan, direction, .. } => scan.as_mut().expect("open scan").next_in(self.mcx, *direction)?,
        };
        Ok(self.present)
    }

    pub(super) fn seek(&mut self, key: Option<i32>, ssi: bool) -> PgResult<bool> {
        if self.memo && key == self.last { return Ok(self.present); }
        self.last = key;
        self.present = match key {
            Some(key) => match &mut self.reader {
                Reader::Index { scan, .. } => scan.as_mut().expect("open scan").seek_join_i32(self.mcx, key)?,
                Reader::Lookup(scan) => scan.seek(self.mcx, &self.heap, key)?,
                Reader::Heap(scan) => scan.seek(&self.heap, key)?,
                Reader::Ordered(_) => unreachable!("only the driver can be ordered"),
            },
            None if ssi => match &mut self.reader {
                Reader::Index { scan, .. } => scan.as_mut().expect("open scan").seek_null_join_i32(self.mcx)?,
                // No row can match, so none is read and the table stays
                // unlocked until a key that is not NULL. The executor scans
                // and locks it here all the same: what the statement returned
                // does not depend on it, so a writer of it is no conflict,
                // and PostgreSQL may abort (40001) where this does not.
                Reader::Lookup(_) | Reader::Heap(_) => false,
                Reader::Ordered(_) => unreachable!("only the driver can be ordered"),
            },
            None => false,
        };
        Ok(self.present)
    }

    pub(super) fn read(&mut self, att: i16) -> (u64, bool) {
        if !self.present { return (0, true); }
        let slot = match &mut self.reader {
            Reader::Lookup(scan) => {
                let i = att as usize - 1;
                return (scan.values[i].as_u64(), scan.nulls[i]);
            }
            Reader::Heap(scan) => &mut scan.slot,
            Reader::Ordered(scan) => scan.current(),
            Reader::Index { scan, .. } => &mut scan.as_mut().expect("open scan").slot,
        };
        let mut null = false;
        let v = exectuples::slot_getattr(slot, i32::from(att), &mut null);
        (v.as_u64(), null)
    }
}

impl Drop for Input<'_> {
    fn drop(&mut self) {
        if let Reader::Index { scan, .. } = &mut self.reader {
            if let Some(scan) = scan.take() {
                let _ = scan.end(self.mcx);
            }
        }
    }
}
