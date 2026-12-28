//! Gravity backends: a v1 IR program as `gravity_program::Code` — mapped through TPDE, or interpreted as tier 0 (docs/gravity/backend.md).
#![deny(unsafe_code)]

use gravity_abi::Ctx;
use gravity_ir::{Func, Program, Type};
use gravity_program::Code;
use mcx::{MemoryContext, SendRoot};
use types_error::{PgError, PgResult, ERRCODE_INVALID_PARAMETER_VALUE};

pub use gravity_interp;
pub use gravity_ir;
pub use gravity_tpde;

pub mod cache;
#[cfg(not(target_family = "wasm"))]
pub mod disk;
pub mod dump;
pub mod perfmap;
pub mod promote;
mod raw;
#[cfg(target_family = "wasm")]
pub mod wasm;
pub use cache::{Lookup, Outcome};
pub use raw::{mapped, with_row_estimate};
use raw::{interp_run, rows_read, tier0_run};

/// The entry signature every `Code` speaks (abi-v2 §2): one `Ptr` (the ctx) in, one `I64` (the status) out.
pub fn check_entry(program: &Program, entry: Func) -> Result<(), String> {
    let f = program.funcs.get(entry.index()).ok_or_else(|| format!("gravity_backend: entry f{} of {} functions", entry.0, program.funcs.len()))?;
    if f.params.as_slice() != [Type::Ptr] || f.returns.as_slice() != [Type::I64] {
        return Err(format!("gravity_backend: entry {} is {:?} -> {:?}, not (ptr) -> (i64)", f.name, f.params, f.returns));
    }
    Ok(())
}

struct Mapped {
    compiled: gravity_tpde::Compiled<'static>,
    context: SendRoot,
}

fn check_entries(program: &Program, entries: &[Func]) -> PgResult<()> {
    for &e in entries {
        if let Err(m) = check_entry(program, e) {
            return Err(PgError::error(m).with_sqlstate(ERRCODE_INVALID_PARAMETER_VALUE).into());
        }
    }
    Ok(())
}

/// A `Code` per entry of `program` through the process-shared code cache (`cache`, docs/gravity/code-cache.md): the module
/// compiled once per content per process — every function in one compile, so a program of n pipelines costs one compile, not
/// n (D230) — and a hit for every later caller; the `Outcome` says which.
///
/// Tier 0 (H16 (d)): with `pgrust.gravity_tier0_rows` non-zero, a miss the interpreter can take hands back
/// tier-0 codes. Serial executions within the cap may interpret on first use and while the pool
/// compiles. Other executions obtain native code through the cache. Zero compiles immediately.
pub fn mapped_cached_all(program: &Program, entries: &[Func]) -> PgResult<(Vec<Code>, Outcome)> {
    mapped_cached_keyed(program, entries, None, &[])
}

/// `mapped_cached_all` under the program's code key when the caller holds it (`key`: `cache::key_of(program)`, gravity_lower
/// `Lowered::key`, taken once by the lowerer); `None`: taken here. D3886: the key is taken once per program, where a miss
/// hashed the whole IR in the lookup, again in `tiered_codes` or the compile, and once more in the pool's compile.
/// D4005: `sites` = lines of the program that run on fewer rows than the statement reads, each with those rows (exec
/// knobs/tier0.rs `site_rows`: a projection's entries and its node's planned rows); the derived cap weighs them (`sited_cap`).
pub fn mapped_cached_keyed(program: &Program, entries: &[Func], key: Option<cache::CodeKey>, sites: &[(u32, u64)]) -> PgResult<(Vec<Code>, Outcome)> {
    mapped_cached_for_page(program, entries, key, sites, None)
}

/// Existing site estimates may cover selected lines. Independent entries
/// instead price every function in entry order, including any repeats.
pub enum PagePrice {
    Sites(Vec<(u32, u64)>),
    Entries { visits: Vec<u64>, ceiling: u64 },
    /// Only the first entry reads the whole input. The rest read a page.
    SortedPage { read: u64, visits: u64 },
    /// The rows every entry visits over the whole first execution (exec knobs/tier0.rs `entry_reads`): the entries whose
    /// interpretation would cost more than their own compile are compiled alone, the rest interpret.
    Reads(Vec<u64>),
}

fn entry_cap(program: &Program, entries: &[Func], visits: &[u64]) -> Option<u64> {
    if entries.len() < program.funcs.len() {
        return cell_price(program, entries, visits);
    }
    if entries.len() != program.funcs.len() || entries.len() != visits.len() {
        return None;
    }
    // The caller supplies visit counts only. Derive the charged lines
    // from this very program, never from projections or pre-pruning tags.
    let sizes = entries.iter().map(|&e| {
        let lines = program.func(e).blocks.iter().map(|b| b.insts.len() as u64 + 1).sum::<u64>();
        (e.index(), lines)
    });
    entry_price(sizes, visits)
}

fn entry_price(sizes: impl ExactSizeIterator<Item = (usize, u64)>, visits: &[u64]) -> Option<u64> {
    use gravity_program::cost::compile::{
        COMPILE_FIXED, COMPILE_PER_LINE, INTERP_ROW_FLOOR, INTERP_ROW_PER_LINE,
    };
    if visits.is_empty() || sizes.len() != visits.len() {
        return None;
    }
    let mut seen = vec![false; visits.len()]; // alloc: Cold
    let mut lines = 0u64;
    let mut cost = 0.0;
    let mut peak = 0;
    for ((id, n), &rows) in sizes.zip(visits) {
        if n == 0 || rows == 0 || rows == u64::MAX || core::mem::replace(seen.get_mut(id)?, true) {
            return None;
        }
        lines = lines.checked_add(n)?;
        // Charge the interpreter floor on every entry. Forgo the
        // negative fixed term, which a split estimate could count twice.
        cost += (INTERP_ROW_PER_LINE.ns * n as f64).max(INTERP_ROW_FLOOR.ns) * rows as f64;
        peak = peak.max(rows);
    }
    let compile = COMPILE_FIXED.ns + COMPILE_PER_LINE.ns * lines as f64;
    // The driver must still check each actual width and row prediction.
    // Give it no more than the largest row estimate included in this price.
    (2.0 * cost <= compile).then_some(peak)
}

#[cfg(test)]
mod entry_price_tests {
    use super::entry_price;

    #[test]
    fn entry_price_requires_independent_complete_work() {
        let f = [(1, 60_000), (0, 1_000)];
        assert_eq!(entry_price(f.into_iter(), &[1, 900]), Some(900));
        assert_eq!(entry_price(f.into_iter(), &[900, 1]), None);
        assert_eq!(entry_price(f.into_iter(), &[1, 200_000]), None);
        assert_eq!(entry_price(f.into_iter(), &[1]), None);
        assert_eq!(entry_price(f.into_iter(), &[1, 0]), None);
        assert_eq!(entry_price(f.into_iter(), &[1, u64::MAX]), None);
        assert_eq!(entry_price([(1, 500), (1, 500)].into_iter(), &[1, 1]), None);
        assert_eq!(entry_price([(0, 500), (2, 500)].into_iter(), &[1, 1]), None);
        assert_eq!(entry_price([(0, 1)].into_iter(), &[10_000]), None);
    }
}


