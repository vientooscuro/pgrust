//! Integer and boolean expressions over variables, constants and record fields (`i + 1`, `NOT found`, `n % 2 = 0`), the bulk
//! of a loop's statements, computed from the datums in place. An expression keeps its compiled program: that one runs, and
//! raises, whenever this reading meets what it does not do itself (an overflow, a division by zero, a datum of another type).

use super::*;
use types_nodes::primnodes::{BoolExpr, BoolExprType, Const, FuncExpr, NullTest, NullTestType, OpExpr, Param, ParamKind};

const DEPTH: usize = 8;
const LONGEST: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ty {
    I4,
    I8,
    Bool,
}

impl Ty {
    fn of(t: Oid) -> Option<Ty> {
        match t {
            INT4OID => Some(Ty::I4),
            INT8OID => Some(Ty::I8),
            BOOLOID => Some(Ty::Bool),
            _ => None,
        }
    }

    #[inline(always)]
    fn read(self, d: Datum) -> i64 {
        match self {
            Ty::I4 => i64::from(d.as_i32()),
            Ty::I8 => d.as_i64(),
            Ty::Bool => i64::from(d.as_bool()),
        }
    }

    #[inline(always)]
    fn datum(self, v: i64) -> Datum {
        match self {
            Ty::I4 => Datum::from_i32(v as i32),
            Ty::I8 => Datum::from_i64(v),
            Ty::Bool => Datum::from_bool(v != 0),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Bin {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

// A postfix program over a stack of (value, is null).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Var(Dno, Ty),
    Field(Dno, Dno, Oid, Ty),
    Const(i64, bool),
    /// Two strict arguments; `true`: the result is an int4.
    Bin(Bin, bool),
    Neg(bool),
    /// int8 to int4 (int4 to int8 does nothing here).
    ToI4,
    Not,
    And,
    Or,
    IsNull(bool),
}

pub(super) struct Quick {
    ops: Box<[Op]>,
    ret: Ty,
    // The plan cache's invalidations and the search path the plan was last found valid under.
    valid: core::cell::Cell<(u64, u64)>,
}

// (operation, int4 result): the builtins over int4 and int8.
fn binary(funcid: Oid) -> Option<(Bin, bool)> {
    use Bin::*;
    Some(match funcid {
        177 => (Add, true),
        181 => (Sub, true),
        141 => (Mul, true),
        154 => (Div, true),
        156 => (Mod, true),
        463 | 1274 | 1278 => (Add, false),
        464 | 1275 | 1279 => (Sub, false),
        465 | 1276 | 1280 => (Mul, false),
        466 | 1277 | 1281 => (Div, false),
        945 | 947 => (Mod, false),
        65 | 467 | 474 | 852 => (Eq, false),
        144 | 468 | 475 | 853 => (Ne, false),
        66 | 469 | 476 | 854 => (Lt, false),
        147 | 470 | 477 | 855 => (Gt, false),
        149 | 471 | 478 | 856 => (Le, false),
        150 | 472 | 479 | 857 => (Ge, false),
        _ => return None,
    })
}

struct Build<'f> {
    func: &'f PlFunction,
    ops: Vec<Op>,
    depth: usize,
}

impl Build<'_> {
    fn push(&mut self, op: Op, takes: usize) -> Option<()> {
        self.depth = self.depth - takes + 1;
        if self.depth > DEPTH || self.ops.len() == LONGEST {
            return None;
        }
        self.ops.push(op);
        Some(())
    }

    fn call(&mut self, funcid: Oid, args: &types_nodes::NodeList<'_>) -> Option<()> {
        for a in args.iter() {
            self.node(a)?;
        }
        match (funcid, args.len()) {
            (212, 1) => self.push(Op::Neg(true), 1),
            (462, 1) => self.push(Op::Neg(false), 1),
            (480, 1) => self.push(Op::ToI4, 1),
            (481, 1) => Some(()),
            (_, 2) => binary(funcid).and_then(|(b, i4)| self.push(Op::Bin(b, i4), 2)),
            _ => None,
        }
    }

    fn node(&mut self, n: types_nodes::Node<'_>) -> Option<()> {
        if self.ops.len() == LONGEST {
            return None;
        }
        if let Some(p) = n.as_variant::<Param>() {
            let ty = Ty::of(p.paramtype).filter(|_| p.paramkind == ParamKind::PARAM_EXTERN)?;
            let dno = p.paramid - 1;
            let op = match self.func.datums.get(usize::try_from(dno).ok()?)? {
                PlDatum::Var(v) if v.datatype.typoid == p.paramtype => Op::Var(dno, ty),
                PlDatum::RecField(f) => Op::Field(dno, f.recparentno, p.paramtype, ty),
                _ => return None,
            };
            self.push(op, 0)
        } else if let Some(c) = n.as_variant::<Const>() {
            let ty = Ty::of(c.consttype)?;
            let v = if c.constisnull { 0 } else { ty.read(c.constvalue) };
            self.push(Op::Const(v, c.constisnull), 0)
        } else if let Some(o) = n.as_variant::<OpExpr>() {
            self.call(o.opfuncid, &o.args)
        } else if let Some(f) = n.as_variant::<FuncExpr>() {
            self.call(f.funcid, &f.args)
        } else if let Some(b) = n.as_variant::<BoolExpr>() {
            let (op, takes) = match b.boolop {
                BoolExprType::NOT_EXPR => (Op::Not, 1),
                BoolExprType::AND_EXPR => (Op::And, 2),
                BoolExprType::OR_EXPR => (Op::Or, 2),
            };
            for (i, a) in b.args.iter().enumerate() {
                self.node(a)?;
                if i + 1 >= takes {
                    self.push(op, takes)?;
                }
            }
            Some(())
        } else if let Some(t) = n.as_variant::<NullTest>() {
            self.node(t.arg.filter(|_| !t.argisrow)?)?;
            self.push(Op::IsNull(t.nulltesttype == NullTestType::IS_NULL), 1)
        } else {
            None
        }
    }
}

impl Quick {
    pub(super) fn of(func: &PlFunction, node: types_nodes::Node<'_>, rettype: Oid) -> Option<Box<Quick>> {
        let ret = Ty::of(rettype)?;
        let mut b = Build { func, ops: Vec::new(), depth: 0 };
        b.node(node)?;
        debug_assert_eq!(b.depth, 1);
        Some(Box::new(Quick { ops: b.ops.into_boxed_slice(), ret, valid: core::cell::Cell::new((u64::MAX, u64::MAX)) }))
    }

