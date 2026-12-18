//! A necessary condition for a leading date_part(year[, month]) equality.
//! Rejecting obvious misses before deforming the rest of an index row also
//! avoids touching the projection's wide or by-reference values.
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use adt_datetime::{date2j, POSTGRES_EPOCH_JDATE, USECS_PER_DAY};
use adt_timestamp::{END_TIMESTAMP, MIN_TIMESTAMP};
use gravity_decompose::expr::{const_bytes, const_fixed_bytes};
use types_core::catalog::{FLOAT8OID, INTERVALOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use types_nodes::{Node, NodeList};
use types_snapshot::{SnapshotData, SNAPSHOT_MVCC};

use super::{IndexSource, SiteRecipe};
use crate::{HostRegistry, Recipe};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Clock {
    attno: i16,
    shift: i64,
    zoned: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Span {
    clock: Clock,
    lo: i64,
    hi: i64,
}

impl Span {
    fn accepts(&self, slot: &mut types_slot::SlotData<'static>) -> bool {
        let mut null = false;
        let ts = exectuples::slot_getattr(slot, i32::from(self.clock.attno), &mut null).as_i64();
        if null { return false }
        // Let the original expression handle infinite and overflowing
        // timestamps at its usual point in the demand order.
        if !(MIN_TIMESTAMP..END_TIMESTAMP).contains(&ts) { return true }
        let Some(t) = ts.checked_add(self.clock.shift) else { return true };
        !(MIN_TIMESTAMP..END_TIMESTAMP).contains(&t) || (self.lo..self.hi).contains(&t)
    }
}

fn date_part(n: Node<'_>, rel: u32) -> Option<(Clock, bool, i32)> {
    let op = n.as_op_expr()?;
    if op.opno != 670 || op.opfuncid != 293 || op.args.len() != 2 { return None }
    let f = op.args.nth(0).as_func_expr()?;
    let zoned = match f.funcid {
        1171 => true,
        2021 => false,
        _ => return None,
    };
    if f.args.len() != 2 { return None }
    let units = f.args.nth(0).as_const()?;
    if units.consttype != TEXTOID { return None }
    let s = const_bytes(units)?;
    let year = s.eq_ignore_ascii_case(b"year");
    if !year && !s.eq_ignore_ascii_case(b"month") { return None }
    let c = op.args.nth(1).as_const()?;
    if c.consttype != FLOAT8OID || c.constisnull || !c.constbyval { return None }
    let x = c.constvalue.as_f64();
    if x != f64::from(x as i32) { return None }
    let ts = f.args.nth(1);
    let (v, shift) = if let Some(o) = ts.as_op_expr() {
        if o.args.len() != 2 { return None }
        let interval = o.args.nth(1).as_const()?;
        if interval.consttype != INTERVALOID { return None }
        let image = const_fixed_bytes(interval, 16)?;
        if image[8..] != [0; 8] { return None }
        let n = i64::from_ne_bytes(image[..8].try_into().ok()?);
        let us = match (o.opfuncid, zoned) {
            (1189, true) | (2032, false) => n,
            (1190, true) | (2033, false) => n.checked_neg()?,
            _ => return None,
        };
        (o.args.nth(0).as_var()?, us)
    } else {
        (ts.as_var()?, 0)
    };
    let typ = if zoned { TIMESTAMPTZOID } else { TIMESTAMPOID };
    if v.varno != rel as i32 || v.varattno <= 0 || v.varlevelsup != 0 || v.vartype != typ { return None }
    Some((Clock { attno: v.varattno, shift, zoned }, year, x as i32))
}

fn span(qual: &NodeList<'_>, rel: u32) -> Option<Span> {
    let mut clock = None;
    let (mut year, mut month) = (None, None);
    // Never move a test across an earlier call that can raise or act.
    for q in qual.iter() {
        if q.as_null_test().is_some_and(|t| !t.argisrow && t.arg.and_then(|a| a.as_var()).is_some_and(|v| v.varattno > 0)) {
            continue;
        }
        let Some((t, annual, k)) = date_part(q, rel) else { break };
        if clock.is_some_and(|x| x != t) { break }
        clock = Some(t);
        if annual { year = Some(k) } else { month = Some(k) }
        if year.is_some() && month.is_some() { break }
    }
    let clock = clock?;
    let y = year.filter(|y| (1..=9999).contains(y))?;
    let m = month.unwrap_or(1);
    if !(1..=12).contains(&m) { return None }
    let start = |y, m| i64::from(date2j(y, m, 1) - POSTGRES_EPOCH_JDATE) * USECS_PER_DAY;
    let end = if month.is_none() || m == 12 { start(y + 1, 1) } else { start(y, m + 1) };
    // Keep either boundary in the original program, independent of a
    // changing session zone. Even POSIX offsets reach 167:59:60, plus
    // a possible hour for daylight saving.
    let margin = if clock.zoned { 8 * USECS_PER_DAY } else { 0 };
    if clock.zoned && !adt_datetime::tz::with_session_timezone(|zone| zone.is_some_and(|zone| {
        let z = &zone.state;
        z.leapcnt == 0 && z.ttis[..z.typecnt as usize].iter().all(|x| i64::from(x.tt_utoff).abs() * 1_000_000 <= margin)
    })) {
        return None;
    }
    Some(Span { clock, lo: start(y, m) - margin, hi: end + margin })
}

impl SiteRecipe {
    /// Called only on the statement's freshly bound main registry.
    pub fn calendar_filter(&mut self, qual: &NodeList<'_>, rel: u32, reg: &HostRegistry) -> bool {
        if self.only || self.filter.is_some() || self.worker().is_some() || self.ranges().is_some()
            || self.leaves().is_some() || self.index_am != super::BTREE_AM_OID
        {
            return false;
        }
        let Some(range) = span(qual, rel) else { return false };
        self.misses = history(reg, self, range);
        self.filter = Some(Rc::new(move |slot| Ok(range.accepts(slot)))); // alloc: Program
        true
    }
}

// Only empty, complete walks are shared. A match in the prefilter
// disqualifies a probe even if a later SQL condition discards that row.
pub(super) struct Misses {
    span: Span,
    entries: RefCell<Entries>,
}

struct Entries {
    owner: Option<memledger::Owner>,
    snapshot: Weak<SnapshotData<'static>>,
    command: types_core::CommandId,
    subxid: types_core::SubTransactionId,
    slots: [Option<i32>; 64],
}

impl Misses {
    fn new(span: Span) -> Self {
        let entries = RefCell::new(Entries {
            owner: None,
            snapshot: Weak::new(),
            command: 0,
            subxid: 0,
            slots: [None; 64],
        });
        Self { span, entries }
    }

    fn lookup(&self, source: &IndexSource, key: i32, store: bool) -> bool {
        let Some(snapshot) = &source.snapshot else { return false };
        let Some((owner, _)) = gravity_driver::stmt_context() else { return false };
        if snapshot.snapshot_type != SNAPSHOT_MVCC { return false }
        let subxid = xact_seams::get_current_sub_transaction_id::call();
        let mut e = self.entries.borrow_mut();
        if e.owner != Some(owner) || e.subxid != subxid || e.command != snapshot.curcid.get()
            || !e.snapshot.upgrade().is_some_and(|s| Rc::ptr_eq(&s, snapshot))
        {
            e.owner = Some(owner);
            e.snapshot = Rc::downgrade(snapshot);
            e.command = snapshot.curcid.get();
            e.subxid = subxid;
            e.slots.fill(None);
            if store { return false }
        }
        let slot = (key as u32).wrapping_mul(0x9e37_79b9) >> 26;
        let hit = e.slots[slot as usize] == Some(key);
        if store { e.slots[slot as usize] = Some(key) }
        hit
    }
}

fn full_key(recipe: &SiteRecipe, span: Span) -> Option<i16> {
    use types_scan::scankey::{SK_ISNULL, SK_SEARCHNOTNULL};
    let k = recipe.keys.first()?;
    // Exactly int4eq on the leading integer key. The only admitted
    // extra key, timestamp IS NOT NULL, excludes no possible match.
    let col = *recipe.key_heap_attnos.first()?;
    if k.sk_attno != 1 || col <= 0 || k.sk_flags != 0 || k.sk_func.fn_oid != 65
        || k.sk_strategy != types_scan::BTEqualStrategyNumber || k.sk_subtype != types_core::INT4OID
    {
        return None;
    }
    match recipe.nkeys {
        1 => Some(col),
        2 if recipe.keys[1].sk_flags == (SK_ISNULL | SK_SEARCHNOTNULL)
            && recipe.key_heap_attnos[1] == span.clock.attno => Some(col),
        _ => None,
    }
}

fn history(registry: &HostRegistry, recipe: &SiteRecipe, span: Span) -> Option<Rc<Misses>> {
    if !xact_seams::get_current_sub_transaction_id::is_installed()
        || !xact_seams::isolation_is_serializable::is_installed() || xact_seams::isolation_is_serializable::call()
    {
        return None;
    }
    let column = full_key(recipe, span)?;
    // Bound the cost of finding another branch on a large Append.
    for prior in registry.recipes.iter().rev().take(32) {
        let Recipe::Index(old) = prior else { continue };
        let Some(cache) = &old.misses else { continue };
        if old.heap == recipe.heap && cache.span == span && old.key_heap_attnos[0] == column {
            return Some(cache.clone());
        }
    }
    Some(Rc::new(Misses::new(span))) // alloc: Program
}

impl IndexSource {
    // Even across two different indexes the same equality on an
    // unfiltered heap column covers all rows needed by either scan.
    pub(super) fn cached_miss(&mut self) -> bool {
        let Some(misses) = &self.recipe.misses else { return false };
        let Some(index) = &self.index else { return false };
        if !self.heap.as_ref().is_some_and(super::heap_am)
            || index.rd_opfamily.first() != Some(&1976) || index.rd_opcintype.first() != Some(&types_core::INT4OID)
            || !index.rd_index.as_ref().is_some_and(|i| {
                !i.has_indpred && i.indisvalid && i.indisready
                    && self.recipe.keys.iter().zip(&self.recipe.key_heap_attnos).all(|(k, a)| {
                        i.indkey.get(k.sk_attno as usize - 1) == Some(a)
                    })
            })
        {
            return false;
        }
        let key = self.keys[0].sk_argument.as_i32();
        if misses.lookup(self, key, false) { return true }
        self.pending_miss = Some(key);
        false
    }

    pub(super) fn complete_miss(&mut self) {
        if let (Some(key), Some(misses)) = (self.pending_miss.take(), &self.recipe.misses) {
            misses.lookup(self, key, true);
        }
    }
}
