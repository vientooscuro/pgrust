//! Bounded reuse of by-value projections for interleaved unique key
//! probes. LastPoint admits immediate unique equality under one MVCC
//! snapshot. All entries die with the binding, including on EPQ.

use super::{IndexSource, Relation, Result, ScanPos, Word};
use crate::ops::scan::index_window::Cells;
use std::mem::size_of;
use types_core::{CommandId, SubTransactionId};

const COLUMNS: usize = 3;
const SAMPLE: usize = 256;
const MAX_ENTRIES: usize = 4096;
const ADMIT_HITS: u16 = 16;

#[derive(Default)]
pub(super) struct Points {
    remaining: u16,
    table: Option<Box<Table>>,
}

#[derive(Default, Clone, Copy)]
struct Entry {
    key: i32,
    block: u32,
    off: u16,
    nulls: u8,
    values: [Word; COLUMNS],
}

struct Table {
    command: CommandId,
    subxid: SubTransactionId,
    hits: u16,
    misses: u16,
    capacity: usize,
    entries: memledger::ChargedVec<Entry>,
}

impl Table {
    fn slot(&mut self, key: i32) -> &mut Entry {
        let bits = self.entries.len().trailing_zeros();
        let index = (key as u32).wrapping_mul(0x9e3779b1) >> (32 - bits);
        &mut self.entries.as_mut_slice()[index as usize]
    }

    // Grow only for a site with demonstrated key reuse. A direct-mapped
    // table can drop all prior entries on resize.
    #[cold]
    fn grow(&mut self) {
        let old = self.entries.len();
        if self.capacity > old && self.entries.resize(self.capacity, Entry::default()).is_ok() {
            self.entries.as_mut_slice()[..old].fill(Entry::default());
        }
    }
}

impl Points {
    pub(super) fn new(attnos: &[i16], heap: &Relation<'_>) -> Self {
        if heap.rd_id < types_core::catalog::FirstUnpinnedObjectId
            || !(1..=COLUMNS).contains(&attnos.len()) || attnos.iter().any(|&a| {
            a <= 0 || !heap.rd_att.attrs[a as usize - 1].attbyval
        }) {
            return Self::default();
        }
        Self { remaining: 128, table: None }
    }

    #[inline]
    pub(super) fn active(&self) -> bool {
        self.table.is_some()
    }

    #[inline]
    pub(super) fn sampling(&self) -> bool {
        self.remaining != 0
    }

    #[cold]
    fn start(&mut self, command: CommandId, subxid: SubTransactionId) {
        let Some((owner, _)) = gravity_driver::stmt_context() else { return };
        let budget = crate::inputs::work_mem_kb().max(0) as usize * 1024 / 16;
        let mut capacity = MAX_ENTRIES;
        while capacity * size_of::<Entry>() > budget {
            capacity /= 2;
        }
        if capacity < 32 {
            return;
        }
        let mut entries = memledger::ChargedVec::new(Some(owner), memledger::Kind::Region);
        if entries.resize(capacity.min(SAMPLE), Entry::default()).is_ok() {
            self.table = Some(Box::new(Table { command, subxid, hits: 0, misses: 0, capacity, entries })); // alloc: Node charged owner
        }
    }

    pub(super) fn save(&mut self, (key, command, subxid): (i32, CommandId, SubTransactionId),
                       pos: ScanPos, attnos: &[i16], vals: &[datum::Datum], nulls: &[bool]) {
        if self.remaining != 0 {
            self.remaining -= 1;
            if self.remaining == 0 {
                self.start(command, subxid);
            }
        }
        let Some(table) = self.table.as_mut() else { return };
        if table.command != command || table.subxid != subxid {
            self.table = None;
            return;
        }
        // A scan over mostly distinct keys should pay only for a small sample.
        if table.hits < ADMIT_HITS {
            table.misses += 1;
            if table.misses == 512 {
                self.table = None;
                return;
            }
        }
        let slot = table.slot(key);
        *slot = Entry { key, block: pos.block, off: pos.off, ..Entry::default() };
        // bounded("key-columns: one to three by-value outputs")
        for (i, &a) in attnos.iter().enumerate() {
            let j = a as usize - 1;
            if nulls[j] {
                slot.nulls |= 1 << i;
            } else {
                slot.values[i] = vals[j].as_u64();
            }
        }
    }
}

impl IndexSource {
    pub(super) fn replay_point(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        let Some(table) = &mut self.repeat.points.table else { return Ok(false) };
        let key = self.keys[0].sk_argument.as_i32();
        let entry = *table.slot(key);
        if entry.off == 0 || entry.key != key || table.command != self.snapshot.as_ref().expect("bound").curcid.get()
            || table.subxid != xact_seams::get_current_sub_transaction_id::call()
        {
            return Ok(false);
        }
        cancelpoll::step("index_source replay: one unique heap row").tick()?;
        // bounded("key-columns: one to three by-value outputs")
        for k in 0..self.recipe.attnos.len() {
            cells.put(k, entry.values[k], entry.nulls & (1 << k) != 0);
        }
        self.pos = ScanPos::row(self.recipe.heap, entry.block, entry.off);
        self.open = false;
        if table.hits < ADMIT_HITS {
            table.hits += 1;
            if table.hits == ADMIT_HITS {
                table.grow();
            }
        }
        Ok(true)
    }
}
