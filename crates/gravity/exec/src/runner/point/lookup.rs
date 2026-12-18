//! An unnamed portal over a short chain of unique, parameterized joins.
//! An outer tuple contributes at most one output. Bind opens scans under the portal
//! snapshot, Execute drives the actual AMs and never fetches past its count.
use datum::Datum;
use mcx::{Mcx, PgVec};
use types_core::{fmgr::F_INT4EQ, Oid, BOOLOID, INT4OID};
use types_error::PgResult;
use types_nodes::jointype::JoinType;
use types_nodes::list::NodeList;
use types_nodes::parsenodes::RTEKind;
use types_nodes::plannodes::{IndexScan, NestLoop, PlannedStmt, Scan as BaseScan};
use types_nodes::primnodes::{ParamKind, Var, INDEX_VAR, INNER_VAR, OUTER_VAR};
use types_nodes::{CmdType, Node, NodeTag};
use types_portal::params::ParamExternData;
use types_rel::RELKIND_RELATION;

use super::{out, probe, rel, select, small};

mod builtin;
mod input;
mod project;

use input::Input;
pub(super) use project::MAX_DEPTH;

const INT4_EQ: Oid = 96;
const MAX_LOOKUPS: usize = 16;

#[derive(Clone, Copy)]
struct Column {
    input: usize,
    att: i16,
}

enum Driver<'p> {
    Index(select::Shape<'p>),
    Heap(&'p BaseScan<'p>, Oid, Option<small::Shape<'p>>),
}

pub(super) struct Shape<'p> {
    pub tlist: &'p NodeList<'p>,
    root: Node<'p>,
    count: u16,
    driver: Driver<'p>,
    joins: usize,
    steps: usize,
}

fn simple(n: Node<'_>) -> Option<()> {
    let p = n.as_plan()?;
    (!p.parallel_aware && !p.async_capable && p.initPlan.is_nil()).then_some(())
}

fn slot<'p>(cols: &'p NodeList<'p>, v: &Var<'_>) -> Option<&'p Var<'p>> {
    let i = usize::try_from(v.varattno).ok()?.checked_sub(1)?;
    if v.varlevelsup != 0 || i >= cols.len() {
        return None;
    }
    let t = cols.nth(i).as_target_entry()?;
    let origin = t.expr.as_var()?;
    (!t.resjunk && t.resno == v.varattno && v.vartype == origin.vartype
        && v.vartypmod == origin.vartypmod && v.varcollid == origin.varcollid).then_some(origin)
}

// Follow setrefs positions once at Bind. A PARAM_EXEC may draw its value
// from an earlier inner, including one that was null-extended.
fn column<'p>(mut node: Node<'p>, mut level: usize, mut v: &'p Var<'p>) -> Option<Column> {
    while let Some(j) = node.as_nest_loop() {
        let p = &j.join.plan;
        node = match v.varno {
            OUTER_VAR => {
                level = level.checked_sub(1)?;
                p.lefttree?
            }
            INNER_VAR => p.righttree?,
            _ => return None,
        };
        v = slot(&node.as_plan()?.targetlist, v)?;
        if let Some(m) = node.as_memoize() {
            if v.varno != OUTER_VAR {
                return None;
            }
            node = m.plan.lefttree?;
            v = slot(&node.as_plan()?.targetlist, v)?;
        }
    }
    let s = node.as_index_scan().map(|i| &i.scan).or_else(|| node.as_seq_scan().map(|s| &s.scan))?;
    (v.varno == s.scanrelid as i32 && v.varlevelsup == 0 && v.varattno > 0).then_some(Column { input: level, att: v.varattno })
}

