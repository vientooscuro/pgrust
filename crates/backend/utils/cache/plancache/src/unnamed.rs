//! A repeated read-only SELECT has the same custom plan for the same
//! decoded arguments. Keep at most one such plan in the source's usual
//! invalidation slot. A changed value replaces it, even for a different
//! Bind of the same Parse. Never retain pointers into the caller.

use super::*;
use types_core::catalog::{NUMERICOID, TEXTARRAYOID};
use types_core::{
    BOOLOID, BYTEAOID, CHAROID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, OIDOID,
    TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};
use types_portal::params;

fn binding(params: ParamListHandle) -> Option<Vec<u8>> {
    if params.is_null() || params::is_fetch_hooked(params) || params::num_params(params) > 64 {
        return None;
    }
    params::with(params, |values| {
        let mut key = Vec::with_capacity(values.len() * 13);
        for p in values {
            if p.pflags != params::PARAM_FLAG_CONST {
                return None;
            }
            key.extend_from_slice(&p.ptype.to_ne_bytes());
            key.push(p.isnull as u8);
            if p.isnull {
                continue;
            }
            match p.ptype {
                BOOLOID | CHAROID | INT2OID | INT4OID | INT8OID | OIDOID | FLOAT4OID
                | FLOAT8OID | DATEOID | TIMEOID | TIMESTAMPOID | TIMESTAMPTZOID => {
                    key.extend_from_slice(&p.value.as_u64().to_ne_bytes());
                }
                TEXTOID | VARCHAROID | BYTEAOID | TEXTARRAYOID | NUMERICOID => {
                    let ptr = p.value.as_usize() as *const u8;
                    // SAFETY: The caller owns these non-null datums
                    // through this call. Only read ordinary 4B-U images.
                    let data = unsafe {
                        if ptr.is_null() || !cfg!(target_endian = "little") || *ptr & 3 != 0 {
                            return None;
                        }
                        datum::VarlenaRef::from_ptr(ptr).as_bytes()
                    };
                    if key.len() + data.len() > 4096 {
                        return None;
                    }
                    // Retain the length and complete flat image, including
                    // array dimensions, bounds, null bitmap and numeric scale.
                    key.extend_from_slice(data);
                }
                _ => return None,
            }
        }
        Some(key)
    })
}

/// A function source uses the same slot as the extended protocol, but
/// only for the initial custom plans. Once the estimator has had enough
/// distinct bindings, keep its generic choice on the normal path.
pub fn GetFunctionPlan(
    h: CachedPlanSourceHandle,
    params: ParamListHandle,
) -> PgResult<CachedPlanHandle> {
    if !params.is_null()
        && guc_tables::vars::plan_cache_mode.read() == guc_tables::consts::PLAN_CACHE_MODE_AUTO
        && with_source(h, |s| {
            s.is_saved && s.is_valid && (s.num_custom_plans < 5 || s.binding.is_some())
                && matches!(s.query_list, [q] if q.commandType == CmdType::CMD_SELECT && q.canSetTag
                    && q.utilityStmt.is_none() && !q.hasModifyingCTE && !q.hasForUpdate
                    && q.rowMarks.is_nil() && !q.hasRowSecurity)
        })
    {
        return GetBoundPlan(h, params).map(|(plan, _)| plan);
    }
    GetCachedPlan(h, params, None, QueryEnvHandle::NULL)
}

pub(super) fn matching_plan(
    h: CachedPlanSourceHandle,
    params: ParamListHandle,
) -> Option<CachedPlanHandle> {
    let key = binding(params)?;
    with_source(h, |s| s.gplan.filter(|_| s.binding.as_ref() == Some(&key)))
}

/// For a saved read-only SELECT. Retain the same planner and executor
/// lock checks as a named plan, including revalidation after locking.
pub fn GetBoundPlan(
    h: CachedPlanSourceHandle,
    params: ParamListHandle,
) -> PgResult<(CachedPlanHandle, bool)> {
    let normal_plan = || GetCachedPlan(h, params, None, QueryEnvHandle::NULL).map(|p| (p, false));
    // After five custom builds the standard estimator can amortize a
    // generic plan over changing bindings. Do not displace a matching
    // specialization or pay to serialize values for a generic plan.
    let custom = choose_custom_plan(h, params, false);
    if !custom && with_source(h, |s| s.binding.is_none()) {
        return normal_plan();
    }
    let Some(key) = binding(params) else { return normal_plan() };
    let matched = with_source(h, |s| s.binding.as_ref() == Some(&key));
    if !custom && !matched {
        return normal_plan();
    }
    RevalidateCachedQuery(h, QueryEnvHandle::NULL, true)?;
    if matched && CheckCachedPlan(h)? {
        let plan = with_source(h, |s| s.gplan.expect("checked plan"));
        IncrCachedPlan(plan);
        return Ok((plan, true));
    }
    ReleaseGenericPlan(h);
    let plan = BuildCachedPlan(h, params, QueryEnvHandle::NULL)?;
    with_cache(|pc| {
        let p = plan_mut(pc, plan);
        p.refcount += 2; // One for the source and one for the new portal.
        p.is_saved = true;
        let cost = cached_plan_cost(p.stmt_list, true);
        let src = source_mut(pc, h);
        debug_assert!(src.is_saved);
        src.binding = Some(key);
        src.gplan = Some(plan);
        src.total_custom_cost += cost;
        src.num_custom_plans += 1;
    });
    Ok((plan, false))
}
