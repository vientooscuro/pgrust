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
use types_nodes::plannodes::{IndexOnlyScan, IndexScan, Join, NestLoop, PlannedStmt, Scan as BaseScan};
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

#[derive(Clone, Copy)]
enum Source {
    Driver,
    Outer(Column),
    Fixed(Option<i32>),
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
    hash_inputs: usize,
    reverse_page: bool,
    page_not: Option<&'p Var<'p>>,
    text: Option<TextEq<'p>>,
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
        if let Some(pass) = node.as_memoize().map(|m| &m.plan).or_else(|| node.as_hash().map(|h| &h.plan))
            .or_else(|| node.as_material().map(|m| &m.plan))
        {
            if v.varno != OUTER_VAR {
                return None;
            }
            node = pass.lefttree?;
            v = slot(&node.as_plan()?.targetlist, v)?;
        }
    }
    let s = if let Some(i) = node.as_index_only_scan() {
        if v.varno != INDEX_VAR { return None; }
        v = slot(&i.indextlist, v)?;
        &i.scan
    } else {
        node.as_index_scan().map(|i| &i.scan).or_else(|| node.as_seq_scan().map(|s| &s.scan))?
    };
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

#[derive(Clone, Copy)]
struct TextEq<'p> {
    input: usize,
    var: &'p Var<'p>,
    value: u64,
    coll: Oid,
}

// The scan qual is evaluated before null extension and before LIMIT.
// Only one non-volatile, strict text equality is admitted. The executor
// keeps the original collation, including for nondeterministic collations.
fn text_eq<'p>(i: &'p IndexScan<'p>) -> Option<TextEq<'p>> {
    use types_core::catalog::{TEXTOID, VARCHAROID};
    let quals = &i.scan.plan.qual;
    if quals.len() != 1 || quals.nth(0).node_tag() != NodeTag::T_OpExpr { return None; }
    let op = quals.nth(0).as_op_expr()?;
    if op.opno != 98 || op.opfuncid != 67 || op.opretset || op.opresulttype != BOOLOID
        || op.inputcollid == 0 || op.args.len() != 2
    {
        return None;
    }
    let lhs = op.args.nth(0);
    let var = if let Some(r) = lhs.as_relabel_type() {
        let v = r.arg.as_var()?;
        if r.resulttype != TEXTOID || r.resultcollid != op.inputcollid || v.vartype != VARCHAROID {
            return None;
        }
        v
    } else {
        lhs.as_var().filter(|v| v.vartype == TEXTOID)?
    };
    let c = op.args.nth(1).as_const()?;
    if var.varno != i.scan.scanrelid as i32 || var.varattno <= 0 || var.varlevelsup != 0
        || var.varcollid != op.inputcollid || c.consttype != TEXTOID
        || c.constisnull || c.constbyval || c.constlen != -1
    {
        return None;
    }
    Some(TextEq { input: 0, var, value: c.constvalue.as_u64(), coll: op.inputcollid })
}

fn plain_index<'p>(i: &'p IndexScan<'p>) -> bool {
    (i.scan.plan.qual.is_nil() || text_eq(i).is_some()) && i.indexorderby.is_nil() && i.indexorderbyorig.is_nil()
        && i.indexorderbyops.is_nil() && matches!(i.indexorderdir, -1 | 1)
}

fn vars(cols: &NodeList<'_>) -> bool {
    cols.iter().enumerate().all(|(i, n)| n.as_target_entry().is_some_and(|t| {
        t.resno as usize == i + 1 && !t.resjunk && t.expr.as_var().is_some_and(|v| v.varlevelsup == 0 && v.varattno > 0)
    }))
}

enum Inner<'p> {
    Only { scan: &'p IndexOnlyScan<'p>, param: &'p Var<'p>, memo: bool },
    Index { scan: &'p IndexScan<'p>, param: Option<&'p Var<'p>>, memo: bool },
    Heap { scan: &'p BaseScan<'p>, param: Option<&'p Var<'p>>, attno: i16 },
}

