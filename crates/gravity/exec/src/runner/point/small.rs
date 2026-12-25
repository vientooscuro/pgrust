//! A fixed SQL page over a small heap with one int4 equality. Statistics
//! decide whether the direct scan is worthwhile, never where to stop it.
use mcx::{Mcx, PgBox, PgVec};
use types_core::{fmgr::F_INT4EQ, Oid, BOOLOID, INT4OID};
use types_error::PgResult;
use types_nodes::list::NodeList;
use types_nodes::plannodes::PlannedStmt;
use types_nodes::primnodes::ParamKind;
use types_nodes::NodeTag;
use types_portal::params::ParamExternData;
use types_rel::Relation;
use types_scan::sdir::ScanDirection;
use types_slot::SlotData;

use super::{probe::Value, rel, select};

const INT4_EQ: Oid = 96;

pub(super) struct Shape<'p> {
    pub relid: Oid,
    pub tlist: &'p NodeList<'p>,
    pub count: u16,
    pub(super) attno: i16,
    key: Value<'p>,
}

pub(super) fn shape<'p>(p: &PlannedStmt<'p>, params: &[ParamExternData]) -> Option<Shape<'p>> {
    let root = p.planTree?;
    let scan = &root.as_limit()?.plan.lefttree?.as_seq_scan()?.scan;
    let plan = &scan.plan;
    if plan.qual.len() != 1 || plan.lefttree.is_some() || plan.righttree.is_some()
        || !plan.initPlan.is_nil() || plan.parallel_aware || plan.targetlist.is_nil()
    {
        return None;
    }
    let (relid, _) = select::plain_relation(p, scan).ok()?;
    let (_, count @ 1..=256) = select::fixed_limit(root, params)? else { return None };
    if !plan.targetlist.iter().all(|t| t.as_target_entry().is_some_and(select::entry)) {
        return None;
    }
    filtered(scan, relid, count as u16)
}

pub(super) fn filtered<'p>(scan: &'p types_nodes::plannodes::Scan<'p>, relid: Oid, count: u16) -> Option<Shape<'p>> {
    let plan = &scan.plan;
    if plan.qual.len() != 1 { return None; }
    let qual = plan.qual.nth(0);
    // DistinctExpr and NullIfExpr share OpExpr's layout, not its semantics.
    if qual.node_tag() != NodeTag::T_OpExpr {
        return None;
    }
    let op = qual.as_op_expr()?;
    if op.opno != INT4_EQ || op.opfuncid != F_INT4EQ || op.opretset || op.opresulttype != BOOLOID || op.args.len() != 2 {
        return None;
    }
    let col = op.args.nth(0).as_var()?;
    if col.vartype != INT4OID || col.varno != scan.scanrelid as i32 || col.varlevelsup != 0 || col.varattno <= 0 {
        return None;
    }
    let arg = op.args.nth(1);
    let key = match arg.as_const() {
        Some(c) if c.consttype == INT4OID && c.constbyval && c.constlen == 4 && !c.constisnull => Value::Const(c),
        Some(_) => return None,
        None => Value::Param(arg.as_param().filter(|p| p.paramkind == ParamKind::PARAM_EXTERN && p.paramtype == INT4OID)?),
    };
    Some(Shape { relid, tlist: &plan.targetlist, count, attno: col.varattno, key })
}

impl Shape<'_> {
    pub(super) fn key(&self, heap: &Relation<'_>, params: &[ParamExternData]) -> Option<i32> {
        if rel::table_refusal(heap).is_some() || !(0..=4).contains(&heap.rd_rel.relpages)
            || !(0.0..=256.0).contains(&heap.rd_rel.reltuples)
        {
            return None;
        }
        self.bound_key(heap, params)
    }

    // The lookup executor has already checked the heap AM and physical
    // scan budget. Its bound does not depend on a stale tuple estimate.
    pub(super) fn bound_key(&self, heap: &Relation<'_>, params: &[ParamExternData]) -> Option<i32> {
        let a = heap.rd_att.attrs.get(self.attno as usize - 1)?;
        if a.attisdropped || a.atttypid != INT4OID || !a.attbyval || a.attlen != 4 {
            return None;
        }
        let (d, null) = self.key.get(params)?;
        (!null).then(|| d.as_i32())
    }
}

/// A heap scan of the statement's own under the active snapshot.
pub(super) fn begin_query_scan<'m>(mcx: Mcx<'m>, heap: &Relation<'m>) -> PgResult<tableam::TableScanDesc<'m>> {
    let mut scan = tableam::table_beginscan(mcx, heap, Some(snapmgr::GetActiveSnapshot()), 0, PgVec::new_in(mcx))?;
    tableam::table_scan_for_query(&mut scan);
    Ok(scan)
}

pub(super) struct Scan<'m> {
    mcx: Mcx<'m>,
    desc: Option<tableam::TableScanDesc<'m>>,
    pub(super) slot: SlotData<'m>,
    attno: i32,
    key: i32,
}

impl<'m> Scan<'m> {
    pub(super) fn begin(mcx: Mcx<'m>, heap: &Relation<'m>, s: &Shape<'_>, key: i32) -> PgResult<PgBox<'m, Self>> {
        gravity_expr::nodes::func::execute_gate(F_INT4EQ)?;
        Self::begin_checked(mcx, heap, s.attno, key)
    }

    // For joins, the plan-wide gate walk covers this expression as well.
    pub(super) fn begin_checked(mcx: Mcx<'m>, heap: &Relation<'m>, attno: i16, key: i32) -> PgResult<PgBox<'m, Self>> {
        let mut scan = Self::pending(mcx, heap, attno, key)?;
        scan.desc = Some(begin_query_scan(mcx, heap)?);
        Ok(scan)
    }

    pub(super) fn pending(mcx: Mcx<'m>, heap: &Relation<'m>, attno: i16, key: i32) -> PgResult<PgBox<'m, Self>> {
        let slot = tableam::table_slot_create(mcx, heap)?;
        let scan = Self { mcx, desc: None, slot, attno: i32::from(attno), key };
        PgBox::try_new_in(scan, mcx).map_err(|_| mcx.oom_boxed(core::mem::size_of::<Self>()))
    }

    /// A unique sequential inner opens only on the first non-null key.
    pub(super) fn seek(&mut self, heap: &Relation<'m>, key: i32) -> PgResult<bool> {
        self.key = key;
        if let Some(desc) = &mut self.desc {
            exectuples::exec_clear_tuple(&mut self.slot, self.mcx);
            tableam::table_rescan(self.mcx, desc, None)?;
        } else {
            self.desc = Some(begin_query_scan(self.mcx, heap)?);
        }
        Ok(self.next()?.is_some())
    }

    pub(super) fn next(&mut self) -> PgResult<Option<&mut SlotData<'m>>> {
        let desc = self.desc.as_mut().expect("open heap scan");
        loop {
            cancelpoll::interrupts::check()?;
            if !tableam::table_scan_getnextslot(self.mcx, desc, ScanDirection::ForwardScanDirection, &mut self.slot)? {
                return Ok(None);
            }
            if self.attno == 0 { return Ok(Some(&mut self.slot)); }
            let mut null = false;
            let v = exectuples::slot_getattr(&mut self.slot, self.attno, &mut null);
            if !null && v.as_i32() == self.key {
                return Ok(Some(&mut self.slot));
            }
        }
    }
}

impl Drop for Scan<'_> {
    fn drop(&mut self) {
        if let Some(desc) = self.desc.take() {
            exectuples::exec_clear_tuple(&mut self.slot, self.mcx);
            let _ = tableam::table_endscan(desc);
        }
    }
}