// Twin scalar readers keep separate pipelines but call a single
// appended IR function. The compiler sees the shared body once. The
// interpreter traverses it at the summed frequency of *all* callers.
fn cell_price(program: &Program, entries: &[Func], visits: &[u64]) -> Option<u64> {
    use gravity_ir::{Op, Terminator};
    // Twin stubs are the original entries in order. Every helper is
    // appended afterwards. Keep all other arrangements on the old path.
    if entries.len() != visits.len() || entries.iter().enumerate().any(|(i, e)| e.index() != i) {
        return None;
    }
    let mut expanded = vec![0u64; program.funcs.len()]; // alloc: Cold
    expanded.get_mut(..visits.len())?.copy_from_slice(visits);
    for (caller, f) in program.funcs.iter().enumerate() {
        for block in f.blocks.iter() {
            for (j, inst) in block.insts.iter().enumerate() {
                let Op::Call { callee, .. } = &inst.op else { continue };
                // Only a one-block direct tail call from an entry to
                // a helper. Reject cycles, calls from helpers and extra sites.
                if f.blocks.len() != 1 || j + 1 != block.insts.len()
                    || !matches!(&block.term, Terminator::Return(_))
                {
                    return None;
                }
                charge_stub(visits, &mut expanded, caller, callee.index())?;
            }
        }
    }
    // entry_price declines an unreferenced helper (visit count zero).
    let sizes = program.funcs.iter().enumerate().map(|(i, f)| {
        (i, f.blocks.iter().map(|b| b.insts.len() as u64 + 1).sum::<u64>())
    });
    entry_price(sizes, &expanded)?;
    visits.iter().copied().max()
}

fn charge_stub(visits: &[u64], expanded: &mut [u64], caller: usize, callee: usize) -> Option<()> {
    if callee < visits.len() {
        return None;
    }
    let count = expanded.get_mut(callee)?;
    *count = count.checked_add(*visits.get(caller)?)?;
    Some(())
}

#[cfg(test)]
mod cell_price_tests {
    use super::{charge_stub, entry_price};

    #[test]
    fn cell_price_charges_every_reader_and_no_other_graph() {
        let visits = [150, 150];
        let mut calls = [150, 150, 0];
        let sizes = [(0, 8), (1, 8), (2, 20_000)];
        assert_eq!(entry_price(sizes.into_iter(), &calls), None);
        assert_eq!(charge_stub(&visits, &mut calls, 0, 2), Some(()));
        assert_eq!(entry_price(sizes.into_iter(), &calls), Some(150));
        assert_eq!(charge_stub(&visits, &mut calls, 1, 2), Some(()));
        assert_eq!(calls[2], 300);
        assert_eq!(entry_price(sizes.into_iter(), &calls), None);
        assert_eq!(charge_stub(&visits, &mut calls, 1, 0), None);
        assert_eq!(charge_stub(&visits, &mut calls, 2, 2), None);
        assert_eq!(charge_stub(&visits, &mut calls, 1, 3), None);
        calls[2] = u64::MAX;
        assert_eq!(charge_stub(&visits, &mut calls, 0, 2), None);
    }
}

/// A hot scan should not force a wide scalar consumer through the
/// synchronous compiler. Only independent pipeline entries can split.
/// The IR kept for promotion and the module key both remain unchanged.
struct InitialNative {
    slots: Vec<usize>,
    peak: u64,
}

fn initial_native(program: &Program, entries: &[Func], visits: &[u64], ceiling: u64) -> Option<InitialNative> {
    if entries.len() != program.funcs.len() || visits.len() != entries.len()
        || cfg!(target_family = "wasm") || cache::budget_bytes() == 0
    {
        return None;
    }
    let sizes = entries.iter().map(|&entry| {
        let n = program.func(entry).blocks.iter().map(|b| b.insts.len() as u64 + 1).sum::<u64>();
        (entry.index(), n)
    });
    let trial = split_work(sizes, visits, ceiling)?;
    // No sibling function may call a candidate from the interpreter.
    // A leaf must not need a different function index after extraction.
    if program.funcs.iter().any(|f| f.blocks.iter().any(|b| {
        b.insts.iter().any(|i| matches!(i.op, gravity_ir::Op::Call { .. }))
    })) {
        return None;
    }
    Some(trial)
}

fn split_work(sizes: impl ExactSizeIterator<Item = (usize, u64)>, visits: &[u64], ceiling: u64) -> Option<InitialNative> {
    use gravity_program::cost::compile::{
        COMPILE_FIXED, COMPILE_PER_LINE, INTERP_ROW_FLOOR, INTERP_ROW_PER_LINE,
    };
    if visits.len() != sizes.len() || ceiling == 0 || ceiling == u64::MAX {
        return None;
    }
    let mut native = 0.0;
    let mut interp = 0.0;
    let mut slots = Vec::new(); // alloc: Cold
    let mut lines = 0u64;
    let mut peak = 0;
    for (i, ((entry, n), &rows)) in sizes.zip(visits).enumerate() {
        // Only the canonical one-entry-per-pipeline layout.
        if entry != i || n == 0 || rows == 0 || rows == u64::MAX {
            return None;
        }
        lines = lines.checked_add(n)?;
        peak = peak.max(rows);
        let compile = COMPILE_FIXED.ns + COMPILE_PER_LINE.ns * n as f64;
        let cost = (INTERP_ROW_PER_LINE.ns * n as f64).max(INTERP_ROW_FLOOR.ns) * rows as f64;
        if cost > compile {
            native += compile;
            slots.push(i); // alloc: Cold
        } else {
            interp += cost;
        }
    }
    let full = COMPILE_FIXED.ns + COMPILE_PER_LINE.ns * lines as f64;
    // Pay the fixed compiler overhead separately for every extra module.
    // Keep the ordinary twofold margin for all interpreted entries.
    if slots.is_empty() || ceiling > peak || peak as f64 * INTERP_ROW_FLOOR.ns > full
        || 2.0 * native > full || native + 2.0 * interp > full
    {
        return None;
    }
    Some(InitialNative { slots, peak: ceiling })
}

/// `PagePrice::Reads`: the entries to compile before the first row, by each entry's own break-even (the interpreter's
/// extra over its rows against the compile of its lines, tier 0's twofold margin on the interpreter's side), and the row
/// cap of the rest. Refused (the whole-module compile) unless the split saves a quarter of that compile at least: every
/// extra module pays the compiler's fixed cost, and the pool compiles the whole module besides.
fn reads_split(program: &Program, entries: &[Func], visits: &[u64]) -> Option<InitialNative> {
    if entries.len() != program.funcs.len() || visits.len() != entries.len()
        || cfg!(target_family = "wasm") || cache::budget_bytes() == 0
        || !entries.iter().enumerate().all(|(i, e)| e.index() == i)
    {
        return None;
    }
    if program.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i.op, gravity_ir::Op::Call { .. })))) {
        return None;
    }
    let sizes = entries.iter().map(|&e| program.func(e).blocks.iter().map(|b| b.insts.len() as u64 + 1).sum::<u64>());
    split_reads(sizes, visits)
}

fn split_reads(sizes: impl ExactSizeIterator<Item = u64>, visits: &[u64]) -> Option<InitialNative> {
    use gravity_program::cost::compile::{COMPILE_FIXED, COMPILE_PER_LINE, INTERP_ROW_FLOOR, INTERP_ROW_PER_LINE};
    if visits.len() != sizes.len() {
        return None;
    }
    let (mut native, mut interp, mut lines, mut peak) = (0.0, 0.0, 0u64, 0u64);
    let mut slots = Vec::new(); // alloc: Cold
    for (i, (n, &rows)) in sizes.zip(visits).enumerate() {
        if n == 0 || rows == u64::MAX {
            return None;
        }
        lines = lines.checked_add(n)?;
        let compile = COMPILE_FIXED.ns + COMPILE_PER_LINE.ns * n as f64;
        let cost = (INTERP_ROW_PER_LINE.ns * n as f64).max(INTERP_ROW_FLOOR.ns) * rows.max(1) as f64;
        if 2.0 * cost > compile {
            native += compile;
            slots.push(i); // alloc: Cold
        } else {
            interp += cost;
            peak = peak.max(rows.max(1));
        }
    }
    let full = COMPILE_FIXED.ns + COMPILE_PER_LINE.ns * lines as f64;
    if peak == 0 || native + 2.0 * interp > 0.75 * full {
        return None;
    }
    Some(InitialNative { slots, peak })
}

