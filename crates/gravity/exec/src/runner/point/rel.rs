//! The table tests every stage that reads or writes a table shares (`None`: the stage takes the table): a plain or
//! materialized heap table that is not a system table (a catalog or a TOAST table), a temporary one, or under row
//! security; and an index that is the table's.
use gravity_expr::nodes::var::column_is;
use mcx::Mcx;
use types_error::PgResult;
use types_nodes::list::NodeList;
use types_nodes::Node;
use types_rel::{NoLock, Relation, RELKIND_MATVIEW, RELKIND_RELATION};

pub(super) fn table_refusal(heap: &Relation<'_>) -> Option<&'static str> {
    let r = &heap.rd_rel;
    if !matches!(r.relkind, RELKIND_RELATION | RELKIND_MATVIEW) || !gravity_hosts::ops::scan::index_source::heap_am(heap) {
        return Some("table kind");
    }
    // IsSystemRelation (catalog.c): a catalog or a TOAST table. Their point reads (shared catalogs, column-privileged ones
    // such as pg_authid, catalog snapshots, system columns) are a later widening with its own proof
    if catalog_seams::is_catalog_relation::call(heap) || catalog_seams::is_toast_relation::call(heap) {
        return Some("system table");
    }
    if r.relpersistence == types_core::catalog::RELPERSISTENCE_TEMP || r.relrowsecurity {
        return Some("temporary or row-security table");
    }
    None
}

/// Decide before table_beginscan, which already counts a scan. These
/// thresholds are only admission hints. A later extension cannot truncate
/// the walk or force a retry after its first read.
pub(super) fn small_walk(heap: &Relation<'_>) -> PgResult<bool> {
    walk_fits(heap, 64)
}

pub(super) fn walk_fits(heap: &Relation<'_>, pages: u32) -> PgResult<bool> {
    let buffers = bufmgr_seams::active_buffers_or(init_small::globals::NBuffers()).max(0) as u32;
    let cap = pages.min(buffers / 4);
    if heap.rd_rel.relpages > cap as i32 {
        return Ok(false);
    }
    Ok(bufmgr_seams::relation_get_number_of_blocks_in_fork::call(heap, types_core::ForkNumber::MAIN_FORKNUM)? <= cap)
}

pub(super) const OTHER_TYPES: &str = "column types";

/// The columns a scan of `heap` alone sends (`tlist`: columns and constants) and compares (`keys`: its indexqualorig) are
/// still of the plan's types. These roads take the row's cells as they are; the program raises PostgreSQL's error
/// (`admit::row_types`). Asked where what a road keeps is made, not at a statement that finds it kept.
pub(super) fn columns_fit(heap: &Relation<'_>, tlist: &[Node<'_>], keys: &NodeList<'_>) -> bool {
    let fits = |n: Node<'_>| {
        let n = n.as_relabel_type().map_or(n, |r| r.arg);
        n.as_var().is_none_or(|v| v.varattno <= 0 || column_is(v.varattno, v.vartype, &heap.rd_att))
    };
    tlist.iter().filter_map(|t| t.as_target_entry()).all(|t| fits(t.expr))
        && keys.iter().filter_map(|k| k.as_op_expr()).all(|k| k.args.iter().all(fits))
}

/// `index` is one of `heap`'s.
pub(super) fn index_of(heap: &Relation<'_>, index: &Relation<'_>) -> bool {
    index.rd_index.as_ref().is_some_and(|f| f.indrelid == heap.rd_id)
}

