//! PostgreSQL 19's fast path of RI_FKey_check (ri_triggers.c `ri_FastPathCheck`): the referenced key is looked up in its
//! unique index and its row locked FOR KEY SHARE, with no query run. PostgreSQL 18's query stays for what a plain btree
//! lookup by compiled comparisons does not answer the same way (`referenced`, `FkProbe::over`).
use core::cell::{Cell, RefCell};
use std::rc::Rc;

use datum::Datum;
use mcx::PgHashMap;
use tableam_vocab::{
    LockTupleMode, LockWaitPolicy, TM_FailureData, TM_Result, TUPLE_LOCK_FLAG_FIND_LAST_VERSION,
    TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS,
};
use types_core::{InvalidOid, Oid};
use types_error::{PgError, PgResult, ERRCODE_T_R_SERIALIZATION_FAILURE};
use types_rel::{AccessShareLock, NoLock, Relation, RELKIND_RELATION};
use types_nbtree::BT_POS_FEW_ITEMS;
use types_scan::scankey::ScanKeyData;
use types_scan::ScanDirection;

use cache_syscache::{AUTHMEMROLEMEM, AUTHOID, DATABASEOID, NAMESPACEOID, PROCOID, RELOID};

use crate::{cache_mcx, ri_ForgetConstraintInfo, ri_LoadConstraintInfo, syscache_hash_value, RiConstraintInfo};

const FIRST_NORMAL_OID: Oid = 16384;
const HEAP_AM: Oid = 2;
const BTREE_AM: Oid = 403;
const BT_EQUAL: i32 = 3;

/// The lookup of one constraint's referenced key, a key per index column.
pub(crate) struct FkProbe {
    index: Oid,
    /// The constraint's key each index column holds.
    of: Vec<usize>,
    keys: Vec<ScanKeyData>,
    /// The owner found to have the query's rights, and `RIGHTS` as of then.
    may: Cell<Option<(Oid, u64)>>,
    /// The syscache hash of the referenced table's pg_class row.
    table: u32,
    /// The last lookup's scan, for the next one.
    ready: Cell<Option<Box<Ready>>>,
}

/// A lookup's scan, parked between two of them (`index_parkscan`), its slot and its keys.
struct Ready {
    scan: types_relscan::IndexScanDescData<'static>,
    slot: types_slot::SlotData<'static>,
    keys: Vec<ScanKeyData>,
}

impl Ready {
    fn small(&self) -> bool {
        matches!(&self.scan.opaque, types_relscan::IndexScanOpaque::Btree(so) if so.currPos.items_made() <= BT_POS_FEW_ITEMS && so.killedItems.capacity() <= BT_POS_FEW_ITEMS)
    }
}

thread_local! {
    /// By constraint; None: its checks run the query.
    static PROBES: RefCell<Option<PgHashMap<'static, Oid, Option<Rc<FkProbe>>>>> = const { RefCell::new(None) };
    /// Counts `forget_probes`: a lookup built across one is not kept.
    static FORGOTTEN: Cell<u64> = const { Cell::new(0) };
    /// Counts the changes of what `may_probe` reads.
    static RIGHTS: Cell<u64> = const { Cell::new(0) };
}

fn rights_changed(_arg: Datum, _cacheid: i32, _hashvalue: u32) {
    RIGHTS.with(|r| r.set(r.get() + 1));
}

/// Of pg_class only a referenced table's own row: every CREATE TABLE, ANALYZE and VACUUM changes some row of it.
fn table_changed(arg: Datum, cacheid: i32, hashvalue: u32) {
    let ours = |m: &PgHashMap<'static, Oid, Option<Rc<FkProbe>>>| m.values().flatten().any(|p| p.table == hashvalue);
    if hashvalue == 0 || PROBES.with(|c| c.try_borrow().map_or(true, |m| m.as_ref().is_some_and(ours))) {
        rights_changed(arg, cacheid, hashvalue);
    }
}

/// The rows a right is read from: the table's, the schema's and the operators' functions', and the roles' (superuser,
/// membership; pg_database_owner's is the database's owner).
pub(crate) fn watch_rights() -> PgResult<()> {
    inval::invalidate::CacheRegisterSyscacheCallback(RELOID, table_changed, Datum::null())?;
    for cache in [NAMESPACEOID, PROCOID, AUTHOID, AUTHMEMROLEMEM, DATABASEOID] {
        inval::invalidate::CacheRegisterSyscacheCallback(cache, rights_changed, Datum::null())?;
    }
    Ok(())
}