fn unmaterialize<'p>(n: Node<'p>) -> Option<Node<'p>> {
    simple(n)?;
    if let Some(m) = n.as_material() {
        // Only unwrap positional pass-throughs. Bind proves uniqueness
        // and caps the size of any materialized heap dimension.
        if !m.plan.qual.is_nil() || m.plan.righttree.is_some() || !vars(&m.plan.targetlist)
            || xact::IsInParallelMode() || xact::TransactionStartedDuringRecovery()
        {
            return None;
        }
        let child = m.plan.lefttree?;
        simple(child)?;
        let cols = &child.as_plan()?.targetlist;
        if cols.len() != m.plan.targetlist.len() { return None; }
        for n in m.plan.targetlist.iter() {
            let t = n.as_target_entry()?;
            let v = t.expr.as_var()?;
            if v.varno != OUTER_VAR || v.varattno != t.resno { return None; }
            slot(cols, v)?;
        }
        Some(child)
    } else {
        Some(n)
    }
}

fn heap_inner<'p>(p: &'p PlannedStmt<'p>, j: &'p NestLoop<'p>, n: Node<'p>) -> Option<Inner<'p>> {
    let base = unmaterialize(n)?;
    let material = n.as_material();
    let scan = &base.as_seq_scan()?.scan;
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
    let key = if let Some(m) = material { slot(&m.plan.targetlist, key)? } else { key };
    let col = slot(&scan.plan.targetlist, key)?;
    Some(Inner::Heap { scan, param: Some(param), attno: col.varattno })
}

fn material_input(node: Node<'_>) -> bool {
    node.as_nest_loop().is_some_and(|j| j.join.plan.righttree.is_some_and(|r| r.as_material().is_some()))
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
fn hash_inner<'p>(p: &'p PlannedStmt<'p>, node: Node<'p>, reverse_page: bool) -> Option<Inner<'p>> {
    let j = node.as_hash_join()?;
    let join = &j.join;
    // For a reversed page only the probe side must be unique, not the
    // preserved build. Bind requires that side's immediate int4 primary key.
    if !matches!(join.jointype, JoinType::JOIN_LEFT | JoinType::JOIN_RIGHT)
        || !join.inner_unique && !(reverse_page && join.jointype == JoinType::JOIN_RIGHT)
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
    // A right join preserves the build tuple. Its opposite key must
    // be unique independently of inner_unique.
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
    Some(Inner::Heap { scan, param: Some(param), attno: col.varattno })
}

fn equality<'p>(expr: Node<'p>, varno: i32, is_arg: &impl Fn(Node<'p>) -> bool) -> Option<()> {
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
    Some(())
}

// A one-column index-only input projects its key. Resolve INDEX_VAR
// through indextlist before reading the visible heap row with the same
// btree probe and snapshot as an ordinary index input. That read locks the
// row and the leaf page, where the executor locks the heap page it skips.
fn index_only_key<'p>(p: &'p PlannedStmt<'p>, i: &'p IndexOnlyScan<'p>, is_arg: impl Fn(Node<'p>) -> bool) -> Option<()> {
    if xact::IsInParallelMode() || xact::TransactionStartedDuringRecovery()
        || !i.scan.plan.qual.is_nil() || !i.indexorderby.is_nil() || !matches!(i.indexorderdir, -1 | 1)
        || i.indexqual.len() != 1 || i.recheckqual.len() != 1 || i.indextlist.len() != 1
        || !vars(&i.scan.plan.targetlist) || !vars(&i.indextlist)
    {
        return None;
    }
    scan_relation(p, &i.scan)?;
    for n in i.scan.plan.targetlist.iter() {
        let v = n.as_target_entry()?.expr.as_var()?;
        if v.varno != INDEX_VAR { return None; }
        slot(&i.indextlist, v)?;
    }
    equality(i.indexqual.nth(0), INDEX_VAR, &is_arg)?;
    equality(i.recheckqual.nth(0), INDEX_VAR, &is_arg)
}