    // None: the compiled program is to answer.
    #[inline]
    fn run(&self, mut var: impl FnMut(Dno) -> Option<(Datum, bool)>, mut field: impl FnMut(Dno, Dno, Oid) -> Option<(Datum, bool)>) -> Option<(Datum, bool)> {
        let mut st = [(0i64, false); DEPTH];
        let mut n = 0usize;
        for op in self.ops.iter() {
            match *op {
                Op::Var(dno, ty) => {
                    let (d, null) = var(dno)?;
                    st[n & (DEPTH - 1)] = (if null { 0 } else { ty.read(d) }, null);
                    n += 1;
                }
                Op::Field(dno, rec, t, ty) => {
                    let (d, null) = field(dno, rec, t)?;
                    st[n & (DEPTH - 1)] = (if null { 0 } else { ty.read(d) }, null);
                    n += 1;
                }
                Op::Const(v, null) => {
                    st[n & (DEPTH - 1)] = (v, null);
                    n += 1;
                }
                Op::Bin(b, i4) => {
                    n -= 1;
                    let (y, yn) = st[n & (DEPTH - 1)];
                    let (x, xn) = st[(n - 1) & (DEPTH - 1)];
                    let r = if xn || yn { (0, true) } else { (binary_value(b, x, y).filter(|&v| !i4 || i32::try_from(v).is_ok())?, false) };
                    st[(n - 1) & (DEPTH - 1)] = r;
                }
                Op::Neg(i4) => {
                    let (x, null) = st[(n - 1) & (DEPTH - 1)];
                    st[(n - 1) & (DEPTH - 1)] = (x.checked_neg().filter(|&v| !i4 || i32::try_from(v).is_ok())?, null);
                }
                Op::ToI4 => {
                    i32::try_from(st[(n - 1) & (DEPTH - 1)].0).ok()?;
                }
                Op::Not => {
                    let t = &mut st[(n - 1) & (DEPTH - 1)];
                    t.0 = i64::from(t.0 == 0 && !t.1);
                }
                Op::And | Op::Or => {
                    n -= 1;
                    let ((y, yn), (x, xn)) = (st[n & (DEPTH - 1)], st[(n - 1) & (DEPTH - 1)]);
                    // The value that decides whatever the other argument is.
                    let sure = i64::from(*op == Op::Or);
                    st[(n - 1) & (DEPTH - 1)] = if !xn && x == sure || !yn && y == sure {
                        (sure, false)
                    } else if xn || yn {
                        (0, true)
                    } else {
                        (1 - sure, false)
                    };
                }
                Op::IsNull(want) => {
                    let t = &mut st[(n - 1) & (DEPTH - 1)];
                    *t = (i64::from(t.1 == want), false);
                }
            }
        }
        let (v, null) = st[0];
        Some((if null { Datum::null() } else { self.ret.datum(v) }, null))
    }
}

#[inline(always)]
fn binary_value(b: Bin, x: i64, y: i64) -> Option<i64> {
    Some(match b {
        Bin::Add => x.checked_add(y)?,
        Bin::Sub => x.checked_sub(y)?,
        Bin::Mul => x.checked_mul(y)?,
        Bin::Div => x.checked_div(y)?,
        // int4mod / int8mod: anything modulo -1 is 0
        Bin::Mod if y == -1 => 0,
        Bin::Mod => x.checked_rem(y)?,
        Bin::Eq => i64::from(x == y),
        Bin::Ne => i64::from(x != y),
        Bin::Lt => i64::from(x < y),
        Bin::Le => i64::from(x <= y),
        Bin::Gt => i64::from(x > y),
        Bin::Ge => i64::from(x >= y),
    })
}

impl<'a> Estate<'a> {
    // The expression's value when it is a `Quick` one, its program built in this transaction and its plan still valid.
    pub(super) fn eval_quick(&mut self, expr: &PlExpr) -> PgResult<Option<(Datum, bool, Oid, i32)>> {
        loop {
            let read = with_quick(expr.expr_id, |se, q| {
                let stands = catalog_namespace::StandingSearchPathGeneration().is_some_and(|g| q.valid.get() == (plancache::PlanCacheInvalCounter(), g));
                if !stands {
                    return Err((se.psrc, se.cplan));
                }
                Ok(self.run_quick(q).map(|(v, isnull)| (v, isnull, se.rettype, se.rettypmod)))
            });
            let (psrc, cplan) = match read {
                None => return Ok(None),
                Some(Ok(value)) => return Ok(value),
                Some(Err(plan)) => plan,
            };
            // Outside the plans' borrow: either may read the catalogs.
            let now = (plancache::PlanCacheInvalCounter(), catalog_namespace::ActiveSearchPathGeneration()?);
            if !plancache::CachedPlanIsSimplyValid(psrc, cplan)? {
                return Ok(None);
            }
            // What the check itself invalidated, or a path that does not stand, is for the general evaluation.
            let stands = now.0 == plancache::PlanCacheInvalCounter() && catalog_namespace::StandingSearchPathGeneration() == Some(now.1);
            let noted = with_quick(expr.expr_id, |se, q| {
                let same = (se.psrc, se.cplan) == (psrc, cplan);
                if same {
                    q.valid.set(now);
                }
                same
            });
            if !stands || noted != Some(true) {
                return Ok(None);
            }
        }
    }

