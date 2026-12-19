//! An unnamed portal over a short chain of unique lookups.
//! An outer tuple contributes at most one output. Bind opens scans under the portal
//! snapshot, Execute drives the actual AMs and never fetches past its count.
use datum::Datum;
use mcx::{Mcx, PgVec};
use types_core::{fmgr::F_INT4EQ, Oid, BOOLOID, INT4OID};
use types_error::PgResult;
use types_nodes::jointype::JoinType;
use types_nodes::list::NodeList;
use types_nodes::parsenodes::RTEKind;
use types_nodes::plannodes::{IndexScan, Join, NestLoop, PlannedStmt, Scan as BaseScan};
use types_nodes::primnodes::{ParamKind, Var, INDEX_VAR, INNER_VAR, OUTER_VAR};
use types_nodes::{CmdType, Node, NodeTag};
use types_portal::params::ParamExternData;
use types_rel::RELKIND_RELATION;

use super::{ordered, out, probe, rel, select, small};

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
    pub(super) ssi: bool,
    pub tlist: &'p NodeList<'p>,
    root: Node<'p>,
    count: u16,
    driver: Driver<'p>,
    order: Option<ordered::Key>,
    // Input slots of a projection the planner postponed until after Sort.
    sorted_slots: Option<&'p NodeList<'p>>,
    // Nonzero when the final projection reads a computed sort input.
    input_steps: usize,
    joins: usize,
    steps: usize,
}

impl Shape<'_> {
    fn projects_before_sort(&self) -> bool {
        self.order.is_some() && self.sorted_slots.is_none()
    }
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

fn join<'p>(node: Node<'p>) -> Option<&'p Join<'p>> {
    node.as_nest_loop().map(|n| &n.join).or_else(|| node.as_hash_join().map(|h| &h.join))
}

// Follow setrefs positions once at Bind. A PARAM_EXEC may draw its value
// from an earlier inner, including one that was null-extended.
fn column<'p>(mut node: Node<'p>, mut level: usize, mut v: &'p Var<'p>) -> Option<Column> {
    while let Some(j) = join(node) {
        let p = &j.plan;
        // Input zero is always the preserved side of a right hash join.
        if (v.varno == OUTER_VAR) != (j.jointype == JoinType::JOIN_RIGHT) {
            level = level.checked_sub(1)?;
        }
        node = match v.varno {
            OUTER_VAR => p.lefttree?,
            INNER_VAR => p.righttree?,
            _ => return None,
        };
        v = slot(&node.as_plan()?.targetlist, v)?;
        if let Some(pass) = node.as_memoize().map(|m| &m.plan).or_else(|| node.as_hash().map(|h| &h.plan)) {
            if v.varno != OUTER_VAR {
                return None;
            }
            node = pass.lefttree?;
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

fn right_build(node: Node<'_>) -> bool {
    node.as_hash_join().is_some_and(|j| j.join.jointype == JoinType::JOIN_RIGHT)
}

fn driver_node<'p>(j: &Join<'p>) -> Option<Node<'p>> {
    if j.jointype == JoinType::JOIN_RIGHT {
        j.plan.righttree?.as_hash()?.plan.lefttree
    } else {
        j.plan.lefttree
    }
}

// The Hash is only a positional pass-through to its scan. Check
// both sets of keys and recheck the immediate primary key at Bind.
fn hash_inner<'p>(p: &'p PlannedStmt<'p>, node: Node<'p>) -> Option<Inner<'p>> {
    let j = node.as_hash_join()?;
    let join = &j.join;
    if !matches!(join.jointype, JoinType::JOIN_LEFT | JoinType::JOIN_RIGHT) || !join.inner_unique
        || !join.joinqual.is_nil() || !join.plan.qual.is_nil()
        || !j.hashoperators.iter().eq([INT4_EQ]) || !j.hashcollations.iter().eq([0])
        || j.hashkeys.len() != 1
    {
        return None;
    }
    let h = join.plan.righttree?;
    simple(h)?;
    let hash = h.as_hash()?;
    let c = hash.plan.lefttree?;
    simple(c)?;
    let targets = &c.as_plan()?.targetlist;
    // A right join preserves the build tuple. Its filter must be a point
    // lookup. The opposite key must be unique independently of inner_unique.
    let right = join.jointype == JoinType::JOIN_RIGHT;
    let lookup = if right { join.plan.lefttree? } else { c };
    simple(lookup)?;
    let scan = &lookup.as_seq_scan()?.scan;
    if hash.hashkeys.len() != 1 || hash.plan.righttree.is_some() || !hash.plan.qual.is_nil()
        || !scan.plan.qual.is_nil() || !vars(targets) || right && !vars(&scan.plan.targetlist)
        || hash.plan.targetlist.len() != targets.len() || !vars(&hash.plan.targetlist)
    {
        return None;
    }
    scan_relation(p, scan)?;
    for t in hash.plan.targetlist.iter() {
        let te = t.as_target_entry()?;
        let v = te.expr.as_var()?;
        if v.varno != OUTER_VAR || v.varattno != te.resno { return None; }
        slot(targets, v)?;
    }
    let (a, b) = super::one_join::eq(&j.hashclauses)?;
    let param = a.as_var()?;
    let key = b.as_var()?;
    let matches = |expr: Node<'p>, var: &Var<'_>| expr.as_var().is_some_and(|v| {
        v.varno == OUTER_VAR && v.varlevelsup == 0 && v.vartype == INT4OID
            && v.varattno == var.varattno && var.vartype == INT4OID && var.varlevelsup == 0
    });
    if param.varno != OUTER_VAR || key.varno != INNER_VAR ||
        !matches(j.hashkeys.nth(0), param) || !matches(hash.hashkeys.nth(0), key)
    {
        return None;
    }
    let (param, key) = if right { (key, param) } else { (param, key) };
    let col = slot(&scan.plan.targetlist, key)?;
    Some(Inner::Heap { scan, param, attno: col.varattno })
}