#[cfg(test)]
mod split_reads_tests {
    use super::split_reads;

    #[test]
    fn only_the_entries_that_read_many_rows_compile() {
        // a 158k-row filtered scan beside three wide entries of a few rows each
        let plan = split_reads([900u64, 12_000, 9_000, 7_000].into_iter(), &[158_000, 3, 1, 40]).unwrap();
        assert_eq!(plan.slots, [0]);
        assert_eq!(plan.peak, 40);
        // nothing heavy: every entry interprets
        let all = split_reads([900u64, 12_000].into_iter(), &[20, 3]).unwrap();
        assert!(all.slots.is_empty());
        assert_eq!(all.peak, 20);
    }

    #[test]
    fn a_split_that_saves_little_or_knows_too_little_is_refused() {
        // the heavy entries are most of the module
        assert!(split_reads([20_000u64, 1_000].into_iter(), &[50_000, 2]).is_none());
        // every entry heavy
        assert!(split_reads([2_000u64, 3_000].into_iter(), &[50_000, 90_000]).is_none());
        // an unknown estimate, or a mismatch
        assert!(split_reads([2_000u64, 3_000].into_iter(), &[u64::MAX, 2]).is_none());
        assert!(split_reads([2_000u64, 3_000].into_iter(), &[2]).is_none());
    }
}

/// Compile selected leaves synchronously through the standard mapping
/// cache. Failure of this optional path falls back to the ordinary module
/// compile, except that resource errors and cancellation must propagate.
fn native_leaves(program: &Program, entries: &[Func], key: cache::CodeKey, split: &InitialNative)
    -> PgResult<Option<Vec<(usize, Code)>>> {
    use types_error::error::{ERRCODE_OUT_OF_MEMORY, ERRCODE_QUERY_CANCELED, errcode_to_category};
    let mut ready = Vec::with_capacity(split.slots.len()); // alloc: Cold
    for &i in &split.slots {
        let f = entries[i];
        let Some(leaf) = program.leaf(f, Some(cache::birth_owner())) else {
            return Ok(None);
        };
        match compiled(&leaf, Func(0)) {
            Ok((code, _)) => {
                // D303: preserve the original entry's semantic identity,
                // retaining the leaf's own mapping, byte count and owner.
                ready.push((i, code.with_identity(key.0 ^ f.0 as u128))); // alloc: Cold
            }
            Err(e) => {
                let class = errcode_to_category(e.sqlstate());
                if e.message() == cache::INTERRUPTED || class == errcode_to_category(ERRCODE_OUT_OF_MEMORY)
                    || class == errcode_to_category(ERRCODE_QUERY_CANCELED)
                {
                    return Err(e);
                }
                return Ok(None);
            }
        }
    }
    Ok(Some(ready))
}

#[cfg(test)]
mod initial_native_tests {
    use super::split_work;

    #[test]
    fn initial_native_prices_the_full_sort_and_only_a_page_of_lookups() {
        let shape = [(0, 7_000), (1, 45_000)];
        let plan = split_work(shape.into_iter(), &[24_000, 100], 100).unwrap();
        assert_eq!(plan.slots, [0]);
        assert_eq!(plan.peak, 100);
        assert!(split_work(shape.into_iter(), &[24_000, 1_000], 1_000).is_none());
        assert!(split_work(shape.into_iter(), &[40, 100], 100).is_none());
    }

    #[test]
    fn initial_native_prices_all_leaves_and_rejects_an_expensive_head() {
        let shape = [(0, 30_000), (1, 1_600), (2, 1_800), (3, 1_500)];
        let mut rows = [2, 11_000, 5_000, 4];
        let plan = split_work(shape.into_iter(), &rows, 6).unwrap();
        assert_eq!(plan.slots, [1, 2]);
        assert_eq!(plan.peak, 6);
        assert!(split_work(shape.into_iter(), &rows[..2], 6).is_none());
        assert!(split_work(shape.into_iter(), &rows, 50_000).is_none());
        assert!(split_work([(0, 30_000), (0, 500)].into_iter(), &[2, 800], 2).is_none());
        rows[1] = u64::MAX;
        assert!(split_work(shape.into_iter(), &rows, 6).is_none());
        rows[1] = 400_000;
        assert!(split_work(shape.into_iter(), &rows, 6).is_none());
        rows[1] = 1;
        rows[0] = 3_000;
        assert!(split_work(shape.into_iter(), &rows, 6).is_none());
        rows[0] = 2;
        rows[2] = 2;
        assert!(split_work(shape.into_iter(), &rows, 2).is_none());
        assert!(split_work([(0, 100), (1, 30_000)].into_iter(), &[1, 4_000], 1).is_none());
    }
}

/// Try a page-specific cost only if the ordinary automatic estimate
/// would synchronously compile. Explicit tier choices take precedence.
pub fn mapped_cached_for_page(
    program: &Program,
    entries: &[Func],
    key: Option<cache::CodeKey>,
    sites: &[(u32, u64)],
    page: Option<&dyn Fn() -> Option<PagePrice>>,
) -> PgResult<(Vec<Code>, Outcome)> {
    mapped_cached_for_execution(program, entries, key, sites, page, false)
}

/// A caller that can finish without starting the driver may request
/// on-demand compilation. A zero cap tells the driver to promote at
/// its first real start, independent of all current and future estimates.
pub fn mapped_cached_for_execution(
    program: &Program,
    entries: &[Func],
    key: Option<cache::CodeKey>,
    sites: &[(u32, u64)],
    page: Option<&dyn Fn() -> Option<PagePrice>>,
    on_demand: bool,
) -> PgResult<(Vec<Code>, Outcome)> {
    let estimate = |rows| {
        if rows == u64::MAX { None } else { page.and_then(|f| f()) }
    };
    mapped_cached_for_plan(program, entries, key, sites, &estimate, on_demand)
}

