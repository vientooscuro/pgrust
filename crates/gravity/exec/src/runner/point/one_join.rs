//! A bounded Hash Right Join whose build input is restricted by a single
//! immediate int4 primary key. With at most one build tuple, probe order is
//! forward heap order. Only the unmatched build tuple can follow the probes.
use datum::Datum;
use mcx::{Mcx, PgBox, PgVec};
use types_core::{fmgr::F_INT4EQ, InvalidOid, Oid, BOOLOID, BTREE_AM_OID, INT4OID, TEXTOID};
use types_error::PgResult;
use types_nodes::jointype::JoinType;
use types_nodes::list::NodeList;
use types_nodes::nodes_enums::CmdType;
use types_nodes::parsenodes::RTEKind;
use types_nodes::plannodes::{PlannedStmt, Scan as Seq};
use types_nodes::primnodes::{Var, INNER_VAR, OUTER_VAR};
use types_nodes::{Node, NodeTag};
use types_portal::params::ParamExternData;
use types_rel::{NoLock, Relation, RELKIND_RELATION};
use types_scan::sdir::ScanDirection;
use types_slot::SlotData;

use super::{out, rel, select};

const TEXTCAT: Oid = 1258;
const TEXT_CONCAT: Oid = 654;
pub(super) const MAX_DEPTH: usize = 4;
const INT4_EQ: Oid = 96;
const INT4_BTREE_OPS: Oid = 1978;

struct Input<'p> {
    scan: &'p Seq<'p>,
    relid: Oid,
    key: i16,
}

pub(super) struct Shape<'p> {
    pub tlist: &'p NodeList<'p>,
    outer: Input<'p>,
    inner: Input<'p>,
    filter: i16,
    value: i32,
    count: u16,
    steps: usize,
}

fn var<'p>(n: Node<'p>, source: i32) -> Option<&'p Var<'p>> {
    n.as_var().filter(|v| v.varno == source && v.varlevelsup == 0 && v.varattno > 0)
}

fn eq<'p>(list: &NodeList<'p>) -> Option<(Node<'p>, Node<'p>)> {
    if list.len() != 1 || list.nth(0).node_tag() != NodeTag::T_OpExpr {
        return None;
    }
    let op = list.nth(0).as_op_expr()?;
    if op.opno != INT4_EQ || op.opfuncid != F_INT4EQ || op.opresulttype != BOOLOID || op.opretset || op.args.len() != 2 {
        return None;
    }
    Some((op.args.nth(0), op.args.nth(1)))
}

fn input<'p>(p: &PlannedStmt<'p>, scan: &'p Seq<'p>, source: i32, operand: Node<'p>, keys: &NodeList<'p>) -> Option<Input<'p>> {
    let pos = scan.scanrelid as usize;
    if !(1..=p.rtable.len()).contains(&pos) || scan.plan.lefttree.is_some() || scan.plan.righttree.is_some() || keys.len() != 1 {
        return None;
    }
    let rte = p.rtable.nth(pos - 1).as_range_tbl_entry()?;
    if rte.rtekind != RTEKind::RTE_RELATION || rte.relkind != RELKIND_RELATION || rte.inh || rte.tablesample.is_some()
        || !rte.securityQuals.is_nil() || rte.security_barrier
    {
        return None;
    }
    let key = var(operand, source)?;
    let hash = var(keys.nth(0), OUTER_VAR)?;
    if key.vartype != INT4OID || hash.vartype != INT4OID || key.varattno != hash.varattno {
        return None;
    }
    let mut input = Input { scan, relid: rte.relid, key: 0 };
    input.key = input.attribute(key)?;
    Some(input)
}

impl Input<'_> {
    fn attribute(&self, slot: &Var<'_>) -> Option<i16> {
        let pos = usize::try_from(slot.varattno).ok()?;
        if !(1..=self.scan.plan.targetlist.len()).contains(&pos) {
            return None;
        }
        let te = self.scan.plan.targetlist.nth(pos - 1).as_target_entry()?;
        let v = var(te.expr, self.scan.scanrelid as i32)?;
        (slot.varlevelsup == 0 && slot.vartype == v.vartype && slot.vartypmod == v.vartypmod && slot.varcollid == v.varcollid).then_some(v.varattno)
    }

    fn accepts(&self, heap: &Relation<'_>) -> bool {
        if rel::table_refusal(heap).is_some() || heap.rd_rel.relkind != RELKIND_RELATION {
            return false;
        }
        self.scan.plan.targetlist.iter().enumerate().all(|(i, n)| {
            let Some(te) = n.as_target_entry() else { return false };
            let Some(v) = var(te.expr, self.scan.scanrelid as i32) else { return false };
            !te.resjunk && te.resno as usize == i + 1 && heap.rd_att.attrs.get(v.varattno as usize - 1).is_some_and(|a| {
                !a.attisdropped && a.atttypid == v.vartype && a.atttypmod == v.vartypmod && a.attcollation == v.varcollid
                    && (a.atttypid != INT4OID || (a.attbyval && a.attlen == 4))
            })
        })
    }
}