fn index_key<'p>(p: &'p PlannedStmt<'p>, n: Node<'p>, is_arg: impl Fn(Node<'p>) -> bool) -> Option<&'p IndexScan<'p>> {
    let s = n.as_index_scan()?;
    if !plain_index(s) || s.indexqual.len() != 1 || s.indexqualorig.len() != 1 || !vars(&s.scan.plan.targetlist) {
        return None;
    }
    scan_relation(p, &s.scan)?;
    for (quals, varno) in [(&s.indexqual, INDEX_VAR), (&s.indexqualorig, s.scan.scanrelid as i32)] {
        equality(quals.nth(0), varno, &is_arg)?;
    }
    Some(s)
}

// A join whose two keys were reduced to constants can have a
// non-parameterized inner. Both copies of its equality must agree.
fn fixed_inner<'p>(p: &'p PlannedStmt<'p>, n: Node<'p>) -> Option<Inner<'p>> {
    if xact::IsolationIsSerializable() || xact::IsInParallelMode() || xact::TransactionStartedDuringRecovery() {
        return None;
    }
    let base = unmaterialize(n)?;
    if let Some(seq) = base.as_seq_scan() {
        let scan = &seq.scan;
        if !vars(&scan.plan.targetlist) { return None; }
        let (relid, _) = scan_relation(p, scan)?;
        let filter = small::filtered(scan, relid, 1)?;
        return Some(Inner::Heap { scan, param: None, attno: filter.attno });
    }
    let i = base.as_index_scan()?;
    if i.indexqual.len() != 1 { return None; }
    let key = probe::key_of(i.indexqual.nth(0))?;
    let is_arg = |n: Node<'_>| match key.value {
        probe::Value::Param(p) => n.as_param().is_some_and(|a| {
            a.paramkind == ParamKind::PARAM_EXTERN && a.paramtype == INT4OID && a.paramid == p.paramid
        }),
        probe::Value::Const(c) => n.as_const().is_some_and(|a| {
            a.consttype == INT4OID && a.constbyval && a.constlen == 4 && !a.constisnull
                && a.constvalue.as_i32() == c.constvalue.as_i32()
        }),
    };
    let scan = index_key(p, base, is_arg)?;
    Some(Inner::Index { scan, param: None, memo: true })
}

