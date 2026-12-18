//! A sort of one whole-row result has no comparisons. A simple scan
//! predicate still runs on the original tuple before it is kept or dropped.
use datum::Datum;
use mcx::Mcx;
use types_core::{
    catalog::{INT4OID, INT8OID, TIMESTAMPTZOID},
    Oid,
};
use types_error::PgResult;
use types_nodes::plannodes::FunctionScan;
use types_nodes::primnodes::ParamKind;
use types_nodes::NodeTag;
use types_portal::{params, ParamListHandle};

const MAX_COLS: usize = 16;

fn predicate(
    scan: &FunctionScan<'_>,
    args: ParamListHandle,
    desc: &types_tuple::TupleDescData<'_>,
    values: &[Datum],
    nulls: &[bool],
) -> Option<bool> {
    for expr in scan.scan.plan.qual.iter() {
        if expr.node_tag() != NodeTag::T_OpExpr {
            return None;
        }
        let op = expr.as_op_expr()?;
        let left = op.args.nth(0).as_var()?;
        if left.varno != scan.scan.scanrelid as i32 || left.varattno <= 0 || left.varlevelsup != 0 {
            return None;
        }
        let i = left.varattno as usize - 1;
        if desc.attrs.get(i)?.atttypid != left.vartype {
            return None;
        }
        let right = op.args.nth(1);
        let (ty, val, null) = if let Some(c) = right.as_const() {
            (c.consttype, c.constvalue, c.constisnull)
        } else {
            let p = right.as_param()?;
            if p.paramkind != ParamKind::PARAM_EXTERN {
                return None;
            }
            let r = params::slot(args, p.paramid)?;
            if p.paramtype != r.ptype || r.pflags & params::PARAM_FLAG_CONST == 0 {
                return None;
            }
            (r.ptype, r.value, r.isnull)
        };
        // Built-in strict integer and timestamptz ordering only. Comparison
        // functions, not operator spellings, establish the semantics.
        let lhs = values[i];
        let pass = match (op.opfuncid, left.vartype, ty) {
            (66, INT4OID, INT4OID) => lhs.as_i32() < val.as_i32(),
            (149, INT4OID, INT4OID) => lhs.as_i32() <= val.as_i32(),
            (147, INT4OID, INT4OID) => lhs.as_i32() > val.as_i32(),
            (150, INT4OID, INT4OID) => lhs.as_i32() >= val.as_i32(),
            (476, INT8OID, INT4OID) => lhs.as_i64() < i64::from(val.as_i32()),
            (478, INT8OID, INT4OID) => lhs.as_i64() <= i64::from(val.as_i32()),
            (477, INT8OID, INT4OID) => lhs.as_i64() > i64::from(val.as_i32()),
            (479, INT8OID, INT4OID) => lhs.as_i64() >= i64::from(val.as_i32()),
            (469, INT8OID, INT8OID) | (1154, TIMESTAMPTZOID, TIMESTAMPTZOID) => lhs.as_i64() < val.as_i64(),
            (471, INT8OID, INT8OID) | (1155, TIMESTAMPTZOID, TIMESTAMPTZOID) => lhs.as_i64() <= val.as_i64(),
            (470, INT8OID, INT8OID) | (1157, TIMESTAMPTZOID, TIMESTAMPTZOID) => lhs.as_i64() > val.as_i64(),
            (472, INT8OID, INT8OID) | (1156, TIMESTAMPTZOID, TIMESTAMPTZOID) => lhs.as_i64() >= val.as_i64(),
            _ => return None,
        };
        if null || nulls[i] || !pass {
            return Some(false);
        }
    }
    Some(true)
}

pub(super) fn sorted(mcx: Mcx<'_>, scan: &FunctionScan<'_>, params: ParamListHandle, elem: Oid, a: Datum) -> PgResult<Option<Datum>> {
    let entry = typcache::lookup_type_cache(elem, typcache::TYPECACHE_TUPDESC)?;
    if entry.typtype() != b'c' as i8 || entry.typlen() != -1 || entry.typbyval() || entry.typalign() != b'd' as i8 {
        return Ok(None);
    }
    let Some(item) = super::raw::single_composite(a, elem) else {
        return Ok(None);
    };
    let Some(desc) = entry.tupdesc() else {
        return Ok(None);
    };
    let n = desc.attrs.len();
    if n > MAX_COLS || n as i32 != desc.natts || desc.tdtypeid != elem || desc.attrs.iter().any(|a| a.attisdropped) {
        return Ok(None);
    }
    let mut values = [Datum::null(); MAX_COLS];
    let mut nulls = [true; MAX_COLS];
    if !super::raw::read_composite(item, &desc, &mut values[..n], &mut nulls[..n]) {
        return Ok(None);
    }
    let image = match predicate(scan, params, &desc, &values, &nulls) {
        Some(true) => arrayfuncs::construct_array(mcx, &[item], elem, -1, false, b'd')?,
        Some(false) => arrayfuncs::construct_empty_array(mcx, elem)?,
        None => return Ok(None),
    };
    Ok(Some(Datum::from_u64(image.leak().as_ptr() as u64)))
}
