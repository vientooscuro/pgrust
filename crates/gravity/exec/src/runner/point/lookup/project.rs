//! Bind the projection to physical attributes. Branch targets skip the
//! unused arm of CASE or COALESCE, including any detoast performed by it.
use datum::Datum;
use gravity_expr::nodes::func::expr_type;
use mcx::{Mcx, PgVec};
use types_core::{Oid, BOOLOID, INT4OID, TEXTOID};
use types_core::catalog::{DATEOID, INTERVALOID, NUMERICOID, TIMESTAMPTZOID};
use types_error::PgResult;
use types_nodes::primnodes::{BoolExprType, NullTestType, ScalarArrayOpExpr};
use types_nodes::{Node, NodeTag};

use super::{builtin, column, Column, Input, Shape};

const MAX_ARMS: usize = 32;
pub(crate) const MAX_DEPTH: usize = 24;

#[derive(Clone, Copy)]
pub(super) enum Op<'p> {
    Read(Column),
    Sorted(usize),
    Constant(u64, bool),
    IsNull(bool),
    Not,
    StrictBinary(Oid, Oid),
    Call(Oid, Oid, u8, usize),
    Json(Node<'p>, usize),
    Any(&'p ScalarArrayOpExpr<'p>, usize),
    AsText(Oid),
    FromText(Oid),
    ShortCircuit(bool, usize),
    Combine(bool),
    Branch(usize),
    Jump(usize),
    Pick(usize),
}

pub(super) struct Tape<'a, 'm, 'p> {
    buf: Option<&'a mut PgVec<'m, Op<'p>>>,
    n: usize,
    below: bool,
    direct: Option<&'a Input<'m>>,
}

impl<'p> Tape<'_, '_, 'p> {
    pub(super) fn count() -> Self {
        Self { buf: None, n: 0, below: false, direct: None }
    }

    pub(super) fn len(&self) -> usize {
        self.n
    }

    fn emit(&mut self, op: Op<'p>) -> usize {
        let i = self.n;
        if let Some(steps) = &mut self.buf {
            steps.push(op);
        }
        self.n += 1;
        i
    }

    fn patch(&mut self, i: usize) {
        if let Some(steps) = &mut self.buf {
            match &mut steps[i] {
                Op::Branch(n) | Op::Jump(n) | Op::Pick(n) | Op::ShortCircuit(_, n) => *n = self.n,
                _ => unreachable!("branch target"),
            }
        }
    }

    pub(super) fn input(&mut self, s: &Shape<'p>, cols: &'p types_nodes::list::NodeList<'p>) -> Option<()> {
        self.below = true;
        for (i, n) in cols.iter().enumerate() {
            let t = n.as_target_entry()?;
            if t.resno as usize != i + 1 || super::out::cstring(t) { return None; }
            self.lower(s, t.expr, 0)?;
        }
        self.below = false;
        Some(())
    }

