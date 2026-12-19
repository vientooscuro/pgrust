//! Typed projection operations beyond simple variables. Only built-in
//! functions that cannot run SQL are eligible.
use datum::Datum;
use gravity_expr::nodes::func::expr_type;
use mcx::{Mcx, PgVec};
use types_core::catalog::{DATEOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INTERVALOID, NUMERICOID, TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, TIMETZOID};
use types_core::Oid;
use types_error::PgResult;
use types_nodes::primnodes::{FuncExpr, ScalarArrayOpExpr};

// These strict builtins don't call SQL or inspect the calling expression.
// Preserve the original argument types and collation, including for text.
pub(super) fn supported(f: &FuncExpr<'_>) -> bool {
    if f.funcretset || f.funcvariadic || !(1..=3).contains(&f.args.len()) {
        return false;
    }
    let first = expr_type(f.args.nth(0));
    if f.args.len() == 1 {
        return matches!((f.funcid, first, f.funcresulttype),
            (2024, DATEOID, TIMESTAMPOID)
            | (1178, TIMESTAMPTZOID, DATEOID)
            | (870, TEXTOID, TEXTOID)
            | (1740, INT4OID, NUMERICOID)
            | (1174, DATEOID, TIMESTAMPTZOID)
            | (317, FLOAT8OID, INT4OID)
            | (1743, FLOAT8OID, NUMERICOID)
            | (1746, NUMERICOID, FLOAT8OID));
    }
    let second = expr_type(f.args.nth(1));
    if f.args.len() == 3 {
        return f.funcid == 877 && first == TEXTOID && second == INT4OID
            && expr_type(f.args.nth(2)) == INT4OID && f.funcresulttype == TEXTOID;
    }
    // date_part(text,date) is a SQL wrapper, unlike the variants below.
    matches!((f.funcid, first, second, f.funcresulttype),
        (1171, TEXTOID, TIMESTAMPTZOID, FLOAT8OID)
        | (1172, TEXTOID, INTERVALOID, FLOAT8OID)
        | (1273, TEXTOID, TIMETZOID, FLOAT8OID)
        | (1385, TEXTOID, TIMEOID, FLOAT8OID)
        | (2021, TEXTOID, TIMESTAMPOID, FLOAT8OID)
        | (1218, TEXTOID, INTERVALOID, INTERVALOID)
        | (1707, NUMERICOID, INT4OID, NUMERICOID)
        | (883, TEXTOID, INT4OID, TEXTOID)
        | (1770, TIMESTAMPTZOID, TEXTOID, TEXTOID))
}

const JSON_ARGS: usize = 16;

pub(super) fn supports_json(f: &FuncExpr<'_>) -> bool {
    use types_core::catalog::{BOOLOID, FLOAT4OID, JSONBOID, UNKNOWNOID, VARCHAROID};
    if f.funcretset || f.funcvariadic || f.funcresulttype != JSONBOID { return false; }
    match (f.funcid, f.args.len()) {
        (3271, 1..=JSON_ARGS) | (3272 | 3274, 0) => {}
        (3273, n @ 2..=JSON_ARGS) if n % 2 == 0 => {}
        _ => return false,
    }
    // User types and composites can invoke arbitrary output functions.
    f.args.iter().all(|a| match expr_type(a) {
        BOOLOID | INT2OID | INT4OID | INT8OID | FLOAT4OID | FLOAT8OID | NUMERICOID
        | TEXTOID | VARCHAROID | JSONBOID => true,
        UNKNOWNOID => a.as_const().is_some(),
        _ => false,
    })
}

fn elements<'p>(a: &'p ScalarArrayOpExpr<'_>) -> Option<(&'p [u8], bool)> {
    const INT4_ARRAY: Oid = 1007;
    if !a.useOr || a.negfuncid != 0 || a.args.len() != 2 { return None; }
    let rhs = a.args.nth(1).as_const()?;
    let elem = expr_type(a.args.nth(0));
    let byval = match (elem, rhs.consttype, a.opno, a.opfuncid) {
        (INT4OID, INT4_ARRAY, 96, 65) => true,
        (TEXTOID, types_core::catalog::TEXTARRAYOID, 98, 67) => false,
        _ => return None,
    };
    let body = gravity_decompose::expr::const_bytes(rhs)?;
    if body.len() > 8192 { return None; }
    let word = |i: usize| Some(u32::from_ne_bytes(body.get(i..i+4)?.try_into().ok()?));
    if word(8)? != elem { return None; }
    match word(0)? {
        0 => Some((body, byval)),
        1 if word(12)? <= 32 => Some((body, byval)),
        _ => None,
    }
}

pub(super) fn supports_any(a: &ScalarArrayOpExpr<'_>) -> bool {
    elements(a).is_some()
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

// Keep both halves of CoerceViaIO inside the row context. The input
// routines take the type's own I/O parameter and unconstrained typmod.
pub(super) fn from_text(row: Mcx<'_>, ty: Oid, word: u64) -> PgResult<u64> {
    let text = fmgr_core::oid_function_call1_coll_in(47, 0, row, Datum::from_u64(word))?;
    let input = match ty {
        INT4OID => return Ok(fmgr_core::oid_function_call1_coll_in(42, 0, row, text)?.as_u64()),
        INTERVALOID => 1160,
        NUMERICOID => 1701,
        _ => unreachable!("checked cast target"),
    };
    let mut f = fmgr_core::fmgr_info(input)?;
    Ok(fmgr_core::function_call3_coll_in(&mut f, 0, row, text, Datum::from_u32(ty), Datum::from_i32(-1))?.as_u64())
}

struct Candidates<'m> {
    values: PgVec<'m, Datum>,
    nulls: Option<PgVec<'m, bool>>,
    text_eq: Option<usize>,
    // By-reference elements point into the normalized array.
    _image: PgVec<'m, u8>,
}