/// A constraint changed (REINDEX CONCURRENTLY gives it another index), or the session ends.
pub(crate) fn forget_probes() {
    FORGOTTEN.with(|f| f.set(f.get() + 1));
    PROBES.with(|c| drop(c.borrow_mut().take()));
}

/// How often a constraint changed so far (`forget_probes`): what was read across a change is not kept.
pub(crate) fn changes() -> u64 {
    FORGOTTEN.with(Cell::get)
}

/// The referenced row exists and is locked; None: the constraint's query has to answer.
pub(crate) fn referenced(riinfo: &RiConstraintInfo, fk_rel: &Relation<'_>, pk_rel: &Relation<'static>, vals: &[Datum]) -> PgResult<Option<bool>> {
    // a deferred check after SET TRANSACTION READ ONLY: the query reports it; a partitioned or non-heap table
    if xact::XactReadOnly() || pk_rel.rd_rel.relkind != RELKIND_RELATION || pk_rel.rd_rel.relam != HEAP_AM {
        return Ok(None);
    }
    let constraint = riinfo.constraint_id;
    // REINDEX CONCURRENTLY may take the index away between the constraint's row and its lock; under the lock on `pk_rel` the
    // next reading finds one that stays
    for _ in 0..3 {
        let known = PROBES.with(|c| c.borrow().as_ref().and_then(|m| m.get(&constraint).cloned()));
        let kept = match known {
            Some(Some(p)) => Some(p),
            Some(None) => return Ok(None),
            None => None,
        };
        let before = changes();
        let fresh = if kept.is_none() { Some(ri_LoadConstraintInfo(constraint)?) } else { None };
        if fresh.as_ref().is_some_and(|i| i.hasperiod) {
            keep(constraint, None, before);
            return Ok(None);
        }
        let oid = kept.as_ref().map_or_else(|| fresh.as_ref().map_or(InvalidOid, |i| i.conindid), |p| p.index);
        let index = match indexam::try_index_open(cache_mcx().mcx(), oid, AccessShareLock)? {
            Some(i) if i.rd_index.as_ref().is_some_and(|f| f.indrelid == pk_rel.rd_id && f.indisvalid && f.indisready) => i,
            gone => {
                if let Some(i) = gone {
                    i.close(AccessShareLock)?;
                }
                inval::local::AcceptInvalidationMessages()?;
                ri_ForgetConstraintInfo(constraint);
                forget_probes();
                continue;
            }
        };
        let probe = match (kept, fresh) {
            (Some(p), _) => Some(p),
            (None, Some(info)) => {
                let p = FkProbe::over(&info, fk_rel, &index)?.map(Rc::new);
                keep(constraint, p.clone(), before);
                p
            }
            (None, None) => None,
        };
        // an index whose HOT chains some snapshot may still see broken is not for every snapshot (get_relation_info)
        let probe = probe.filter(|_| index.rd_index.as_ref().is_some_and(|f| !f.indcheckxmin));
        let found = match probe {
            Some(p) if p.may_probe(pk_rel)? => Some(p.look(riinfo, pk_rel, &index, vals)?),
            _ => None,
        };
        index.close(NoLock)?;
        return Ok(found);
    }
    Ok(None)
}

/// `probe` answers for the constraint from now on, unless a constraint changed since `before`.
fn keep(constraint: Oid, probe: Option<Rc<FkProbe>>, before: u64) {
    if changes() == before {
        PROBES.with(|c| c.borrow_mut().get_or_insert_with(|| PgHashMap::new_in(cache_mcx().mcx())).insert(constraint, probe));
    }
}