    #[inline]
    fn run_quick(&self, q: &Quick) -> Option<(Datum, bool)> {
        let (datums, promised, fields, retyped) = (&self.datums, &self.promise_pending, &self.recfield_idx, &self.var_type_overrides);
        let plain = |dno: Dno| (promised.is_empty() || !promised.contains(&dno)) && (retyped.is_empty() || !retyped.contains_key(&dno));
        let var = |dno: Dno| match &datums[dno as usize] {
            DatumVal::Var { value, isnull, exp: None, .. } if plain(dno) => Some((*value, *isnull)),
            _ => None,
        };
        let field = |dno: Dno, rec: Dno, t: Oid| {
            let DatumVal::Rec(Some(rv)) = &datums[rec as usize] else { return None };
            let &(id, i) = fields.get(dno as usize)?;
            (id == rv.desc.id && rv.desc.types[i as usize] == t).then(|| (rv.values[i as usize], rv.nulls[i as usize]))
        };
        q.run(var, field)
    }
}

// The expression's `Quick`, with what it was built from. None too for its first evaluation in a transaction, and for one
// after a COMMIT took the portal's snapshot: they have more to do.
#[inline]
fn with_quick<R>(expr_id: u32, f: impl FnOnce(&SimpleExpr, &Quick) -> R) -> Option<R> {
    EXPR_PLANS.with(|t| match t.borrow().get(&expr_id) {
        Some(PlanEntry { simple: SimpleState::Ready(se), .. }) => {
            let q = se.quick.as_deref()?;
            (se.lxid == current_lxid() && !se.offer && snapmgr::ActiveSnapshotSet()).then(|| f(se, q))
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(ops: &[Op], ret: Ty, vars: &[Option<i64>]) -> Option<Option<i64>> {
        let q = Quick { ops: ops.into(), ret, valid: core::cell::Cell::new((0, 0)) };
        let var = |d: Dno| Some(vars[d as usize].map_or((Datum::null(), true), |v| (Datum::from_i64(v), false)));
        q.run(var, |_, _, _| None).map(|(d, null)| (!null).then(|| ret.read(d)))
    }

    #[test]
    fn arithmetic_leaves_what_raises_to_the_program() {
        let bin = |b, i4| [Op::Var(0, Ty::I8), Op::Var(1, Ty::I8), Op::Bin(b, i4)];
        let r = |b, i4, x: i64, y: i64| run(&bin(b, i4), Ty::I8, &[Some(x), Some(y)]);
        assert_eq!(r(Bin::Add, true, 2, 3), Some(Some(5)));
        assert_eq!(r(Bin::Add, true, i32::MAX as i64, 1), None);
        assert_eq!(r(Bin::Add, false, i32::MAX as i64, 1), Some(Some(1 << 31)));
        assert_eq!(r(Bin::Mul, false, i64::MAX, 2), None);
        assert_eq!(r(Bin::Div, false, 7, 0), None);
        assert_eq!(r(Bin::Div, false, i64::MIN, -1), None);
        assert_eq!(r(Bin::Div, true, i32::MIN as i64, -1), None);
        assert_eq!(r(Bin::Div, false, -7, 2), Some(Some(-3)));
        assert_eq!(r(Bin::Mod, false, i64::MIN, -1), Some(Some(0)));
        assert_eq!(r(Bin::Mod, false, -7, 2), Some(Some(-1)));
        assert_eq!(r(Bin::Mod, false, 7, 0), None);
        assert_eq!(run(&bin(Bin::Add, true), Ty::I8, &[None, Some(1)]), Some(None));
        assert_eq!(run(&[Op::Var(0, Ty::I8), Op::ToI4], Ty::I4, &[Some(1 << 40)]), None);
        assert_eq!(run(&[Op::Var(0, Ty::I8), Op::Neg(true)], Ty::I4, &[Some(i32::MIN as i64)]), None);
    }

    #[test]
    fn booleans_are_three_valued() {
        let (t, f, n) = (Some(1), Some(0), None);
        for (x, y, and, or) in [(t, t, t, t), (t, f, f, t), (f, f, f, f), (t, n, n, t), (n, t, n, t), (f, n, f, n), (n, f, f, n), (n, n, n, n)] {
            let two = |op| run(&[Op::Var(0, Ty::I8), Op::Var(1, Ty::I8), op], Ty::I8, &[x, y]);
            assert_eq!((two(Op::And), two(Op::Or)), (Some(and), Some(or)), "{x:?} {y:?}");
        }
        for (x, not, isnull) in [(t, f, f), (f, t, f), (n, n, t)] {
            assert_eq!(run(&[Op::Var(0, Ty::I8), Op::Not], Ty::I8, &[x]), Some(not));
            assert_eq!(run(&[Op::Var(0, Ty::I8), Op::IsNull(true)], Ty::I8, &[x]), Some(isnull));
            assert_eq!(run(&[Op::Var(0, Ty::I8), Op::IsNull(false)], Ty::I8, &[x]), Some(isnull.map(|v| 1 - v)));
        }
    }
}
