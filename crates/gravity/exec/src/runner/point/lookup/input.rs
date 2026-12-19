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

use super::{column, inner, ordered, probe, rel, scan_relation, select, small, Column, Driver, Inner, Shape};

fn accepts(heap: &Relation<'_>, scan: &BaseScan<'_>) -> bool {
    if rel::table_refusal(heap).is_some() || heap.rd_rel.relkind != RELKIND_RELATION {
        return false;
    }
    scan.plan.targetlist.iter().all(|t| {
        let Some(v) = t.as_target_entry().and_then(|t| t.expr.as_var()) else { return false };
        v.varno == scan.scanrelid as i32 && v.varattno > 0
            && heap.rd_att.attrs.get(v.varattno as usize - 1).is_some_and(|a| {
                !a.attisdropped && a.atttypid == v.vartype && a.atttypmod == v.vartypmod && a.attcollation == v.varcollid
                    && (a.atttypid != INT4OID || a.attbyval && a.attlen == 4)
            })
    })
}

// A planner estimate of one row, even with inner_unique, is not a proof
// that dropping the rest of an index scan is sound.
fn unique_key(heap: &Relation<'_>, index: &Relation<'_>, s: &IndexScan<'_>) -> bool {
    const INTEGER_OPS: Oid = 1976;
    if !rel::index_of(heap, index) || probe::btree_refusal(index).is_some()
        || index.rd_opfamily.first() != Some(&INTEGER_OPS)
    {
        return false;
    }
    let form = index.rd_index.as_ref().expect("validated btree");
    let op = s.indexqualorig.nth(0).as_op_expr().expect("checked equality");
    let key = op.args.nth(0).as_var().expect("checked column").varattno;
    form.indnkeyatts == 1 && form.indkey.get(0) == Some(&key)
        && heap.rd_att.attrs.get(key as usize - 1).is_some_and(|a| {
            !a.attisdropped && a.atttypid == INT4OID && a.attbyval && a.attlen == 4
        })
}

// A one-page unique hash input is cheaper to read once than to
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
    pub(super) source: Option<Column>,
    present: bool,
    memo: bool,
    last: Option<i32>,
}

impl<'m> Input<'m> {
    fn new(mcx: Mcx<'m>, heap: Relation<'m>, reader: Reader<'m>, source: Option<Column>, memo: bool) -> Self {
        Self { mcx, heap, reader, source, present: false, memo, last: None }
    }

    pub(super) fn driver(mcx: Mcx<'m>, s: &Shape<'_>, ps: &[ParamExternData], filters_rows: bool) -> PgResult<Option<Self>> {
        let (heap, reader) = match &s.driver {
            Driver::Index(i) => {
                let heap = table::table_open(mcx, i.relid, NoLock)?;
                let index = indexam::index_open(mcx, i.scan.indexid, select::index_lockmode(i))?;
                let mut ops: probe::KeyOps = [(0, 0); types_core::fmgr::INDEX_MAX_KEYS as usize];
                if !accepts(&heap, &i.scan.scan) || select::relation_refusal(&heap, &index, i, ps, &mut ops)?.is_some() {
                    return Ok(None);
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
            Driver::Heap(base, relid, None) if s.order.is_some() => {
                let heap = table::table_open(mcx, *relid, NoLock)?;
                if !accepts(&heap, base) { return Ok(None); }
                let key = s.order.expect("checked ordered driver");
                let Some(scan) = ordered::Scan::begin_key(mcx, &heap, key, s.count, s.root.as_hash_join().is_some())? else { return Ok(None) };
                (heap, Reader::Ordered(scan))
            }
            Driver::Heap(base, relid, filter) => {
                let heap = table::table_open(mcx, *relid, NoLock)?;
                if !accepts(&heap, base) || !rel::small_walk(&heap)? {
                    return Ok(None);
                }
                let (attno, key) = if let Some(h) = filter {
                    let Some(key) = h.key(&heap, ps) else { return Ok(None) };
                    if super::right_build(s.root) && !rel::single_i32_key(&heap, h.attno)? { return Ok(None); }
                    (h.attno, key)
                } else { (0, 0) };
                let scan = small::Scan::begin_checked(mcx, &heap, attno, key)?;
                (heap, Reader::Heap(scan))
            }
        };
        let mut input = Self::new(mcx, heap, reader, None, false);
        if let Reader::Index { scan: Some(ref mut scan), .. } = input.reader {
            scan.rescan()?;
        }
        Ok(Some(input))
    }

    pub(super) fn attach<'p>(mcx: Mcx<'m>, p: &'p PlannedStmt<'p>, node: Node<'p>, level: usize, ssi: bool) -> PgResult<Option<Self>> {
        let inner = inner(p, node).expect("checked equality");
        let param = match inner {
            Inner::Index { param, .. } | Inner::Heap { param, .. } => param,
        };
        let Some(source) = column(node, level, param) else { return Ok(None) };
        if source.input >= level { return Ok(None); }
        let (scan, memo) = match inner {
            Inner::Heap { scan, attno, .. } => {
                let (relid, _) = scan_relation(p, scan).expect("checked base relation");
                let heap = table::table_open(mcx, relid, NoLock)?;
                // The one-row right build needs just one seek into the lookup.
                let hash = node.as_hash_join().is_some() && !super::right_build(node);
                let pages = if hash { 1 } else { 64 };
                if !accepts(&heap, scan) || !rel::single_i32_key(&heap, attno)? || !rel::walk_fits(&heap, pages)? {
                    return Ok(None);
                }
                if hash {
                    let lookup = Lookup::new(mcx, attno)?;
                    return Ok(Some(Self::new(mcx, heap, Reader::Lookup(lookup), Some(source), true)));
                }
                let pending = small::Scan::pending(mcx, &heap, attno, 0)?;
                return Ok(Some(Self::new(mcx, heap, Reader::Heap(pending), Some(source), hash)));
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
        let scan = probe::Scan::begin_join_i32(mcx, &heap, &index)?;
        let reader = Reader::Index { scan: Some(scan), _index: index, direction: ScanDirection::ForwardScanDirection };
        Ok(Some(Self::new(mcx, heap, reader, Some(source), memo)))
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
                Reader::Lookup(_) | Reader::Heap(_) | Reader::Ordered(_) => unreachable!("SSI lookup requires an index"),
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
