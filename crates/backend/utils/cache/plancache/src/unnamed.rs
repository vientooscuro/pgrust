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

// The key of a list of plain values, handed to `put` piece by piece until it answers false. False also for a list that
// has no key.
fn encode(params: ParamListHandle, mut put: impl FnMut(&[u8]) -> bool) -> bool {
    if params.is_null() || params::is_fetch_hooked(params) || params::num_params(params) > 64 {
        return false;
    }
    params::with(params, |values| {
        let mut len = 0;
        values.iter().all(|p| {
            if p.pflags != params::PARAM_FLAG_CONST || !put(&p.ptype.to_ne_bytes()) || !put(&[p.isnull as u8]) {
                return false;
            }
            len += 5;
            if p.isnull {
                return true;
            }
            let (word, width) = (p.value.as_u64(), match p.ptype {
                // Only the type's own width: the datum word's upper bytes are not defined for a narrower value, and two
                // equal arguments differed there (57 of 265 application statements missed their plan across backends).
                BOOLOID | CHAROID => 1,
                INT2OID => 2,
                INT4OID | OIDOID | FLOAT4OID | DATEOID => 4,
                INT8OID | FLOAT8OID | TIMEOID | TIMESTAMPOID | TIMESTAMPTZOID => 8,
                TEXTOID | VARCHAROID | BYTEAOID | TEXTARRAYOID | NUMERICOID => {
                    let ptr = p.value.as_usize() as *const u8;
                    // SAFETY: The caller owns these non-null datums
                    // through this call. Only read ordinary 4B-U images.
                    let data = unsafe {
                        if ptr.is_null() || !cfg!(target_endian = "little") || *ptr & 3 != 0 {
                            return false;
                        }
                        datum::VarlenaRef::from_ptr(ptr).as_bytes()
                    };
                    len += data.len();
                    // Retain the length and complete flat image, including
                    // array dimensions, bounds, null bitmap and numeric scale.
                    return len <= 4096 && put(data);
                }
                _ => return false,
            });
            len += width;
            match width {
                1 => put(&(word as u8).to_ne_bytes()),
                2 => put(&(word as u16).to_ne_bytes()),
                4 => put(&(word as u32).to_ne_bytes()),
                _ => put(&word.to_ne_bytes()),
            }
        })
    })
}

pub(super) fn binding(params: ParamListHandle) -> Option<Vec<u8>> {
    let mut key = Vec::with_capacity(params::num_params(params) * 13);
    encode(params, |piece| {
        key.extend_from_slice(piece);
        true
    })
    .then_some(key)
}

/// `binding(params)` is `key`, without building it: what a repeated call asks.
fn is_binding(params: ParamListHandle, key: &[u8]) -> bool {
    let mut rest = key;
    encode(params, |piece| match rest.strip_prefix(piece) {
        Some(tail) => {
            rest = tail;
            true
        }
        None => false,
    }) && rest.is_empty()
}