fn scan_relation(p: &PlannedStmt<'_>, scan: &BaseScan<'_>) -> Option<(Oid, types_rel::LOCKMODE)> {
    let id = scan.scanrelid as usize;
    if !(1..=p.rtable.len()).contains(&id) || scan.plan.lefttree.is_some() || scan.plan.righttree.is_some() {
        return None;
    }
    let r = p.rtable.nth(id - 1).as_range_tbl_entry()?;
    if r.rtekind != RTEKind::RTE_RELATION || r.relkind != RELKIND_RELATION || r.inh || r.tablesample.is_some()
        || !r.securityQuals.is_nil() || r.security_barrier
    {
        return None;
    }
    Some((r.relid, r.rellockmode))
}

fn plain_index(i: &IndexScan<'_>) -> bool {
    i.scan.plan.qual.is_nil() && i.indexorderby.is_nil() && i.indexorderbyorig.is_nil()
        && i.indexorderbyops.is_nil() && matches!(i.indexorderdir, -1 | 1)
}

fn vars(cols: &NodeList<'_>) -> bool {
    cols.iter().enumerate().all(|(i, n)| n.as_target_entry().is_some_and(|t| {
        t.resno as usize == i + 1 && !t.resjunk && t.expr.as_var().is_some_and(|v| v.varlevelsup == 0 && v.varattno > 0)
    }))
}

enum Inner<'p> {
    Index { scan: &'p IndexScan<'p>, param: &'p Var<'p>, memo: bool },
    Heap { scan: &'p BaseScan<'p>, param: &'p Var<'p>, attno: i16 },
}

fn heap_inner<'p>(p: &'p PlannedStmt<'p>, j: &'p NestLoop<'p>, n: Node<'p>) -> Option<Inner<'p>> {
    let scan = &n.as_seq_scan()?.scan;
    simple(n)?;
    scan_relation(p, scan)?;
    if !j.nestParams.is_nil() || j.join.joinqual.len() != 1 || !scan.plan.qual.is_nil() || !vars(&scan.plan.targetlist) {
        return None;
    }
    let expr = j.join.joinqual.nth(0);
    if expr.node_tag() != NodeTag::T_OpExpr { return None; }
    let op = expr.as_op_expr()?;
    if op.opno != INT4_EQ || op.opfuncid != F_INT4EQ || op.opresulttype != BOOLOID || op.opretset || op.args.len() != 2 {
        return None;
    }
    let (a, b) = (op.args.nth(0).as_var()?, op.args.nth(1).as_var()?);
    let (param, key) = match (a.varno, b.varno) {
        (OUTER_VAR, INNER_VAR) => (a, b),
        (INNER_VAR, OUTER_VAR) => (b, a),
        _ => return None,
    };
    if param.varlevelsup != 0 || param.vartype != INT4OID || key.vartype != INT4OID {
        return None;
    }
    let col = slot(&scan.plan.targetlist, key)?;
    Some(Inner::Heap { scan, param, attno: col.varattno })
}