/// The tests of a table a point write changes (pglpoint S3, `None`: the stage writes it): S1's (`table_refusal`), a plain
/// table (a materialized view is changed only by REFRESH), no trigger of any kind (relhastriggers: a user trigger, a
/// constraint trigger, and the RI triggers of a foreign key on either side), no rule, and neither a partition nor an
/// inheritance parent. Each is the program's to serve; a published table is the write host's (its bind runs
/// CheckCmdReplicaIdentity, as the program's does).
pub(super) fn write_refusal(heap: &Relation<'_>) -> Option<&'static str> {
    if let Some(why) = table_refusal(heap) {
        return Some(why);
    }
    let r = &heap.rd_rel;
    if r.relkind != RELKIND_RELATION {
        return Some("table kind");
    }
    if heap.rd_hastriggers {
        return Some("triggers");
    }
    if heap.rd_hasrules {
        return Some("rules");
    }
    if r.relispartition || r.relhassubclass {
        return Some("partition or inheritance");
    }
    None
}

/// The further tests of a table a point UPDATE writes (pglpoint S3b, `None`: the stage writes it), after `write_refusal`:
/// no generated column of either kind (a stored one ExecComputeStoredGenerated recomputes) and no identity column; no SET
/// column (`set`, attnos) that any index reads (RelationGetIndexAttrBitmap's hot-blocking and summarizing columns, an
/// expression's or a predicate's columns included: a key change takes LockTupleExclusive and puts new entries in every
/// index, a later widening); and no exclusion constraint (indisexclusion). The planner opened and locked every index of
/// the result relation at its own lock mode (get_relation_info), so they are read here with NoLock.
pub(super) fn update_refusal(mcx: Mcx<'_>, heap: &Relation<'_>, set: &[i16]) -> PgResult<Option<&'static str>> {
    let att = &heap.rd_att;
    let generated = att.constr.as_deref().is_some_and(|c| c.has_generated_stored || c.has_generated_virtual);
    if generated || att.attrs.iter().any(|a| !a.attisdropped && (a.attidentity != 0 || a.attgenerated != 0)) {
        return Ok(Some("generated or identity column"));
    }
    let indexed = relcache_seams::relation_get_index_attr_bitmap::call(heap.rd_id)?;
    if set.iter().any(|a| indexed.hot_blocking.binary_search(a).is_ok() || indexed.summarized.binary_search(a).is_ok()) {
        return Ok(Some("indexed column"));
    }
    for &oid in relcache_seams::relation_get_index_list::call(mcx, heap.rd_id)?.iter() {
        let index = indexam::index_open(mcx, oid, NoLock)?;
        let exclusion = index.rd_index.as_ref().is_some_and(|f| f.indisexclusion);
        indexam::index_close(index, NoLock)?;
        if exclusion {
            return Ok(Some("exclusion constraint"));
        }
    }
    Ok(None)
}

/// The join's row estimate alone cannot justify a single match. Check
/// the primary key again at Bind under the plan's existing table lock.
pub(super) fn single_i32_key(heap: &Relation<'_>, filter: i16) -> PgResult<bool> {
    const INT4_BTREE_OPS: types_core::Oid = 1978;
    use types_core::{InvalidOid, BTREE_AM_OID, INT4OID};
    let Some(a) = heap.rd_att.attrs.get(filter as usize - 1) else { return Ok(false) };
    if a.attisdropped || a.atttypid != INT4OID || !a.attbyval || a.attlen != 4 {
        return Ok(false);
    }
    let pk = || heap.rd_indexlist.borrow().as_ref().filter(|l| !l.ispkdeferrable && l.pkindex != InvalidOid).map(|l| l.pkindex);
    let Some(oid) = pk() else { return Ok(false) };
    let Some(index) = relcache_seams::relation_id_get_relation::call(oid)? else { return Ok(false) };
    let valid = index.rd_rel.relam == BTREE_AM_OID && index.rd_index.as_ref().is_some_and(|i| {
        i.indrelid == heap.rd_id && i.indisprimary && i.indisunique && i.indimmediate && i.indisready && i.indisvalid
            && !i.indcheckxmin && !i.has_indpred && i.indexprs_src.is_none() && i.indpred_src.is_none()
            && i.indnkeyatts == 1 && i.indkey0() == filter
    });
    Ok(valid && syscache_seams::pg_index_indclass_element::call(oid, 0)? == Some(INT4_BTREE_OPS) && pk() == Some(oid))
}