#[cfg(test)]
#[test]
fn a_key_is_recognized_without_being_built() {
    let text = |s: &str| {
        let mut img = datum::set_varsize_4b(4 + s.len()).to_vec();
        img.extend_from_slice(s.as_bytes());
        // Word-aligned, as a palloc'd image is.
        let mut words = vec![0u64; img.len().div_ceil(8)];
        // SAFETY: the words hold at least the image's bytes.
        unsafe { core::ptr::copy_nonoverlapping(img.as_ptr(), words.as_mut_ptr().cast(), img.len()) };
        words
    };
    let (short, long, huge) = (text("ab"), text("abc"), text(&"x".repeat(5000)));
    let at = |w: &[u64]| Datum::from_usize(w.as_ptr() as usize);
    let list = |value: Datum, ptype: Oid, isnull: bool| {
        [
            params::ParamExternData { value: Datum::from_i32(7), isnull: false, pflags: params::PARAM_FLAG_CONST, ptype: INT4OID },
            params::ParamExternData { value, isnull, pflags: params::PARAM_FLAG_CONST, ptype },
        ]
    };
    let lists = [
        list(at(&short), TEXTOID, false),
        list(at(&long), TEXTOID, false),
        list(Datum::null(), TEXTOID, true),
        list(Datum::null(), INT8OID, true),
        list(Datum::from_i32(7), INT4OID, false),
        list(Datum::from_i32(7), INT8OID, false),
    ];
    // SAFETY: the lists and their images outlive the handles.
    let handles: Vec<_> = lists.iter().map(|l| unsafe { params::register_pl_owned(l) }).collect();
    let keys: Vec<_> = handles.iter().map(|&h| binding(h).expect("plain values")).collect();
    for (i, &h) in handles.iter().enumerate() {
        for (j, key) in keys.iter().enumerate() {
            assert_eq!(is_binding(h, key), i == j, "{i} {j}");
        }
        assert!(!is_binding(h, &keys[i][..keys[i].len() - 1]));
        params::free(h);
    }
    let over = list(at(&huge), TEXTOID, false);
    // SAFETY: as above.
    let h = unsafe { params::register_pl_owned(&over) };
    assert!(binding(h).is_none() && !is_binding(h, &keys[0]));
    params::free(h);
}

/// Only the access path is retained across planning, never a node, datum
/// or pointer into a released custom plan.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Index { only: bool, direction: i32 },
    Bitmap,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LookupPath {
    index: Oid,
    column: i16,
    opcode: Oid,
    access: Access,
    sorted: bool,
    aggregate: Oid,
    wrapper: Oid,
}

#[derive(Clone, Copy)]
struct Lookup {
    path: LookupPath,
    rows: f64,
}