fn inner<'p>(p: &'p PlannedStmt<'p>, node: Node<'p>) -> Option<Inner<'p>> {
    let Some(j) = node.as_nest_loop() else { return hash_inner(p, node) };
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
    let output = limit.as_limit()?.plan.lefttree?;
    let result = output.as_result();
    let child = if let Some(r) = result {
        simple(output)?;
        if !r.plan.qual.is_nil() || r.resconstantqual.is_some() || r.plan.righttree.is_some() {
            return None;
        }
        r.plan.lefttree?
    } else {
        output
    };
    let sorted = child.node_tag() == NodeTag::T_Sort;
    let mut node = if sorted { child.as_sort()?.plan.lefttree? } else { child };
    let root = node;
    let cols = &join(root)?.plan.targetlist;
    let (tlist, sorted_slots) = if let Some(r) = result {
        if !sorted {
            return None;
        }
        (&r.plan.targetlist, Some(cols))
    } else {
        (cols, None)
    };
    let ssi = xact::IsolationIsSerializable();
    if xact::IsolationUsesXactSnapshot() && !ssi
        || ssi && (sorted || xact::IsInParallelMode() || xact::TransactionStartedDuringRecovery())
    {
        return None;
    }
    if p.commandType != CmdType::CMD_SELECT || p.utilityStmt.is_some() || !p.canSetTag || p.hasReturning || p.hasModifyingCTE
        || !p.rowMarks.is_nil() || !p.subplans.is_nil() || !p.resultRelations.is_nil() || !p.partPruneInfos.is_nil()
        || p.parallelModeNeeded || snapmgr::HistoricSnapshotActive() || tlist.is_nil()
    {
        return None;
    }
    let (_, count @ 1..=64) = select::fixed_limit(limit, ps)? else { return None };
    simple(limit)?;
    let right = right_build(root);
    if right && (sorted || ssi || !p.paramExecTypes.is_nil() || xact::IsInParallelMode() || xact::TransactionStartedDuringRecovery()) {
        return None;
    }
    let mut joins = 0;
    while let Some(j) = join(node) {
        // Sorting the driver first requires exactly one output per row.
        // inner() also proves uniqueness and excludes post-join filters.
        if sorted && j.jointype != JoinType::JOIN_LEFT {
            return None;
        }
        if joins == MAX_LOOKUPS || joins != 0 && !vars(&j.plan.targetlist) {
            return None;
        }
        simple(node)?;
        let rhs = inner(p, node)?;
        if node.as_hash_join().is_some() && (ssi || joins != 0 || !right && !vars(cols)) {
            return None;
        }
        // No memo hits or heap readers. ExecNestLoop's inner_unique takes
        // just the first visible match, in this exact scan direction.
        if ssi && (joins >= 4 || j.jointype != JoinType::JOIN_LEFT ||
            !matches!(rhs, Inner::Index { scan, memo: false, .. } if scan.indexorderdir == 1))
        {
            return None;
        }
        joins += 1;
        node = driver_node(j)?;
        if right { break; }
    }
    if root.as_hash_join().is_some() && (joins != 1 || !right && !sorted || result.is_some()) {
        return None;
    }
    simple(node)?;
    let driver = if let Some(i) = node.as_index_scan() {
        if !plain_index(i) || !vars(&i.scan.plan.targetlist) || i.indexqual.is_nil() != i.indexqualorig.is_nil() {
            return None;
        }
        if right && (i.indexqual.len() != 1 || i.indexqualorig.len() != 1
            || i.indexqualorig.nth(0).node_tag() != NodeTag::T_OpExpr)
        {
            return None;
        }
        let (relid, lockmode) = scan_relation(p, &i.scan)?;
        let page = i.indexqual.is_nil().then_some(count as u16);
        if !i.indexqual.iter().all(|n| n.node_tag() == NodeTag::T_OpExpr && probe::key_of(n).is_some()) {
            return None;
        }
        Driver::Index(select::Shape { scan: i, relid, lockmode, page })
    } else {
        if ssi { return None; }
        let scan = &node.as_seq_scan()?.scan;
        if !vars(&scan.plan.targetlist) { return None; }
        let (relid, _) = scan_relation(p, scan)?;
        let filter = if scan.plan.qual.is_nil() { None } else { Some(small::filtered(scan, relid, count as u16)?) };
        if right && filter.is_none() { return None; }
        Driver::Heap(scan, relid, filter)
    };
    let order = if sorted {
        if !matches!(driver, Driver::Heap(_, _, None)) { return None; }
        Some(ordered::key(child, |v| {
            let key = column(root, joins, v)?;
            (key.input == 0).then_some(key.att)
        })?)
    } else {
        None
    };
    let mut s = Shape { ssi, tlist, root, count: count as u16, driver, order, sorted_slots, input_steps: 0, joins, steps: 0 };
    let mut tape = project::Tape::count();
    if sorted_slots.is_some() && !vars(cols) {
        // Keep the original evaluation boundary: the input must be valid
        // for every row, even for rows not selected by the bounded sort.
        tape.input(&s, cols)?;
        s.input_steps = tape.len();
    }
    for (i, t) in tlist.iter().enumerate() {
        let te = t.as_target_entry()?;
        if te.resjunk || te.resno as usize != i + 1 || te.resname.is_some_and(|n| n.len() >= gravity_program::program::NAME_LEN)
            || out::cstring(te) || ssi && !probe::ssi_output(gravity_expr::nodes::func::expr_type(te.expr))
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
    check_input: usize,
    hidden: usize,
    pub remaining: u16,
    pub computed: bool,
    ssi: bool,
}

