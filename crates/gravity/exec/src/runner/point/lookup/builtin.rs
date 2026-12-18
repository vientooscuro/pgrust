//! Typed projection operations beyond simple variables. Only strict,
//! built-in functions that cannot run SQL are eligible.
use datum::Datum;
use gravity_expr::nodes::func::expr_type;
use mcx::{Mcx, PgVec};
use types_core::catalog::{DATEOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INTERVALOID, NUMERICOID, TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, TIMETZOID};
use types_core::Oid;
use types_error::PgResult;
use types_nodes::primnodes::FuncExpr;

pub(super) fn part(f: &FuncExpr<'_>) -> bool {
    if f.funcretset || f.funcvariadic || f.funcresulttype != FLOAT8OID || f.args.len() != 2
        || expr_type(f.args.nth(0)) != TEXTOID
    {
        return false;
    }
    // date_part(text, date) is a SQL wrapper. Leave it to the normal
    // planner unless it already became the built-in timestamp variant.
    matches!((f.funcid, expr_type(f.args.nth(1))),
        (1171, TIMESTAMPTZOID) | (1172, INTERVALOID) | (1273, TIMETZOID)
        | (1385, TIMEOID) | (2021, TIMESTAMPOID))
}

pub(super) fn text_output(ty: Oid) -> Option<Oid> {
    Some(match ty {
        INT2OID => 39,
        INT4OID => 43,
        INT8OID => 461,
        FLOAT8OID => 215,
        NUMERICOID => 1702,
        DATEOID => 1085,
        TIMEOID => 1144,
        TIMESTAMPOID => 1313,
        TIMESTAMPTZOID => 1151,
        _ => return None,
    })
}

pub(super) fn as_text(row: Mcx<'_>, func: Oid, d: u64) -> PgResult<u64> {
    crate::runner::raw::lookup_text(row, func, d)
}

// date_part can return NULL for non-null inputs (e.g. infinity).
// Share its frame, never its result, within a single portal.
pub(super) struct Parts<'m>(PgVec<'m, gravity_fn::FmgrCall>);

impl<'m> Parts<'m> {
    pub(super) fn new(mcx: Mcx<'m>) -> Self {
        Self(PgVec::new_in(mcx))
    }

    pub(super) fn bind(&mut self, mcx: Mcx<'m>, func: Oid, coll: Oid) -> PgResult<usize> {
        if let Some(i) = self.0.iter().position(|c| c.oid() == func && c.collation() == coll) {
            return Ok(i);
        }
        let call = gravity_fn::FmgrCall::bind(func, 2, coll)?;
        self.0.try_reserve(1).map_err(|_| mcx.oom(core::mem::size_of::<gravity_fn::FmgrCall>()))?;
        self.0.push(call);
        Ok(self.0.len() - 1)
    }

    pub(super) fn eval(&mut self, row: Mcx<'_>, i: usize, unit: u64, value: u64) -> PgResult<(u64, bool)> {
        let args = [Datum::from_u64(unit), Datum::from_u64(value)];
        let d = self.0[i].call(row, &args, &[false, false])?;
        Ok((d.value.as_u64(), d.isnull))
    }
}
