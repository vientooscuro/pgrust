//! Bounded reuse of small projections for interleaved unique key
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
    /// One-based index of a short text column, zero for by-value projections.
    text: u8,
    table: Option<Box<Table>>,
}

#[derive(Default, Clone, Copy)]
struct Entry {
    key: i32,
    block: u32,
    off: u16,
    nulls: u8,
    /// First entry in a bucket only. Occupies padding.
    hand: u8,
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
    fn first(&self, key: i32) -> usize {
        let bits = self.entries.len().trailing_zeros();
        ((key as u32).wrapping_mul(0x9e3779b1) >> (32 - bits)) as usize & !3
    }

    fn lookup(&self, key: i32) -> Entry {
        let first = self.first(key);
        let slots = self.entries.as_slice();
        slots[first..first + 4].iter().find(|e| e.off != 0 && e.key == key).copied().unwrap_or_default()
    }

    /// Replace one of four neighbours in rotation. Use the same buckets
    /// while sampling: collisions can hide reuse from the admission test.
    /// Hits never rewrite the cache and no entry grows or moves.
    fn save(&mut self, entry: Entry) {
        let first = self.first(entry.key);
        let slots = self.entries.as_mut_slice();
        let hand = slots[first].hand;
        slots[first + hand as usize] = entry;
        slots[first].hand = (hand + 1) & 3;
    }

    // Clear the sample when the hash mask changes.
    #[cold]
    fn grow(&mut self) {
        let old = self.entries.len();
        if self.capacity > old && self.entries.resize(self.capacity, Entry::default()).is_ok() {
            self.entries.as_mut_slice()[..old].fill(Entry::default());
        }
    }
}

/// Preserve either packed or ordinary inline text, including the header.
/// External and compressed data always use the regular tuple walk.
fn inline_text(image: &[u8]) -> Option<[Word; 2]> {
    let len = image.len();
    if !(1..=16).contains(&len) {
        return None;
    }
    #[cfg(target_endian = "little")]
    let packed = (len as u8) << 1 | 1;
    #[cfg(target_endian = "big")]
    let packed = len as u8 | 0x80;
    let plain = types_tuple::varatt::set_varsize_4b_word(len as u32).to_ne_bytes();
    if image[0] != packed && !image.starts_with(&plain) {
        return None;
    }
    let mut bytes = [0; 16];
    bytes[..len].copy_from_slice(image);
    Some([Word::from_ne_bytes(bytes[..8].try_into().ok()?), Word::from_ne_bytes(bytes[8..].try_into().ok()?)])
}

impl Points {
    pub(super) fn new(attnos: &[i16], heap: &Relation<'_>) -> Self {
        use types_core::catalog::{TEXTOID, VARCHAROID};
        if heap.rd_id < types_core::catalog::FirstUnpinnedObjectId || !(1..=COLUMNS).contains(&attnos.len()) {
            return Self::default();
        }
        let mut text = 0;
        for (i, &a) in attnos.iter().enumerate() {
            if a <= 0 {
                return Self::default();
            }
            let attr = &heap.rd_att.attrs[a as usize - 1];
            if !attr.attbyval {
                if text > 0 || attnos.len() > 2 || attr.attlen != -1 || !matches!(attr.atttypid, TEXTOID | VARCHAROID) {
                    return Self::default();
                }
                text = i as u8 + 1;
            }
        }
        Self { remaining: 128, text, table: None }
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
        // bounded("other: the capacity halves each turn, and 0 entries fit any budget")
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
                       pos: ScanPos, attnos: &[i16], vals: &[datum::Datum], nulls: &[bool], cells: &Cells<'_>) {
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
        if self.text != 0 {
            let lane = self.text as usize - 1;
            let other = 1 - lane;
            let mut entry = Entry { key, block: pos.block, off: pos.off, ..Entry::default() };
            if nulls[attnos[lane] as usize - 1] {
                entry.nulls |= 1 << lane;
            } else {
                let Some(image) = cells.last_image(lane).and_then(inline_text) else { return };
                entry.values[..2].copy_from_slice(&image);
            }
            if let Some(&a) = attnos.get(other) {
                if nulls[a as usize - 1] {
                    entry.nulls |= 1 << other;
                } else {
                    entry.values[2] = vals[a as usize - 1].as_u64();
                }
            }
            table.save(entry);
            return;
        }
        let mut slot = Entry { key, block: pos.block, off: pos.off, ..Entry::default() };
        // bounded("key-columns: one to three by-value outputs")
        for (i, &a) in attnos.iter().enumerate() {
            let j = a as usize - 1;
            if nulls[j] {
                slot.nulls |= 1 << i;
            } else {
                slot.values[i] = vals[j].as_u64();
            }
        }
        table.save(slot);
    }
}

impl IndexSource {
    pub(super) fn replay_point(&mut self, cells: &mut Cells<'_>) -> Result<bool> {
        let Some(table) = &mut self.repeat.points.table else { return Ok(false) };
        let key = self.keys[0].sk_argument.as_i32();
        let entry = table.lookup(key);
        if entry.off == 0 || entry.key != key || table.command != self.snapshot.as_ref().expect("bound").curcid.get()
            || table.subxid != xact_seams::get_current_sub_transaction_id::call()
        {
            return Ok(false);
        }
        cancelpoll::step("index_source replay: one unique heap row").tick()?;
        if self.repeat.points.text == 0 {
            // bounded("key-columns: one to three by-value outputs")
            for k in 0..self.recipe.attnos.len() {
                cells.put(k, entry.values[k], entry.nulls & (1 << k) != 0);
            }
        } else {
            let lane = self.repeat.points.text as usize - 1;
            // The local copy is word-aligned. put copies the complete validated
            // image into this row's window before growth or another probe.
            cells.put(lane, entry.values.as_ptr() as Word, entry.nulls & (1 << lane) != 0);
            if self.recipe.attnos.len() == 2 {
                let other = 1 - lane;
                cells.put(other, entry.values[2], entry.nulls & (1 << other) != 0);
            }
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
