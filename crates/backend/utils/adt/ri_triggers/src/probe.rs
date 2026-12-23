//! PostgreSQL 19's fast path of RI_FKey_check (ri_triggers.c `ri_FastPathCheck`): the referenced key is looked up in its
//! unique index and its row locked FOR KEY SHARE, with no query run. PostgreSQL 18's query stays for what a plain btree
//! lookup by compiled comparisons does not answer the same way (`FkProbe::build`, `may_probe`).
use core::cell::{Cell, RefCell};
use std::rc::Rc;

use datum::Datum;
use mcx::{Mcx, PgHashMap};
use tableam_vocab::{
    LockTupleMode, LockWaitPolicy, TM_FailureData, TM_Result, TUPLE_LOCK_FLAG_FIND_LAST_VERSION,
    TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS,
};
use types_core::{InvalidOid, Oid};
use types_error::{PgError, PgResult, ERRCODE_T_R_SERIALIZATION_FAILURE};
use types_rel::{AccessShareLock, NoLock, Relation, RELKIND_RELATION};
use types_scan::scankey::ScanKeyData;
use types_scan::ScanDirection;

use crate::{cache_mcx, ri_LoadConstraintInfo, RiConstraintInfo};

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
}

thread_local! {
    /// By constraint; None: its checks run the query.
    static PROBES: RefCell<Option<PgHashMap<'static, Oid, Option<Rc<FkProbe>>>>> = const { RefCell::new(None) };
    /// Counts `forget_probes`: a lookup built across one is not kept.
    static FORGOTTEN: Cell<u64> = const { Cell::new(0) };
}

/// A constraint changed (REINDEX CONCURRENTLY gives it another index), or the session ends.
pub(crate) fn forget_probes() {
    FORGOTTEN.with(|f| f.set(f.get() + 1));
    PROBES.with(|c| drop(c.borrow_mut().take()));
}

/// The referenced row exists and is locked; None: the constraint's query has to answer.
pub(crate) fn referenced<'mcx>(mcx: Mcx<'mcx>, riinfo: &RiConstraintInfo, fk_rel: &Relation<'mcx>, pk_rel: &Relation<'mcx>, vals: &[Datum]) -> PgResult<Option<bool>> {
    let known = PROBES.with(|c| c.borrow().as_ref().and_then(|m| m.get(&riinfo.constraint_id).cloned()));
    let probe = match known {
        Some(p) => p,
        None => {
            let before = FORGOTTEN.with(Cell::get);
            // the index as of the lock on `pk_rel`: until it goes, REINDEX CONCURRENTLY drops none
            let p = FkProbe::build(mcx, &ri_LoadConstraintInfo(riinfo.constraint_id)?, fk_rel, pk_rel)?.map(Rc::new);
            if FORGOTTEN.with(Cell::get) == before {
                PROBES.with(|c| c.borrow_mut().get_or_insert_with(|| PgHashMap::new_in(cache_mcx().mcx())).insert(riinfo.constraint_id, p.clone()));
            }
            p
        }
    };
    let Some(probe) = probe else { return Ok(None) };
    if !may_probe(pk_rel)? {
        return Ok(None);
    }
    let index = indexam::index_open(mcx, probe.index, AccessShareLock)?;
    // an index whose HOT chains some snapshot may still see broken is not for every snapshot (get_relation_info)
    if index.rd_index.as_ref().is_none_or(|i| !i.indisvalid || !i.indisready || i.indcheckxmin) {
        index.close(AccessShareLock)?;
        return Ok(None);
    }
    let found = probe.look(mcx, riinfo, pk_rel, &index, vals)?;
    index.close(NoLock)?;
    Ok(Some(found))
}

/// The query runs as the table's owner and needs these; without one of them it reports which.
fn may_probe(pk_rel: &Relation<'_>) -> PgResult<bool> {
    use types_nodes::parsenodes::{ACL_SELECT, ACL_UPDATE, ACL_USAGE};
    let owner = pk_rel.rd_rel.relowner;
    if superuser::superuser_arg(owner)? {
        return Ok(true);
    }
    const NAMESPACE_RELATION_ID: Oid = 2615;
    Ok(aclchk_seams::object_aclcheck::call(NAMESPACE_RELATION_ID, pk_rel.rd_rel.relnamespace, owner, ACL_USAGE)? == 0
        && aclchk_seams::pg_class_aclcheck_ext::call(pk_rel.rd_id, owner, ACL_SELECT)?.0 == 0
        && aclchk_seams::pg_class_aclcheck_ext::call(pk_rel.rd_id, owner, ACL_UPDATE)?.0 == 0)
}