impl<'m> Scan<'m> {
    pub(super) fn begin(mcx: Mcx<'m>, p: &'static PlannedStmt<'static>, s: &Shape<'static>, ps: &[ParamExternData]) -> PgResult<Option<Self>> {
        let right = right_build(s.root);
        if (s.ssi || right) && snapmgr::GetActiveSnapshot().snapshot_type != types_snapshot::SNAPSHOT_MVCC {
            return Ok(None);
        }
        super::super::start_checks(p, gravity_program::Cmd::Select, mcx)?;
        let mut nodes = [s.root; MAX_LOOKUPS];
        let mut n = s.root;
        for cell in nodes[..s.joins].iter_mut().rev() {
            *cell = n;
            n = driver_node(join(n).expect("checked join")).expect("checked driver");
        }
        let mut inputs = PgVec::new_in(mcx);
        inputs.try_reserve_exact(s.joins + 1)
            .map_err(|_| mcx.oom((s.joins + 1) * core::mem::size_of::<Input<'_>>()))?;
        // In SSI the driver is always an index. Open all indexes in plan
        // order, without touching any tuples. The ordinary path defers its
        // potentially eager heap driver until after the inner checks.
        if s.ssi {
            let Some(driver) = Input::driver(mcx, s, ps, false)? else { return Ok(None) };
            inputs.push(driver);
        }
        let mut required = 0;
        for (i, &node) in nodes[..s.joins].iter().enumerate() {
            let level = i + 1;
            if join(node).expect("checked join").jointype == JoinType::JOIN_INNER {
                required |= 1u32 << level;
            }
            let Some(inner) = Input::attach(mcx, p, node, level, s.ssi)? else { return Ok(None) };
            inputs.push(inner);
        }
        if !s.ssi {
            let Some(driver) = Input::driver(mcx, s, ps, required != 0)? else { return Ok(None) };
            inputs.insert(0, driver);
        }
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
                project::Op::Json(node, i) => {
                    *i = calls.bind_json(mcx, *node)?;
                    computed = true;
                }
                project::Op::Any(a, i) => {
                    *i = calls.bind_any(mcx, a)?;
                    computed = true;
                }
                project::Op::StrictBinary(..) | project::Op::AsText(_) | project::Op::FromText(_) => computed = true,
                _ => {}
            }
        }
        let check_input = if s.projects_before_sort() && computed { steps.len() } else { s.input_steps };
        let hidden = if s.input_steps == 0 { 0 } else { s.sorted_slots.expect("input columns").len() };
        // Only Bind can prove both the driver and its lookup are unique.
        let remaining = if right { 1 } else { s.count };
        Ok(Some(Self { inputs, steps, calls, computed, required, check_input, hidden, remaining, ssi: s.ssi }))
    }

