//! Bind the projection to physical attributes. Branch targets skip the
//! unused arm of CASE or COALESCE, including any detoast performed by it.
use datum::Datum;
use gravity_expr::nodes::func::expr_type;
use mcx::{Mcx, PgVec};
use types_core::{Oid, BOOLOID, INT4OID, TEXTOID};
use types_error::PgResult;
use types_nodes::primnodes::{BoolExprType, NullTestType};
use types_nodes::{Node, NodeTag};

use super::{builtin, column, Column, Input, Shape};

const MAX_ARMS: usize = 8;
pub(crate) const MAX_DEPTH: usize = 24;

#[derive(Clone, Copy)]
pub(super) enum Op {
    Read(Column),
    Constant(u64, bool),
    IsNull(bool),
    StrictBinary(Oid, Oid),
    Part(Oid, Oid, usize),
    AsText(Oid),
    Timestamp,
    ShortCircuit(bool, usize),
    Combine(bool),
    Branch(usize),
    Jump(usize),
    Pick(usize),
}

pub(super) struct Tape<'a, 'm> {
    buf: Option<&'a mut PgVec<'m, Op>>,
    n: usize,
}

impl Tape<'_, '_> {
    pub(super) fn count() -> Self {
        Self { buf: None, n: 0 }
    }

    pub(super) fn len(&self) -> usize {
        self.n
    }

    fn emit(&mut self, op: Op) -> usize {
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

    pub(super) fn lower<'p>(&mut self, s: &Shape<'p>, n: Node<'p>, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let child = depth + 1;
        if let Some(v) = n.as_var() {
            self.emit(Op::Read(column(s.root, s.joins, v)?));
        } else if let Some(c) = n.as_const() {
            self.emit(Op::Constant(c.constvalue.as_u64(), c.constisnull));
        } else if let Some(t) = n.as_null_test() {
            if t.argisrow { return None; }
            self.lower(s, t.arg?, child)?;
            self.emit(Op::IsNull(t.nulltesttype == NullTestType::IS_NULL));
        } else if let Some(b) = n.as_bool_expr() {
            let decisive = match b.boolop {
                BoolExprType::AND_EXPR => false,
                BoolExprType::OR_EXPR => true,
                _ => return None,
            };
            if b.args.len() != 2 || !b.args.iter().all(|a| expr_type(a) == BOOLOID) { return None; }
            self.lower(s, b.args.nth(0), child)?;
            let done = self.emit(Op::ShortCircuit(decisive, 0));
            self.lower(s, b.args.nth(1), child)?;
            self.emit(Op::Combine(decisive));
            self.patch(done);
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
            if c.args.len() != 2 || !c.args.iter().all(|a| expr_type(a) == c.coalescetype) {
                return None;
            }
            self.lower(s, c.args.nth(0), child)?;
            let done = self.emit(Op::Pick(0));
            self.lower(s, c.args.nth(1), child)?;
            self.patch(done);
        } else if let Some(io) = n.as_coerce_via_io() {
            if io.resulttype != TEXTOID { return None; }
            let f = builtin::text_output(expr_type(io.arg))?;
            self.lower(s, io.arg, child)?;
            self.emit(Op::AsText(f));
        } else if let Some(f) = n.as_func_expr() {
            if builtin::part(f) {
                self.lower(s, f.args.nth(0), child)?;
                self.lower(s, f.args.nth(1), child)?;
                self.emit(Op::Part(f.funcid, f.inputcollid, 0));
            } else if f.funcid == 2024 && !f.funcretset && !f.funcvariadic && f.args.len() == 1
                && f.funcresulttype == types_core::TIMESTAMPOID && expr_type(f.args.nth(0)) == types_core::DATEOID
            {
                self.lower(s, f.args.nth(0), child)?;
                self.emit(Op::Timestamp);
            } else {
                return None;
            }
        } else if n.node_tag() == NodeTag::T_OpExpr {
            let op = n.as_op_expr()?;
            if op.opretset || op.args.len() != 2 { return None; }
            // Strict built-ins with no SQL callbacks. Use the original
            // operator function and collation, also for nondeterministic text.
            let ty = match (op.opno, op.opfuncid, op.opresulttype) {
                (654, 1258, TEXTOID) | (98, 67, BOOLOID) | (531, 157, BOOLOID) | (1209, 850, BOOLOID) => TEXTOID,
                (96, 65, BOOLOID) | (518, 144, BOOLOID) | (97, 66, BOOLOID) | (523, 149, BOOLOID)
                | (521, 147, BOOLOID) | (525, 150, BOOLOID) => INT4OID,
                (670, 293, BOOLOID) | (672, 295, BOOLOID) | (673, 296, BOOLOID)
                | (674, 297, BOOLOID) | (675, 298, BOOLOID) => types_core::FLOAT8OID,
                _ => return None,
            };
            for arg in op.args.iter() {
                if expr_type(arg) != ty { return None; }
                self.lower(s, arg, child)?;
            }
            self.emit(Op::StrictBinary(op.opfuncid, op.inputcollid));
        } else {
            return None;
        }
        Some(())
    }
}

pub(super) fn make<'m>(mcx: Mcx<'m>, s: &Shape<'_>) -> PgResult<PgVec<'m, Op>> {
    let mut steps = PgVec::new_in(mcx);
    steps.try_reserve_exact(s.steps).map_err(|_| mcx.oom(s.steps * core::mem::size_of::<Op>()))?;
    let mut tape = Tape { buf: Some(&mut steps), n: 0 };
    for t in s.tlist.iter() {
        let te = t.as_target_entry().expect("target checked at Bind");
        tape.lower(s, te.expr, 0).expect("projection checked at Bind");
    }
    debug_assert_eq!(steps.len(), s.steps);
    Ok(steps)
}

fn pop(values: &mut PgVec<'_, u64>, nulls: &mut PgVec<'_, u8>) -> (u64, bool) {
    (values.pop().expect("operand"), nulls.pop().expect("null flag") != 0)
}

pub(super) fn execute(inputs: &mut [Input<'_>], steps: &[Op], parts: &mut builtin::Parts<'_>, row: Mcx<'_>,
                      values: &mut PgVec<'_, u64>, nulls: &mut PgVec<'_, u8>) -> PgResult<()> {
    values.clear();
    nulls.clear();
    let mut pc = 0;
    while pc < steps.len() {
        let op = steps[pc];
        pc += 1;
        let (d, null) = match op {
            Op::Read(c) => inputs[c.input].read(c.att),
            Op::Constant(v, null) => (v, null),
            Op::IsNull(test) => {
                let (_, null) = pop(values, nulls);
                (u64::from(null == test), false)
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
            Op::AsText(func) => {
                let (v, null) = pop(values, nulls);
                if null { (0, true) } else { (builtin::as_text(row, func, v)?, false) }
            }
            Op::Timestamp => {
                let (v, null) = pop(values, nulls);
                if null { (0, true) } else {
                    let t = fmgr_core::oid_function_call1_coll_in(2024, 0, row, Datum::from_u64(v))?;
                    (t.as_u64(), false)
                }
            }
            Op::Part(_, _, i) => {
                let (b, bn) = pop(values, nulls);
                let (a, an) = pop(values, nulls);
                if an || bn { (0, true) } else { parts.eval(row, i, a, b)? }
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
