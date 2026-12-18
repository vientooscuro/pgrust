//! Short whole-row arrays with simple built-in sort keys. Run predicates
//! in input order, falling back on any tie or unsupported comparison.
use datum::Datum;
use mcx::Mcx;
use types_core::{
    catalog::{INT4OID, INT8OID, TIMESTAMPTZOID},
    Oid,
};
use types_error::PgResult;
use types_nodes::plannodes::{FunctionScan, Sort};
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
    // Validate *every* comparison, including a later clause masked by
    // an earlier false result. Parameter slots here carry no fetch hook.
    let mut keep = true;
    for expr in scan.scan.plan.qual.iter() {
        if expr.node_tag() != NodeTag::T_OpExpr {
            return None;
        }
        let op = expr.as_op_expr()?;
        if op.opno >= types_core::catalog::FirstUnpinnedObjectId || op.inputcollid != 0 {
            return None;
        }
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
        keep &= !null && !nulls[i] && pass;
    }
    Some(keep)
}

const MAX_ROWS: usize = 8;
const MAX_KEYS: usize = 3;

#[derive(Clone, Copy, Default)]
struct Key {
    field: usize,
    narrow: bool,
    descending: bool,
}

fn sort_keys(
    scan: &FunctionScan<'_>,
    sort: &Sort<'_>,
    desc: &types_tuple::TupleDescData<'_>,
    keys: &mut [Key; MAX_KEYS],
) -> Option<usize> {
    let n = usize::try_from(sort.numCols).ok()?;
    if !(1..=MAX_KEYS).contains(&n)
        || sort.sortColIdx.len() != n || sort.sortOperators.len() != n
        || sort.collations.len() != n || sort.gravity_rewrite.is_some()
        || desc.attrs.iter().any(|a| !a.attbyval || !matches!(a.atttypid, INT4OID | INT8OID | TIMESTAMPTZOID))
    {
        return None;
    }
    for (i, key) in keys[..n].iter_mut().enumerate() {
        let idx = usize::try_from(sort.sortColIdx[i]).ok()?.checked_sub(1)?;
        let target = scan.scan.plan.targetlist.iter().nth(idx)?.as_target_entry()?;
        let v = target.expr.as_var()?;
        if target.resno != sort.sortColIdx[i] || v.varno != scan.scan.scanrelid as i32
            || v.varattno <= 0 || v.varlevelsup != 0 || v.varcollid != 0
        {
            return None;
        }
        let field = v.varattno as usize - 1;
        if desc.attrs.get(field)?.atttypid != v.vartype {
            return None;
        }
        let descending = match (v.vartype, sort.sortOperators[i]) {
            (INT4OID, 97) | (INT8OID, 412) | (TIMESTAMPTZOID, 1322) => false,
            (INT4OID, 521) | (INT8OID, 413) | (TIMESTAMPTZOID, 1324) => true,
            _ => return None,
        };
        *key = Key { field, narrow: v.vartype == INT4OID, descending };
    }
    Some(n)
}

#[inline(never)]
fn select_rows(
    scan: &FunctionScan<'_>,
    sort: &Sort<'_>,
    args: ParamListHandle,
    desc: &types_tuple::TupleDescData<'_>,
    rows: &mut [Datum],
) -> Option<usize> {
    let mut keys = [Key::default(); MAX_KEYS];
    let n = if rows.len() == 1 { 0 } else { sort_keys(scan, sort, desc, &mut keys)? };
    let mut order = [[0i64; MAX_KEYS]; MAX_ROWS];
    let mut kept = 0;
    let width = desc.natts as usize;
    // At most eight rows, with three by-value keys each. The work stays
    // bounded even for a deeply nested SPI call.
    for i in 0..rows.len() {
        let item = rows[i];
        let mut values = [Datum::null(); MAX_COLS];
        let mut nulls = [true; MAX_COLS];
        if !super::raw::read_composite(item, desc, &mut values[..width], &mut nulls[..width]) {
            return None;
        }
        if !predicate(scan, args, desc, &values, &nulls)? {
            continue;
        }
        let mut key = [0i64; MAX_KEYS];
        for (j, k) in keys[..n].iter().enumerate() {
            if nulls[k.field] {
                return None;
            }
            let v = values[k.field];
            let number = if k.narrow { i64::from(v.as_i32()) } else { v.as_i64() };
            // Bitwise inversion reverses signed order even at MIN and MAX.
            key[j] = if k.descending { !number } else { number };
        }
        let at = order[..kept].partition_point(|x| *x < key);
        if at < kept && order[at] == key {
            return None;
        }
        order.copy_within(at..kept, at + 1);
        rows.copy_within(at..kept, at + 1);
        order[at] = key;
        rows[at] = item;
        kept += 1;
    }
    Some(kept)
}

pub(super) fn sorted(mcx: Mcx<'_>, scan: &FunctionScan<'_>, sort: &Sort<'_>, params: ParamListHandle, elem: Oid, a: Datum) -> PgResult<Option<Datum>> {
    let entry = typcache::lookup_type_cache(elem, typcache::TYPECACHE_TUPDESC)?;
    if entry.typtype() != b'c' as i8 || entry.typlen() != -1 || entry.typbyval() || entry.typalign() != b'd' as i8 {
        return Ok(None);
    }
    let mut items = [Datum::null(); MAX_ROWS];
    let Some(count) = super::raw::composites(a, elem, &mut items) else {
        return Ok(None);
    };
    let Some(desc) = entry.tupdesc() else {
        return Ok(None);
    };
    let n = desc.attrs.len();
    if n > MAX_COLS || n as i32 != desc.natts || desc.tdtypeid != elem || desc.attrs.iter().any(|a| a.attisdropped) {
        return Ok(None);
    }
    let Some(len) = select_rows(scan, sort, params, &desc, &mut items[..count]) else {
        return Ok(None);
    };
    let image = if len == 0 {
        arrayfuncs::construct_empty_array(mcx, elem)?
    } else {
        arrayfuncs::construct_array(mcx, &items[..len], elem, -1, false, b'd')?
    };
    Ok(Some(Datum::from_u64(image.leak().as_ptr() as u64)))
}