    fn lookup(&mut self) -> PgResult<bool> {
        for i in 1..self.inputs.len() {
            let k = self.inputs[i].source.expect("parameterized index");
            let (d, null) = self.inputs[k.input].read(k.att);
            let matched = self.inputs[i].seek((!null).then(|| Datum::from_u64(d).as_i32()), self.ssi)?;
            if !matched && self.required & (1 << i) != 0 { return Ok(false); }
        }
        Ok(true)
    }

    pub(super) fn next(&mut self, row: Mcx<'_>, values: &mut PgVec<'_, u64>, nulls: &mut PgVec<'_, u8>) -> PgResult<bool> {
        if self.check_input != 0 {
            // A Sort above the joins must still raise errors on non-winning
            // rows. Validate in heap order and replay only the winning keys.
            // The projection is deterministic, under the same portal snapshot.
            let mut scratch = super::portal::page_row_context();
            while self.inputs[0].collect_one()? {
                cancelpoll::interrupts::check()?;
                let matched = self.lookup()?;
                debug_assert!(matched);
                project::execute(&mut self.inputs, &self.steps[..self.check_input], &mut self.calls, scratch.mcx(), values, nulls)?;
                values.clear();
                nulls.clear();
                scratch.reset();
            }
            self.check_input = 0;
        }
        loop {
            cancelpoll::interrupts::check()?;
            if self.remaining == 0 || !self.inputs[0].advance()? { return Ok(false); }
            if self.lookup()? { break; }
        }
        project::execute(&mut self.inputs, &self.steps, &mut self.calls, row, values, nulls)?;
        if self.hidden != 0 {
            // The output can reference an input slot more than once.
            // All by-reference values still belong to this same row.
            let width = values.len() - self.hidden;
            values.copy_within(self.hidden.., 0);
            nulls.copy_within(self.hidden.., 0);
            values.truncate(width);
            nulls.truncate(width);
        }
        self.remaining -= 1;
        Ok(true)
    }
}
