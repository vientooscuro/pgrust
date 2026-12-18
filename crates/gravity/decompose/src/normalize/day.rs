//! A local calendar day starts at a single known instant for timestamps
//! and fixed-offset timestamptz values. Keep casts in changing zones: a
//! transition can skip a date or cross the same midnight twice.
use super::{Const, DATEOID, Datum, END_TIMESTAMP, MIN_TIMESTAMP, Node, NodeList, OpExpr, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY, ZONE};

/// Derived::Retype uses the original date strategy, including whether
/// the boundary is the following midnight. IMPLIED uses bit 7.
pub(super) const DAY: u8 = 0x40;

struct Test<'p> {
    arg: Node<'p>,
    ty: u32,
    k: &'p Const,
    strategy: u8,
    opno: u32,
    code: u32,
}

fn shape<'p>(x: Node<'p>, k: Node<'p>, op: u32) -> Option<Test<'p>> {
    let cast = x.as_func_expr()?;
    let ty = match cast.funcid {
        2029 => TIMESTAMPOID,
        1178 => TIMESTAMPTZOID,
        _ => return None,
    };
    if cast.funcretset || cast.funcresulttype != DATEOID || cast.args.len() != 1 {
        return None;
    }
    let k = k.as_const().filter(|k| k.consttype == DATEOID && k.constbyval && k.constlen == 4)?;
    let (family, DATEOID, DATEOID, strategy) = crate::effects::builtin_btree_member(op)? else { return None };
    let bound = match strategy {
        1 | 2 => 1, // < D, <= D become < midnight(D), < midnight(D+1)
        4 | 5 => 4, // >= D, > D become >= midnight(D), >= midnight(D+1)
        _ => return None,
    };
    let opno = crate::effects::builtin_btree_op(family, ty, ty, bound)?;
    let code = crate::effects::builtin_oper(opno)?.code;
    Some(Test { arg: cast.args.nth(0), ty, k, strategy, opno, code })
}

fn midnight(ty: u32, strategy: u8, day: i32) -> Option<i64> {
    if matches!(day, i32::MIN | i32::MAX) {
        return None;
    }
    let day = i64::from(day) + i64::from(matches!(strategy, 2 | 5));
    let mut t = day.checked_mul(USECS_PER_DAY)?;
    if ty == TIMESTAMPTZOID {
        let z = ZONE.get().filter(|z| (z.active)())?;
        t = t.checked_sub((z.fixed_seconds)()?.checked_mul(1_000_000)?)?;
    }
    (MIN_TIMESTAMP..END_TIMESTAMP).contains(&t).then_some(t)
}

pub(super) fn class<'p>(x: Node<'p>, k: Node<'p>, op: u32) -> Option<bool> {
    let test = shape(x, k, op)?;
    Some(!test.k.constisnull && midnight(test.ty, test.strategy, test.k.constvalue.as_i32()).is_some())
}

pub(super) fn value(ty: u32, strategy: u8, day: i32, stable_zone: &dyn Fn() -> bool) -> Option<Datum> {
    let t = midnight(ty, strategy, day)?;
    if ty == TIMESTAMPTZOID {
        if !stable_zone() { return None; }
        super::zone_read();
    }
    Some(Datum::from_i64(t))
}

/// Both operands must be the plan's. A cast exposed by dropping a
/// surrounding COALESCE had no day class in the front key. A date
/// derived by another rule cannot itself be filed as a plan literal.
pub(super) fn filter<'p>(
    mcx: mcx::Mcx<'p>, rti: i32, plan: Node<'p>, q: Node<'p>, stable_zone: &dyn Fn() -> bool,
) -> types_error::PgResult<Option<Node<'p>>> {
    let Some(o) = q.as_op_expr().filter(|o| o.args.len() == 2) else { return Ok(None) };
    let (x, k) = (o.args.nth(0), o.args.nth(1));
    let Some(test) = shape(x, k, o.opno) else { return Ok(None) };
    let original = |arg: Node<'p>| plan.as_op_expr().is_some_and(|o| o.args.iter().any(|n| n.ptr_eq(arg)));
    if test.k.constisnull || !original(x) || !original(k) {
        return Ok(None);
    }
    let column = |x: Node<'_>| x.as_var().is_some_and(|v| {
        v.varno == rti && v.varattno > 0 && v.varlevelsup == 0 && v.vartype == test.ty && v.varnullingrels.is_empty()
    });
    if !column(test.arg) && !test.arg.as_coalesce_expr().is_some_and(|c| c.coalescetype == test.ty && c.args.len() >= 2 && c.args.iter().all(column)) {
        return Ok(None);
    }
    let Some(v) = value(test.ty, test.strategy, test.k.constvalue.as_i32(), stable_zone) else { return Ok(None) };
    let c = Node::mk_const(mcx, test.ty, -1, 0, 8, v, false, true)?;
    crate::bake::derived_note(super::addr(c), crate::bake::Derived::Retype { src: super::addr(k), strategy: test.strategy | DAY });
    let args = NodeList::from_slice(mcx, &[test.arg, c])?;
    Ok(Some(Node::mk(mcx, OpExpr { opno: test.opno, opfuncid: test.code, args, ..*o })?))
}