pub(super) fn shape<'p>(p: &PlannedStmt<'p>, params: &[ParamExternData]) -> Option<Shape<'p>> {
    let root = p.planTree?;
    let limit = &root.as_limit()?.plan;
    let hj = limit.lefttree?.as_hash_join()?;
    let plan = &hj.join.plan;
    if hj.join.jointype != JoinType::JOIN_RIGHT || !hj.join.inner_unique || !hj.join.joinqual.is_nil() || !plan.qual.is_nil()
        || p.commandType != CmdType::CMD_SELECT || p.utilityStmt.is_some() || !p.canSetTag || p.hasReturning || p.hasModifyingCTE
        || !p.rowMarks.is_nil() || !p.subplans.is_nil() || !p.paramExecTypes.is_nil() || !p.resultRelations.is_nil()
        || p.parallelModeNeeded || p.rtable.len() != 3 || xact::IsolationUsesXactSnapshot() || snapmgr::HistoricSnapshotActive()
    {
        return None;
    }
    let left = &plan.lefttree?.as_seq_scan()?.scan;
    let hash = plan.righttree?.as_hash()?;
    let right = &hash.plan.lefttree?.as_seq_scan()?.scan;
    if [limit, plan, &hash.plan, &left.plan, &right.plan].iter().any(|p| p.parallel_aware || p.async_capable || !p.initPlan.is_nil())
        || !left.plan.qual.is_nil() || !hash.plan.qual.is_nil() || hash.plan.righttree.is_some()
        || !hj.hashoperators.iter().eq([INT4_EQ]) || !hj.hashcollations.iter().eq([InvalidOid])
    {
        return None;
    }
    let (_, count @ 1..=256) = select::fixed_limit(root, params)? else { return None };
    let (a, b) = eq(&hj.hashclauses)?;
    let outer = input(p, left, OUTER_VAR, a, &hj.hashkeys)?;
    let inner = input(p, right, INNER_VAR, b, &hash.hashkeys)?;
    if outer.relid == inner.relid || hash.plan.targetlist.len() != right.plan.targetlist.len() {
        return None;
    }
    // Hash does no projection. Require setrefs' positional passthrough.
    for (i, n) in hash.plan.targetlist.iter().enumerate() {
        let te = n.as_target_entry()?;
        let v = var(te.expr, OUTER_VAR)?;
        if te.resjunk || te.resno as usize != i + 1 || v.varattno != te.resno {
            return None;
        }
        inner.attribute(v)?;
    }
    let (col, arg) = eq(&right.plan.qual)?;
    let filter = var(col, right.scanrelid as i32)?;
    let value = match arg.as_const() {
        Some(c) if c.consttype == INT4OID && c.constbyval && c.constlen == 4 && !c.constisnull => c.constvalue,
        Some(_) => return None,
        None => select::bound_param(arg, INT4OID, params)?,
    };
    if filter.vartype != INT4OID || plan.targetlist.is_nil() {
        return None;
    }
    let mut s = Shape { tlist: &plan.targetlist, outer, inner, filter: filter.varattno, value: value.as_i32(), count: count as u16, steps: 0 };
    for (i, n) in s.tlist.iter().enumerate() {
        let te = n.as_target_entry()?;
        if te.resjunk || te.resno as usize != i + 1 || te.resname.is_some_and(|name| name.len() >= gravity_program::program::NAME_LEN) {
            return None;
        }
        let mut steps = 0;
        s.project(te.expr, 0, &mut |_| steps += 1)?;
        s.steps += steps;
        if out::cstring(te) {
            return None;
        }
    }
    Some(s)
}