    pub(super) fn lower(&mut self, s: &Shape<'p>, n: Node<'p>, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let child = depth + 1;
        let before_sort = self.below || s.projects_before_sort();
        if let Some(v) = n.as_var() {
            let v = if let Some(cols) = s.sorted_slots.filter(|_| !self.below) {
                if v.varno != super::OUTER_VAR { return None; }
                if s.input_steps != 0 {
                    use gravity_expr::nodes::func::{expr_collation, expr_typmod};
                    let i = usize::try_from(v.varattno).ok()?.checked_sub(1)?;
                    let te = cols.as_slice().get(i)?.as_target_entry()?;
                    if te.resjunk || te.resno != v.varattno || v.varlevelsup != 0
                        || v.vartype != expr_type(te.expr) || v.vartypmod != expr_typmod(te.expr)
                        || v.varcollid != expr_collation(te.expr)
                    {
                        return None;
                    }
                    self.emit(Op::Sorted(i));
                    return Some(());
                }
                super::slot(cols, v)?
            } else {
                v
            };
            if self.direct.is_some_and(|input| !input.accepts_var(v)) { return None; }
            self.emit(Op::Read(column(s.root, s.joins, v)?));
        } else if let Some(c) = n.as_const() {
            self.emit(Op::Constant(c.constvalue.as_u64(), c.constisnull));
        } else if let Some(t) = n.as_null_test() {
            if t.argisrow { return None; }
            self.lower(s, t.arg?, child)?;
            self.emit(Op::IsNull(t.nulltesttype == NullTestType::IS_NULL));
        } else if let Some(b) = n.as_bool_expr() {
            let len = b.args.len();
            if len > MAX_ARMS || !b.args.iter().all(|a| expr_type(a) == BOOLOID) {
                return None;
            }
            if b.boolop == BoolExprType::NOT_EXPR && len == 1 {
                self.lower(s, b.args.nth(0), child)?;
                self.emit(Op::Not);
                return Some(());
            }
            let decisive = match b.boolop {
                BoolExprType::AND_EXPR if len >= 2 => false,
                BoolExprType::OR_EXPR if len >= 2 => true,
                _ => return None,
            };
            let mut exits = [0; MAX_ARMS - 1];
            self.lower(s, b.args.nth(0), child)?;
            for (arg, exit) in b.args.iter().skip(1).zip(&mut exits) {
                *exit = self.emit(Op::ShortCircuit(decisive, 0));
                self.lower(s, arg, child)?;
                self.emit(Op::Combine(decisive));
            }
            for &exit in &exits[..len - 1] {
                self.patch(exit);
            }
        } else if let Some(c) = n.as_case_expr() {
            if c.arg.is_some() || !(1..=MAX_ARMS).contains(&c.args.len()) || expr_type(c.defresult?) != c.casetype {
                return None;
            }
            let mut exits = [0; MAX_ARMS];
            for (arm, exit) in c.args.iter().zip(&mut exits) {
                let w = arm.as_case_when()?;
                if expr_type(w.expr?) != BOOLOID || expr_type(w.result?) != c.casetype { return None; }
                self.lower(s, w.expr?, child)?;
                let on_false = self.emit(Op::Branch(0));
                self.lower(s, w.result?, child)?;
                *exit = self.emit(Op::Jump(0));
                self.patch(on_false);
            }
            self.lower(s, c.defresult?, child)?;
            for &exit in &exits[..c.args.len()] {
                self.patch(exit);
            }
        } else if let Some(c) = n.as_coalesce_expr() {
            let len = c.args.len();
            if !(1..=MAX_ARMS).contains(&len)
                || !c.args.iter().all(|a| expr_type(a) == c.coalescetype)
            {
                return None;
            }
            let mut exits = [0; MAX_ARMS - 1];
            self.lower(s, c.args.nth(0), child)?;
            for (arg, exit) in c.args.iter().skip(1).zip(&mut exits) {
                *exit = self.emit(Op::Pick(0));
                self.lower(s, arg, child)?;
            }
            for &exit in &exits[..len - 1] {
                self.patch(exit);
            }
        } else if let Some(io) = n.as_coerce_via_io() {
            if !before_sort && expr_type(io.arg) == TEXTOID
                && matches!(io.resulttype, INT4OID | INTERVALOID | NUMERICOID)
            {
                self.lower(s, io.arg, child)?;
                self.emit(Op::FromText(io.resulttype));
                return Some(());
            }
            if io.resulttype != TEXTOID { return None; }
            let f = builtin::text_output(expr_type(io.arg))?;
            if before_sort && !matches!(f, 39 | 43 | 461) { return None; }
            self.lower(s, io.arg, child)?;
            self.emit(Op::AsText(f));
        } else if let Some(f) = n.as_func_expr() {
            if before_sort { return None; }
            if builtin::supports_json(f) {
                // Each completed sibling still occupies a slot while lowering the next.
                for (i, arg) in f.args.iter().enumerate() {
                    self.lower(s, arg, depth + i.max(1))?;
                }
                self.emit(Op::Json(n, 0));
                return Some(());
            }
            if !builtin::supported(f) { return None; }
            for (i, arg) in f.args.iter().enumerate() {
                self.lower(s, arg, depth + i.max(1))?;
            }
            self.emit(Op::Call(f.funcid, f.inputcollid, f.args.len() as u8, 0));
        } else if let Some(a) = n.as_scalar_array_op_expr() {
            if before_sort || !builtin::supports_any(a) { return None; }
            self.lower(s, a.args.nth(0), child)?;
            self.emit(Op::Any(a, 0));
        } else if n.node_tag() == NodeTag::T_OpExpr {
            let op = n.as_op_expr()?;
            if op.opretset || op.args.len() != 2 { return None; }
            // Replay may span portal executions. Exclude operators relying
            // on session state, callbacks or locale-specific behavior.
            if before_sort && !matches!(op.opfuncid, 1258 | 65 | 144 | 66 | 149 | 147 | 150 | 141 | 181) {
                use gravity_fn::typesem::collation::{C_COLLATION_OID, DEFAULT_COLLATION_OID, POSIX_COLLATION_OID};
                // Replay text equality only for the fixed database default, C or POSIX.
                if !matches!(op.opfuncid, 67 | 157)
                    || !matches!(op.inputcollid, C_COLLATION_OID | DEFAULT_COLLATION_OID | POSIX_COLLATION_OID)
                {
                    return None;
                }
            }
            // Strict built-ins with no SQL callbacks. Use the original
            // operator function and collation, also for nondeterministic text.
            let left = match (op.opno, op.opfuncid, op.opresulttype) {
                (654, 1258, TEXTOID) | (98, 67, BOOLOID) | (531, 157, BOOLOID) | (1209, 850, BOOLOID) => TEXTOID,
                (1322, 1154, BOOLOID) | (1325, 1156, BOOLOID) | (1328, 1188, INTERVALOID)
                | (1327, 1189, TIMESTAMPTZOID) => TIMESTAMPTZOID,
                (1332, 1164, BOOLOID) => INTERVALOID,
                (2384, 2377, BOOLOID) | (2385, 2378, BOOLOID) | (2386, 2379, BOOLOID)
                | (2387, 2381, BOOLOID) | (2388, 2380, BOOLOID) | (2389, 2382, BOOLOID) => TIMESTAMPTZOID,
                (1101, 1142, DATEOID) => DATEOID,
                (1096, 1088, BOOLOID) => DATEOID,
                (528, 154, INT4OID) | (551, 177, INT4OID) => INT4OID,
                (592, 219, types_core::FLOAT8OID) | (593, 217, types_core::FLOAT8OID)
                | (594, 216, types_core::FLOAT8OID) => types_core::FLOAT8OID,
                (1752, 1718, BOOLOID) | (1753, 1719, BOOLOID) | (1754, 1722, BOOLOID)
                | (1755, 1723, BOOLOID) | (1756, 1720, BOOLOID) | (1757, 1721, BOOLOID)
                | (1758, 1724, NUMERICOID) | (1759, 1725, NUMERICOID) => NUMERICOID,
                (1761, 1727, NUMERICOID) | (1760, 1726, NUMERICOID) => NUMERICOID,
                (514, 141, INT4OID) | (555, 181, INT4OID) | (96, 65, BOOLOID) | (518, 144, BOOLOID) | (97, 66, BOOLOID) | (523, 149, BOOLOID)
                | (521, 147, BOOLOID) | (525, 150, BOOLOID) => INT4OID,
                (591, 218, types_core::FLOAT8OID) | (670, 293, BOOLOID) | (672, 295, BOOLOID) | (673, 296, BOOLOID)
                | (674, 297, BOOLOID) | (675, 298, BOOLOID) => types_core::FLOAT8OID,
                _ => return None,
            };
            let right = match op.opfuncid {
                1142 => INT4OID,
                1189 => INTERVALOID,
                2377..=2382 => DATEOID,
                _ => left,
            };
            for (arg, ty) in op.args.iter().zip([left, right]) {
                if expr_type(arg) != ty { return None; }
                self.lower(s, arg, child)?;
            }
            if matches!(op.opfuncid, 141 | 154 | 177 | 216..=219 | 1142 | 1189 | 1156 | 1164 | 1718..=1726 | 2377..=2382) {
                self.emit(Op::Call(op.opfuncid, op.inputcollid, 2, 0));
            } else {
                self.emit(Op::StrictBinary(op.opfuncid, op.inputcollid));
            }
        } else {
            return None;
        }
        Some(())
    }
}