fn lookup(p: &CachedPlan, bound: bool) -> Option<Lookup> {
    use types_nodes::primnodes::{AGGSPLIT_SIMPLE, INDEX_VAR, ParamKind};
    let [stmt] = p.stmt_list else { return None };
    if !p.is_valid || p.depends_on_role || !plain_read(stmt)
        || stmt.parallelModeNeeded || stmt.transientPlan || !stmt.partPruneInfos.is_nil()
    { return None; }
    let r = stmt.planTree?.as_result()?;
    let t = &r.plan;
    if r.resconstantqual.is_some() || !t.qual.is_nil() || t.righttree.is_some()
        || t.targetlist.len() != 1
    { return None; }
    let f = t.targetlist.nth(0).as_target_entry()?.expr.as_func_expr()?;
    if f.funcretset || f.args.is_nil() || !f.args.iter().skip(1).all(|v| {
        v.as_const().is_some() || v.as_param().is_some_and(|p| p.paramkind == ParamKind::PARAM_EXTERN)
    }) { return None; }
    // A scalar InitPlan can already have been made the Result's only child.
    let node = match t.lefttree {
        Some(n) if stmt.subplans.is_nil() && t.initPlan.is_nil() => n,
        None if t.initPlan.len() == 1 && stmt.subplans.len() == 1 => stmt.subplans.nth(0)?,
        _ => return None,
    };
    let agg = node.as_agg()?;
    let a = &agg.plan;
    if agg.numCols != 0 || agg.aggsplit != AGGSPLIT_SIMPLE || !agg.groupingSets.is_nil()
        || !agg.chain.is_nil() || !a.qual.is_nil() || !a.initPlan.is_nil()
        || a.righttree.is_some() || a.targetlist.len() != 1
    { return None; }
    let aggregate = a.targetlist.nth(0).as_target_entry()?.expr.as_aggref()?.aggfnoid;
    let child = a.lefttree?;
    let sort = child.as_sort();
    let leaf = match sort { Some(s) => s.plan.lefttree?, None => child };
    let (scan, index, quals, access) = if let Some(s) = leaf.as_index_scan() {
        (&s.scan.plan, s.indexid, &s.indexqual, Access::Index { only: false, direction: s.indexorderdir })
    } else if let Some(s) = leaf.as_index_only_scan() {
        (&s.scan.plan, s.indexid, &s.indexqual, Access::Index { only: true, direction: s.indexorderdir })
    } else {
        // A bitmap path qualifies only if it carries one equality to the
        // same heap. A bitmap union, intersection or residual filter does not.
        let heap = leaf.as_bitmap_heap_scan()?;
        let base = &heap.scan.plan;
        let idx = base.lefttree?.as_bitmap_index_scan()?;
        if base.righttree.is_some() || heap.bitmapqualorig.len() != 1 || idx.isshared
            || idx.scan.scanrelid != heap.scan.scanrelid || idx.indexqualorig.len() != 1
            || !idx.scan.plan.qual.is_nil() || !idx.scan.plan.initPlan.is_nil()
            || idx.scan.plan.plan_rows != base.plan_rows
        { return None; }
        (base, idx.indexid, &idx.indexqual, Access::Bitmap)
    };
    if !scan.qual.is_nil() || !scan.initPlan.is_nil() || quals.len() != 1
        || !scan.plan_rows.is_finite() || scan.plan_rows < 1.0
    { return None; }
    let op = quals.nth(0).as_op_expr()?;
    if op.args.len() != 2 || op.opretset || op.inputcollid != 0 { return None; }
    let key = op.args.nth(0).as_var()?;
    if key.varno != INDEX_VAR || key.varattno <= 0 { return None; }
    let rhs = op.args.nth(1);
    let ty = if bound {
        let c = rhs.as_const()?;
        if c.constisnull { return None; }
        c.consttype
    } else {
        let param = rhs.as_param()?;
        if param.paramkind != ParamKind::PARAM_EXTERN || param.paramid <= 0 { return None; }
        param.paramtype
    };
    if !matches!((key.vartype, ty, op.opno),
        (INT2OID, INT2OID, 94) | (INT4OID, INT4OID, 96) | (INT8OID, INT8OID, 410)
        | (INT8OID, INT4OID, 416) | (INT4OID, INT8OID, 15))
    { return None; }
    let path = LookupPath { index, column: key.varattno, opcode: op.opno,
        access, sorted: sort.is_some(), aggregate, wrapper: f.funcid };
    Some(Lookup { path, rows: scan.plan_rows })
}

fn can_probe(s: &CachedPlanSource) -> bool {
    s.is_saved && s.is_valid && s.requires_reval && !s.is_oneshot && !s.depends_on_rls
        && s.num_custom_plans == 1 && s.cursor_options & (CURSOR_OPT_CUSTOM_PLAN | CURSOR_OPT_GENERIC_PLAN) == 0
        && guc_tables::vars::plan_cache_mode.read() == guc_tables::consts::PLAN_CACHE_MODE_AUTO
        && matches!(shared::peek(s), [q] if q.commandType == CmdType::CMD_SELECT && q.canSetTag
            && q.hasSubLinks && q.utilityStmt.is_none() && !q.hasModifyingCTE && !q.hasForUpdate
            && q.rowMarks.is_nil() && !q.hasRowSecurity && q.limitCount.is_none() && q.limitOffset.is_none())
}

/// This bit belongs to the accepted plan generation. A later forced
/// generic or an executor alternative cannot inherit its predecessor's proof.
fn verified(h: CachedPlanSourceHandle) -> Option<CachedPlanHandle> {
    with_cache(|pc| {
        let s = source_mut(pc, h);
        if s.binding.is_some() || !can_probe(s) { return None; }
        let id = s.gplan?;
        let p = plan_mut(pc, id);
        (p.function_lookup && p.is_valid && p.is_saved).then_some(id)
    })
}

fn previous_lookup(h: CachedPlanSourceHandle) -> Option<Lookup> {
    with_cache(|pc| {
        let s = source_mut(pc, h);
        if s.binding.is_none() || s.lookup_refused || !can_probe(s) { return None; }
        let id = s.gplan?;
        let p = plan_mut(pc, id);
        if !p.is_saved || p.unnest_mode != guc_tables::backing::pgrust_gravity_unnest() {
            return None;
        }
        lookup(p, true)
    })
}