impl FkProbe {
    /// The query runs as the table's owner and needs these rights; without one of them it reports which.
    fn may_probe(&self, pk_rel: &Relation<'_>) -> PgResult<bool> {
        use types_nodes::parsenodes::{ACL_EXECUTE, ACL_SELECT, ACL_UPDATE, ACL_USAGE};
        const NAMESPACE_RELATION_ID: Oid = 2615;
        const PROCEDURE_RELATION_ID: Oid = 1255;
        let owner = pk_rel.rd_rel.relowner;
        let now = (owner, RIGHTS.with(Cell::get));
        // a recording takes the reads themselves
        if self.may.get() == Some(now) && !gravity_deps::armed() {
            return Ok(true);
        }
        if superuser::superuser_arg(owner)? {
            self.may.set(Some(now));
            return Ok(true);
        }
        let mut may = aclchk_seams::object_aclcheck::call(NAMESPACE_RELATION_ID, pk_rel.rd_rel.relnamespace, owner, ACL_USAGE)? == 0
            && aclchk_seams::pg_class_aclcheck_ext::call(pk_rel.rd_id, owner, ACL_SELECT)?.0 == 0
            && aclchk_seams::pg_class_aclcheck_ext::call(pk_rel.rd_id, owner, ACL_UPDATE)?.0 == 0;
        for key in &self.keys {
            may = may && aclchk_seams::object_aclcheck::call(PROCEDURE_RELATION_ID, key.sk_func.fn_oid, owner, ACL_EXECUTE)? == 0;
        }
        if may {
            self.may.set(Some(now));
        }
        Ok(may)
    }

    /// None: an index other than a btree of PostgreSQL's own operators, a referencing type the operator takes only through a
    /// cast function, a nondeterministic collation.
    fn over(riinfo: &RiConstraintInfo, fk_rel: &Relation<'_>, index: &Relation<'_>) -> PgResult<Option<FkProbe>> {
        let Some(form) = index.rd_index.as_ref() else { return Ok(None) };
        let n = form.indnkeyatts as usize;
        if index.rd_rel.relam != BTREE_AM || n != riinfo.nkeys {
            return Ok(None);
        }
        let (mut of, mut keys) = (Vec::with_capacity(n), Vec::with_capacity(n)); // alloc: Cold
        for c in 0..n {
            let Some(i) = riinfo.pk_attnums[..n].iter().position(|&a| a == form.indkey[c]) else { return Ok(None) };
            let (op, family, collation) = (riinfo.pf_eq_oprs[i], index.rd_opfamily[c], index.rd_indcollation[c]);
            if op >= FIRST_NORMAL_OID || family >= FIRST_NORMAL_OID || lsyscache::get_op_opfamily_strategy(op, family)? != BT_EQUAL {
                return Ok(None);
            }
            let (_, right) = lsyscache::operator::op_input_types(op)?;
            let fk_type = fk_rel.rd_att.attr(riinfo.fk_attnums[i] as usize - 1).atttypid;
            if lsyscache::get_typtype(right)? != lsyscache::TYPTYPE_BASE || fk_type != right && !coerce::IsBinaryCoercible(fk_type, right)? {
                return Ok(None);
            }
            if collation != InvalidOid && !lsyscache::get_collation_isdeterministic(collation)? {
                return Ok(None);
            }
            let mut key = ScanKeyData::empty();
            key.sk_attno = c as i16 + 1;
            key.sk_strategy = BT_EQUAL as u16;
            key.sk_subtype = if right == index.rd_opcintype[c] { InvalidOid } else { right };
            key.sk_collation = collation;
            fmgr_core::fmgr_info_into(lsyscache::operator::get_opcode(op)?, &mut key.sk_func)?;
            of.push(i);
            keys.push(key);
        }
        Ok(Some(FkProbe { index: index.rd_id, of, keys, may: Cell::new(None), table: syscache_hash_value(RELOID, riinfo.pk_relid)?, ready: Cell::new(None) }))
    }