enum Column {
    Outer(i16),
    Inner(i16),
    Constant(u64, bool),
    TextCat(Oid),
}

impl Shape<'_> {
    // Emit both sides before their operator. A null on one side must not
    // suppress evaluation of a nested concatenation on the other side.
    fn project(&self, n: Node<'_>, depth: usize, emit: &mut impl FnMut(Column)) -> Option<()> {
        let op = if let Some(v) = n.as_var() {
            match v.varno {
                OUTER_VAR => Column::Outer(self.outer.attribute(v)?),
                INNER_VAR => Column::Inner(self.inner.attribute(v)?),
                _ => return None,
            }
        } else if let Some(c) = n.as_const() {
            Column::Constant(c.constvalue.as_u64(), c.constisnull)
        } else {
            if depth == MAX_DEPTH || n.node_tag() != NodeTag::T_OpExpr {
                return None;
            }
            let op = n.as_op_expr()?;
            if op.opno != TEXT_CONCAT || op.opfuncid != TEXTCAT || op.opretset
                || op.opresulttype != TEXTOID || op.args.len() != 2
            {
                return None;
            }
            for arg in op.args.iter() {
                if gravity_expr::nodes::func::expr_type(arg) != TEXTOID {
                    return None;
                }
                self.project(arg, depth + 1, emit)?;
            }
            Column::TextCat(op.inputcollid)
        };
        emit(op);
        Some(())
    }
}

// The hash build side's row estimate and inner_unique alone say nothing
// about how many rows its filter allows. Recheck the actual constraint on
// every Bind under the plan's table lock, without keeping a relcache entry.
fn single_build(heap: &Relation<'_>, filter: i16) -> PgResult<bool> {
    let Some(a) = heap.rd_att.attrs.get(filter as usize - 1) else { return Ok(false) };
    if a.attisdropped || a.atttypid != INT4OID || !a.attbyval || a.attlen != 4 {
        return Ok(false);
    }
    let pk = || heap.rd_indexlist.borrow().as_ref().filter(|l| !l.ispkdeferrable && l.pkindex != InvalidOid).map(|l| l.pkindex);
    let Some(oid) = pk() else { return Ok(false) };
    let Some(index) = relcache_seams::relation_id_get_relation::call(oid)? else { return Ok(false) };
    let valid = index.rd_rel.relam == BTREE_AM_OID && index.rd_index.as_ref().is_some_and(|i| {
        i.indrelid == heap.rd_id && i.indisprimary && i.indisunique && i.indimmediate && i.indisready && i.indisvalid
            && !i.indcheckxmin && !i.has_indpred && i.indexprs_src.is_none() && i.indpred_src.is_none()
            && i.indnkeyatts == 1 && i.indkey0() == filter
    });
    Ok(valid && syscache_seams::pg_index_indclass_element::call(oid, 0)? == Some(INT4_BTREE_OPS) && pk() == Some(oid))
}

struct Side<'m> {
    mcx: Mcx<'m>,
    desc: Option<tableam::TableScanDesc<'m>>,
    slot: SlotData<'m>,
    key: i16,
    heap: Relation<'m>,
}

impl<'m> Side<'m> {
    fn new(mcx: Mcx<'m>, heap: Relation<'m>, key: i16) -> PgResult<PgBox<'m, Self>> {
        let slot = tableam::table_slot_create(mcx, &heap)?;
        let side = Self { mcx, desc: None, slot, key, heap };
        PgBox::try_new_in(side, mcx).map_err(|_| mcx.oom_boxed(core::mem::size_of::<Self>()))
    }

    fn next(&mut self) -> PgResult<bool> {
        cancelpoll::interrupts::check()?;
        // Execute has pushed the snapshot registered at Bind. An empty
        // build never begins a probe scan, and Describe alone begins neither.
        if self.desc.is_none() {
            self.desc = Some(tableam::table_beginscan(self.mcx, &self.heap, Some(snapmgr::GetActiveSnapshot()), 0, PgVec::new_in(self.mcx))?);
        }
        let scan = self.desc.as_mut().expect("open heap scan");
        tableam::table_scan_getnextslot(self.mcx, scan, ScanDirection::ForwardScanDirection, &mut self.slot)
    }

    fn value(&mut self, att: i16) -> (u64, bool) {
        let mut null = false;
        let d = exectuples::slot_getattr(&mut self.slot, i32::from(att), &mut null);
        (d.as_u64(), null)
    }

    fn int4(&mut self, att: i16) -> Option<i32> {
        let mut null = false;
        let d = exectuples::slot_getattr(&mut self.slot, i32::from(att), &mut null);
        (!null).then(|| d.as_i32())
    }
}