fn inner<'p>(p: &'p PlannedStmt<'p>, j: &'p NestLoop<'p>) -> Option<Inner<'p>> {
    let plan = &j.join.plan;
    if !matches!(j.join.jointype, JoinType::JOIN_LEFT | JoinType::JOIN_INNER)
        || !j.join.inner_unique || !plan.qual.is_nil()
    {
        return None;
    }
    if !j.join.joinqual.is_nil() {
        return heap_inner(p, j, plan.righttree?);
    }
    if j.nestParams.len() != 1 {
        return None;
    }
    let param = j.nestParams.nth(0).as_nest_loop_param()?;
    let v = param.paramval.as_var()?;
    if v.varno != OUTER_VAR || v.vartype != INT4OID || v.varattno <= 0 || v.varlevelsup != 0
        || p.paramExecTypes.iter().nth(usize::try_from(param.paramno).ok()?) != Some(INT4OID)
    {
        return None;
    }
    let is_arg = |n: Node<'_>| n.as_param().is_some_and(|a| {
        a.paramkind == ParamKind::PARAM_EXEC && a.paramtype == INT4OID && a.paramid == param.paramno
    });
    let mut n = plan.righttree?;
    let memo = n.as_memoize();
    if let Some(m) = memo {
        simple(n)?;
        if m.numKeys != 1 || m.hashOperators != [INT4_EQ] || m.collations != [0]
            || m.param_exprs.len() != 1 || !is_arg(m.param_exprs.nth(0)) || !m.plan.qual.is_nil()
            || m.plan.righttree.is_some() || !vars(&m.plan.targetlist)
        {
            return None;
        }
        n = m.plan.lefttree?;
    }
    simple(n)?;
    let s = n.as_index_scan()?;
    if !plain_index(s) || s.indexqual.len() != 1 || s.indexqualorig.len() != 1 || !vars(&s.scan.plan.targetlist) {
        return None;
    }
    scan_relation(p, &s.scan)?;
    for (quals, varno) in [(&s.indexqual, INDEX_VAR), (&s.indexqualorig, s.scan.scanrelid as i32)] {
        let expr = quals.nth(0);
        if expr.node_tag() != NodeTag::T_OpExpr { return None; }
        let op = expr.as_op_expr()?;
        if op.opno != INT4_EQ || op.opfuncid != F_INT4EQ || op.opresulttype != BOOLOID || op.opretset
            || op.args.len() != 2 || !is_arg(op.args.nth(1))
        {
            return None;
        }
        let a = op.args.nth(0).as_var()?;
        if a.varno != varno || a.varlevelsup != 0 || a.vartype != INT4OID || a.varattno <= 0
            || (varno == INDEX_VAR && a.varattno != 1)
        {
            return None;
        }
    }
    Some(Inner::Index { scan: s, param: v, memo: memo.is_some() })
}

pub(super) fn shape<'p>(p: &'p PlannedStmt<'p>, ps: &[ParamExternData]) -> Option<Shape<'p>> {
    let limit = p.planTree?;
    let mut node = limit.as_limit()?.plan.lefttree?;
    let root = node;
    let tlist = &root.as_nest_loop()?.join.plan.targetlist;
    if p.commandType != CmdType::CMD_SELECT || p.utilityStmt.is_some() || !p.canSetTag || p.hasReturning || p.hasModifyingCTE
        || !p.rowMarks.is_nil() || !p.subplans.is_nil() || !p.resultRelations.is_nil() || !p.partPruneInfos.is_nil()
        || p.parallelModeNeeded || xact::IsolationUsesXactSnapshot() || snapmgr::HistoricSnapshotActive() || tlist.is_nil()
    {
        return None;
    }
    let (_, count @ 1..=64) = select::fixed_limit(limit, ps)? else { return None };
    simple(limit)?;
    let mut joins = 0;
    while let Some(j) = node.as_nest_loop() {
        if joins == MAX_LOOKUPS || joins != 0 && !vars(&j.join.plan.targetlist) {
            return None;
        }
        simple(node)?;
        inner(p, j)?;
        joins += 1;
        node = j.join.plan.lefttree?;
    }
    simple(node)?;
    let driver = if let Some(i) = node.as_index_scan() {
        if !plain_index(i) || !vars(&i.scan.plan.targetlist) || i.indexqual.is_nil() != i.indexqualorig.is_nil() {
            return None;
        }
        let (relid, lockmode) = scan_relation(p, &i.scan)?;
        let page = i.indexqual.is_nil().then_some(count as u16);
        if !i.indexqual.iter().all(|n| n.node_tag() == NodeTag::T_OpExpr && probe::key_of(n).is_some()) {
            return None;
        }
        Driver::Index(select::Shape { scan: i, relid, lockmode, page })
    } else {
        let scan = &node.as_seq_scan()?.scan;
        if !vars(&scan.plan.targetlist) { return None; }
        let (relid, _) = scan_relation(p, scan)?;
        let filter = if scan.plan.qual.is_nil() { None } else { Some(small::filtered(scan, relid, count as u16)?) };
        Driver::Heap(scan, relid, filter)
    };
    let mut s = Shape { tlist, root, count: count as u16, driver, joins, steps: 0 };
    let mut tape = project::Tape::count();
    for (i, t) in tlist.iter().enumerate() {
        let te = t.as_target_entry()?;
        if te.resjunk || te.resno as usize != i + 1 || te.resname.is_some_and(|n| n.len() >= gravity_program::program::NAME_LEN)
            || out::cstring(te)
        {
            return None;
        }
        tape.lower(&s, te.expr, 0)?;
    }
    s.steps = tape.len();
    Some(s)
}