/// Only a changed, encodable binding reaches this point. Build an ordinary
/// unbound plan and keep it only when both access and estimated cardinality
/// agree. A skewed first key can bias the estimate in either direction.
fn try_lookup(h: CachedPlanSourceHandle, previous: Lookup) -> PgResult<Option<CachedPlanHandle>> {
    ReleaseGenericPlan(h);
    let trial = build_generic_plan(h, QueryEnvHandle::NULL)?;
    let accepted = with_cache(|pc| {
        let p = plan_mut(pc, trial);
        p.refcount += 1; // The caller's pin, released below on rejection.
        let shape = lookup(p, false);
        // An inlined body's literal is read again by each plan PostgreSQL builds for these calls.
        let same = !p.inlined_literal && shape.is_some_and(|q| q.path == previous.path && q.rows == previous.rows);
        let cost = cached_plan_cost(p.stmt_list, false);
        let generic = shared::Generic::of(p);
        let s = source_mut(pc, h);
        let cheap = cost >= 0.0 && cost < s.total_custom_cost;
        if !same || !cheap || !can_probe(s) || s.gplan.is_some() { return false; }
        s.gplan = Some(trial);
        s.generic_cost = cost;
        if let Some(choice) = &s.choice {
            choice.note_generic(generic);
        }
        s.num_generic_plans += 1;
        let p = plan_mut(pc, trial);
        p.refcount += 1; // The source owns the second pin.
        p.is_saved = true;
        p.function_lookup = true;
        true
    });
    if accepted {
        Ok(Some(trial))
    } else {
        // The discarded sample cannot affect the five-plan estimator.
        // The normal bound path below keeps the second key and its cost.
        ReleaseCachedPlan(trial);
        with_source(h, |s| s.lookup_refused = true);
        Ok(None)
    }
}

/// A function source uses the same slot as the extended protocol, but
/// only for the initial custom plans. Once the estimator has had enough
/// distinct bindings, keep its generic choice on the normal path.
pub fn GetFunctionPlan(
    h: CachedPlanSourceHandle,
    params: ParamListHandle,
) -> PgResult<CachedPlanHandle> {
    // Before the choice of a path: a source DISCARD ALL reset takes the other backends' plans again.
    if !params.is_null() && with_source(h, |s| s.is_saved && !s.is_valid) {
        RevalidateCachedQuery(h, QueryEnvHandle::NULL, true)?;
    }
    if !params.is_null()
        && guc_tables::vars::plan_cache_mode.read() == guc_tables::consts::PLAN_CACHE_MODE_AUTO
        && with_source(h, |s| {
            s.is_saved && s.is_valid && (s.num_custom_plans < CUSTOM_PLANS || s.binding.is_some())
                && matches!(shared::peek(s), [q] if q.commandType == CmdType::CMD_SELECT && q.canSetTag
                    && q.utilityStmt.is_none() && !q.hasModifyingCTE && !q.hasForUpdate
                    && q.rowMarks.is_nil() && !q.hasRowSecurity)
        })
    {
        if let Some(id) = verified(h) {
            RevalidateCachedQuery(h, QueryEnvHandle::NULL, true)?;
            if CheckCachedPlan(h)? && verified(h) == Some(id) {
                with_cache(|pc| {
                    source_mut(pc, h).num_generic_plans += 1;
                    plan_mut(pc, id).refcount += 1;
                });
                return Ok(id);
            }
        }
        return bound_plan(h, params, true).map(|(plan, _)| plan);
    }
    GetCachedPlan(h, params, None, QueryEnvHandle::NULL)
}