impl Drop for Side<'_> {
    fn drop(&mut self) {
        if let Some(desc) = self.desc.take() {
            exectuples::exec_clear_tuple(&mut self.slot, self.mcx);
            let _ = tableam::table_endscan(desc);
        }
    }
}

pub(super) struct Scan<'m> {
    outer: PgBox<'m, Side<'m>>,
    inner: PgBox<'m, Side<'m>>,
    columns: PgVec<'m, Column>,
    filter: i16,
    value: i32,
    started: bool,
    key: Option<i32>,
    matched: bool,
    pub remaining: u16,
    pub computed: bool,
}

impl<'m> Scan<'m> {
    pub(super) fn begin(mcx: Mcx<'m>, p: &'static PlannedStmt<'static>, s: &Shape<'static>) -> PgResult<Option<Self>> {
        super::super::start_checks(p, gravity_program::Cmd::Select, mcx)?;
        let outer = table::table_open(mcx, s.outer.relid, NoLock)?;
        let inner = table::table_open(mcx, s.inner.relid, NoLock)?;
        if !s.outer.accepts(&outer) || !s.inner.accepts(&inner) || !single_build(&inner, s.filter)? {
            return Ok(None);
        }
        if !rel::small_walk(&inner)? || !rel::small_walk(&outer)? {
            return Ok(None);
        }
        let outer = Side::new(mcx, outer, s.outer.key)?;
        let inner = Side::new(mcx, inner, s.inner.key)?;
        super::super::start_gates::plan_gates(p, None)?;
        let mut columns = mcx::vec_with_capacity_in(mcx, s.steps)?;
        for n in s.tlist.iter() {
            let te = n.as_target_entry().expect("checked by shape");
            s.project(te.expr, 0, &mut |op| columns.push(op)).expect("checked by shape");
        }
        Ok(Some(Self {
            computed: s.steps > s.tlist.len(),
            outer, inner, columns, filter: s.filter, value: s.value, started: false, key: None, matched: false, remaining: s.count,
        }))
    }

    pub(super) fn next(&mut self, row: Mcx<'_>, values: &mut PgVec<'_, u64>, nulls: &mut PgVec<'_, u8>) -> PgResult<bool> {
        if self.remaining == 0 {
            cancelpoll::interrupts::check()?;
            return Ok(false);
        }
        // Keep the build slot pinned until its last by-reference output has
        // been sent, even across a protocol suspension.
        if !self.started {
            while self.inner.next()? {
                if self.inner.int4(self.filter) == Some(self.value) {
                    self.started = true;
                    let key = self.inner.key;
                    self.key = self.inner.int4(key);
                    break;
                }
            }
            if !self.started {
                return Ok(false);
            }
        }
        let outer_key = self.outer.key;
        let present = loop {
            if !self.outer.next()? {
                if self.matched {
                    return Ok(false);
                }
                self.remaining = 1;
                break false;
            }
            if self.key.is_some() && self.outer.int4(outer_key) == self.key {
                self.matched = true;
                break true;
            }
        };
        values.clear();
        nulls.clear();
        for col in &self.columns {
            let (d, null) = match *col {
                Column::Outer(att) if present => self.outer.value(att),
                Column::Outer(_) => (0, true),
                Column::Inner(att) => self.inner.value(att),
                Column::Constant(d, null) => (d, null),
                Column::TextCat(coll) => {
                    let rhs = values.pop().expect("right argument");
                    let lhs = values.pop().expect("left argument");
                    let right_null = nulls.pop().expect("right null flag");
                    let left_null = nulls.pop().expect("left null flag");
                    if (left_null | right_null) != 0 {
                        (0, true)
                    } else {
                        let mut f = fmgr_core::fmgr_info(TEXTCAT)?;
                        let d = fmgr_core::function_call2_coll_in(
                            &mut f, coll, row, Datum::from_u64(lhs), Datum::from_u64(rhs),
                        )?;
                        (d.as_u64(), false)
                    }
                }
            };
            values.push(d);
            nulls.push(u8::from(null));
        }
        self.remaining -= 1;
        Ok(true)
    }
}