pub(super) struct Scan<'m> {
    inputs: PgVec<'m, Input<'m>>,
    steps: PgVec<'m, project::Op<'static>>,
    calls: builtin::Calls<'m>,
    required: u32,
    pub remaining: u16,
    pub computed: bool,
}

impl<'m> Scan<'m> {
    pub(super) fn begin(mcx: Mcx<'m>, p: &'static PlannedStmt<'static>, s: &Shape<'static>, ps: &[ParamExternData]) -> PgResult<Option<Self>> {
        super::super::start_checks(p, gravity_program::Cmd::Select, mcx)?;
        let mut nodes = [s.root; MAX_LOOKUPS];
        let mut n = s.root;
        for cell in nodes[..s.joins].iter_mut().rev() {
            *cell = n;
            n = n.as_nest_loop().expect("checked join").join.plan.lefttree.expect("checked outer");
        }
        let mut inputs = PgVec::new_in(mcx);
        inputs.try_reserve_exact(s.joins + 1)
            .map_err(|_| mcx.oom((s.joins + 1) * core::mem::size_of::<Input<'_>>()))?;
        // A small driver counts its scan at begin. Check every inner
        // first, so a decline cannot double-count the outer scan.
        let mut required = 0;
        for &node in &nodes[..s.joins] {
            if node.as_nest_loop().expect("checked join").join.jointype == JoinType::JOIN_INNER {
                required |= 1u32 << (inputs.len() + 1);
            }
            let Some(inner) = Input::attach(mcx, p, node, inputs.len() + 1)? else { return Ok(None) };
            inputs.push(inner);
        }
        let Some(driver) = Input::driver(mcx, s, ps, required != 0)? else { return Ok(None) };
        inputs.insert(0, driver);
        super::super::start_gates::plan_gates(p, None)?;
        let mut steps = project::make(mcx, s)?;
        let mut calls = builtin::Calls::new(mcx);
        let mut computed = false;
        for op in &mut steps {
            match op {
                project::Op::Call(func, coll, arity, i) => {
                    *i = calls.bind(mcx, *func, *coll, *arity as usize)?;
                    computed = true;
                }
                project::Op::Any(a, i) => {
                    *i = calls.bind_any(mcx, a)?;
                    computed = true;
                }
                project::Op::StrictBinary(..) | project::Op::AsText(_) => computed = true,
                _ => {}
            }
        }
        Ok(Some(Self { inputs, steps, calls, computed, required, remaining: s.count }))
    }

    pub(super) fn next(&mut self, row: Mcx<'_>, values: &mut PgVec<'_, u64>, nulls: &mut PgVec<'_, u8>) -> PgResult<bool> {
        'outer: loop {
            cancelpoll::interrupts::check()?;
            if self.remaining == 0 || !self.inputs[0].advance()? { return Ok(false); }
            for i in 1..self.inputs.len() {
                let k = self.inputs[i].source.expect("parameterized index");
                let (d, null) = self.inputs[k.input].read(k.att);
                let matched = self.inputs[i].seek((!null).then(|| Datum::from_u64(d).as_i32()))?;
                if !matched && self.required & (1 << i) != 0 { continue 'outer; }
            }
            break;
        }
        project::execute(&mut self.inputs, &self.steps, &mut self.calls, row, values, nulls)?;
        self.remaining -= 1;
        Ok(true)
    }
}