fn inner<'p>(p: &'p PlannedStmt<'p>, node: Node<'p>, reverse_page: bool) -> Option<Inner<'p>> {
    let Some(j) = node.as_nest_loop() else { return hash_inner(p, node, reverse_page) };
    let plan = &j.join.plan;
    if !matches!(j.join.jointype, JoinType::JOIN_LEFT | JoinType::JOIN_INNER)
        || !j.join.inner_unique || !plan.qual.is_nil()
    {
        return None;
    }
    if !j.join.joinqual.is_nil() {
        return heap_inner(p, j, plan.righttree?);
    }
    if j.nestParams.is_nil() {
        return fixed_inner(p, plan.righttree?);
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
    if let Some(i) = n.as_index_only_scan() {
        index_only_key(p, i, is_arg)?;
        return Some(Inner::Only { scan: i, param: v, memo: memo.is_some() });
    }
    let scan = index_key(p, n, is_arg)?;
    Some(Inner::Index { scan, param: Some(v), memo: memo.is_some() })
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
    let single = join(root).is_none();
    if single && ((root.as_seq_scan().is_none() && root.as_index_scan().is_none())
        || !p.paramExecTypes.is_nil() || xact::IsolationIsSerializable() && root.as_seq_scan().is_none()
        || xact::IsInParallelMode() || xact::TransactionStartedDuringRecovery())
    {
        return None;
    }
    let cols = &root.as_plan()?.targetlist;
    let (tlist, sorted_slots) = if let Some(r) = result {
        if !sorted {
            return None;
        }
        (&r.plan.targetlist, Some(cols))
    } else {
        (cols, None)
    };
    // Every reader below is the executor's own: heapam's scan locks the
    // relation as it begins and checks each page, and an index probe locks
    // through its AM. A copy of a table read once stays under that lock.
    let ssi = xact::IsolationIsSerializable();
    if xact::IsolationUsesXactSnapshot() && !ssi
        || ssi && (xact::IsInParallelMode() || xact::TransactionStartedDuringRecovery())
    {
        return None;
    }
    if p.commandType != CmdType::CMD_SELECT || p.utilityStmt.is_some() || !p.canSetTag || p.hasReturning || p.hasModifyingCTE
        || !p.rowMarks.is_nil() || !p.subplans.is_nil() || !p.resultRelations.is_nil() || !p.partPruneInfos.is_nil()
        || p.parallelModeNeeded || snapmgr::HistoricSnapshotActive() || tlist.is_nil()
    {
        return None;
    }
    let (_, count @ 1..=64) = select::page_limit(limit, ps, single)? else { return None };
    simple(limit)?;
    let right = right_build(root);
    if right && (sorted || !p.paramExecTypes.is_nil() || xact::IsInParallelMode() || xact::TransactionStartedDuringRecovery()) {
        return None;
    }
    // These build sides are bounded by a physical page and an immediate
    // primary key each. As with nested loops, the ordered outer stream
    // supplies exactly one row for each left join.
    let hash_page = sorted && !right
        && !xact::IsInParallelMode() && !xact::TransactionStartedDuringRecovery();
    let mut text = None;
    let mut hash_inputs = 0;
    let mut reverse_page = false;
    let mut joins = 0;
    while let Some(j) = join(node) {
        // A final right hash can preserve the same driver row as a left
        // lookup. Require a bare heap at the bottom, one join key and no
        // rejecting quals. Input::attach validates both the key and budget.
        if sorted && j.jointype != JoinType::JOIN_LEFT {
            if !hash_page || joins == 0 || !right_build(node)
                || driver_node(j)?.as_seq_scan().is_none()
            {
                return None;
            }
            reverse_page = true;
        }
        if joins == MAX_LOOKUPS || joins != 0 && !vars(&j.plan.targetlist) {
            return None;
        }
        simple(node)?;
        let rhs = inner(p, node, reverse_page)?;
        if let Inner::Index { scan, .. } = rhs {
            if !scan.scan.plan.qual.is_nil() {
                if text.is_some() { return None; }
                let mut qual = text_eq(scan)?;
                qual.input = joins;
                text = Some(qual);
            }
        }
        if node.as_hash_join().is_some() {
            if hash_page {
                hash_inputs += 1;
                if hash_inputs > 4 { return None; }
            } else if joins != 0 || !right && !vars(cols) {
                return None;
            }
        }
        // ExecNestLoop's inner_unique takes just the first visible match, in
        // this exact scan direction.
        if ssi && match rhs {
            Inner::Index { scan, .. } => scan.indexorderdir != 1,
            Inner::Only { scan, .. } => scan.indexorderdir != 1,
            Inner::Heap { .. } => false,
        } {
            return None;
        }
        joins += 1;
        node = driver_node(j)?;
        if right { break; }
    }
    if !hash_page && root.as_hash_join().is_some() && (joins != 1 || !right && !sorted || result.is_some()) {
        return None;
    }
    if let Some(qual) = &mut text {
        qual.input = joins - qual.input;
    }
    simple(node)?;
    let mut page_not = None;
    let driver = if let Some(i) = node.as_index_scan() {
        if !plain_index(i) || !single && !vars(&i.scan.plan.targetlist) || i.indexqual.is_nil() != i.indexqualorig.is_nil() {
            return None;
        }
        if right && (i.indexqual.len() != 1 || i.indexqualorig.len() != 1
            || i.indexqualorig.nth(0).node_tag() != NodeTag::T_OpExpr)
        {
            return None;
        }
        if !i.scan.plan.qual.is_nil() {
            if text.is_some() { return None; }
            // A point miss in the driving index can be proved before opening
            // any joins. Defer that shape to the existing outer-key path.
            if !single && i.indexqual.len() == 1 && i.indexqual.nth(0).node_tag() == NodeTag::T_OpExpr
                && probe::key_of(i.indexqual.nth(0)).is_some_and(|k| {
                    k.attno == 1 && k.opno == INT4_EQ && k.opfuncid == F_INT4EQ
                })
            {
                return None;
            }
            text = Some(text_eq(i)?);
        }
        let (relid, lockmode) = scan_relation(p, &i.scan)?;
        let page = i.indexqual.is_nil().then_some(count as u16);
        if !i.indexqual.iter().all(|n| n.node_tag() == NodeTag::T_OpExpr && probe::key_of(n).is_some()) {
            return None;
        }
        Driver::Index(select::Shape { scan: i, relid, lockmode, page })
    } else {
        let scan = &node.as_seq_scan()?.scan;
        if !single && !vars(&scan.plan.targetlist) { return None; }
        let (relid, _) = scan_relation(p, scan)?;
        let filter = if scan.plan.qual.is_nil() {
            None
        } else if reverse_page && scan.plan.qual.len() == 1 && scan.plan.qual.nth(0).as_bool_expr().is_some() {
            let b = scan.plan.qual.nth(0).as_bool_expr()?;
            if b.boolop != types_nodes::primnodes::BoolExprType::NOT_EXPR || b.args.len() != 1 {
                return None;
            }
            let v = b.args.nth(0).as_var()?;
            if v.varno != scan.scanrelid as i32 || v.varlevelsup != 0 || v.varattno <= 0
                || v.vartype != BOOLOID || v.varcollid != 0
            {
                return None;
            }
            page_not = Some(v);
            None
        } else {
            Some(small::filtered(scan, relid, count as u16)?)
        };
        if right && filter.is_none() { return None; }
        Driver::Heap(scan, relid, filter)
    };
    if text.is_some() && (sorted || right || ssi || xact::IsInParallelMode() || xact::TransactionStartedDuringRecovery()) {
        return None;
    }
    let order = if sorted {
        let Driver::Heap(_, _, ref filter) = driver else { return None };
        if (single || filter.is_some() || hash_inputs != 0) && (child.as_sort()?.gravity_rewrite.is_some()
            || xact::IsInParallelMode() || xact::TransactionStartedDuringRecovery())
        {
            return None;
        }
        Some(ordered::key(child, single || hash_inputs != 0, |v| {
            let key = column(root, joins, v)?;
            (key.input == 0).then_some(key.att)
        })?)
    } else {
        None
    };
    let mut s = Shape { ssi, tlist, root, count: count as u16, driver, order, sorted_slots, input_steps: 0, joins, hash_inputs, reverse_page, page_not, text, steps: 0 };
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

struct Filter {
    input: usize,
    att: i16,
    value: u64,
    frame: usize,
    scratch: mcx::MemoryContext,
}

pub(super) struct Scan<'m> {
    filter: Option<mcx::PgBox<'m, Filter>>,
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
        let filtered_sort = s.order.is_some() && matches!(s.driver, Driver::Heap(_, _, Some(_)));
        if s.hash_inputs > 1 && (s.hash_inputs as u64) * 16 * types_core::BLCKSZ as u64 > crate::inputs::hash_mem::work_mem_bytes() {
            return Ok(None);
        }
        if (s.ssi || right || s.joins == 0 || filtered_sort || s.hash_inputs != 0 || s.text.is_some())
            && snapmgr::GetActiveSnapshot().snapshot_type != types_snapshot::SNAPSHOT_MVCC
        {
            return Ok(None);
        }
        super::super::start_checks(p, gravity_program::Cmd::Select, mcx)?;
        let mut nodes = [s.root; MAX_LOOKUPS];
        let mut n = s.root;
        for cell in nodes[..s.joins].iter_mut().rev() {
            *cell = n;
            n = driver_node(join(n).expect("checked join")).expect("checked driver");
        }
        let reverse_pages = if s.reverse_page {
            // The reversed join is the last hash. Reserve the ordered driver
            // and every other one-page copy, including nested Material nodes.
            let material = nodes[..s.joins].iter().filter(|&&n| material_input(n)).count();
            let other = s.hash_inputs.saturating_sub(1) + material;
            let budget = crate::inputs::hash_mem::work_mem_bytes() / (16 * types_core::BLCKSZ as u64);
            let pages = budget.saturating_sub(16 + other as u64).min(12) as u32;
            if pages == 0 { return Ok(None); }
            pages
        } else { 0 };
        let mut inputs = PgVec::new_in(mcx);
        inputs.try_reserve_exact(s.joins + 1)
            .map_err(|_| mcx.oom((s.joins + 1) * core::mem::size_of::<Input<'_>>()))?;
        // In SSI open an index driver before the inner indexes, in plan
        // order, without touching any tuples. A heap driver locks its table
        // as it begins: it waits until after the inner checks.
        let first = s.ssi && matches!(s.driver, Driver::Index(_));
        if first {
            let Some(driver) = Input::driver(mcx, s, ps, false)? else { return Ok(None) };
            inputs.push(driver);
        }
        let mut required = 0;
        for (i, &node) in nodes[..s.joins].iter().enumerate() {
            let level = i + 1;
            if join(node).expect("checked join").jointype == JoinType::JOIN_INNER {
                required |= 1u32 << level;
            }
            let Some(inner) = Input::attach(mcx, p, node, level, s.ssi, ps, reverse_pages)? else { return Ok(None) };
            inputs.push(inner);
        }
        if !first {
            let Some(driver) = Input::driver(mcx, s, ps, required != 0 || s.text.is_some_and(|t| t.input == 0))? else { return Ok(None) };
            inputs.insert(0, driver);
        }
        super::super::start_gates::plan_gates(p, None)?;
        // With no join, the scan itself owns arbitrary projection expressions.
        // Check each physical attribute while binding them, including the
        // operands of branches that may never run.
        let direct = (s.joins == 0).then(|| &inputs[0]);
        let Some(mut steps) = project::make(mcx, s, direct)? else { return Ok(None) };
        let mut calls = builtin::Calls::new(mcx);
        let filter = if let Some(t) = s.text {
            if !inputs[t.input].accepts_var(t.var) { return Ok(None); }
            let filter = Filter {
                input: t.input,
                att: t.var.varattno,
                value: t.value,
                frame: calls.bind(mcx, 67, t.coll, 2)?,
                scratch: super::portal::page_row_context(),
            };
            Some(mcx::PgBox::try_new_in(filter, mcx).map_err(|_| mcx.oom_boxed(core::mem::size_of::<Filter>()))?)
        } else { None };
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
        Ok(Some(Self { inputs, steps, calls, computed, filter, required, check_input, hidden, remaining, ssi: s.ssi }))
    }

    fn matches(&mut self, input: usize) -> PgResult<bool> {
        let Some(f) = self.filter.as_mut().filter(|f| f.input == input) else { return Ok(true) };
        let (d, null) = self.inputs[input].read(f.att);
        if null { return Ok(false); }
        let (ok, null) = self.calls.eval(f.scratch.mcx(), f.frame, &[d, f.value], &[0, 0])?;
        f.scratch.reset();
        Ok(!null && ok != 0)
    }

    fn lookup(&mut self) -> PgResult<bool> {
        for i in 1..self.inputs.len() {
            let key = match self.inputs[i].source {
                Source::Outer(k) => {
                    let (d, null) = self.inputs[k.input].read(k.att);
                    (!null).then(|| Datum::from_u64(d).as_i32())
                }
                Source::Fixed(key) => key,
                Source::Driver => unreachable!("driver cannot be an inner input"),
            };
            let mut matched = self.inputs[i].seek(key, self.ssi)?;
            if matched && !self.matches(i)? {
                self.inputs[i].present = false;
                matched = false;
            }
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
            if self.matches(0)? && self.lookup()? { break; }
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