impl FkProbe {
    /// None: a partitioned or non-heap referenced table, a temporal key, an index other than a btree of PostgreSQL's own
    /// operators, a referencing type the operator takes only through a cast function, a nondeterministic collation.
    fn build(mcx: Mcx<'_>, riinfo: &RiConstraintInfo, fk_rel: &Relation<'_>, pk_rel: &Relation<'_>) -> PgResult<Option<FkProbe>> {
        if riinfo.hasperiod || pk_rel.rd_rel.relkind != RELKIND_RELATION || pk_rel.rd_rel.relam != HEAP_AM || riinfo.conindid == InvalidOid {
            return Ok(None);
        }
        let index = indexam::index_open(mcx, riinfo.conindid, AccessShareLock)?;
        let built = Self::over(riinfo, fk_rel, &index);
        index.close(NoLock)?;
        built
    }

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
        Ok(Some(FkProbe { index: index.rd_id, of, keys }))
    }

    /// ri_FastPathProbeOne under the snapshot SPI would take: a row the snapshot sees with the key, locked as LockRows does.
    fn look<'mcx>(&self, mcx: Mcx<'mcx>, riinfo: &RiConstraintInfo, pk_rel: &Relation<'mcx>, index: &Relation<'mcx>, vals: &[Datum]) -> PgResult<bool> {
        let mut keys = self.keys.clone();
        for (key, &i) in keys.iter_mut().zip(&self.of) {
            key.sk_argument = vals[i];
        }
        xact::CommandCounterIncrement()?;
        let snapshot = snapmgr::GetTransactionSnapshot()?;
        snapmgr::PushActiveSnapshot(&snapshot)?;
        let mut slot = tableam::table_slot_create(mcx, pk_rel)?;
        let mut scan = indexam::index_beginscan(mcx, pk_rel, index, snapshot.clone(), keys.len() as i32, 0)?;
        indexam::index_rescan(&mut scan, Some(&keys), None)?;
        let own_snapshot = xact::IsolationUsesXactSnapshot();
        let flags = TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS | if own_snapshot { 0 } else { TUPLE_LOCK_FLAG_FIND_LAST_VERSION };
        let mut found = false;
        while !found && indexam::index_getnext_slot(mcx, &mut scan, ScanDirection::ForwardScanDirection, &mut slot)? {
            let tid = slot.base().tts_tid;
            exectuples::exec_clear_tuple(&mut slot, mcx);
            let mut tmfd = TM_FailureData::default();
            let cid = xact::GetCurrentCommandId(false)?;
            found = match tableam::table_tuple_lock(mcx, pk_rel, &tid, &Some(snapshot.clone()), &mut slot, cid, LockTupleMode::LockTupleKeyShare, LockWaitPolicy::LockWaitBlock, flags, &mut tmfd)? {
                // the row moved on while its lock was waited for: its last version may hold another key
                TM_Result::TM_Ok if tmfd.traversed => self.holds(mcx, riinfo, &mut slot, &mut keys)?,
                TM_Result::TM_Ok => true,
                TM_Result::TM_Updated if own_snapshot => return Err(serialization_failure("update")),
                TM_Result::TM_Deleted if own_snapshot => return Err(serialization_failure("delete")),
                TM_Result::TM_Deleted | TM_Result::TM_SelfModified => false,
                TM_Result::TM_Invisible => return Err(Box::new(PgError::error("attempted to lock invisible tuple".to_string()))), // alloc: Cold
                r => return Err(Box::new(PgError::error(format!("unexpected table_tuple_lock status: {}", r as u32)))), // alloc: Cold
            };
        }
        indexam::index_endscan(scan)?;
        exectuples::exec_clear_tuple(&mut slot, mcx);
        snapmgr::PopActiveSnapshot()?;
        Ok(found)
    }

    /// recheck_matched_pk_tuple: the row of `slot` still has the key.
    fn holds(&self, mcx: Mcx<'_>, riinfo: &RiConstraintInfo, slot: &mut types_slot::SlotData<'_>, keys: &mut [ScanKeyData]) -> PgResult<bool> {
        for (key, &i) in keys.iter_mut().zip(&self.of) {
            let mut isnull = false;
            let v = exectuples::slot_getattr(slot, riinfo.pk_attnums[i] as i32, &mut isnull);
            if isnull || !types_fmgr::function_call2_coll_in(&mut key.sk_func, key.sk_collation, mcx, v, key.sk_argument)?.as_bool() {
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
pub(crate) fn keep_for_test(mcx: Mcx<'static>, constraint: Oid) {
    PROBES.with(|c| c.borrow_mut().get_or_insert_with(|| PgHashMap::new_in(mcx)).insert(constraint, None));
}

#[cfg(test)]
pub(crate) fn kept_for_test() -> usize {
    PROBES.with(|c| c.borrow().as_ref().map_or(0, |m| m.len()))
}
