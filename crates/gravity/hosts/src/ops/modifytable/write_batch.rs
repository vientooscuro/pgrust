//! An INSERT's rows held back and written together (`WritePlan.batch`): `heap_multi_insert` fills each page once under one
//! WAL record, where ExecInsert locks, logs and unlocks it per row. Nothing of the statement can see the difference: the
//! decomposer lets nothing the statement runs look at the table meanwhile (`insert_apart`), each row
//! lands where `heap_insert` would put it (`TABLE_INSERT_ROW_PLACEMENT`), and the index entries and AFTER ROW events follow
//! in row order, so the first error is the row's PostgreSQL stops at. A row's own error (its expressions, NOT NULL, CHECK)
//! comes after the errors of the rows held before it: the driver settles the writer first (`Writer::settle`).

use datum::Datum;
use gravity_abi::Datum as Word;
use heaptuple::HeapTuple;
use tableam_vocab::{BulkInsertStateData, TABLE_INSERT_ROW_PLACEMENT};
use types_core::CommandId;
use types_error::PgResult;
use types_rel::Relation;

use crate::ops::modifytable::index_maint::IndexMaint;
use crate::ops::modifytable::trigger::TriggerHost;
use crate::ops::modifytable::trigger_stmt::{batch_empty, batch_held};
use crate::scratch::NodeScratch;

/// copyfrom.c MAX_BUFFERED_TUPLES / MAX_BUFFERED_BYTES, the bytes the formed tuples'.
const MAX_ROWS: usize = 1000;
const MAX_BYTES: usize = 65535;

pub(crate) struct RowBatch {
    /// The rows' tuples, in `scratch`'s bind context: dropped before its reset.
    rows: Vec<HeapTuple<'static>>,
    bytes: usize,
    bulk: BulkInsertStateData,
    values: Vec<Datum>,
    nulls: Vec<bool>,
    words: Vec<Word>,
    wnulls: Vec<u8>,
    /// `bind`: the tuples; `exec`: one row's index entries and event.
    scratch: NodeScratch,
}

impl RowBatch {
    pub(crate) fn new(natts: usize) -> RowBatch {
        RowBatch { rows: Vec::new(), bytes: 0, bulk: heapam::hio::GetRowInsertState(), values: vec![Datum::null(); natts], nulls: vec![false; natts], words: vec![0; natts], wnulls: vec![0; natts], scratch: NodeScratch::new("GravityWriteBatch").with_bind() } // alloc: Exec
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The row's tuple kept for the flush; `false`: the toaster's or a page's own row (`needs_own_insert`), not kept.
    pub(crate) fn hold(&mut self, heap: &Relation<'static>, values: &[Datum], nulls: &[bool]) -> PgResult<bool> {
        let tup = heaptuple::heap_form_tuple(self.scratch.bind_mcx(), &heap.rd_att, values, nulls)?;
        if heapam::dml::needs_own_insert(heap, &tup) {
            return Ok(false);
        }
        if self.rows.is_empty() {
            batch_held();
        }
        self.bytes += tup.t_len as usize;
        self.rows.push(tup); // alloc: Exec
        Ok(true)
    }

    pub(crate) fn full(&self) -> bool {
        self.rows.len() >= MAX_ROWS || self.bytes >= MAX_BYTES
    }

    /// The rows held go in, or on an error are dropped with the statement: none is written twice.
    pub(crate) fn flush(&mut self, heap: &Relation<'static>, cid: CommandId, maint: &mut IndexMaint, triggers: Option<&mut TriggerHost>, root: Option<&Relation<'static>>) -> PgResult<()> {
        let r = if self.rows.is_empty() { Ok(()) } else { self.write(heap, cid, maint, triggers, root) };
        self.clear();
        r
    }

    fn write(&mut self, heap: &Relation<'static>, cid: CommandId, maint: &mut IndexMaint, triggers: Option<&mut TriggerHost>, root: Option<&Relation<'static>>) -> PgResult<()> {
        let RowBatch { rows, bulk, values, nulls, words, wnulls, scratch, .. } = self;
        let put = heapam::dml::heap_multi_insert_tuples(heap, rows, cid, TABLE_INSERT_ROW_PLACEMENT, Some(&mut *bulk));
        // no pin outlives the flush: the statement's own reads of the page may want its cleanup lock
        bulk.current_buf = None;
        put?;
        let want = maint.last_column(heap.rd_att.natts as usize);
        let mut after = triggers.filter(|t| t.after_rows());
        if want == 0 && after.is_none() {
            return Ok(());
        }
        for t in rows.iter() {
            cancelpoll::interrupts::check()?;
            let mcx = scratch.exec_mcx();
            if want > 0 {
                types_tuple::getattr::heap_deform_tuple_prefix(t, &heap.rd_att, values, nulls, want);
                // bounded("key-columns: one cell per column of the row, at most MaxTupleAttributeNumber (1664) columns")
                for k in 0..want {
                    words[k] = values[k].as_u64();
                    wnulls[k] = nulls[k] as u8;
                }
                maint.insert(mcx, heap, &t.t_self, words, wnulls, false, false)?;
            }
            if let Some(a) = after.as_deref_mut() {
                a.after_insert(mcx, heap, root, t.t_self, if want > 0 { maint.rechecks() } else { &[] })?;
            }
            scratch.reset_exec();
        }
        Ok(())
    }

    /// The pages the last flush extended by and did not fill, handed to the FSM.
    pub(crate) fn end(&mut self, heap: &Relation<'static>) -> PgResult<()> {
        heapam::hio::RecordUnusedBulkPages(heap, &mut self.bulk)
    }

    pub(crate) fn clear(&mut self) {
        if !self.rows.is_empty() {
            batch_empty();
        }
        self.rows.clear();
        self.bytes = 0;
        self.scratch.reset_exec();
        self.scratch.reset_bind();
    }
}

impl Drop for RowBatch {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use crate::StashScope;
    use gravity_driver::Error;
    use types_error::{PgError, SqlState, ERRCODE_CHECK_VIOLATION, ERRCODE_DATA_CORRUPTED, ERRCODE_DIVISION_BY_ZERO, ERRCODE_OUT_OF_MEMORY, ERRCODE_QUERY_CANCELED};

    fn settles(code: SqlState) -> bool {
        let e = crate::stash(Box::new(PgError::error("x").with_sqlstate(code))); // alloc: Cold
        let own = StashScope::enter();
        let r = own.ends_a_row(&e);
        drop(own);
        assert_eq!(crate::take_error().map(|e| e.sqlstate()), Some(code), "the run's own error is put back");
        r
    }

    /// The rows held go in before the error of a later row, never after a cancel, a lack of memory or a damaged page.
    #[test]
    fn only_a_rows_own_error_lets_the_rows_before_it_in() {
        assert!(settles(ERRCODE_CHECK_VIOLATION) && settles(ERRCODE_DIVISION_BY_ZERO));
        assert!(!settles(ERRCODE_QUERY_CANCELED) && !settles(ERRCODE_OUT_OF_MEMORY) && !settles(ERRCODE_DATA_CORRUPTED));
        let none = StashScope::enter();
        assert!(none.ends_a_row(&Error::Raised(1)), "a kernel's raise carries its code alone");
        assert!(!none.ends_a_row(&Error::Cancelled) && !none.ends_a_row(&Error::host("gravity: a bug")));
        assert!(!none.ends_a_row(&Error::OutOfMemory { bytes: 1, held: 0, capacity: 0, why: None }));
    }
}