/// The estimate is consulted only after the ordinary first-run price
/// declined. An unknown scan count requires its own cost model.
pub fn mapped_cached_for_plan(
    program: &Program,
    entries: &[Func],
    key: Option<cache::CodeKey>,
    sites: &[(u32, u64)],
    price: &dyn Fn(u64) -> Option<PagePrice>,
    on_demand: bool,
) -> PgResult<(Vec<Code>, Outcome)> {
    check_entries(program, entries)?;
    debug_assert!(key.map_or(true, |k| k == cache::key_of(program)), "gravity backend: a code key that is not the program's");
    let key = key.unwrap_or_else(|| cache::key_of(program));
    let (cap, derived) = tier0_rows(program);
    let (rows, bound) = if cap != 0 { rows_read() } else { (u64::MAX, u64::MAX) };
    if tier_log() {
        let sizes: Vec<u64> = entries.iter().map(|&e| program.func(e).blocks.iter().map(|b| b.insts.len() as u64 + 1).sum()).collect(); // alloc: Cold
        let calls = program.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i.op, gravity_ir::Op::Call { .. }))));
        eprintln!("TIERLOG admit key={:x} lines={} funcs={} entries={} calls={} cap={} derived={} rows={} bound={} on_demand={} hit={} sizes={:?}",
            key.0 as u64, ir_lines(program), program.funcs.len(), entries.len(), calls, cap, derived, rows as i64, bound as i64, on_demand, cache::lookup_keyed(key, entries).is_some(), sizes);
    }
    if on_demand && derived && rows == u64::MAX && !cfg!(target_family = "wasm")
        && tier0_hold_ms() == 0 && cache::budget_bytes() != 0
    {
        if let Some(h) = cache::lookup_keyed(key, entries) {
            return Ok(h);
        }
        if tier0_ok(program).is_ok() {
            // Keep one owned IR in the program's eviction weight.
            // No estimate or bound from the first parameter is cached.
            return tiered_codes(program, entries, 0, u64::MAX, key, true);
        }
    }
    // a module a process of this binary already compiled maps from the persistent cache: native code from the first run,
    // whatever the rows (no interpreter, no pool job)
    #[cfg(not(target_family = "wasm"))]
    if tier0_env() == Tier0Env::Unset && tier0_hold_ms() == 0 && cache::budget_bytes() != 0 && disk_pays(program, rows) && disk::has(key) {
        if tier_log() { eprintln!("TIERLOG path key={:x} disk", key.0 as u64); }
        return compiled_keyed(key, program, entries);
    }
    let cap = if derived { sited_cap(program, rows, sites).unwrap_or(cap) } else { cap };
    let mut split = None;
    let alternative = if derived && rows > cap {
        price(rows)
            .and_then(|price| match price {
                PagePrice::SortedPage { read, visits } => {
                    if rows == u64::MAX || entries.len() < 2 { return None; }
                    let mut prices = vec![visits; entries.len()]; // alloc: Cold
                    prices[0] = read;
                    let policy = initial_native(program, entries, &prices, visits)?;
                    if policy.slots != [0] { return None; }
                    split = Some(policy);
                    Some(visits)
                }
                PagePrice::Reads(visits) => {
                    let policy = reads_split(program, entries, &visits);
                    if tier_log() { eprintln!("TIERLOG split key={:x} got={:?}", key.0 as u64, policy.as_ref().map(|p| (p.slots.clone(), p.peak))); }
                    let policy = policy?;
                    let max = policy.peak;
                    if !policy.slots.is_empty() {
                        split = Some(policy);
                    }
                    Some(max)
                }
                PagePrice::Sites(_) if rows == u64::MAX => None,
                PagePrice::Sites(charges) => page_cap(ir_lines(program), rows, &charges),
                PagePrice::Entries { visits, ceiling } => entry_cap(program, entries, &visits).or_else(|| {
                    if rows == u64::MAX {
                        return None;
                    }
                    let policy = initial_native(program, entries, &visits, ceiling)?;
                    // The usual entry price requires a serial first entry.
                    if policy.slots.first() == Some(&0) { return None; }
                    let max = policy.peak;
                    split = Some(policy);
                    Some(max)
                }),
            })
    } else {
        None
    };
    let cap = alternative.unwrap_or(cap);
    if alternative.is_some() || cap != 0 && rows <= cap {
        if let Some(h) = cache::lookup_keyed(key, entries) {
            return Ok(h);
        }
        match tier0_ok(program) {
            Ok(()) => {
                let leaves = match &split {
                    Some(s) => native_leaves(program, entries, key, s)?,
                    None => Some(Vec::new()),
                };
                if let Some(leaves) = leaves {
                    if tier_log() { eprintln!("TIERLOG path key={:x} tier0 cap={} alt={} native_leaves={}", key.0 as u64, cap, alternative.is_some(), leaves.len()); }
                    fires::fire("tier0.interpreted"); // shapecheck fire signal (REGISTRY EX-18): a miss runs its first execution interpreted
                    let (mut codes, outcome) = tiered_codes(program, entries, cap, bound, key, alternative.is_some())?;
                    for (i, code) in leaves {
                        codes[i] = code;
                    }
                    return Ok((codes, outcome));
                }
            }
            Err(_) => {
                TIER0_REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
    #[cfg(not(target_family = "wasm"))]
    if derived && !cfg!(target_os = "macos") {
        let t = std::time::Instant::now();
        if let Some(codes) = parallel_native(program, entries, key)? {
            if tier_log() { eprintln!("TIERLOG path key={:x} parallel us={} lookup={:?}", key.0 as u64, t.elapsed().as_micros(), codes.1.lookup as u8); }
            return Ok(codes);
        }
    }
    if tier_log() {
        let t = std::time::Instant::now();
        let r = compiled_keyed(key, program, entries);
        let tm = r.as_ref().map(|c| c.1.timing).unwrap_or_default();
        let passes: Vec<u64> = gravity_tpde::view::PASS_TOTAL_NS.iter().map(|a| a.load(std::sync::atomic::Ordering::Relaxed) / 1000).collect(); // alloc: Cold
        eprintln!("TIERLOG path key={:x} sync us={} view={} analysis={} encode={} install={} total={} passes_us={:?}", key.0 as u64, t.elapsed().as_micros(), tm.view_ns / 1000, tm.analysis_ns / 1000, tm.encode_ns / 1000, tm.install_ns / 1000, tm.total_ns / 1000, passes);
        return r;
    }
    #[cfg(not(target_os = "macos"))]
    return compiled_keyed(key, program, entries);
    #[cfg(target_os = "macos")]
    return compiled_or_interpreted(key, program, entries);
}

/// macOS safety net: a compile the platform refused to map executable (`gravity_tpde::MAPPING_REFUSED`, e.g. a build
/// whose runtime forbids writable-then-executable memory) runs the program interpreted (tier 0's interpreter, the
/// reference semantics, uncached: the next miss tries the compile again) instead of failing the statement. Every other
/// error, and a program the interpreter refuses, stays the compile's error.
#[cfg(target_os = "macos")]
fn compiled_or_interpreted(key: cache::CodeKey, program: &Program, entries: &[Func]) -> PgResult<(Vec<Code>, Outcome)> {
    match compiled_keyed(key, program, entries) {
        Err(e) if e.message() == gravity_tpde::MAPPING_REFUSED && tier0_ok(program).is_ok() => {
            MAPPING_REFUSED_INTERPRETED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let shared = std::sync::Arc::new(program.clone_owned(Some(cache::PROGRAM_CACHES))); // alloc: Program
            let mut out = Vec::with_capacity(entries.len()); // alloc: Program
            for &f in entries {
                out.push(interp_shared(shared.clone(), f, key.0).map_err(|m| Box::new(PgError::error(m)))?);
            }
            Ok((out, Outcome { lookup: Lookup::Miss, key, bytes: 0, timing: Default::default(), ns: 0 }))
        }
        r => r,
    }
}

// Partition only independent native entries. A break-even estimate based
// on the smaller half keeps small modules on the ordinary compile path.
#[cfg(not(target_family = "wasm"))]
fn halves(sizes: impl ExactSizeIterator<Item = (Func, usize)>) -> Option<[Vec<Func>; 2]> {
    const MIN_LINES: usize = 1500;
    let mut ranked: Vec<_> = sizes.collect(); // alloc: Cold
    ranked.sort_unstable_by_key(|&(f, n)| (core::cmp::Reverse(n), f.0));
    let mut parts = [Vec::new(), Vec::new()];
    let mut cost = [0usize; 2];
    for (f, n) in ranked {
        let i = usize::from(cost[1] < cost[0]);
        cost[i] = cost[i].checked_add(n)?;
        parts[i].push(f); // alloc: Cold
    }
    if cost[0].min(cost[1]) < MIN_LINES { return None; }
    // Submit the smaller one, leaving time for the worker to claim it.
    if cost[0] < cost[1] { parts.swap(0, 1); }
    Some(parts)
}

#[cfg(not(target_family = "wasm"))]
fn parallel_native(program: &Program, entries: &[Func], key: cache::CodeKey) -> PgResult<Option<(Vec<Code>, Outcome)>> {
    use std::sync::Arc;
    if entries.len() < 2 || entries.len() != program.funcs.len()
        || !entries.iter().enumerate().all(|(i, e)| e.index() == i)
    {
        return Ok(None);
    }
    let start = std::time::Instant::now();
    let sizes = entries.iter().map(|&f| {
        let n = program.func(f).blocks.iter().map(|b| b.insts.len() + 1).sum::<usize>();
        (f, n)
    });
    let Some([front, back]) = halves(sizes) else { return Ok(None) };
    if cache::budget_bytes() == 0 || tier0_hold_ms() != 0 || perfmap::mode() != 0 || dump::dir().is_some() {
        return Ok(None);
    }
    if let Some(hit) = cache::lookup_keyed(key, entries) { return Ok(Some(hit)); }
    let ka = cache::part_key(key, &front);
    let kb = cache::part_key(key, &back);
    let ia = &entries[..front.len()];
    let ib = &entries[..back.len()];
    let cached_a = cache::lookup_keyed(ka, ia);
    let cached_b = cache::lookup_keyed(kb, ib);
    let cold = cached_a.is_none() && cached_b.is_none();
    if cold && !promote::spare() { return Ok(None); }
    let pending = if cached_b.is_none() {
        let Some(b) = program.leaves(&back, Some(cache::PROGRAM_CACHES)) else { return Ok(None) };
        Some(Arc::new(b)) // alloc: Program
    } else {
        None
    };
    let (ca, oa) = match cached_a {
        Some(pair) => pair,
        None => {
            let Some(a) = program.leaves(&front, Some(cache::birth_owner())) else { return Ok(None) };
            if let Some(b) = &pending {
                promote::submit_spare(b.clone(), ib.into(), kb); // alloc: Program
            }
            compiled_keyed(ka, &a, ia)?
        }
    };
    // A normal cache claim joins the worker. It handles interrupts, a
    // busy or stopped worker, eviction and a failed speculative compile.
    let (cb, ob) = match (cached_b, pending) {
        (Some(pair), _) => pair,
        (None, Some(b)) => compiled_keyed(kb, &b, ib)?,
        (None, None) => unreachable!(),
    };
    let mut out = Vec::with_capacity(entries.len()); // alloc: Cold
    for (which, codes) in [(&front, ca), (&back, cb)] {
        for (&f, code) in which.iter().zip(codes) {
            out.push((f.0, code.with_identity(key.0 ^ f.0 as u128))); // alloc: Cold
        }
    }
    out.sort_unstable_by_key(|i| i.0);
    let codes = out.into_iter().map(|(_, c)| c).collect(); // alloc: Program
    let lookup = match (oa.lookup, ob.lookup) {
        (Lookup::Hit, Lookup::Hit) => Lookup::Hit,
        (Lookup::Miss, _) | (_, Lookup::Miss) => Lookup::Miss,
        _ => Lookup::Lost,
    };
    let mut timing = oa.timing;
    timing.view_ns += ob.timing.view_ns;
    timing.analysis_ns += ob.timing.analysis_ns;
    timing.encode_ns += ob.timing.encode_ns;
    timing.install_ns += ob.timing.install_ns;
    timing.total_ns += ob.timing.total_ns;
    let total = Outcome { key, lookup, bytes: oa.bytes + ob.bytes, timing, ns: start.elapsed().as_nanos() as u64 };
    Ok(Some((codes, total)))
}

/// Misses whose compile the platform refused to map, run interpreted instead (`compiled_or_interpreted`, macOS only).
#[cfg(target_os = "macos")]
pub static MAPPING_REFUSED_INTERPRETED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A TPDE compile's scratch context, owned at birth as the code's root is (`cache::birth_owner`: the compiling
/// statement's on a backend, the program caches' on the compile pool): `gravity_tpde::compile_owned`'s `own`.
fn own_scratch(c: &MemoryContext) {
    c.set_owner(cache::birth_owner());
}

/// Mapping a filed image (a file read, the relocation walk, the page protections: about `DISK_LOAD_NS`) beats
/// interpreting the first execution only when the interpreter's extra over the statement's rows costs more; a statement of
/// a few rows over a small program interprets as before and the compile pool maps the image beside it.
#[cfg(not(target_family = "wasm"))]
fn disk_pays(program: &Program, rows: u64) -> bool {
    use gravity_program::cost::compile::{INTERP_ROW_FLOOR, INTERP_ROW_PER_LINE};
    const DISK_LOAD_NS: f64 = 150_000.0;
    rows == u64::MAX || (INTERP_ROW_PER_LINE.ns * ir_lines(program) as f64).max(INTERP_ROW_FLOOR.ns) * rows.max(1) as f64 > DISK_LOAD_NS
}

/// The TPDE compile of a module for the code cache, with the mapper's relocatable image when the persistent cache is on
/// (`disk`: the cache files it under the module's key).
#[cfg(not(target_family = "wasm"))]
fn tpde_compile(ctx: &'static MemoryContext, program: &Program, tags: Option<&gravity_ir::JitTags>) -> PgResult<gravity_tpde::Compiled<'static>> {
    match disk::on() {
        true => gravity_tpde::compile_exporting(ctx.mcx(), program, own_scratch, tags),
        false => gravity_tpde::compile_tagged(ctx.mcx(), program, own_scratch, tags),
    }
}

#[cfg(not(target_family = "wasm"))]
fn compiled_all(program: &Program, entries: &[Func]) -> PgResult<(Vec<Code>, Outcome)> {
    cache::get_or_compile_all(program, entries, |ctx| tpde_compile(ctx, program, None))
}

/// The compile pool's compile of a module (promote.rs `run`): `compiled_all`, with the key held `hold_ms` first inside its
/// claim (D3811's fault injection, `TIER0_HOLD_ENV`), so a promotion of the same module waits on that compile as it waits
/// on a long one (cache `Flight::wait`).
#[cfg(not(target_family = "wasm"))]
pub(crate) fn pool_compiled_all(program: &Program, entries: &[Func], hold_ms: u64, key: cache::CodeKey) -> PgResult<(Vec<Code>, Outcome)> {
    cache::get_or_compile_keyed(key, program, entries, |ctx| {
        if hold_ms != 0 {
            pgsync::thread::sleep(std::time::Duration::from_millis(hold_ms));
        }
        perfmap::with_tags(key.0, |tags| tpde_compile(ctx, program, tags))
    })
}

#[cfg(target_family = "wasm")]
pub(crate) fn pool_compiled_all(program: &Program, entries: &[Func], _hold_ms: u64, _key: cache::CodeKey) -> PgResult<(Vec<Code>, Outcome)> {
    compiled_all(program, entries)
}

/// `compiled_all` under the program's key, taken once by the caller (`tiered_codes`).
#[cfg(not(target_family = "wasm"))]
fn compiled_keyed(key: cache::CodeKey, program: &Program, entries: &[Func]) -> PgResult<(Vec<Code>, Outcome)> {
    cache::get_or_compile_keyed(key, program, entries, |ctx| perfmap::with_tags(key.0, |tags| tpde_compile(ctx, program, tags)))
}

/// wasm32: one gravity_wasm module installed into the server's function table (`wasm`, lane wasmjit stage 2); TPDE is
/// native-only.
#[cfg(target_family = "wasm")]
fn compiled_all(program: &Program, entries: &[Func]) -> PgResult<(Vec<Code>, Outcome)> {
    wasm::compiled_all(program, entries)
}

#[cfg(target_family = "wasm")]
fn compiled_keyed(_key: cache::CodeKey, program: &Program, entries: &[Func]) -> PgResult<(Vec<Code>, Outcome)> {
    wasm::compiled_all(program, entries)
}

/// `pgrust.gravity_tier0_rows` (docs/gravity/breakers.md "Knobs", exec knobs/tier0.rs): the rows at most every pipeline of a
/// tier-0 program predicts; 0 = tier 0 off; unset = the cost home's break-even for the program's IR (`tier0_cap`). Read at
/// each miss through the GUC seam (a session's SET counts).
pub const TIER0_GUC: &str = "pgrust.gravity_tier0_rows";
/// `PGRUST_GRAVITY_TIER0`: `force` = every miss the interpreter can take is tier 0 whatever its rows (the agreement
/// run); `off` = none, whatever the option says; `fail` = `force`, and every promotion's compile fails (the fault
/// injection: the code stays interpreted, rows = PG's) (read once).
pub const TIER0_ENV: &str = "PGRUST_GRAVITY_TIER0";
/// `PGRUST_GRAVITY_TIER0_HOLD_MS` (exec knobs/tier0.rs; D3811's fault injection, server start only, as
/// `PGRUST_GRAVITY_TIER0=fail`): the compile pool's compile of a module a tier-0 miss hands it holds the module's key this
/// many ms before it compiles (at most the cost home's `TIER0_HOLD_MAX_MS`), so the program's next execution waits for it
/// (cache `Flight::wait`) as for a long compile. Unset, unparsable or 0 = no hold (read once).
pub const TIER0_HOLD_ENV: &str = "PGRUST_GRAVITY_TIER0_HOLD_MS";

/// `PGRUST_GRAVITY_TIERLOG`: one stderr line per backend admission with the tier inputs (read once).
fn tier_log() -> bool {
    static ON: pgsync::OnceLock<bool> = pgsync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = gravity_driver::env::set("PGRUST_GRAVITY_TIERLOG");
        if on {
            fn clock() -> u64 {
                static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
                T0.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
            }
            gravity_tpde::set_clock(clock);
        }
        on
    })
}

fn tier0_hold_ms() -> u64 {
    static HOLD: pgsync::OnceLock<u64> = pgsync::OnceLock::new();
    *HOLD.get_or_init(|| gravity_driver::env::num::<u64>(TIER0_HOLD_ENV).unwrap_or(0).min(gravity_program::cost::runtime::TIER0_HOLD_MAX_MS))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tier0Env {
    Unset,
    Force,
    Off,
    Fail,
}

fn tier0_env() -> Tier0Env {
    static FORCED: pgsync::OnceLock<Tier0Env> = pgsync::OnceLock::new();
    *FORCED.get_or_init(|| match gravity_driver::env::text(TIER0_ENV).as_deref().map(str::trim) {
        Some("force") => Tier0Env::Force,
        Some("off") => Tier0Env::Off,
        Some("fail") => Tier0Env::Fail,
        _ => Tier0Env::Unset,
    })
}

/// The row cap for this miss: the env override, else the option, else the break-even for `program` (`tier0_cap`); 0
/// without the GUC seam. And whether it is the break-even (`sited_cap` may weigh it).
fn tier0_rows(program: &Program) -> (u64, bool) {
    match tier0_env() {
        Tier0Env::Force | Tier0Env::Fail => (u64::MAX, false),
        Tier0Env::Off => (0, false),
        Tier0Env::Unset if gravity_driver::env::guc_installed() => gravity_driver::env::guc_num::<u64>(TIER0_GUC).map_or_else(|| (tier0_cap(program), true), |n| (n, false)),
        Tier0Env::Unset => (0, false),
    }
}

/// The cost home's tier-0 cap for `program` (gap-optoverfit EX-18, `gravity_program::cost::compile`): the rows whose
/// interpretation costs half the compile of its IR lines (every function's instructions and block terminators).
pub fn tier0_cap(program: &Program) -> u64 {
    gravity_program::cost::compile::tier0_rows(ir_lines(program))
}

/// Every function's instructions and block terminators.
fn ir_lines(program: &Program) -> u64 {
    program.funcs.iter().flat_map(|f| f.blocks.iter()).map(|b| b.insts.len() as u64 + 1).sum()
}

/// D4005: the break-even when some of the program's lines run on fewer rows than the statement reads (`rows`): each site's
/// lines count the share of a statement row they run on (its rows over `rows`, at most 1), the rest a whole row, so the
/// interpreter's extra per row is that many lines' (`cost::compile::tier0_rows_running`); the compile is every line's.
/// `None` (the plain cap) without a site or a bound on the rows. The tagged lines are the lowering's, before dead blocks
/// were emptied, so they are held to the program's.
fn sited_cap(program: &Program, rows: u64, sites: &[(u32, u64)]) -> Option<u64> {
    sited_rows(ir_lines(program), rows, sites)
}

/// `sited_cap` over a program of `lines` lines.
fn sited_rows(lines: u64, rows: u64, sites: &[(u32, u64)]) -> Option<u64> {
    if sites.is_empty() || rows == 0 || rows == u64::MAX {
        return None;
    }
    let saved: f64 = sites.iter().map(|&(l, r)| l as f64 * (1.0 - r.min(rows) as f64 / rows as f64)).sum();
    Some(gravity_program::cost::compile::tier0_rows_running(lines, lines as f64 - saved.min(lines as f64)))
}

/// The interpreter's minimum cost is per row *visited*. If each IR
/// line belongs to a separately priced page entry, use the busiest entry
/// instead of a filtered relation's total row count for that floor. This
/// applies only to bounded page estimates, whose entries never overlap.
/// A partial map or a broad inner retains the ordinary whole-scan price.
fn page_cap(lines: u64, rows: u64, charges: &[(u32, u64)]) -> Option<u64> {
    let plain = gravity_program::cost::compile::tier0_rows(lines);
    if lines != 0 && charges.iter().all(|&(_, read)| read <= plain)
        && charges.iter().map(|&(n, _)| u64::from(n)).sum::<u64>() == lines
    {
        return Some(plain);
    }
    sited_rows(lines, rows, charges).filter(|&cap| rows <= cap)
}

#[cfg(test)]
mod sited {
    use super::{page_cap, sited_rows};
    use gravity_program::cost::compile::tier0_rows;

    #[test]
    fn a_fully_priced_page_pays_the_floor_only_for_visited_rows() {
        let lines = 32_000;
        let rel = 100_000;
        let cap = tier0_rows(lines);
        let page = [(30_000, cap), (2_000, 1)];
        assert!(sited_rows(lines, rel, &page).unwrap() < rel);
        assert_eq!(page_cap(lines, rel, &page), Some(cap));
        assert_eq!(page_cap(lines, rel, &page[..1]), None);
        assert_eq!(page_cap(lines, rel, &[(30_000, cap + 1), (2_000, 1)]), None);
        assert_eq!(page_cap(lines, rel, &[(30_000, 1), (2_000, u64::MAX)]), None);
        assert_eq!(page_cap(lines, rel, &[]), None);
    }

    #[test]
    fn a_projection_over_few_rows_raises_the_cap() {
        // 50,000 of 55,000 lines project the 2 rows a filter keeps of 1,000 read: the cap clears the 1,000
        let cap = sited_rows(55_000, 1_000, &[(50_000, 2)]).unwrap();
        assert!(cap > 1_000 && tier0_rows(55_000) < 1_000, "{cap} against the plain {}", tier0_rows(55_000));
        // a site on every row the statement reads (or more, or unknown) saves nothing
        assert_eq!(sited_rows(55_000, 1_000, &[(50_000, 1_000)]), Some(tier0_rows(55_000)));
        assert_eq!(sited_rows(55_000, 1_000, &[(50_000, u64::MAX)]), Some(tier0_rows(55_000)));
        // no site, or no bound on the statement's rows: the plain cap
        assert_eq!(sited_rows(55_000, 1_000, &[]), None);
        assert_eq!(sited_rows(55_000, u64::MAX, &[(50_000, 2)]), None);
        // tagged lines past the program's (dead blocks emptied after the lowering) are held to its lines
        assert_eq!(sited_rows(1_000, 1_000, &[(5_000, 0)]), sited_rows(1_000, 1_000, &[(1_000, 0)]));
    }
}

/// Misses tier 0 could not take (a host the interpreter refuses), compiled at once.
pub static TIER0_REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// What the interpreter refuses at run time (`Trap::UnsupportedHostSignature`), checked before tier 0 is chosen: a host
/// with more than 8 arguments or a float argument or result.
fn tier0_ok(program: &Program) -> Result<(), String> {
    for h in program.host_fns.iter() {
        if h.params.len() > 8 || h.params.iter().any(|t| t.is_float()) || h.ret.is_some_and(|t| t.is_float()) {
            return Err(format!("host {} {:?} -> {:?}", h.name, h.params, h.ret)); // alloc: Cold
        }
    }
    Ok(())
}

/// What the tier-0 codes of one module share: its IR until its compiled code is filed, then that code alone. A program
/// that never runs again would keep its IR, some ten times its code, for as long as the program tiers keep the program.
pub(crate) struct Module {
    key: cache::CodeKey,
    ir: pgsync::Mutex<Option<std::sync::Arc<Program>>>,
    made: pgsync::OnceLock<std::sync::Arc<cache::Entry>>,
    /// `Code::tier0_held`.
    held: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Module {
    fn new(key: cache::CodeKey, ir: std::sync::Arc<Program>) -> std::sync::Arc<Module> {
        let held = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(ir.bytes())); // alloc: Program
        std::sync::Arc::new(Module { key, ir: pgsync::Mutex::new(Some(ir)), made: pgsync::OnceLock::new(), held }) // alloc: Program
    }

    /// The IR; `None` once `made` is set. A run that took it ends on it.
    fn ir(&self) -> Option<IrHold> {
        pgsync::lock(&self.ir).clone().map(|p| IrHold(Some(p)))
    }

    fn made(&self) -> &std::sync::Arc<cache::Entry> {
        self.made.get().expect("the IR goes after the module is made")
    }

    /// The module's compile filed it (or failed: nothing changes): the IR goes. Not on wasm, whose codes are table
    /// indexes the installation gives.
    pub(crate) fn land(&self) {
        if cfg!(target_family = "wasm") || self.made.get().is_some() {
            return;
        }
        let Some(e) = cache::filed(self.key) else { return };
        let bytes = e.bytes();
        if self.made.set(e).is_ok() {
            self.held.store(bytes, std::sync::atomic::Ordering::Relaxed);
            self.free();
        }
    }

    fn free(&self) {
        let gone = pgsync::lock(&self.ir).take();
        drop(IrHold(gone));
    }

    fn promoted(&self, es: &[Func], i: usize) -> Result<Code, String> {
        let Some(ir) = self.ir() else { return Ok(cache::code_of(self.made(), es[i])) };
        let code = promoted(ir.program(), es, i, self.key)?;
        drop(ir);
        self.land();
        Ok(code)
    }
}

/// A hold on a module's IR. It ends, an unwind's way too, on the program caches' account, where the IR was made
/// (`tiered_codes`): any hold may be the last, which frees it.
struct IrHold(Option<std::sync::Arc<Program>>);

impl IrHold {
    fn program(&self) -> &std::sync::Arc<Program> {
        self.0.as_ref().expect("held until the drop")
    }
}

impl Drop for IrHold {
    fn drop(&mut self) {
        let _home = cache::home().enter();
        drop(self.0.take());
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        self.free();
    }
}

/// One tier-0 code per entry: the interpreter over a copy of the IR now, the whole module compiled through the cache at
/// the promotion (every entry's `up` compiles it once; the later ones hit). Each code's identity is the IR's content key
/// and its entry (D303): the program key tells two tier-0 programs of one descriptor shape apart.
/// The module's compile is handed to the pool now. Eligible runs interpret until the pool releases its
/// job. No submission under fault injection (`PGRUST_GRAVITY_TIER0=fail`: the promotion must fail) or with the cache off.
fn tiered_codes(program: &Program, entries: &[Func], cap: u64, bound: u64, key: cache::CodeKey, page_leader: bool) -> PgResult<(Vec<Code>, Outcome)> {
    let id = key.0;
    // one copy of the IR for every entry's interpreter and the promotion's compile, on the program caches (it outlives the
    // statement: the codes and the compile pool hold it)
    let shared = {
        // the compile pool may free it: made and freed on the program caches' account (`Module::free`)
        let _home = cache::home().enter();
        std::sync::Arc::new(program.clone_unpooled(cache::PROGRAM_CACHES)) // alloc: Program
    };
    for &f in entries {
        check_entry(&shared, f).map_err(|e| Box::new(PgError::error(e)))?;
    }
    let module = Module::new(key, shared.clone());
    let all: std::sync::Arc<[Func]> = entries.into(); // alloc: Program
    // A zero cap reserves compilation for the first driver start.
    let pending = if cap != 0 && tier0_env() != Tier0Env::Fail && cache::budget_bytes() != 0 {
        let hold = tier0_hold_ms();
        let job = promote::submit(shared, std::sync::Arc::downgrade(&module), all.clone(), hold, key);
        // D3811 explicitly exercises cancellation while waiting for a held cache key.
        if hold == 0 { job } else { std::sync::Weak::new() }
    } else {
        std::sync::Weak::new()
    };
    let mut out = Vec::with_capacity(entries.len()); // alloc: Program
    for (i, &f) in entries.iter().enumerate() {
        let t0 = Code::interp(tier0_run, Box::new(Tier0State { module: module.clone(), entry: f })).with_identity(id ^ f.0 as u128); // alloc: Program
        let (m, es) = (module.clone(), all.clone());
        let up = move || m.promoted(&es, i);
        out.push(Code::tiered(t0, cap, Box::new(up)).tier0_bound(bound).tier0_held(module.held.clone()).tier0_page(page_leader).tier0_module(id).tier0_background(pending.clone()).with_identity(id ^ f.0 as u128)); // alloc: Program
    }
    Ok((out, Outcome { lookup: Lookup::Miss, key, bytes: 0, timing: Default::default(), ns: 0 }))
}

/// A tier-0 code's promotion: entry `i` of the whole module compiled through the cache. The code generator's refusal or
/// caught panic comes back as the reason (the code stays interpreted, `Tiered::promote`); a resource error PG would raise
/// too (class 53, insufficient resources: out of memory; class 57, operator intervention: a cancel) is thrown as an ereport
/// is, the statement's error as PG's.
///
/// D3811: a compile stopped by a pending interrupt (D2909's stop points), or a wait for the compile pool's compile of the
/// module ended by one (cache `Flight::wait`), takes the interrupt through the host's check (`cache::take_interrupt`):
/// PostgreSQL's own error (a cancel's 57014, a terminate's FATAL) thrown as an ereport is, and the code is not failed (a
/// failure is never retried: a cancel would leave the program interpreted for good). An interrupt that raised nothing (a
/// catch-up) promotes again. With no check installed (a test without the host) it is the reason, as before.
fn promoted(p: &Program, es: &[Func], i: usize, key: cache::CodeKey) -> Result<Code, String> {
    promoted_out(p, es, i, key).map(|c| c.0)
}

/// `promoted`, with the code cache's outcome for it (`Outcome::lookup`: whether this call compiled; `ns`: the compile, or
/// the wait for another's).
fn promoted_out(p: &Program, es: &[Func], i: usize, key: cache::CodeKey) -> Result<(Code, Outcome), String> {
    if tier0_env() == Tier0Env::Fail {
        return Err("gravity backend: PGRUST_GRAVITY_TIER0=fail (fault injection)".to_string()); // alloc: Cold
    }
    // TPDE compiles the entire module, but only this entry needs a mapped
    // handle. Rebuilding every handle for each promotion is quadratic.
    // The wasm installation indexes its table by the original entry order.
    #[cfg(not(target_family = "wasm"))]
    let (es, i) = (core::slice::from_ref(&es[i]), 0);
    loop {
        match compiled_keyed(key, p, es) {
            Ok((mut c, out)) => return Ok((c.swap_remove(i), out)),
            Err(e) if e.message() == cache::INTERRUPTED => match cache::take_interrupt() {
                Err(raised) => std::panic::panic_any(raised),
                Ok(true) => continue,
                Ok(false) => return Err(e.message().to_string()), // alloc: Cold
            },
            Err(e) => {
                let class = types_error::error::errcode_to_category(e.sqlstate());
                if class == types_error::error::errcode_to_category(types_error::error::ERRCODE_OUT_OF_MEMORY) || class == types_error::error::errcode_to_category(types_error::error::ERRCODE_QUERY_CANCELED) {
                    std::panic::panic_any(e);
                }
                return Err(e.message().to_string()); // alloc: Cold
            }
        }
    }
}

/// D3168 S0: a pipeline's staged function (gravity_program `Staged`) from `side`, that function alone
/// (`gravity_ir::Program::leaf`), copied onto the program caches as tier 0's IR is: compiled through the code cache the
/// first time its plain function hands a call on, once per module in the process; interpreted under `interp` (the plain
/// code's own form: a rig's interpreter) and where the code generator refuses it (as a failed promotion is), so the rows
/// never depend on the compile. An interrupt or a resource error the compile meets is thrown as `promoted` throws it.
/// `tag`: its shape's memo entry (gravity_program `stage_memo`), marked chosen at the make; 0: none.
/// The IR is the code cache's (`cache::file_side`): in its bytes, freed by its trim. A side whose IR the trim took makes
/// no code: its plain function runs with the stage off, and its shape, chosen, lowers the staged function again.
pub fn staged(side: &Program, interp: bool, tag: u64) -> Box<dyn gravity_program::code::Staged> {
    let own = memledger::charge::Charge::open(cache::PROGRAM_CACHES, memledger::charge::release_of(cache::PROGRAM_CACHES), memledger::Kind::Region, memledger::charge::Door::Heap, core::mem::size_of::<Side>() as u64);
    let ir = cache::file_side(side.clone_owned(Some(cache::PROGRAM_CACHES))); // alloc: Program charged PROGRAM_CACHES (the IR's root is the caches' from its birth; SideIr::own its Arc block and root header)
    Box::new(Side { _own: own, ir, interp, tag, trimmed: core::sync::atomic::AtomicBool::new(false), code: pgsync::OnceLock::new() }) // alloc: Program charged PROGRAM_CACHES (Side::_own: the box; the IR's root is the caches' from its birth)
}

/// `staged`'s function: its box's bytes on the program caches (`_own`), its IR in the code cache, the code once made.
struct Side {
    _own: memledger::charge::Charge,
    ir: cache::SideRef,
    interp: bool,
    tag: u64,
    trimmed: core::sync::atomic::AtomicBool,
    code: pgsync::OnceLock<Code>,
}

impl Drop for Side {
    fn drop(&mut self) {
        self.ir.forget();
    }
}

impl gravity_program::code::Staged for Side {
    fn code(&self) -> Option<&Code> {
        use core::sync::atomic::Ordering::Relaxed;
        if let Some(c) = self.code.get() {
            return Some(c);
        }
        if self.trimmed.load(Relaxed) {
            return None;
        }
        if self.tag != 0 {
            gravity_program::code::stage_memo::chose(self.tag);
        }
        let Some(ir) = self.ir.get() else {
            self.trimmed.store(true, Relaxed);
            return None;
        };
        let _ = self.code.set(staged_made(ir.ir(), self.interp));
        drop(ir);
        // its module is the code cache's (an interpreted one has its own copy): the IR is done
        self.ir.forget();
        self.code.get()
    }
}

fn staged_made(p: &Program, interpret: bool) -> Code {
    use std::sync::atomic::Ordering::Relaxed;
    let (key, f) = (cache::key_of(p), Func(0));
    let made = if interpret { Err(String::new()) } else { promoted_out(p, &[f], 0, key) };
    let code = match made {
        Ok((code, out)) => {
            if out.lookup != Lookup::Hit {
                gravity_program::code::STAGED_COMPILED.fetch_add(1, Relaxed);
                gravity_program::code::STAGED_NS.fetch_add(out.ns, Relaxed);
            }
            code
        }
        Err(_) => interp(p.clone_owned(Some(cache::PROGRAM_CACHES)), f).expect("a staged function is a pipeline entry"),
    };
    gravity_program::code::STAGED_MADE.fetch_add(1, Relaxed);
    fires::fire_shared("join.probe.staged.made"); // shapecheck fire signal (D3168 S0): a staged function made at run time
    code
}

/// `mapped_cached_all` for one entry.
pub fn mapped_cached(program: &Program, entry: Func) -> PgResult<(Code, Outcome)> {
    let (mut codes, o) = mapped_cached_all(program, &[entry])?;
    Ok((codes.pop().expect("one entry, one code"), o))
}

/// Never tier 0: the driver never promotes a kernel's code.
pub fn compiled(program: &Program, entry: Func) -> PgResult<(Code, Outcome)> {
    check_entries(program, &[entry])?;
    let (mut codes, o) = compiled_all(program, &[entry])?;
    Ok((codes.pop().expect("one entry, one code"), o))
}

/// Server start (the catalog pre-warm worker): one compile through the cache, so the process's
/// first miss pays its own compile alone — the cache's parent context (a thread of its own) and
/// the compiler's first-use paths cost a fresh server's first statement ~0.5 ms
/// (docs/gravity/cold-floor.md §2). The entry stays cached under its content key (a few bytes).
pub fn warm() -> PgResult<()> {
    let mut pb = gravity_ir::builder::ProgramBuilder::new();
    let f = pb.declare_func("warm", &[Type::Ptr], &[Type::I64]);
    let mut b = pb.define(f);
    let k = b.iconst(Type::I64, 0);
    b.ret(&[k]);
    drop(b);
    compiled_all(&pb.finish(), &[f]).map(|_| ())
}

/// One interpreted call. The one landing pad: a trap's panic (or a host's unwind) is parked and `Code::call` resumes it on
/// return.
fn interpret(program: &Program, entry: Func, ctx: *mut gravity_abi::Ctx) -> i64 {
    gravity_abi::status::unwind::pad(|| match gravity_interp::Interp::new(program).run(entry, &[ctx as u64]) {
        Ok(r) => r[0] as i64,
        Err(trap) => panic!("gravity_backend: the interpreter trapped in {}: {trap:?}", program.func(entry).name),
    })
    .unwrap_or(0)
}

struct Tier0State {
    module: std::sync::Arc<Module>,
    entry: Func,
}

struct InterpState {
    program: std::sync::Arc<Program>,
    entry: Func,
}

/// `Code::interp` over `program`'s `entry`: tier 0, the reference semantics; every call walks the IR. Its identity is the
/// IR's content key and the entry (D303: every interpreted entry is one function, so the program key must see the IR).
pub fn interp(program: Program, entry: Func) -> Result<Code, String> {
    let id = cache::key_of(&program).0;
    interp_shared(std::sync::Arc::new(program), entry, id) // alloc: Program
}

/// `interp` over a program shared with its other entries (tier 0's codes of one module: one copy of the IR, one content
/// key `key` taken by the caller).
fn interp_shared(program: std::sync::Arc<Program>, entry: Func, key: u128) -> Result<Code, String> {
    check_entry(&program, entry)?;
    Ok(Code::interp(interp_run, Box::new(InterpState { program, entry })).with_identity(key ^ entry.0 as u128)) // alloc: Program
}