pub(super) fn make<'m, 'p>(mcx: Mcx<'m>, s: &Shape<'p>, direct: Option<&Input<'m>>) -> PgResult<Option<PgVec<'m, Op<'p>>>> {
    let mut steps = PgVec::new_in(mcx);
    steps.try_reserve_exact(s.steps).map_err(|_| mcx.oom(s.steps * core::mem::size_of::<Op>()))?;
    let mut tape = Tape { buf: Some(&mut steps), n: 0, below: false, direct };
    if s.input_steps != 0 {
        if tape.input(s, s.sorted_slots.expect("input columns")).is_none() { return Ok(None); }
        debug_assert_eq!(tape.len(), s.input_steps);
    }
    for t in s.tlist.iter() {
        let te = t.as_target_entry().expect("target checked at Bind");
        if tape.lower(s, te.expr, 0).is_none() { return Ok(None); }
    }
    debug_assert_eq!(steps.len(), s.steps);
    Ok(Some(steps))
}

fn pop(values: &mut PgVec<'_, u64>, nulls: &mut PgVec<'_, u8>) -> (u64, bool) {
    (values.pop().expect("operand"), nulls.pop().expect("null flag") != 0)
}

pub(super) fn execute(inputs: &mut [Input<'_>], steps: &[Op<'_>], calls: &mut builtin::Calls<'_>, row: Mcx<'_>,
                      values: &mut PgVec<'_, u64>, nulls: &mut PgVec<'_, u8>) -> PgResult<()> {
    values.clear();
    nulls.clear();
    let mut pc = 0;
    while pc < steps.len() {
        let op = steps[pc];
        pc += 1;
        let (d, null) = match op {
            Op::Read(c) => inputs[c.input].read(c.att),
            Op::Sorted(i) => (values[i], nulls[i] != 0),
            Op::Constant(v, null) => (v, null),
            Op::IsNull(test) => {
                let (_, null) = pop(values, nulls);
                (u64::from(null == test), false)
            }
            Op::Not => {
                let (value, null) = pop(values, nulls);
                (u64::from(!null && value == 0), null)
            }
            Op::ShortCircuit(decisive, target) => {
                if *nulls.last().expect("boolean") == 0 && (*values.last().expect("boolean") != 0) == decisive {
                    pc = target;
                }
                continue;
            }
            Op::Combine(decisive) => {
                // The left input was not decisive. A right FALSE in AND
                // (TRUE in OR) wins even if the left input was NULL.
                let (b, bn) = pop(values, nulls);
                let (_, an) = pop(values, nulls);
                (b, bn || an && (b != 0) != decisive)
            }
            Op::FromText(ty) => {
                let (v, null) = pop(values, nulls);
                if null { (0, true) } else { (builtin::from_text(row, ty, v)?, false) }
            }
            Op::AsText(func) => {
                let (v, null) = pop(values, nulls);
                if null { (0, true) } else { (builtin::as_text(row, func, v)?, false) }
            }
            Op::Call(_, _, arity, i) => {
                let base = values.len() - arity as usize;
                let d = calls.eval(row, i, &values[base..], &nulls[base..])?;
                values.truncate(base);
                nulls.truncate(base);
                d
            }
            Op::Json(node, i) => {
                let base = values.len() - node.as_func_expr().expect("JSON constructor").args.len();
                let d = calls.json(row, i, &values[base..], &nulls[base..])?;
                values.truncate(base);
                nulls.truncate(base);
                d
            }
            Op::Any(_, i) => {
                let (v, null) = pop(values, nulls);
                calls.any(row, i, v, null)?
            }
            Op::StrictBinary(func, coll) => {
                let (b, bn) = pop(values, nulls);
                let (a, an) = pop(values, nulls);
                if an || bn {
                    (0, true)
                } else {
                    let mut f = fmgr_core::fmgr_info(func)?;
                    let d = fmgr_core::function_call2_coll_in(
                        &mut f, coll, row, Datum::from_u64(a), Datum::from_u64(b),
                    )?;
                    (d.as_u64(), false)
                }
            }
            Op::Branch(target) => {
                let (v, null) = pop(values, nulls);
                if null || v == 0 { pc = target; }
                continue;
            }
            Op::Jump(target) => {
                pc = target;
                continue;
            }
            Op::Pick(target) => {
                if *nulls.last().expect("coalesce operand") != 0 {
                    pop(values, nulls);
                } else {
                    pc = target;
                }
                continue;
            }
        };
        values.push(d);
        nulls.push(u8::from(null));
    }
    Ok(())
}
