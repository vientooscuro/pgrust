#![allow(non_snake_case)]

use std::cell::Cell;

use cache_syscache::cacheinfo::AUTHOID;
use cache_syscache::{
    GetSysCacheHashValue, ReleaseSysCache, SearchSysCache1, SysCacheGetAttrNotNull, SysCacheKey,
};
use datum::Datum;
use types_core::{catalog::BOOTSTRAP_SUPERUSERID, InvalidOid, Oid};
use types_error::PgResult;

const ANUM_PG_AUTHID_ROLSUPER: i32 = 3;

thread_local! {
    static LAST_ROLEID: Cell<Oid> = const { Cell::new(InvalidOid) };
    static LAST_ROLEID_IS_SUPER: Cell<bool> = const { Cell::new(false) };
    static ROLEID_CALLBACK_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

/// D4682 (client backend thread reuse, launch_backend cpool): a parked thread holds no sinval slot, so a pg_authid
/// change while it waits never reaches RoleidCallback; the next session starts with no remembered answer, as a fresh
/// thread does. The callback's registration stays (once per thread).
pub fn reset_for_thread_reuse() {
    LAST_ROLEID.set(InvalidOid);
    LAST_ROLEID_IS_SUPER.set(false);
}

pub fn superuser() -> PgResult<bool> {
    superuser_arg(miscinit::GetUserId())
}

pub fn superuser_arg(roleid: Oid) -> PgResult<bool> {
    if gravity_deps::armed() {
        note_read(roleid);
    }
    let last = LAST_ROLEID.get();
    if last != InvalidOid && last == roleid {
        return Ok(LAST_ROLEID_IS_SUPER.get());
    }

    // Escape path in case you deleted all your users.
    if !init_small::globals::IsUnderPostmaster() && roleid == BOOTSTRAP_SUPERUSERID {
        return Ok(true);
    }

    let result = match SearchSysCache1(AUTHOID, SysCacheKey::Value(Datum::from_oid(roleid)))? {
        Some(tuple) => {
            let rolsuper =
                SysCacheGetAttrNotNull(AUTHOID, &tuple, ANUM_PG_AUTHID_ROLSUPER)?.as_bool();
            ReleaseSysCache(tuple);
            rolsuper
        }
        None => false,
    };

    if !ROLEID_CALLBACK_REGISTERED.get() {
        inval::invalidate::CacheRegisterSyscacheCallback(AUTHOID, RoleidCallback, Datum::null())?;
        ROLEID_CALLBACK_REGISTERED.set(true);
    }

    LAST_ROLEID.set(roleid);
    LAST_ROLEID_IS_SUPER.set(result);

    Ok(result)
}

// A recorded reader depends on this answer whether it is remembered or read
// here, and on who the current user is when it asks about that user.
#[cold]
#[inline(never)]
fn note_read(roleid: Oid) {
    if roleid == miscinit::GetUserId() {
        gravity_deps::note_setting(gravity_deps::SETTING_ROLE, u64::from(roleid));
    }
    let unused = SysCacheKey::UNUSED;
    let key = SysCacheKey::Value(Datum::from_oid(roleid));
    match GetSysCacheHashValue(AUTHOID, key, unused, unused, unused) {
        Ok(hash) => gravity_deps::note_cat(AUTHOID, hash),
        Err(_) => gravity_deps::note_cat_list(AUTHOID),
    }
}

fn RoleidCallback(_arg: Datum, _cacheid: i32, _hashvalue: u32) {
    LAST_ROLEID.set(InvalidOid);
}

pub fn init_seams() {
    superuser_seams::superuser::set(superuser);
    superuser_seams::superuser_arg::set(superuser_arg);
}

#[cfg(test)]
mod tests;