// Share only frames for identical builtins. Results (including a possible
// NULL from date_part) belong to the current row and the executed branch.
pub(super) struct Calls<'m> {
    frames: PgVec<'m, gravity_fn::FmgrCall>,
    arrays: PgVec<'m, Candidates<'m>>,
}

impl<'m> Calls<'m> {
    pub(super) fn new(mcx: Mcx<'m>) -> Self {
        Self { frames: PgVec::new_in(mcx), arrays: PgVec::new_in(mcx) }
    }

    pub(super) fn bind(&mut self, mcx: Mcx<'m>, func: Oid, coll: Oid, nargs: usize) -> PgResult<usize> {
        if let Some(i) = self.frames.iter().position(|c| c.oid() == func && c.collation() == coll && c.nargs()==nargs) {
            return Ok(i);
        }
        self.frames.try_reserve(1).map_err(|_| mcx.oom(core::mem::size_of::<gravity_fn::FmgrCall>()))?;
        self.frames.push(gravity_fn::FmgrCall::bind(func, nargs, coll)?);
        Ok(self.frames.len() - 1)
    }

    pub(super) fn eval(&mut self, row: Mcx<'_>, i: usize, values: &[u64], nulls: &[u8]) -> PgResult<(u64, bool)> {
        if nulls.iter().any(|&n| n != 0) { return Ok((0, true)); }
        let args = [Datum::from_u64(values[0]), Datum::from_u64(*values.get(1).unwrap_or(&0)), Datum::from_u64(*values.get(2).unwrap_or(&0))];
        let d = self.frames[i].call(row, &args[..values.len()], &[false; 3][..values.len()])?;
        Ok((d.value.as_u64(), d.isnull))
    }

    // A polymorphic call needs the original argument types and literal flags.
    // Keep a separate frame per expression even when OID and arity match.
    pub(super) fn bind_json(&mut self, mcx: Mcx<'m>, node: types_nodes::Node<'static>) -> PgResult<usize> {
        let f = node.as_func_expr().expect("JSON constructor");
        self.frames.try_reserve(1).map_err(|_| mcx.oom(core::mem::size_of::<gravity_fn::FmgrCall>()))?;
        let mut frame = gravity_fn::FmgrCall::bind(f.funcid, f.args.len(), f.inputcollid)?;
        frame.set_fn_expr(node);
        self.frames.push(frame);
        Ok(self.frames.len() - 1)
    }

    pub(super) fn json(&mut self, row: Mcx<'_>, i: usize, values: &[u64], nulls: &[u8]) -> PgResult<(u64, bool)> {
        let n = values.len();
        let mut args = [Datum::from_u64(0); JSON_ARGS];
        let mut flags = [false; JSON_ARGS];
        for j in 0..n {
            args[j] = Datum::from_u64(values[j]);
            flags[j] = nulls[j] != 0;
        }
        let d = self.frames[i].call(row, &args[..n], &flags[..n])?;
        Ok((d.value.as_u64(), d.isnull))
    }

    pub(super) fn bind_any(&mut self, mcx: Mcx<'m>, a: &ScalarArrayOpExpr<'_>) -> PgResult<usize> {
        let (body, byval) = elements(a).expect("array checked at bind");
        let mut image = PgVec::new_in(mcx);
        let size = body.len() + datum::varlena::VARHDRSZ;
        image.try_reserve_exact(size).map_err(|_| mcx.oom(size))?;
        image.extend_from_slice(&datum::varlena::set_varsize_4b(size));
        image.extend_from_slice(body);
        let (values, nulls) = datum::array_build::deconstruct_array_image_nulls(
            mcx, &image, if byval { 4 } else { -1 }, byval, b'i',
        )?;
        let text_eq = if byval { None } else { Some(self.bind(mcx, a.opfuncid, a.inputcollid, 2)?) };
        self.arrays.try_reserve(1).map_err(|_| mcx.oom(core::mem::size_of::<Candidates<'_>>()))?;
        self.arrays.push(Candidates { values, nulls, text_eq, _image: image });
        Ok(self.arrays.len() - 1)
    }

    pub(super) fn any(&mut self, row: Mcx<'_>, i: usize, value: u64, null: bool) -> PgResult<(u64, bool)> {
        let set = &self.arrays[i];
        if set.values.is_empty() { return Ok((0, false)); }
        if null { return Ok((0, true)); }
        let lhs = Datum::from_u64(value);
        let mut unknown = false;
        for (k, &rhs) in set.values.iter().enumerate() {
            if set.nulls.as_ref().is_some_and(|ns| ns[k]) {
                unknown = true;
                continue;
            }
            let equal = if let Some(j) = set.text_eq {
                let d = self.frames[j].call(row, &[lhs, rhs], &[false, false])?;
                unknown |= d.isnull;
                !d.isnull && d.value.as_u64() != 0
            } else {
                lhs.as_i32() == rhs.as_i32()
            };
            if equal { return Ok((1, false)); }
        }
        Ok((0, unknown))
    }
}