pub(super) fn matching_plan(
    h: CachedPlanSourceHandle,
    params: ParamListHandle,
) -> Option<CachedPlanHandle> {
    with_source(h, |s| s.gplan.filter(|_| s.binding.as_ref().is_some_and(|key| is_binding(params, key))))
}

/// For a saved read-only SELECT. Retain the same planner and executor
/// lock checks as a named plan, including revalidation after locking.
pub fn GetBoundPlan(
    h: CachedPlanSourceHandle,
    params: ParamListHandle,
) -> PgResult<(CachedPlanHandle, bool)> {
    bound_plan(h, params, false)
}

fn bound_plan(
    h: CachedPlanSourceHandle,
    params: ParamListHandle,
    function: bool,
) -> PgResult<(CachedPlanHandle, bool)> {
    let normal_plan = || GetCachedPlan(h, params, None, QueryEnvHandle::NULL).map(|p| (p, false));
    // After five custom builds the standard estimator can amortize a
    // generic plan over changing bindings. Do not displace a matching
    // specialization or pay to serialize values for a generic plan.
    let custom = choose_custom_plan(h, params, false);
    if !custom && with_source(h, |s| s.binding.is_none()) {
        // Another backend's plan for these very arguments is ready too, and at least as good as the one without them.
        if function && with_source(h, |s| s.gplan.is_none()) {
            if let Some(key) = binding(params) {
                RevalidateCachedQuery(h, QueryEnvHandle::NULL, true)?;
                if let Some(plan) = shared::published_plan(h, Some(&key))? {
                    keep_bound(h, plan, key, false);
                    return Ok((plan, false));
                }
            }
        }
        return normal_plan();
    }
    let matched = with_source(h, |s| s.binding.as_ref().is_some_and(|key| is_binding(params, key)));
    let key = if matched { None } else { binding(params) };
    if !matched && (!custom || key.is_none()) {
        return normal_plan();
    }
    RevalidateCachedQuery(h, QueryEnvHandle::NULL, true)?;
    if matched && CheckCachedPlan(h)? {
        let plan = with_source(h, |s| s.gplan.expect("checked plan"));
        IncrCachedPlan(plan);
        return Ok((plan, true));
    }
    if function && custom && !matched {
        if let Some(previous) = previous_lookup(h) {
            if let Some(plan) = try_lookup(h, previous)? {
                return Ok((plan, false));
            }
        }
    }
    let Some(key) = key.or_else(|| binding(params)) else { return normal_plan() };
    ReleaseGenericPlan(h);
    // A statement of a function body: another backend's plan for these very arguments.
    let (plan, built) = match shared::published_plan(h, Some(&key))? {
        Some(plan) => (plan, false),
        None => (BuildCachedPlan(h, params, QueryEnvHandle::NULL)?, true),
    };
    keep_bound(h, plan, key, built);
    Ok((plan, false))
}

// The caller's pin on a plan for the arguments of `key`, and the source's own when the slot may keep it.
fn keep_bound(h: CachedPlanSourceHandle, plan: CachedPlanHandle, key: Vec<u8>, built: bool) {
    with_cache(|pc| {
        let p = plan_mut(pc, plan);
        // A plan holding what an inlined body's literal read from the session
        // now is not the plan of a later call with the same arguments: it is
        // this call's custom plan and stays out of the slot.
        let kept = !p.inlined_literal;
        p.refcount += 1 + i32::from(kept); // One for the new portal and one for the source.
        p.is_saved = true;
        let cost = cached_plan_cost(p.stmt_list, true);
        let src = source_mut(pc, h);
        debug_assert!(src.is_saved);
        if kept {
            src.binding = Some(key);
            src.gplan = Some(plan);
        }
        // A copied plan cost no planning, so it says nothing for a generic one. The first counts: the lookup trial needs it.
        if built || src.num_custom_plans == 0 {
            src.total_custom_cost += cost;
            src.num_custom_plans += 1;
        }
        if let (true, Some(choice)) = (built, &src.choice) {
            choice.note_custom(cost);
        }
    });
}