    /// ri_FastPathProbeOne under the snapshot SPI would take: a row the snapshot sees with the key, locked as LockRows does.
    /// `ready` is off its shelf meanwhile: an error leaves none behind.
    fn look(&self, riinfo: &RiConstraintInfo, pk_rel: &Relation<'static>, index: &Relation<'static>, vals: &[Datum]) -> PgResult<bool> {
        let mcx = cache_mcx().mcx();
        xact::CommandCounterIncrement()?;
        let snapshot = snapmgr::GetTransactionSnapshot()?;
        snapmgr::PushActiveSnapshot(&snapshot)?;
        // an altered table has another descriptor
        let kept = self.ready.take().filter(|r| r.slot.base().tts_tupleDescriptor.as_ref().is_some_and(|d| Rc::ptr_eq(d, &pk_rel.rd_att)));
        let mut ready = match kept {
            Some(mut r) => {
                indexam::index_rearmscan(&mut r.scan, pk_rel, index, snapshot.clone())?;
                r
            }
            None => Box::new(Ready {
                scan: indexam::index_beginscan(mcx, pk_rel, index, snapshot.clone(), self.keys.len() as i32, 0)?,
                slot: tableam::table_slot_create(mcx, pk_rel)?,
                keys: self.keys.clone(),
            }),
        };
        let Ready { scan, slot, keys } = &mut *ready;
        for (key, &i) in keys.iter_mut().zip(&self.of) {
            key.sk_argument = vals[i];
        }
        indexam::index_rescan(scan, Some(keys), None)?;
        let own_snapshot = xact::IsolationUsesXactSnapshot();
        let flags = TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS | if own_snapshot { 0 } else { TUPLE_LOCK_FLAG_FIND_LAST_VERSION };
        let mut found = false;
        while !found && indexam::index_getnext_slot(mcx, scan, ScanDirection::ForwardScanDirection, slot)? {
            let tid = slot.base().tts_tid;
            exectuples::exec_clear_tuple(slot, mcx);
            let mut tmfd = TM_FailureData::default();
            let cid = xact::GetCurrentCommandId(false)?;
            found = match tableam::table_tuple_lock(mcx, pk_rel, &tid, &Some(snapshot.clone()), slot, cid, LockTupleMode::LockTupleKeyShare, LockWaitPolicy::LockWaitBlock, flags, &mut tmfd)? {
                // the row moved on while its lock was waited for: its last version may hold another key
                TM_Result::TM_Ok if tmfd.traversed => self.holds(riinfo, slot, keys)?,
                TM_Result::TM_Ok => true,
                TM_Result::TM_Updated if own_snapshot => return Err(serialization_failure("update")),
                TM_Result::TM_Deleted if own_snapshot => return Err(serialization_failure("delete")),
                TM_Result::TM_Deleted | TM_Result::TM_SelfModified => false,
                TM_Result::TM_Invisible => return Err(Box::new(PgError::error("attempted to lock invisible tuple".to_string()))), // alloc: Cold
                r => return Err(Box::new(PgError::error(format!("unexpected table_tuple_lock status: {}", r as u32)))), // alloc: Cold
            };
        }
        exectuples::exec_clear_tuple(slot, mcx);
        // no pin, no relation and no snapshot stays with it: DDL and VACUUM find the table unused
        indexam::index_parkscan(scan)?;
        snapmgr::PopActiveSnapshot()?;
        // one that met many versions of a key holds a page of items
        if ready.small() {
            self.ready.set(Some(ready));
        }
        Ok(found)
    }

    /// recheck_matched_pk_tuple: the row of `slot` still has the key.
    fn holds(&self, riinfo: &RiConstraintInfo, slot: &mut types_slot::SlotData<'_>, keys: &mut [ScanKeyData]) -> PgResult<bool> {
        let scratch = mcx::MemoryContext::new("ri-recheck");
        for (key, &i) in keys.iter_mut().zip(&self.of) {
            let mut isnull = false;
            let v = exectuples::slot_getattr(slot, riinfo.pk_attnums[i] as i32, &mut isnull);
            if isnull || !types_fmgr::function_call2_coll_in(&mut key.sk_func, key.sk_collation, scratch.mcx(), v, key.sk_argument)?.as_bool() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cold]
#[inline(never)]
fn serialization_failure(change: &str) -> Box<PgError> {
    Box::new(PgError::error(format!("could not serialize access due to concurrent {change}")).with_sqlstate(ERRCODE_T_R_SERIALIZATION_FAILURE))
}

#[cfg(test)]
pub(crate) fn keep_for_test(mcx: mcx::Mcx<'static>, constraint: Oid) {
    PROBES.with(|c| c.borrow_mut().get_or_insert_with(|| PgHashMap::new_in(mcx)).insert(constraint, None));
}

#[cfg(test)]
pub(crate) fn kept_for_test() -> usize {
    PROBES.with(|c| c.borrow().as_ref().map_or(0, |m| m.len()))
}
